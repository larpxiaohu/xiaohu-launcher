//! The engine's functions around structures for rays ([`super::super::rays`]): their memory, their sizes, those of the game's files, and what
//! builds, copies and unpacks them.
use super::super::rays::Inputs;
use super::*;

/// What is known of the engine here.
pub(super) mod place {
    /// Which half of the memory for records of structures that are built every frame is filled, and how far each is.
    pub(crate) const TRANSIENT_HALF: usize = 0x75A_4824;
    pub(crate) const TRANSIENT: usize = 0x75A_4810;
    /// Structures to be given back, by list: how many, and (behind four bytes) where they are, of [`GONE`] bytes each.
    pub(crate) const LISTS_GONE: usize = 0x840_A4D4;
    pub(crate) const GONE: usize = 0x30;
    /// The engine's import of the builder's question how big a structure gets.
    pub(crate) const SIZES: usize = 0x679_3F98;
    /// Where the engine copies the bytes of a file's structure into memory of its own, to bring them up to date from then on.
    pub(crate) const BYTES_COPIED: usize = 0x4EE_17BD;
    pub(crate) const BYTES_COPIED_CALL: [u8; 5] = [0xE8, 0x9E, 0xED, 0x05, 0x01];
    /// Where the engine asks for memory it cannot do without: it stops itself when there is none.
    pub(crate) const INSISTED: usize = 0x56A_BF96;
    pub(crate) const INSISTED_CALL: [u8; 5] = [0xE8, 0x95, 0x92, 0x9C, 0xFA];
    /// The one function that says how many materials of what rays may hit fit in a frame. Tables are made and filled by what it says. This is its
    /// answer for the smaller console, half of the other's.
    pub(crate) const MATERIALS_FIT: usize = 0x4EE_01C7;
    pub(crate) const MATERIALS_FIT_SMALL: [u8; 5] = [0xB8, 0x00, 0x20, 0x00, 0x00];
    pub(crate) const MATERIALS_FIT_LARGE: [u8; 5] = [0xB8, 0x00, 0x40, 0x00, 0x00];
    /// How much memory structures may take, the files' counted as large as they are there: 250 MiB with the least of ray tracing and for the smaller
    /// console, 500 for the larger one. The engine takes a stretch of that size and leaves out of a frame what goes past it. (The first is
    /// `mov qword ptr [..], imm32`, the other `mov eax, imm32`.)
    pub(crate) const ROOM_LEAST: usize = 0x325_E763;
    pub(crate) const ROOM_LEAST_SMALL: [u8; 11] = [0x48, 0xC7, 0x05, 0x72, 0x20, 0x1C, 0x05, 0x00, 0x00, 0xA0, 0x0F];
    pub(crate) const ROOM_LEAST_LARGE: [u8; 11] = [0x48, 0xC7, 0x05, 0x72, 0x20, 0x1C, 0x05, 0x00, 0x00, 0x40, 0x1F];
    pub(crate) const ROOM: usize = 0x325_E7E1;
    pub(crate) const ROOM_SMALL: [u8; 5] = [0xB8, 0x00, 0x00, 0xA0, 0x0F];
    pub(crate) const ROOM_LARGE: [u8; 5] = [0xB8, 0x00, 0x00, 0x40, 0x1F];
    /// How many structures of files may be new in a frame: 256, and twice as many while a place loads (`shl eax, 8`, `add eax, 256`, with `eax` 0 or 1).
    /// Each is built at its full size and made smaller some frames later, so what is new at once decides how much memory they take at the most.
    pub(crate) const FILES_NEW_FIT: usize = 0x16E_F80F;
    pub(crate) const FILES_NEW_FIT_MANY: [u8; 8] = [0xC1, 0xE0, 0x08, 0x05, 0x00, 0x01, 0x00, 0x00];
    /// 32 with the smaller console's settings, 64 with the larger one's, and twice as many while a place loads.
    pub(crate) const FILES_NEW_FIT_SMALL: [u8; 8] = [0xC1, 0xE0, 0x05, 0x05, 0x20, 0x00, 0x00, 0x00];
    pub(crate) const FILES_NEW_FIT_LARGE: [u8; 8] = [0xC1, 0xE0, 0x06, 0x05, 0x40, 0x00, 0x00, 0x00];
    /// Of this frame: how many there are (16 bits), how many structures of files are new and how many may be, and the bytes of the engine's own.
    pub(crate) const MATERIALS_USED: usize = 0x840_D918;
    pub(crate) const FILES_NEW: usize = 0x840_D8E8;
    pub(crate) const FILES_NEW_MOST: usize = 0x840_D908;
    pub(crate) const BYTES_COUNTED: usize = 0x840_DB10;
    /// The most of those bytes, and how many of them wait to be given back.
    pub(crate) const BYTES_MOST: usize = 0x842_07F0;
    pub(crate) const BYTES_GOING: usize = 0x842_0800;
    /// Where the engine asks of a structure of a file that is new in the frame whether its geometry comes with it; it is counted among the new ones then, if
    /// there may be one more. (What the engine makes itself is counted there too, but goes past this call.) And the function that answers.
    pub(crate) const COMES_WITH: usize = 0x29_301D;
    pub(crate) const COMES_WITH_CALL: [u8; 5] = [0xE8, 0xCE, 0x5E, 0x07, 0x00];
    pub(crate) const HAS_GEOMETRY: usize = 0x30_8EF0;
    /// Where the engine's scene-build loop asks whether a scene has instances to build. When a scene becomes empty, the engine skips rebuilding
    /// its top-level structures so they keep pointing at freed bottom-level structures; returning 1 for a stale empty scene has the loop build
    /// an empty top-level structure instead.
    pub(crate) const SCENE_BUILD: usize = 0x16E_FAA6;
    pub(crate) const SCENE_BUILD_CALL: [u8; 5] = [0xE8, 0xE5, 0x8A, 0x8E, 0x03];
    pub(crate) const SCENE_VALID: usize = 0x4FD_8590;
    pub(crate) const SCENE_COUNT_AT: usize = 0x10C;
    pub(crate) const SCENE_RECORDS_AT: usize = 0x18;
    pub(crate) const SCENE_RECORD_STRIDE: usize = 0x70;
    pub(crate) const SCENE_RECORD_NODE_AT: usize = 0x18;
}

slots! { O_MEMORY O_MEMORY_BACK O_FILE O_GONE O_STRETCH }

thread_local! {
    /// The engine takes the stretch it deals out by itself.
    static STRETCH: Cell<bool> = const { Cell::new(false) };
    /// What became of the new structure of a file the engine is at ([`comes_with`]).
    static TURN: Cell<Option<Turn>> = const { Cell::new(None) };
}

/// Whether a new structure of a file comes into the frame.
#[derive(Clone, Copy)]
enum Turn {
    Comes,
    /// It does not. So many new ones may be in a frame, which the engine is not to know until it is done with this one.
    Waits(u32),
}

fn put<T>(at: usize, value: T) {
    // SAFETY: the callers': a field or variable of the engine's, on a thread that may write it.
    unsafe { (at as *mut T).write_unaligned(value) };
}

/// Memory for a structure: how much, and whether from the heap for everything (else a piece of the engine's own stretch).
extern "system" fn memory(bytes: u64, of_heap: u8) -> u64 {
    let Some(s) = STATE.get() else { return 0 };
    let rays = &s.r.rays;
    // (With ray tracing off a structure is as big as nothing.)
    if bytes == 0 && !rays.on() {
        return 0;
    }
    if of_heap != 0 {
        let at = if STRETCH.get() { rays.take_stretch(bytes) } else { rays.take(bytes) };
        return at.unwrap_or_else(|| {
            s.r.why("no memory for a structure");
            0
        });
    }
    let at = original!(O_MEMORY, fn(u64, u8) -> u64, bytes, of_heap);
    if at == 0 || rays.piece(at, bytes) {
        return at;
    }
    s.r.why("no memory behind a structure");
    original!(O_MEMORY_BACK, fn(u64) -> (), at);
    0
}

/// The same where the engine stops itself if there is none. With ray tracing off a structure takes nothing, which is no answer there: it gets the least
/// there is, and nothing is built in it.
extern "system" fn insisted(bytes: u64, of_heap: u8) -> u64 {
    let Some(s) = STATE.get() else { return 0 };
    memory(at_least(bytes, s.r.rays.on(), s.r.rays.least), of_heap)
}

fn at_least(bytes: u64, on: bool, least: u64) -> u64 {
    if bytes == 0 && !on { least } else { bytes }
}

/// It is given back.
extern "system" fn memory_back(at: u64) {
    if at != 0 && STATE.get().is_some_and(|s| s.r.rays.given_back(at, "given back")) {
        return;
    }
    original!(O_MEMORY_BACK, fn(u64) -> (), at);
}

/// The engine makes the stretch out of which it deals memory for structures by itself.
extern "system" fn stretch(bytes: u64) {
    STRETCH.set(true);
    original!(O_STRETCH, fn(u64) -> (), bytes);
    STRETCH.set(false);
    tracing::info!("PC renderer: the engine has {} MiB for structures it makes itself", bytes >> 20);
}

/// The API's answer to how big a structure gets: the device, the description, a stream of it (none here), where the answer goes.
pub(in crate::render) extern "system" fn sizes(_: usize, description: usize, _: usize, to: *mut [u64; 3]) {
    let mut answer = [0; 3];
    // SAFETY: the engine's description, alive for the call.
    listening("a structure's sizes", |s| answer = unsafe { s.r.rays.sizes_of(description) });
    // SAFETY: the engine's room for the answer.
    unsafe { to.write_unaligned(answer) };
}

/// A structure of one of the game's files is there: the engine's own function has written down where it is (its entry, which it returns).
#[allow(clippy::too_many_arguments, reason = "the engine's")]
extern "system" fn of_file(
    a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64, h: u64, i: u64, j: u64, k: u64, l: u64, m: u64, n: u64, o: u64, p: u64, q: u64, r: u64, s: u64, t: u64, u: u64,
) -> usize {
    // SAFETY: the engine's variables, on the thread that fills them.
    let before = STATE.get().map(|s| unsafe { s.used() });
    let entry = original!(
        O_FILE,
        fn(u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64) -> usize,
        a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p, q, r, s, t, u
    );
    if let Some((s, before)) = STATE.get().zip(before) {
        // SAFETY: as above.
        unsafe { s.turned(before) };
    }
    // SAFETY: an entry of the engine's, which this thread has just written.
    listening("a file's structure", |s| unsafe { s.of_file(entry) });
    entry
}

/// Extracts top-level structure addresses from a title scene header (`count` at +0x10c, `records` at +0x18,
/// each record of stride 0x70 holding the structure address at +0x18).
///
/// # Safety
/// `scene` must point to a readable scene header laid out as above.
unsafe fn scene_top_addresses(scene: *const u8) -> Option<Vec<u64>> {
    if scene.is_null() {
        return None;
    }
    // SAFETY: the caller's.
    let (count, records) = unsafe {
        (
            scene.add(place::SCENE_COUNT_AT).cast::<u32>().read_unaligned() as usize,
            scene.add(place::SCENE_RECORDS_AT).cast::<*const u8>().read_unaligned(),
        )
    };
    if count == 0 || count > 64 || records.is_null() {
        return None;
    }
    // SAFETY: `records` has `count` records of `SCENE_RECORD_STRIDE` bytes.
    Some((0..count).map(|i| unsafe { records.add(i * place::SCENE_RECORD_STRIDE + place::SCENE_RECORD_NODE_AT).cast::<u64>().read_unaligned() }).collect())
}

/// The scene-build loop's test (`u8 (scene)`): returns the title's own answer, or `1` when an empty scene
/// still has a top-level structure holding instances (or never built) so the loop rebuilds it to empty.
extern "system" fn build_scene(scene: *const u8) -> u8 {
    let Some(s) = STATE.get() else { return 0 };
    // SAFETY: the title's own scene test function with its own argument.
    let answer = unsafe { std::mem::transmute::<usize, extern "system" fn(*const u8) -> u8>(s.base + place::SCENE_VALID)(scene) };
    if answer != 0 || !s.r.rays.on() || !s.r.rays.hold_freed() {
        return answer;
    }
    // SAFETY: `scene` is a live scene struct of the title's build loop.
    let Some(nodes) = (unsafe { scene_top_addresses(scene) }) else {
        return 0;
    };
    u8::from(s.r.rays.scene_is_stale(&nodes))
}

/// Whether a file's structure that is new in the frame comes with its geometry. One that is to wait for a later frame finds that there may be no new ones in
/// this one: the engine leaves it out as it does with those above its own limit, before it has written anything down of it.
extern "system" fn comes_with(file: usize) -> u8 {
    let Some(s) = STATE.get() else { return 0 };
    // SAFETY: the engine's own function, with what the engine asks it; its variables, on the thread that fills them.
    unsafe {
        let with = std::mem::transmute::<usize, extern "system" fn(usize) -> u8>(s.base + place::HAS_GEOMETRY)(file);
        if with != 0 {
            s.takes_turns();
        }
        with
    }
}

/// Structures nobody uses any more are given back, list by list.
extern "system" fn gone(list: u32) {
    // SAFETY: the engine's own call, before it empties the list.
    listening("structures' end", |s| unsafe {
        s.how_full();
        s.gone(list);
    });
    original!(O_GONE, fn(u32) -> (), list);
}

/// In place of the copy of a file's structure into memory the engine has taken for it. Ours is built there from the geometry instead.
extern "system" fn bytes_copied(to: usize, from: usize, bytes: usize) -> usize {
    let ours = STATE.get().is_some_and(|s| s.r.rays.holds(to as u64) || s.r.rays.holds(from as u64));
    if ours {
        // (The entry forgets where the first one was.)
        listening("a file's structure", |s| {
            s.r.rays.given_back(from as u64, "copied away");
        });
    } else {
        // SAFETY: the engine's own copy.
        unsafe { std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, bytes) };
    }
    to
}

/// An instance's flags for the API, from the engine's: seen from both sides, or which side is the front; nothing or everything of it is
/// opaque. (The engine has one more, for a way through structures only the console's builder makes.)
extern "system" fn instance_flags(of: u32) -> u64 {
    let side = if of & 4 != 0 { 1 } else { u64::from(of >> 2 & 2) };
    side | if of & 1 != 0 { 4 } else { u64::from(of << 2 & 8) }
}

impl State {
    /// The bytes of a structure in a file are of no use here. The entry names memory of ours in place of where they would be unpacked, and
    /// the engine has it "unpacked" there: built, from the geometry its record describes. One without a record is not there at all.
    ///
    /// Entries live in two tables: what a frame uses is moved over from the last one's, what stays behind is given back ([`State::gone`]).
    /// So an entry is known by what is in it; one that stands where another was says nothing about that one.
    ///
    /// # Safety
    /// `entry` is nothing or an entry of the engine's this thread may write.
    unsafe fn of_file(&self, entry: usize) {
        let rays = &self.r.rays;
        // SAFETY: the caller's.
        unsafe {
            if entry == 0 || get::<u32>(entry) >> 9 & 1 == 0 || rays.holds(get(entry + 0x20)) {
                return;
            }
            let record = get::<usize>(entry + 0x28);
            if record == 0 {
                self.r.why("a structure of a file without its geometry");
            }
            let at = if record == 0 || !rays.on() { None } else { rays.take_of_file(record + 0x28) };
            put(entry + 0x20, at.unwrap_or(0));
            if at.is_none() {
                put(entry + 0x18, 0u64);
            }
        }
    }

    /// The bytes of structures there is room for in a frame.
    ///
    /// # Safety
    /// The engine's variables.
    unsafe fn most(&self) -> u64 {
        // SAFETY: the caller's.
        unsafe { get::<u64>(self.base + place::BYTES_MOST).saturating_sub(get(self.base + place::BYTES_GOING)) }
    }

    /// How many materials and how many bytes the frame has so far.
    ///
    /// # Safety
    /// The engine's variables.
    unsafe fn used(&self) -> (u16, u64) {
        // SAFETY: the caller's.
        unsafe { (get(self.base + place::MATERIALS_USED), get(self.base + place::BYTES_COUNTED)) }
    }

    /// The engine is about to look whether one more new structure of a file may come into the frame.
    ///
    /// # Safety
    /// The engine's variables, on the thread that fills them.
    unsafe fn takes_turns(&self) {
        // SAFETY: the caller's.
        unsafe {
            if !self.r.rays.waits(self.most()) {
                TURN.set(Some(Turn::Comes));
                return;
            }
            let new_most = self.base + place::FILES_NEW_MOST;
            TURN.set(Some(Turn::Waits(get(new_most))));
            put(new_most, 0u32);
        }
    }

    /// The engine is done with one of the frame's structures; `before`: what was [`used`](State::used) until then. One that waits has left its materials in
    /// the engine's list by now, which nobody names: the next one's go there instead. (Else hundreds that wait would fill that list with every frame.)
    ///
    /// # Safety
    /// As [`State::takes_turns`].
    unsafe fn turned(&self, before: (u16, u64)) {
        match TURN.take() {
            None => {}
            // SAFETY: the caller's.
            Some(Turn::Comes) => self.r.rays.came(unsafe { self.used() }.1.saturating_sub(before.1)),
            Some(Turn::Waits(new_most)) => {
                put(self.base + place::FILES_NEW_MOST, new_most);
                put(self.base + place::MATERIALS_USED, before.0);
            }
        }
    }

    /// How much of what the engine keeps for rays the frame took. What finds no room is left out of the frame, and its structure is given back: over
    /// a limit things come and go from frame to frame.
    ///
    /// # Safety
    /// The engine's variables.
    unsafe fn how_full(&self) {
        // SAFETY: the caller's.
        unsafe {
            let at = |place: usize| self.base + place;
            self.r.rays.full(
                u64::from(get::<u16>(at(place::MATERIALS_USED))),
                [get::<u32>(at(place::FILES_NEW)), get::<u32>(at(place::FILES_NEW_MOST))].map(u64::from),
                [get::<u64>(at(place::BYTES_COUNTED)), self.most()],
            );
        }
    }

    /// # Safety
    /// A list of the engine's, which this thread is about to empty.
    unsafe fn gone(&self, list: u32) {
        let list = self.base + place::LISTS_GONE + 16 * list as usize;
        // SAFETY: the caller's.
        unsafe {
            let (count, all) = (get::<u32>(list), get::<usize>(list + 4));
            for one in (0..count as usize).map(|i| all + place::GONE * i) {
                // (The engine gives back memory of its own itself; a file's belongs to the file.)
                if get::<u32>(one) & 1 != 0 && self.r.rays.given_back(get(one + 0x10), "its file is gone") {
                    put(one + 0x10, 0u64);
                }
            }
        }
    }
}

/// So many of the engine's things in a row.
///
/// # Safety
/// They are there, for as long as the call of the engine's lasts.
unsafe fn row<'a, T>(at: *const T, count: u32) -> &'a [T] {
    if at.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the caller's.
    unsafe { std::slice::from_raw_parts(at, count as usize) }
}

/// The engine builds structures: their records, where they go, for each whether it is there already, how many; memory for the builder's notes
/// (ours come with the recorder); whether they are of geometry.
///
/// # Safety
/// The engine's own call.
unsafe fn builds(r: &mut Recorder, records: *const usize, to: *const u64, again: *const u8, count: u32, bottoms: u8) {
    // SAFETY: the caller's; variables of the engine's.
    unsafe {
        if bottoms == 0
            && let Some(s) = STATE.get()
        {
            // The records of structures of instances are made anew each frame, in one half of their memory and then the other.
            let half = !get::<u32>(s.base + place::TRANSIENT_HALF) & 1;
            put(s.base + place::TRANSIENT_HALF, half);
            put(s.base + place::TRANSIENT + 8 * half as usize, 0u64);
        }
        r.build(row(records, count), row(to, count), if bottoms == 0 { &[] } else { row(again, count) });
    }
}

own! {
    build(b: usize, records: *const usize, to: *const u64, again: *const u8, count: u32, _notes: u64, _bytes: u64, bottoms: u8) of b.wrapping_sub(GRAPHICS_BLOCK), false, |r| builds(r, records, to, again, count, bottoms);
    async_build(b: usize, records: *const usize, to: *const u64, again: *const u8, count: u32, _notes: u64, _bytes: u64, bottoms: u8) of b.wrapping_sub(COMPUTE_BLOCK), true, |r| builds(r, records, to, again, count, bottoms);
    make_small(b: usize, from: *const u64, to: *const u64, count: u32) of b.wrapping_sub(GRAPHICS_BLOCK), false, |r| r.make_small(row(from, count), row(to, count));
    async_make_small(b: usize, from: *const u64, to: *const u64, count: u32) of b.wrapping_sub(COMPUTE_BLOCK), true, |r| r.make_small(row(from, count), row(to, count));
    unpack(b: usize, _from: *const u64, to: *const u64, records: *const usize, count: u32) of b.wrapping_sub(GRAPHICS_BLOCK), false, |r| r.unpack(row(to, count), row(records, count));
    async_unpack(b: usize, _from: *const u64, to: *const u64, records: *const usize, count: u32) of b.wrapping_sub(COMPUTE_BLOCK), true, |r| r.unpack(row(to, count), row(records, count));
}

pub(super) fn hooks() -> Vec<Hook> {
    use entry::*;
    table! {
        0x249_0110 RBP_R15_R14 build;
        0x249_08F0 R15_R14_R13 make_small;
        0x249_0A20 R15_R14_R13 unpack;
        0xFE_4E50 RBP_R15_R14 async_build;
        0xBD_96A0 R15_R14_R13 async_make_small;
        0xEA_6C60 R15_R14_R13 async_unpack;

        0x7_5440 WHICH_HEAP memory O_MEMORY;
        0xBF_AFB0 RSI_20 memory_back O_MEMORY_BACK;
        0x5B1_A6E0 RSI_RDI_RBX_30 stretch O_STRETCH;
        0x29_1A00 RBP_R15_R14 of_file O_FILE;
        0xBF_AEA0 R15_R14_RSI gone O_GONE;
        0x55A_CEB0 FLAGS instance_flags;
    }
}

/// Minimum effective card memory (12.5 GiB, matching `render/limit.rs` `ALL_BELOW`: covers 16/24 GB cards
/// while keeping 6/8/10/12 GB cards — including 12 GB Radeon where `Field::keeps()` pins uncompacted BLAS
/// heaps — at 250 MiB) and ray-structure virtual span (1 GiB, leaving small explicit `XIAOHU_NATIVE_RT_PLACED`
/// buffers at 250 MiB) for raising the engine's 250 MiB BLAS budget to 500 MiB by default.
/// By nobody's own accord, 2 January 2027: three freezes of 0.7 to 1.6 s in two runs with the 500 MiB on an RTX 4070 (none in the runs without), and no frame won.
const BUDGET_500MB_BY_ITSELF: bool = false;
const BUDGET_500MB_MIN_VRAM: u64 = 25 << 29;
const BUDGET_500MB_MIN_SPAN: u64 = 1 << 30;

/// Resolves `XIAOHU_NATIVE_RT_BUDGET_500MB`: explicit `1`/`0` always wins; when unset, enables 500 MiB when ray
/// tracing is on, effective VRAM is at least 12.5 GiB (16 GB+ cards), and ray-structure address space is at least
/// 1 GiB so whole draw distance does not thrash the 250 MiB `bvh_quality=low` (`ROOM_LEAST`) eviction ceiling.
/// Series S 500 MiB ray-structure budget (Avngr001, GPL-3.0).
fn budget_500mb_for(said: Option<&str>, rays_on: bool, effective_vram: u64, structures_span: u64) -> (bool, bool) {
    match said.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => (true, true),
        Some("0" | "off" | "false" | "no") => (false, true),
        _ => (BUDGET_500MB_BY_ITSELF && rays_on && effective_vram >= BUDGET_500MB_MIN_VRAM && structures_span >= BUDGET_500MB_MIN_SPAN, false),
    }
}

/// Checks that `[at, at + len)` lies inside a committed page before patching.
fn is_committed(at: usize, len: usize) -> bool {
    use windows::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: plain VirtualQuery on `at`.
    let got = unsafe { VirtualQuery(Some(at as *const _), &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) };
    let end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
    got != 0 && mbi.State == MEM_COMMIT && at.saturating_add(len) <= end
}

/// Patches the two 250 MiB ray-structure budget immediates to 500 MiB when `want` is true and both sites are committed.
///
/// # Safety
/// `base` is the mapped title image (or a test reservation) with no code running at `ROOM_LEAST` or `ROOM`.
unsafe fn install_room_500mb(base: usize, want: bool) -> Result<bool, String> {
    if !want {
        return Ok(false);
    }
    let (least_at, small_at) = (base + place::ROOM_LEAST, base + place::ROOM);
    if !is_committed(least_at, place::ROOM_LEAST_SMALL.len()) || !is_committed(small_at, place::ROOM_SMALL.len()) {
        return Err(format!("title+{:#x}/{:#x} is not committed", place::ROOM_LEAST, place::ROOM));
    }
    // SAFETY: verified committed and caller guarantees no code is running there.
    unsafe { patch_room_at(least_at, small_at)? };
    Ok(true)
}

/// Patches the two 250 MiB immediates to 500 MiB after verifying the expected machine code.
///
/// # Safety
/// `least_at` and `small_at` must point to writable/patchable code buffers of at least 11 and 5 bytes.
unsafe fn patch_room_at(least_at: usize, small_at: usize) -> Result<(), String> {
    // SAFETY: the caller's.
    unsafe {
        xiaohu_native_loader::patch(least_at, &place::ROOM_LEAST_SMALL, &place::ROOM_LEAST_LARGE)
            .and_then(|()| xiaohu_native_loader::patch(small_at, &place::ROOM_SMALL, &place::ROOM_LARGE))
            .map_err(|e| format!("how much memory structures may take: {e}"))
    }
}

/// `XIAOHU_NATIVE_RAY_NEW_FILES_CAP=1` caps new file ray structures per frame to 32/64 (Series S) or 64/128 (Series X) instead of 256/512 (OFF by default).
/// Per-frame cap on new file ray structures (Avngr001, GPL-3.0-or-later).
fn cap_new_files() -> bool {
    xiaohu_native_core::switch::on("XIAOHU_NATIVE_RAY_NEW_FILES_CAP")
}

/// Fewer structures of files may be new in a frame ([`place::FILES_NEW_FIT`]). Where a mod changed that already, its number stays.
///
/// # Safety
/// `at`: eight bytes of code nobody runs meanwhile.
unsafe fn fewer_new_files(at: usize, small: bool) -> bool {
    let (code, most) = if small { (&place::FILES_NEW_FIT_SMALL, 32) } else { (&place::FILES_NEW_FIT_LARGE, 64) };
    // SAFETY: the caller's.
    match unsafe { xiaohu_native_loader::patch(at, &place::FILES_NEW_FIT_MANY, code) } {
        Ok(()) => tracing::info!("PC renderer: at most {most} structures of files are new in a frame, {} while a place loads (XIAOHU_NATIVE_RAY_NEW_FILES_CAP=1)", 2 * most),
        Err(e) => {
            tracing::warn!("how many structures of files may be new in a frame: {e}: a mod changed it, and its number stays");
            return false;
        }
    }
    true
}

/// Installs the empty-scene rebuild call-site hook only when `hold_freed` is enabled (which requires ray tracing to be on)
/// and the target site lies inside a committed page.
///
/// # Safety
/// `base` is the mapped title image (or a test reservation) with no code running at `base + place::SCENE_BUILD`.
unsafe fn install_scene_build(base: usize, hold_freed: bool) -> Result<bool, String> {
    use windows::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    if !hold_freed {
        return Ok(false);
    }
    let at = base + place::SCENE_BUILD;
    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: plain VirtualQuery on `at`.
    let got = unsafe { VirtualQuery(Some(at as *const _), &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) };
    let end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
    if got == 0 || mbi.State != MEM_COMMIT || at.saturating_add(place::SCENE_BUILD_CALL.len()) > end {
        return Err(format!("title+{:#x} is not committed", place::SCENE_BUILD));
    }
    // SAFETY: verified committed and caller guarantees no code is running there.
    unsafe { xiaohu_native_loader::call_site(at, &place::SCENE_BUILD_CALL, build_scene as *const () as usize) }.map_err(|e| e.to_string())?;
    Ok(true)
}

/// What is changed besides whole functions: the import, the one copy, and the one request for memory.
///
/// # Safety
/// As [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    let hold_freed = STATE.get().is_some_and(|s| s.r.rays.hold_freed());
    // SAFETY: the caller's: the image's table of imports, and a call in its code.
    unsafe {
        let was: [u8; 8] = get(base + place::SIZES);
        xiaohu_native_loader::patch(base + place::SIZES, &was, &(sizes as *const () as usize).to_le_bytes()).map_err(|e| format!("the import of a structure's sizes: {e}"))?;
        xiaohu_native_loader::call_site(base + place::INSISTED, &place::INSISTED_CALL, insisted as *const () as usize)
            .map_err(|e| format!("the memory the engine insists on: {e}"))?;
        xiaohu_native_loader::patch(base + place::MATERIALS_FIT, &place::MATERIALS_FIT_SMALL, &place::MATERIALS_FIT_LARGE)
            .map_err(|e| format!("how many materials rays may hit: {e}"))?;
        let rays_on = STATE.get().is_some_and(|s| s.r.rays.on());
        let structures_span = STATE.get().map_or(0, |s| s.r.rays.structures_span());
        let effective_vram = super::super::limit::of(
            super::super::card::get().map_or_else(super::super::card::memory_of_the_first, |c| c.memory),
        );
        let said_budget = std::env::var("XIAOHU_NATIVE_RT_BUDGET_500MB").ok();
        let (want_500mb, explicit_500mb) = budget_500mb_for(said_budget.as_deref(), rays_on, effective_vram, structures_span);
        match install_room_500mb(base, want_500mb) {
            Ok(true) if explicit_500mb => {
                tracing::info!("PC renderer: ray-structure budget raised from 250 to 500 MiB (XIAOHU_NATIVE_RT_BUDGET_500MB=1)");
            }
            Ok(true) => {
                tracing::info!(
                    "PC renderer: ray-structure budget raised from 250 to 500 MiB for {} MiB card (XIAOHU_NATIVE_RT_BUDGET_500MB=0: keep 250 MiB)",
                    effective_vram >> 20
                );
            }
            Ok(false) => {}
            Err(why) if explicit_500mb => return Err(why),
            Err(why) => tracing::warn!("PC renderer: ray-structure budget stays at 250 MiB: {why}"),
        }
        if cap_new_files() {
            let small = std::env::var("XIAOHU_NATIVE_CONSOLE").is_ok_and(|which| which.trim().eq_ignore_ascii_case("series-s"));
            fewer_new_files(base + place::FILES_NEW_FIT, small);
        }
        if super::super::rays::new_ones_wait() {
            match xiaohu_native_loader::call_site(base + place::COMES_WITH, &place::COMES_WITH_CALL, comes_with as *const () as usize) {
                Ok(()) => tracing::info!("PC renderer: new structures of files wait for room once the engine's budget is full (XIAOHU_NATIVE_RAYS_WAIT=0: do not wait)"),
                Err(why) => tracing::warn!("PC renderer: new structures of files do not wait for room: {why}"),
            }
        }
        match install_scene_build(base, hold_freed) {
            Ok(true) => tracing::info!("PC renderer: empty ray scenes rebuild to empty when freed structures wait"),
            Ok(false) => {}
            Err(why) => tracing::warn!("PC renderer: empty ray scenes stay as the engine builds them: {why}"),
        }
        xiaohu_native_loader::call_site(base + place::BYTES_COPIED, &place::BYTES_COPIED_CALL, bytes_copied as *const () as usize)
            .map_err(|e| format!("the copy of a file's structure: {e}"))
    }
}

/// (An engine's description of a structure is the API's.)
const _: () = assert!(size_of::<Inputs>() == 24);

#[cfg(test)]
mod tests {
    #[test]
    fn memory_the_engine_insists_on_is_never_nothing_with_ray_tracing_off() {
        assert_eq!(super::at_least(0, false, 512), 512);
        assert_eq!(super::at_least(0x1000, false, 512), 0x1000);
        assert_eq!([0, 0x1000].map(|bytes| super::at_least(bytes, true, 512)), [0, 0x1000]);
    }

    #[test]
    fn ray_structure_budget_patches_both_immediates_to_500_mib() {
        let mut least = Box::new(super::place::ROOM_LEAST_SMALL);
        let mut small = Box::new(super::place::ROOM_SMALL);
        let read = |a: &[u8; 11], b: &[u8; 5]| {
            [u32::from_le_bytes(a[7..11].try_into().unwrap()) >> 20, u32::from_le_bytes(b[1..5].try_into().unwrap()) >> 20]
        };
        assert_eq!(read(&least, &small), [250, 250]);
        // SAFETY: heap-allocated mutable byte arrays of exact required sizes.
        unsafe { super::patch_room_at(least.as_mut_ptr() as usize, small.as_mut_ptr() as usize) }.unwrap();
        assert_eq!(read(&least, &small), [500, 500]);
        // Second call must reject mismatched bytes.
        let err = unsafe { super::patch_room_at(least.as_mut_ptr() as usize, small.as_mut_ptr() as usize) }.unwrap_err();
        assert!(err.contains("how much memory structures may take"), "{err}");
    }

    #[test]
    fn ray_structure_budget_auto_enables_on_16gb_with_rays_and_respects_overrides() {
        const SPAN_2G: u64 = 2 << 30;
        const SPAN_640M: u64 = 640 << 20;
        // 6/8/10/12 GB and unknown stay at 250 MiB by default; 16 GB+ with rays on get 500 MiB.
        assert_eq!(super::budget_500mb_for(None, true, 0, SPAN_2G), (false, false));
        assert_eq!(super::budget_500mb_for(None, true, 7_891 << 20, SPAN_2G), (false, false));
        assert_eq!(super::budget_500mb_for(None, true, 8_192 << 20, SPAN_2G), (false, false));
        assert_eq!(super::budget_500mb_for(None, true, 10_053 << 20, SPAN_2G), (false, false));
        assert_eq!(super::budget_500mb_for(None, true, 12_086 << 20, SPAN_2G), (false, false));
        assert_eq!(super::budget_500mb_for(None, true, 16_376 << 20, SPAN_2G), (super::BUDGET_500MB_BY_ITSELF, false));
        // Rayless runs never auto-patch ROOM_LEAST/ROOM.
        assert_eq!(super::budget_500mb_for(None, false, 16_376 << 20, SPAN_2G), (false, false));
        // Small placed buffer (< 1 GiB) stays at 250 MiB unless explicitly forced.
        assert_eq!(super::budget_500mb_for(None, true, 16_376 << 20, SPAN_640M), (false, false));
        // Explicit overrides always win.
        assert_eq!(super::budget_500mb_for(Some("0"), true, 16_376 << 20, SPAN_2G), (false, true));
        assert_eq!(super::budget_500mb_for(Some("off"), true, 12_086 << 20, SPAN_2G), (false, true));
        assert_eq!(super::budget_500mb_for(Some("1"), false, 7_891 << 20, SPAN_640M), (true, true));
        assert_eq!(super::budget_500mb_for(Some("on"), false, 0, 0), (true, true));
    }

    fn new_files(mut code: [u8; 8], small: bool) -> (bool, [u8; 8]) {
        // SAFETY: bytes of the test's own, which are no code to anybody.
        let changed = unsafe { super::fewer_new_files(code.as_mut_ptr() as usize, small) };
        (changed, code)
    }

    #[test]
    fn ray_new_files_cap_defaults_off() {
        if std::env::var_os("XIAOHU_NATIVE_RAY_NEW_FILES_CAP").is_none() {
            assert!(!super::cap_new_files());
        }
    }

    #[test]
    fn each_console_has_its_number_of_new_structures_of_files() {
        let fit = |small| {
            let (changed, code) = new_files(super::place::FILES_NEW_FIT_MANY, small);
            assert!(changed && code[..2] == [0xC1, 0xE0] && code[3] == 0x05);
            [0u32, 1].map(|loads| (loads << code[2]) + u32::from_le_bytes(code[4..].try_into().unwrap()))
        };
        assert_eq!([true, false].map(fit), [[32, 64], [64, 128]]);
    }

    #[test]
    fn a_number_of_new_structures_somebody_else_changed_stays() {
        let theirs = [0xC1, 0xE0, 0x07, 0x05, 0x80, 0x00, 0x00, 0x00];
        assert_eq!(new_files(theirs, true), (false, theirs));
    }

    #[test]
    fn scene_top_addresses_reads_nodes_at_title_offsets() {
        let mut records = vec![0u8; 3 * super::place::SCENE_RECORD_STRIDE];
        let want = [0x1000_0000u64, 0x2000_0000, 0x3000_0000];
        for (i, &addr) in want.iter().enumerate() {
            let off = i * super::place::SCENE_RECORD_STRIDE + super::place::SCENE_RECORD_NODE_AT;
            records[off..off + 8].copy_from_slice(&addr.to_le_bytes());
        }
        let mut scene = vec![0u8; super::place::SCENE_COUNT_AT + 4];
        scene[super::place::SCENE_COUNT_AT..super::place::SCENE_COUNT_AT + 4].copy_from_slice(&3u32.to_le_bytes());
        scene[super::place::SCENE_RECORDS_AT..super::place::SCENE_RECORDS_AT + 8].copy_from_slice(&(records.as_ptr() as usize).to_le_bytes());
        // SAFETY: valid test buffers laid out with the exact scene offsets.
        let got = unsafe { super::scene_top_addresses(scene.as_ptr()) }.expect("addresses");
        assert_eq!(got, want);
        // Zero count or null pointer returns None cleanly.
        scene[super::place::SCENE_COUNT_AT..super::place::SCENE_COUNT_AT + 4].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(unsafe { super::scene_top_addresses(scene.as_ptr()) }, None);
        assert_eq!(unsafe { super::scene_top_addresses(std::ptr::null()) }, None);
    }

    #[test]
    fn scene_build_hook_is_skipped_when_hold_freed_is_off_or_page_uncommitted() {
        use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        const SIZE: usize = 0x200_0000;
        // SAFETY: private uncommitted reservation big enough to span `place::SCENE_BUILD`.
        unsafe {
            let base = VirtualAlloc(None, SIZE, MEM_RESERVE, PAGE_READWRITE) as usize;
            assert_ne!(base, 0);
            // With hold_freed = false (e.g. rays off or NVIDIA default), never touches the uncommitted page.
            assert_eq!(super::install_scene_build(base, false), Ok(false));
            // With hold_freed = true on a sparse image whose SCENE_BUILD page is uncommitted, returns Err instead of faulting.
            let err = super::install_scene_build(base, true).unwrap_err();
            assert!(err.contains("not committed"), "{err}");
            // Once committed with the expected call bytes, installs cleanly.
            let at = base + super::place::SCENE_BUILD;
            assert!(!VirtualAlloc(Some(at as *const _), 0x1000, MEM_COMMIT, PAGE_EXECUTE_READWRITE).is_null());
            std::ptr::copy_nonoverlapping(super::place::SCENE_BUILD_CALL.as_ptr(), at as *mut u8, super::place::SCENE_BUILD_CALL.len());
            assert_eq!(super::install_scene_build(base, true), Ok(true));
            let _ = VirtualFree(base as *mut _, 0, MEM_RELEASE);
        }
    }
}
