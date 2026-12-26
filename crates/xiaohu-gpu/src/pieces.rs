//! Buffers of streamed memory on the card: pieces of the layer's own
//! buffers, named by addresses of the layer's.
//!
//! **What the title does.** A buffer object (`rage_gpu_buffer`) holds its
//! CPU memory at +0x18 and the address the GPU reads at +0x38 (for bind & 4
//! a constant-view record made from it). The title's `gbuf_create_resource`
//! is the one writer of both for the buffers it creates and those placed in
//! a streamed resource; on the console the two are the same bytes. The
//! streaming allocator's arena (`crate::pager`) holds the system copy of
//! every streamed buffer: the bytes the loader read, final from the place
//! to the release (`crate::streamed`), and a vertex copy's bytes, written
//! at each of its fills.
//!
//! **What is done with it.** The front end replaces `gbuf_create_resource`
//! (`apps/xiaohu` `pieces.rs`): a buffer whose memory lies in the arena
//! gets a piece here ([`make`]), its +0x18 stays the system copy and its
//! +0x38 is the piece's address, and the title's readers of +0x38 as a GPU
//! address (the root view setters, the ray-tracing geometry, its views and
//! resource objects, made from it by the title's own callers) name the
//! piece. Its readers of +0x18 as one are rewritten to read +0x38.
//!
//! - **The address.** A range the front end reserves beside the arena at
//!   start-up, by the same call, and never backs with memory ([`open`]): a
//!   piece's address is a number under the title's 40 bits, held wherever
//!   the title and the layer hold a title address (views, records, the
//!   raw-view directory), told apart by a range test ([`holds`]), and a CPU
//!   access through one faults at once. Each [`LARGE`] bytes of the range
//!   is a slot: a large buffer's, or one of an own buffer's.
//! - **The buffers.** Large buffers: buffers on the card of [`LARGE`]
//!   bytes (one raw-view section, `crate::memory`), which shaders may write
//!   (the compute graph's constants are written by programs), made as they
//!   are needed; pieces take their first [`LARGE`] - [`TAIL`] bytes, so a
//!   read rounded up past a piece at the end (a constant view's size to
//!   256, the packed indices' estimate) stays inside the buffer. A piece
//!   over half of one gets a committed buffer of its own, of its size and
//!   the tail.
//! - **A large buffer's memory** is where its pieces lie. The buffer is a
//!   reserved one (`crate::sparse`, class `Geometry`), its memory mapped in
//!   chunks of [`CHUNK`]: a piece holds the chunks it lies on from its
//!   making until its space is free again, and a chunk no piece holds is
//!   unmapped after the reserved buffers' idle time. So the card holds the
//!   pieces' bytes on [`CHUNK`], not [`LARGE`] bytes a buffer: a drive as a
//!   Series S had 611 MB of pieces in four large buffers, 1,024 MB. Pieces
//!   are placed first fit, which keeps them low and the chunks few. Where
//!   the host cannot do it (`crate::sparse` has from which tier and why)
//!   the buffer is committed whole.
//! - **A piece** is a range of one: on 256 bytes (a constant view's
//!   alignment), its length the buffer's count times stride rounded up to
//!   256. Free space per large buffer: a first-fit list in 256-byte units.
//! - **Bytes up.** At the making the system copy's bytes are read into
//!   upload memory on the making thread (a placed buffer's are final then);
//!   a vertex copy's go up again at each fill ([`filled`]). The copies go
//!   to the copy queue ahead of the next host submission, which runs behind
//!   them (`Host::pieces_send`, [`take`]). Upload bytes waiting are bounded
//!   ([`upload_bound`]): a making past the bound waits for a submission or a
//!   cancellation, at most a second. The table's lock protects the table: upload
//!   memory is made with no lock held and installed under the lock
//!   afterwards ([`upload`]), and so are the buffers and their chunks' memory
//!   ([`room_off_lock`]). Bytes that find none are owed and go up with a
//!   later submission ([`Owed`]).
//! - **A piece lives as long as its buffer object.** It is made where the
//!   title makes the object's resource (`gbuf_create_resource`) and
//!   released where the title ends it: `gbuf_release`, which every buffer
//!   class's destructor reaches while the object has memory or a resource,
//!   and which the title also calls on an object it will make again
//!   ([`ended`], told by the front end's detour). Some placed objects the
//!   title never ends: their headers are file data in a chunk, gone when
//!   the chunk is used again.
//!   Those are released
//!   with the system copy: every piece whose system range meets memory the
//!   streaming allocator takes back, a block or a small page's slots
//!   (`crate::pager`, [`released`]), whatever the memory was handed out
//!   for. A released piece's space, and an own buffer's slots, are free
//!   again once the lists recorded before the release have run
//!   ([`Resting`]). The title releases memory and waits for no GPU work, and
//!   nothing of its ties a release to the lists that name the buffer. The
//!   submissions counted at the release do not cover them all: a list may
//!   stand in a queue at a wait, or its submission may not have its number
//!   yet. Given again before it runs, the space holds another piece's bytes
//!   when it does, as copies go up ahead of the lists of their submission. The
//!   console's card finds the old bytes there until the memory is handed out
//!   and written again.
//! - **Several buffer objects over the same bytes.** The title makes more
//!   than one buffer object over one range, or over a part of another's (a
//!   geometry's vertex buffer and its meshlet descriptors' buffers; the
//!   instance lists of map data, each a part of the data another object
//!   holds). Each object has a piece of its own, with the bytes as they
//!   are at its making: nothing is concluded from two objects' addresses
//!   meeting, as nothing tells whether the earlier one is still the
//!   title's. The title's CPU code writes no placed buffer's bytes after
//!   the load, so the copies are equal; a program's write through one
//!   object is not seen through another (the compute graph's constants,
//!   the one place the title does that, name their source's piece:
//!   [`alias_source`]). The makings over bytes a live piece has are
//!   counted, with those bytes.
//! - **Found** by address (a bind; the layer's reads, [`system`]), by
//!   system range (the release, the fills) and by buffer object (the
//!   compute graph's constants, [`alias_source`]).
//!
//! **A bind.** Each large or own buffer has one host copy object
//! (`Shadow::pieces`), owned (the card's memory is the only holder) and
//! never refreshed; `crate::shadow` `found` answers an address in the range
//! with it ([`answer`]) before anything else, so every path that reaches
//! the card through a title address serves pieces with no change. Shader
//! writes declared into one mark the piece ([`gpu_written`]): it is the
//! GPU's from then on, and nothing is copied back.
//!
//! **Where the layer itself reads or writes memory at an address it was
//! given**, a piece's address is not memory. A read goes to the piece's
//! system copy ([`readable`]), counted when a program was declared to
//! write the piece; a write is refused and counted ([`refused`]); none is
//! expected. A copy to or from a piece is made on the card (`crate::list`
//! `copy_owned`).
//!
//! Diagnostics builds count it in the frame lines ([`report`]), with the
//! title's premises the design rests on.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::shadow::Shadow;

/// A large buffer's bytes, and a slot of the address range.
pub(crate) const LARGE: u64 = 256 << 20;
/// The bytes at the end of every buffer no piece takes.
const TAIL: u64 = 1 << 20;
/// How long a large buffer committed whole stays with no piece in it. Its
/// making is an allocation of [`LARGE`] bytes, so one emptied at the end of
/// a scene is there for the next.
const EMPTY_MS: u64 = 30_000;
/// A piece's alignment and unit.
const UNIT: u64 = 256;
/// The units of a large buffer pieces may take.
const UNITS: u32 = ((LARGE - TAIL) / UNIT) as u32;
/// A piece over this many bytes gets a buffer of its own.
const OWN: u64 = LARGE / 2;
/// The bytes of a large buffer that get their memory together: large enough
/// that the pieces made and released each frame map and unmap few of them
/// (geometry mappings run on the copy queue, behind active graphics/compute
/// work on unmaps), small against what a buffer holds.
const CHUNK: u64 = 4 << 20;
/// Upload memory is cut from buffers of this size; a request over
/// [`OWN_UPLOAD`] gets a buffer of its own.
const UPLOAD: u64 = 32 << 20;
const OWN_UPLOAD: u64 = 8 << 20;
const UPLOAD_GATE: &str = "pieces upload arenas";
/// The most upload bytes that wait for a submission before a making waits:
/// `256 MiB` on `>= 20 GiB` RAM systems, capped to `128 MiB` on `< 20 GiB` RAM.
const MOST_DEFAULT: u64 = 256 << 20;
const MOST_SMALL_RAM: u64 = 128 << 20;
const SMALL_RAM_THRESHOLD: u64 = 20 << 30;

fn upload_bound() -> u64 {
    static BOUND: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *BOUND.get_or_init(|| {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain POD structure sized with `dwLength`.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: valid sized pointer.
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0
            && m.ullTotalPhys > 0
            && xiaohu_core::sim_pc::total_ram(m.ullTotalPhys) < SMALL_RAM_THRESHOLD
        {
            MOST_SMALL_RAM
        } else {
            MOST_DEFAULT
        }
    })
}
/// The arena's bytes one entry of the index by system copy stands for.
const REACH: usize = 1 << 16;

/// The reserved range: start and length (0 before [`open`]).
static RANGE: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The address range `[base, base + len)` was reserved for pieces (by the
/// front end, beside the arena, before the title runs).
pub fn open(base: usize, len: usize) {
    let slots = len as u64 / LARGE;
    RANGE[0].store(base as u64, Relaxed);
    RANGE[1].store(slots * LARGE, Relaxed);
    *SHADOWS.write().unwrap_or_else(|e| e.into_inner()) = vec![None; slots as usize];
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{:#x}", slots * LARGE),
        slots,
        "pieces: buffers of streamed memory are named by addresses in this range"
    );
}

/// Run the ignored test alone and let only its child use the process-wide piece state.
#[cfg(test)]
fn in_test_child(test: &str) -> bool {
    const CHILD: &str = "XIAOHU_TEST_PIECE_BUFFER_CHILD";
    if std::env::var_os(CHILD).as_deref() == Some(std::ffi::OsStr::new(test)) {
        return true;
    }
    let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", test, "--ignored", "--nocapture"])
        .env(CHILD, test)
        .output()
        .expect("the test binary started again");
    let report = String::from_utf8_lossy(&out.stdout);
    eprint!("{}", String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && report.contains("test result: ok. 1 passed;"), "{report}");
    false
}

#[cfg(test)]
mod lookup_tests {
    use super::*;

    #[test]
    #[ignore = "requires D3D12 and a private pieces reservation"]
    fn a_lookup_must_fit_the_backing_buffer_even_inside_one_slot() {
        if !in_test_child("pieces::lookup_tests::a_lookup_must_fit_the_backing_buffer_even_inside_one_slot") {
            return;
        }
        if crate::host::host().is_none() {
            eprintln!("skipped: no compatible D3D12 device");
            return;
        }
        let base = 0x7000_0000u64;
        let bytes = 64 << 10;
        open(base as usize, LARGE as usize);
        let mut table = State::default();
        assert_eq!(table.new_buffer(1, bytes, false), Some(0));
        let last = base + bytes - 16;
        let copy = crate::shadow::find(last, 16).expect("a view ending at the buffer boundary");
        assert_eq!(copy.span(), (base, bytes));
        assert!(crate::shadow::find(last, 17).is_none());
        assert!(crate::shadow::find(base + bytes, 1).is_none());
    }
}

/// The address range could not be reserved: no buffer gets a piece (said).
pub fn not_reserved(len: usize) {
    tracing::warn!(
        len = format_args!("{len:#x}"),
        "pieces: their address range could not be reserved; streamed buffers are served from title memory"
    );
}

/// Whether `[at, at + len)` starts in the range of pieces' addresses.
#[inline]
pub fn holds(at: u64, len: u64) -> bool {
    let _ = len;
    let (base, size) = (RANGE[0].load(Relaxed), RANGE[1].load(Relaxed));
    at.wrapping_sub(base) < size
}

/// Whether the watch `[start, end)` touches the synthetic address
/// reservation. A watch can start below it, unlike an address passed to `answer`.
pub(crate) fn meets_reservation(start: u64, end: u64) -> bool {
    let (base, size) = (RANGE[0].load(Relaxed), RANGE[1].load(Relaxed));
    start < end && size != 0 && end > base && (start < base || start - base < size)
}

/// The classes of buffer objects a piece is counted by: the vtables of a
/// buffer placed in a streamed resource (`gbuf_place_from_resource`) and of
/// a vertex buffer (`gbuf_vertex_buffer_create`; in the arena, a vertex
/// copy's). Set by the front end before the title runs.
static CLASSES: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

pub fn classes(placed: usize, vertex: usize) {
    CLASSES[0].store(placed, Relaxed);
    CLASSES[1].store(vertex, Relaxed);
}

/// A piece's kind, by its buffer object's class; for the report only.
/// The class of placed buffers is also that of the title's plain buffer
/// objects whose bind has no vertex, index or constant bit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Placed = 0,
    VertexCopy = 1,
    Other = 2,
}

#[cfg(feature = "diagnostics")]
const KINDS: [&str; 3] = ["placed", "vertex copy", "other"];

fn kind_of(vtable: usize) -> Kind {
    if vtable != 0 && vtable == CLASSES[0].load(Relaxed) {
        Kind::Placed
    } else if vtable != 0 && vtable == CLASSES[1].load(Relaxed) {
        Kind::VertexCopy
    } else {
        Kind::Other
    }
}

struct Piece {
    /// Which making this is (a copy queued for an older one is dropped).
    id: u64,
    /// The slot of its buffer, its offset there and its bytes (on 256).
    slot: u32,
    offset: u64,
    len: u64,
    /// The system copy: the buffer object's memory, and the bytes it uses
    /// (count x stride).
    system: usize,
    used: usize,
    object: usize,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    bind: u16,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    kind: Kind,
    /// A program was declared to write it.
    written: bool,
    /// The chunks of its buffer it lies on, where the buffer is a reserved
    /// one: they keep their memory while this is held.
    span: Option<crate::sparse::Span>,
    /// The count of frames when a bind was last answered from it, plus one (0:
    /// none since its last fill; diagnostics).
    #[cfg(feature = "diagnostics")]
    bound: u64,
}

impl Piece {
    fn meets(&self, a: usize, b: usize) -> bool {
        self.system < b && a < self.system + self.used.max(1)
    }
}

/// A buffer of pieces: a large one (its free units) or one of its own.
struct Buffer {
    resource: ID3D12Resource,
    /// The slots it takes.
    slots: u32,
    /// A large buffer's free units: first unit → units, apart.
    free: Option<BTreeMap<u32, u32>>,
    /// A large buffer that is a reserved one: its memory follows its
    /// pieces' spans.
    sparse: Option<Arc<crate::sparse::Sparse>>,
    /// Since when a large buffer committed whole has been seen with no piece
    /// in it, by [`State::take_empty`]'s clock.
    empty_since: Option<u64>,
}

/// What rests until no list recorded before its release can read it
/// ([`Resting`]).
enum Rest {
    /// Units of a large buffer, with the chunks the piece held: a list
    /// recorded before the release may still read them.
    Units(u32, u32, u32, Option<crate::sparse::Span>),
    /// An own buffer's slots.
    Own(u32),
}

/// How far the count of frames moves until every list recorded before a release
/// has been sent. The count is the submitting thread's (`crate::frame::current`)
/// and moves behind the present of the frame before. While the title's render
/// thread records frame M the count is M-2 at least (it waits for the present
/// before the last, no more: `crate::slotfree`), and frame M's lists have all
/// been sent once it is M+1; a present lets go of what its queue still holds.
const REST_FRAMES: u64 = 3;
/// Where no frame begins (a load that presents nothing) a space counts as sent
/// after this long, and only while no submission is on its way or runs and no
/// queue holds one ([`State::settle`]). Frames that take 0.3 to 1 s are seen on
/// PCs short of memory, their lists recorded and not sent yet: this is longer.
const REST_LONGEST: std::time::Duration = std::time::Duration::from_secs(2);

/// A released space ([`Rest`]), in two steps: until the lists recorded before
/// the release have been sent, then until the submissions counted by then have
/// finished.
struct Resting {
    /// The count of frames at the release (`crate::frame::global_plus_one`),
    /// and when it was.
    frame: u64,
    at: std::time::Instant,
    /// The second step: the last submission counted when the first ended. The
    /// one counted at the release itself without `XIAOHU_PIECE_REST`.
    sent: Option<u64>,
    rest: Rest,
}

impl Resting {
    /// Whether the lists recorded before the release have been sent, with the
    /// count of frames at `frame`; `quiet`: nothing is being sent or runs.
    fn all_sent(&self, frame: u64, now: std::time::Instant, quiet: bool) -> bool {
        frame >= self.frame.saturating_add(REST_FRAMES)
            || (quiet && now.saturating_duration_since(self.at) >= REST_LONGEST)
    }
}

/// Bytes of a piece that found no upload memory: `len` of them from `at` on.
/// They are sent once, at the making or a fill, and would stay what the space
/// held before for as long as the piece lives: another mesh's indices or
/// vertices, which draws and ray-tracing builds read as this one's. So the next
/// submission asks again ([`pay_owed`]), and so on until there is memory; the
/// system copy holds the bytes while the piece lives.
struct Owed {
    address: u64,
    id: u64,
    at: u64,
    len: usize,
}

/// The most of an owed range sent at once.
const OWED_PIECE: usize = 1 << 20;

struct Upload {
    buffer: ID3D12Resource,
    data: *mut u8,
    used: u64,
}

#[derive(Default)]
struct State {
    /// By first slot.
    buffers: BTreeMap<u32, Buffer>,
    /// Slots taken, by any buffer.
    taken: Vec<bool>,
    /// By address.
    pieces: BTreeMap<u64, Piece>,
    /// By each [`REACH`] bytes of the arena its system copy meets (pieces'
    /// system ranges may meet each other's).
    by_system: crate::host::FastMap<usize, Vec<u64>>,
    /// A buffer object's piece.
    by_object: crate::host::FastMap<usize, u64>,
    /// Released spaces, in the order of their release.
    resting: VecDeque<Resting>,
    /// Copies waiting for the next submission.
    copies: Vec<crate::host::CopyUp>,
    /// What found no upload memory yet.
    owed: Vec<Owed>,
    /// What was still owed when a submission took the copies ([`take`]): it
    /// goes through the reserve behind them ([`pay_from_reserve`]).
    due: Vec<Owed>,
    /// Queued bytes plus reservations still being prepared outside `STATE`.
    bytes: u64,
    upload: Option<Upload>,
    next_id: u64,
    large_made: u64,
    own_made: u64,
    /// A thread makes a large buffer with the lock let go ([`Turn`]); others
    /// that need one wait for it ([`LARGE_DONE`]).
    making: bool,
}
// SAFETY: D3D12 objects are free-threaded; the upload mapping is written
// only by the thread that cut its range.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Signalled when a submission or cancellation frees upload space.
static DRAINED: Condvar = Condvar::new();
/// Signalled when a large buffer was made, or could not be ([`Turn`]).
static LARGE_DONE: Condvar = Condvar::new();
/// Lock-free hint that `State::copies` is non-empty: updated under [`STATE`],
/// checked by [`take`] before locking `STATE`.
static HAS_COPIES: AtomicBool = AtomicBool::new(false);
/// As [`HAS_COPIES`], for `State::owed` ([`pay_owed`]).
static HAS_OWED: AtomicBool = AtomicBool::new(false);
/// As [`HAS_COPIES`], for `State::due` ([`pay_from_reserve`]).
static HAS_DUE: AtomicBool = AtomicBool::new(false);
/// The submission the oldest entry of `State::resting` waits for (`u64::MAX`
/// with none, or none yet): updated under [`STATE`], checked by [`take`] before
/// locking `STATE`.
static NEXT_REST: AtomicU64 = AtomicU64::new(u64::MAX);
/// The count of frames at which the oldest entry with no such submission yet
/// gets one (`u64::MAX` with none): as [`NEXT_REST`].
static NEXT_SENT: AtomicU64 = AtomicU64::new(u64::MAX);
/// Pieces released (and their bytes) while lists handed over before had no
/// number yet, since the start ([`say_unsent`]).
static UNSENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// D3D12 buffers, sparse spans, and host-copy wrappers settled by
/// [`State::settle`], dropped *outside* the [`STATE`] mutex guard (and
/// offloaded via [`crate::host::drop_later`]) so COM release never blocks piece
/// or submit work.
#[derive(Default)]
struct SettledDrops {
    #[allow(dead_code)]
    spans: Vec<crate::sparse::Span>,
    #[allow(dead_code)]
    buffers: Vec<Buffer>,
    #[allow(dead_code)]
    shadows: Vec<Arc<Shadow>>,
}
// SAFETY: `ID3D12Resource`, `Sparse`, `Span`, and `Shadow` are free-threaded / Send.
unsafe impl Send for SettledDrops {}

impl SettledDrops {
    fn is_empty(&self) -> bool {
        self.spans.is_empty() && self.buffers.is_empty() && self.shadows.is_empty()
    }
}

/// An empty whole-committed large buffer and its detached shadow handles,
/// dropped outside [`STATE`] via [`reap_empty_whole`].
struct EmptyWholeDrop(#[allow(dead_code)] Buffer, #[allow(dead_code)] Vec<Arc<Shadow>>);
// SAFETY: `ID3D12Resource`, `Sparse`, and `Shadow` are free-threaded / Send.
unsafe impl Send for EmptyWholeDrop {}

/// Bytes of the large buffers' units pieces hold, those resting behind a
/// submission among them, and the large buffers currently installed.
static UNITS_HELD: AtomicU64 = AtomicU64::new(0);
static LARGE_BUFFERS: AtomicU64 = AtomicU64::new(0);

/// For the once-a-minute memory line: bytes the pieces hold of the large
/// buffers, the large buffers, and how many of those are whole (their
/// [`LARGE`] bytes on the card whatever pieces hold).
pub(crate) fn held() -> [u64; 3] {
    [
        UNITS_HELD.load(Relaxed),
        LARGE_BUFFERS.load(Relaxed),
        crate::sparse::made_whole(crate::sparse::Class::Geometry),
    ]
}

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The host copy object of each slot (an own buffer's in each of its
/// slots), read at every bind without the state's lock.
static SHADOWS: RwLock<Vec<Option<Arc<Shadow>>>> = RwLock::new(Vec::new());

fn slot_of(address: u64) -> u32 {
    ((address - RANGE[0].load(Relaxed)) / LARGE) as u32
}

fn slot_address(slot: u32) -> u64 {
    RANGE[0].load(Relaxed) + u64::from(slot) * LARGE
}

impl State {
    /// The piece holding `address`.
    fn at(&self, address: u64) -> Option<(&u64, &Piece)> {
        self.pieces.range(..=address).next_back().filter(|(a, p)| address < **a + p.len.max(UNIT))
    }

    /// Live pieces whose system range meets `[a, b)`, by address.
    fn meeting(&self, a: usize, b: usize) -> Vec<u64> {
        let mut found = Vec::new();
        for part in a / REACH..=(b.max(a + 1) - 1) / REACH {
            let Some(there) = self.by_system.get(&part) else { continue };
            found.extend(there.iter().copied().filter(|address| self.pieces.get(address).is_some_and(|p| p.meets(a, b))));
        }
        found.sort_unstable();
        found.dedup();
        found
    }

    /// Making a piece only reports overlaps. Fills and releases always need
    /// the full set, even when the report is off.
    fn overlaps_for_report(&self, system: usize, len: usize) -> Vec<u64> {
        if cfg!(feature = "diagnostics") {
            self.meeting(system, system + len.max(1))
        } else {
            Vec::new()
        }
    }

    /// What no list recorded before its release can read any more is free
    /// again ([`Resting`]).
    /// Returns settled buffers/spans/shadows to be dropped *outside* [`STATE`].
    fn settle(&mut self) -> SettledDrops {
        // In this order: a list goes from a queue's hold to its submission's
        // way to its number, and then to the count, so it is seen at one of them.
        let frame = crate::frame::global_plus_one();
        let waits = crate::queue::holding() || crate::host::registered();
        let (started, finished) = crate::host::submissions();
        self.settle_at(frame, std::time::Instant::now(), waits, (started, finished))
    }

    /// [`State::settle`] with the count of frames at `frame`, whether a list
    /// handed over `waits` for its number, and the submissions counted and
    /// finished.
    fn settle_at(
        &mut self,
        frame: u64,
        now: std::time::Instant,
        waits: bool,
        (started, finished): (u64, u64),
    ) -> SettledDrops {
        let quiet = !waits && started <= finished;
        // (Released in this order, so behind one not sent none is.)
        let unsent = self.first_unsent();
        for r in self.resting.range_mut(unsent..) {
            if !r.all_sent(frame, now, quiet) {
                break;
            }
            r.sent = Some(started);
        }
        let mut dropped = SettledDrops::default();
        while self.resting.front().is_some_and(|r| r.sent.is_some_and(|sent| sent <= finished)) {
            let Some(Resting { rest, .. }) = self.resting.pop_front() else { break };
            add(SETTLED, 1);
            match rest {
                Rest::Units(slot, first, n, span) => {
                    if crate::perf_flags::test_piece_zero() {
                        self.zero(slot, first, n);
                    }
                    if let Some(free) = self.buffers.get_mut(&slot).and_then(|b| b.free.as_mut()) {
                        give(free, first, n);
                        UNITS_HELD.fetch_sub(u64::from(n) * UNIT, Relaxed);
                    }
                    if let Some(span) = span {
                        dropped.spans.push(span);
                    }
                }
                Rest::Own(slot) => {
                    if let Some((b, shadows)) = self.take_out(slot) {
                        dropped.shadows.extend(shadows);
                        // Lists not yet run that still hold the host copy
                        // keep the buffer; drop outside `STATE`.
                        dropped.buffers.push(b);
                    }
                }
            }
        }
        self.note_next();
        dropped
    }

    /// The bytes of the live pieces, and those of released ones that wait
    /// for lists and for submissions. What the memory report has for geometry
    /// past these is free space in the buffers.
    fn held_bytes(&self) -> [u64; 3] {
        let of = |rest: &Rest| match rest {
            Rest::Units(_, _, n, _) => u64::from(*n) * UNIT,
            Rest::Own(slot) => self.buffers.get(slot).map_or(0, |b| u64::from(b.slots) * LARGE),
        };
        let live: u64 = self.pieces.values().map(|p| p.len).sum();
        let (mut lists, mut submissions) = (0u64, 0u64);
        for r in &self.resting {
            let bytes = of(&r.rest);
            if r.sent.is_none() {
                lists += bytes;
            } else {
                submissions += bytes;
            }
        }
        [live, lists, submissions]
    }

    /// [`State::held_bytes`] in words.
    fn held_line(&self) -> String {
        let [live, lists, submissions] = self.held_bytes();
        format!(
            "pieces: streamed geometry: {} pieces of {} MB in {} buffers; released and not free yet: {} MB wait for \
             lists recorded before, {} MB for submissions",
            self.pieces.len(),
            live >> 20,
            self.buffers.len(),
            lists >> 20,
            submissions >> 20,
        )
    }

    /// The buffer at `slot`, out of the table with its slots free again: to
    /// be dropped outside `STATE`. Lists not yet run that still hold the host
    /// copy keep it.
    fn take_out(&mut self, slot: u32) -> Option<(Buffer, Vec<Arc<Shadow>>)> {
        let b = self.buffers.remove(&slot)?;
        let mut dropped_shadows = Vec::new();
        {
            let mut shadows = SHADOWS.write().unwrap_or_else(|e| e.into_inner());
            for s in slot..slot + b.slots {
                self.taken[s as usize] = false;
                if let Some(e) = shadows.get_mut(s as usize)
                    && let Some(old) = e.take()
                {
                    dropped_shadows.push(old);
                }
            }
        }
        if b.free.is_some() {
            let _ = LARGE_BUFFERS.fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(1)));
            if b.sparse.is_none() {
                crate::sparse::unwhole(crate::sparse::Class::Geometry);
            }
        }
        // Views staged there answer no more.
        let start = slot_address(slot);
        crate::descriptor::stage::changed(start, start + u64::from(b.slots) * LARGE);
        Some((b, dropped_shadows))
    }

    /// The large buffers committed whole that had no piece in them from a
    /// look at least [`EMPTY_MS`] before `now` on, out of the table. The space
    /// of a released piece is free only once nothing can read it
    /// ([`State::settle`]), so nothing reads such a buffer. (A reserved one
    /// has no memory where no piece lies.)
    fn take_empty(&mut self, now: u64) -> Vec<EmptyWholeDrop> {
        let mut idle = Vec::new();
        for (&slot, b) in &mut self.buffers {
            let empty = b.sparse.is_none() && b.free.as_ref().is_some_and(|free| free.get(&0) == Some(&UNITS));
            b.empty_since = empty.then(|| b.empty_since.unwrap_or(now));
            if b.empty_since.is_some_and(|since| now.saturating_sub(since) >= EMPTY_MS) {
                idle.push(slot);
            }
        }
        idle.into_iter()
            .filter_map(|slot| self.take_out(slot).map(|(b, shadows)| EmptyWholeDrop(b, shadows)))
            .collect()
    }

    /// The place in `resting` of the first in its first step (its length with
    /// none). Those in their second lie ahead of it. Looked up, not walked to: a
    /// reload releases tens of thousands of pieces, and each release asks.
    fn first_unsent(&self) -> usize {
        self.resting.partition_point(|r| r.sent.is_some())
    }

    /// What [`take`] asks before it locks [`STATE`].
    fn note_next(&self) {
        let next = self.resting.front().and_then(|r| r.sent).unwrap_or(u64::MAX);
        let sent = self.resting.get(self.first_unsent()).map_or(u64::MAX, |r| r.frame.saturating_add(REST_FRAMES));
        NEXT_REST.store(next, Release);
        NEXT_SENT.store(sent, Release);
    }

    /// Test only (`XIAOHU_TEST_PIECE_ZERO`): zeros over `n` units free from now
    /// on, ahead of what the next piece there sends up.
    fn zero(&mut self, slot: u32, first: u32, n: u32) {
        let Some(to) = self.buffers.get(&slot).map(|b| b.resource.clone()) else { return };
        let Some(from) = crate::host::host().and_then(|h| h.zero_card_buffer().cloned()) else { return };
        let (mut at, end) = (u64::from(first) * UNIT, u64::from(first + n) * UNIT);
        while at < end {
            let len = (end - at).min(crate::host::Host::ZERO_CARD_BYTES);
            self.copies.push(crate::host::CopyUp {
                class: crate::host::CopyClass::Pieces,
                to: to.clone(),
                from: from.clone(),
                offset: 0,
                at,
                len,
            });
            self.bytes += len;
            at += len;
        }
        HAS_COPIES.store(true, Release);
    }

    /// The first run of `n` free slots.
    fn free_slots(&self, n: u32) -> Option<u32> {
        let mut run = 0;
        for (i, &t) in self.taken.iter().enumerate() {
            run = if t { 0 } else { run + 1 };
            if run == n {
                return Some(i as u32 + 1 - n);
            }
        }
        None
    }

    /// `slots` free slots taken for a buffer of `size` bytes to be made
    /// ([`make_buffer`], then [`State::install`]).
    fn reserve(&mut self, slots: u32, size: u64, large: bool) -> Option<New> {
        if self.taken.is_empty() {
            self.taken = vec![false; (RANGE[1].load(Relaxed) / LARGE) as usize];
        }
        let Some(slot) = self.free_slots(slots) else {
            add(NO_SLOT, 1);
            said_once(&SAID_SLOTS, "pieces: their address range is full; buffers made from now on are served from title memory (said once; counted)");
            return None;
        };
        for s in slot..slot + slots {
            self.taken[s as usize] = true;
        }
        Some(New { slot, slots, size, large })
    }

    /// The buffer `made` for `new` is the table's, its host copy over its
    /// slots' addresses, a large one with all its units free. With none made
    /// the slots are free again. No address in them is a piece's before this.
    fn install(&mut self, new: &New, made: Option<Fresh>) {
        let &New { slot, slots, large, .. } = new;
        let Some(Fresh { resource, sparse, shadow }) = made else {
            for s in slot..slot + slots {
                self.taken[s as usize] = false;
            }
            add(NO_BUFFER, 1);
            said_once(&SAID_BUFFER, "pieces: no buffer on the card for more pieces; buffers made from now on are served from title memory (said once; counted)");
            return;
        };
        {
            let mut shadows = SHADOWS.write().unwrap_or_else(|e| e.into_inner());
            for s in slot..slot + slots {
                if let Some(e) = shadows.get_mut(s as usize) {
                    *e = Some(shadow.clone());
                }
            }
        }
        // (Behind the write: a view staged before it ends here, and binds wait
        // for the table alone.)
        let start = slot_address(slot);
        crate::descriptor::stage::changed(start, start + u64::from(slots) * LARGE);
        let free = large.then(|| BTreeMap::from([(0, UNITS)]));
        // Count only installed buffers. Falling back from sparse can
        // still fail to allocate the whole buffer.
        if large && sparse.is_none() {
            crate::sparse::whole(crate::sparse::Class::Geometry);
        }
        self.buffers.insert(slot, Buffer { resource, slots, free, sparse, empty_since: None });
        if large {
            self.large_made += 1;
            LARGE_BUFFERS.fetch_add(1, Relaxed);
            add(LARGE_MADE, 1);
        } else {
            self.own_made += 1;
            add(OWN_MADE, 1);
        }
    }

    /// A buffer made and installed under the lock.
    fn new_buffer(&mut self, slots: u32, size: u64, large: bool) -> Option<u32> {
        let new = self.reserve(slots, size, large)?;
        let made = make_buffer(&new);
        let there = made.is_some();
        self.install(&new, made);
        there.then_some(new.slot)
    }

    /// `n` units of the first large buffer that has them together: its slot
    /// and the first unit.
    fn first_fit(&mut self, n: u32) -> Option<(u32, u32)> {
        self.buffers.iter_mut().find_map(|(&slot, b)| {
            let first = take_units(b.free.as_mut()?, n)?;
            b.empty_since = None;
            Some((slot, first))
        })
    }

    /// Room for a piece of `len` bytes, or what must be made first with the
    /// lock let go ([`room_off_lock`]).
    fn ask(&mut self, len: u64) -> Ask {
        if len > OWN {
            let (slots, size) = own_size(len);
            return self.reserve(slots, size, false).map_or(Ask::Full, Ask::Make);
        }
        let n = (len / UNIT) as u32;
        if let Some((slot, first)) = self.first_fit(n) {
            UNITS_HELD.fetch_add(u64::from(n) * UNIT, Relaxed);
            let sparse = self.buffers.get(&slot).and_then(|b| b.sparse.clone());
            return Ask::Units { slot, first, sparse };
        }
        if self.making {
            return Ask::Wait;
        }
        let new = self.reserve(1, LARGE, true);
        self.making = new.is_some();
        new.map_or(Ask::Full, Ask::Make)
    }

    /// Room for a piece of `len` bytes: its slot and offset, and the chunks
    /// it holds of a reserved buffer. `None` too (counted with no buffer)
    /// where the card has no memory for a chunk it needs. What is missing is
    /// made under the lock (`XIAOHU_PIECES_MAKE_OFF_LOCK=0`).
    fn room(&mut self, len: u64) -> Option<Room> {
        if len > OWN {
            let (slots, size) = own_size(len);
            let slot = self.new_buffer(slots, size, false)?;
            return Some((slot, 0, None));
        }
        let n = (len / UNIT) as u32;
        let (slot, first) = match self.first_fit(n) {
            Some(found) => found,
            None => {
                let slot = self.new_buffer(1, LARGE, true)?;
                let free = self.buffers.get_mut(&slot)?.free.as_mut()?;
                (slot, take_units(free, n)?)
            }
        };
        let offset = u64::from(first) * UNIT;
        let b = self.buffers.get_mut(&slot)?;
        let span = match &b.sparse {
            Some(sparse) => match sparse.span(offset, len) {
                Some(span) => Some(span),
                None => {
                    if let Some(free) = b.free.as_mut() {
                        give(free, first, n);
                    }
                    add(NO_BUFFER, 1);
                    return None;
                }
            },
            None => None,
        };
        UNITS_HELD.fetch_add(u64::from(n) * UNIT, Relaxed);
        Some((slot, offset, span))
    }

    /// The piece at `address` is released: its space rests until the lists
    /// recorded before now have run ([`Resting`]), and the staged views' entries
    /// of the views the title made of it end
    /// (`crate::descriptor::stage::left`).
    fn release(&mut self, address: u64) {
        let Some(p) = self.pieces.remove(&address) else { return };
        crate::descriptor::stage::left(address, address + p.len.max(1));
        for part in p.system / REACH..=(p.system + p.used.max(1) - 1) / REACH {
            if let Some(there) = self.by_system.get_mut(&part) {
                there.retain(|&a| a != address);
                if there.is_empty() {
                    self.by_system.remove(&part);
                }
            }
        }
        if self.by_object.get(&p.object) == Some(&address) {
            self.by_object.remove(&p.object);
        }
        #[cfg(feature = "diagnostics")]
        if p.bound != 0 && crate::frame::global_plus_one() <= p.bound + REST_FRAMES {
            add(RELEASED_BOUND, 1);
        }
        if crate::host::registered() || crate::queue::holding() {
            UNSENT[0].fetch_add(1, Relaxed);
            UNSENT[1].fetch_add(p.len, Relaxed);
        }
        let sent = (!crate::perf_flags::piece_rest()).then(|| crate::host::submissions().0);
        let own = self.buffers.get(&p.slot).is_some_and(|b| b.free.is_none());
        let rest = if own { Rest::Own(p.slot) } else { Rest::Units(p.slot, (p.offset / UNIT) as u32, (p.len / UNIT) as u32, p.span) };
        let frame = crate::frame::global_plus_one();
        self.resting.push_back(Resting { frame, at: std::time::Instant::now(), sent, rest });
        self.note_next();
    }

    /// `len` bytes of upload memory, cut from the current upload buffer, or
    /// what must be made first. `made`, memory made for an earlier `Want`
    /// of the same `len`: a buffer of its own is taken; an upload buffer
    /// replaces the current one only if that still lacks room. What is not
    /// used any more (the made buffer, or the one it replaced) is handed
    /// back, to be let go after the lock.
    fn cut(&mut self, len: u64, made: Option<Made>) -> Result<(Cut, Option<Made>), Want> {
        if len > OWN_UPLOAD {
            return match made {
                Some(Made::Own(buffer, data)) => Ok(((buffer, 0, data), None)),
                _ => Err(Want::Own(len)),
            };
        }
        let len16 = len.next_multiple_of(16);
        let spare = if self.upload.as_ref().is_none_or(|a| a.used + len16 > UPLOAD) {
            match made {
                Some(Made::Upload(a)) => self.upload.replace(a).map(Made::Upload),
                _ => return Err(Want::Upload),
            }
        } else {
            made
        };
        let a = self.upload.as_mut().ok_or(Want::Upload)?;
        let at = a.used;
        a.used += len16;
        // SAFETY: inside the upload buffer's mapping (`UPLOAD` bytes).
        Ok(((a.buffer.clone(), at, unsafe { a.data.add(at as usize) }), spare))
    }
}

/// Where a piece lies: the slot of its buffer, its offset there, and the chunks
/// it holds of a reserved buffer.
type Room = (u32, u64, Option<crate::sparse::Span>);

/// What a making of `len` bytes finds in the table ([`State::ask`]).
enum Ask {
    /// The units from `first` on of the large buffer at `slot` are the
    /// making's. `sparse`: the buffer is a reserved one, and a span of its
    /// chunks is still to be taken.
    Units { slot: u32, first: u32, sparse: Option<Arc<crate::sparse::Sparse>> },
    /// This buffer is to be made.
    Make(New),
    /// Another thread makes a large buffer: its units will do.
    Wait,
    /// No slots are free (counted).
    Full,
}

/// A buffer to be made: the slots taken for it, its bytes, and whether it is a
/// large one.
#[derive(Clone, Copy)]
struct New {
    slot: u32,
    slots: u32,
    size: u64,
    large: bool,
}

/// A buffer made for a [`New`], not in the table yet.
struct Fresh {
    resource: ID3D12Resource,
    sparse: Option<Arc<crate::sparse::Sparse>>,
    shadow: Arc<Shadow>,
}

/// The slots and the bytes of a buffer of its own for a piece of `len` bytes.
fn own_size(len: u64) -> (u32, u64) {
    let size = (len + TAIL).next_multiple_of(1 << 16);
    (size.div_ceil(LARGE) as u32, size)
}

/// The buffer `new` asks for. Driver calls: a large one can take milliseconds.
fn make_buffer(new: &New) -> Option<Fresh> {
    let &New { slot, size, large, .. } = new;
    let host = crate::host::host()?;
    // A large buffer is a reserved one where the host can (module comment): in
    // the common state, as a committed one is.
    let sparse = if large {
        crate::sparse::Sparse::new(
            size,
            CHUNK,
            windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COMMON,
            crate::sparse::Class::Geometry,
        )
    } else {
        None
    };
    let resource = match &sparse {
        Some(s) => {
            crate::host::note_buffer("streamed geometry's pieces, reserved", s.resource(), size);
            s.resource().clone()
        }
        None => host.uav_buffer(crate::hostmem::Pool::Geometry, size)?,
    };
    let start = slot_address(slot);
    crate::host::name(&resource, || {
        format!("pieces {start:#x}+{size:#x}, {}", if large { "large" } else { "a piece's own" })
    });
    let shadow = Arc::new(Shadow::pieces(resource.clone(), start, size));
    Some(Fresh { resource, sparse, shadow })
}

/// The making of `new` with the lock let go. Its end, a panic's too, installs
/// what was made or gives the slots back, and wakes who waited for a large one.
struct Turn {
    new: New,
    made: Option<Fresh>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut g = state();
        let s = g.get_or_insert_with(State::default);
        s.install(&self.new, self.made.take());
        if self.new.large {
            s.making = false;
        }
        drop(g);
        if self.new.large {
            LARGE_DONE.notify_all();
        }
    }
}

/// Room for a piece of `len` bytes ([`State::room`]) from what the table
/// answered (`ask`), its buffer made by `make` and its chunks' memory by `span`
/// with no lock held: submissions ([`take`]), the pager ([`released`]) and
/// recording threads use the table meanwhile.
///
/// What is made is no one else's until it is installed. The slots are marked
/// taken and the units cut from the free ones before the lock is let go. No
/// piece names them yet, so no list and no copy: given back unused, they need
/// not rest. A large buffer is never let go, so the units stay units of one.
/// The span is held before the piece is in the table, so before any copy to it
/// is queued: the chunks are mapped ahead of the first submission that uses
/// them, as before. One large buffer is made at a time.
fn room_off_lock(
    mut ask: Ask,
    len: u64,
    make: impl Fn(&New) -> Option<Fresh>,
    span: impl Fn(&Arc<crate::sparse::Sparse>, u64, u64) -> Option<crate::sparse::Span>,
) -> Option<Room> {
    loop {
        match ask {
            Ask::Full => return None,
            Ask::Units { slot, first, sparse: None } => return Some((slot, u64::from(first) * UNIT, None)),
            Ask::Units { slot, first, sparse: Some(sparse) } => {
                let offset = u64::from(first) * UNIT;
                if let Some(span) = span(&sparse, offset, len) {
                    return Some((slot, offset, Some(span)));
                }
                let n = (len / UNIT) as u32;
                if let Some(free) = state().as_mut().and_then(|s| s.buffers.get_mut(&slot)).and_then(|b| b.free.as_mut()) {
                    give(free, first, n);
                }
                UNITS_HELD.fetch_sub(u64::from(n) * UNIT, Relaxed);
                add(NO_BUFFER, 1);
                return None;
            }
            Ask::Make(new) => {
                let mut turn = Turn { new, made: None };
                turn.made = make(&new);
                let there = turn.made.is_some();
                drop(turn);
                if !there {
                    return None;
                }
                if !new.large {
                    return Some((new.slot, 0, None));
                }
            }
            Ask::Wait => {}
        }
        let mut g = state();
        while g.as_ref().is_some_and(|s| s.making) {
            g = LARGE_DONE.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        ask = g.get_or_insert_with(State::default).ask(len);
    }
}

/// Upload memory a cut lacks ([`State::cut`]): a buffer of its own of that
/// many bytes, or a new upload buffer.
enum Want {
    Own(u64),
    Upload,
}

/// Upload memory made for a [`Want`], with no lock held ([`make_upload`]).
enum Made {
    Own(ID3D12Resource, *mut u8),
    Upload(Upload),
}

/// A cut of upload memory: the buffer, the offset in it, where the CPU
/// writes the bytes.
type Cut = (ID3D12Resource, u64, *mut u8);

/// The upload memory `want` asks for. Called with no lock held: a creation
/// is a driver call.
fn make_upload(want: Want) -> Option<Made> {
    let host = crate::host::host()?;
    Some(match want {
        Want::Own(len) => {
            let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, len)?;
            Made::Own(buffer, data)
        }
        Want::Upload => {
            let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, UPLOAD)?;
            crate::host::name(&buffer, || "the pieces' upload memory".into());
            Made::Upload(Upload { buffer, data, used: 0 })
        }
    })
}

/// Rechecks an upload arena after taking its per-kind maker turn. The ticket
/// is a marker, not a held mutex: callers keep it across allocation, then drop
/// it after installing the arena and releasing the ring lock.
fn recheck_after_upload_turn<'a, C, W>(
    want: W,
    turn: impl FnOnce() -> crate::staging::UploadTurn<'a>,
    mut cut: impl FnMut() -> Result<C, W>,
) -> (W, Option<C>, Option<crate::staging::UploadTicket<'a>>) {
    let ticket = match turn() {
        crate::staging::UploadTurn::Again => None,
        crate::staging::UploadTurn::Make(ticket) => ticket,
    };
    match cut() {
        Ok(cut) => {
            drop(ticket);
            (want, Some(cut), None)
        }
        Err(want) => (want, None, ticket),
    }
}

/// [`make_upload`] for bytes that are owed where there is none: refused by
/// `XIAOHU_TEST_UPLOAD_REFUSE` too.
fn make_upload_or_owe(want: Want) -> Option<Made> {
    static ASKED: AtomicU64 = AtomicU64::new(0);
    if let Some(each) = crate::perf_flags::test_upload_refuse()
        && !ASKED.fetch_add(1, Relaxed).is_multiple_of(each)
    {
        return None;
    }
    make_upload(want)
}

/// `len` bytes of upload memory: the buffer, the offset in it, where the
/// CPU writes them. `STATE` protects the table only: memory to be made (a
/// new upload buffer, or a buffer of its own over [`OWN_UPLOAD`]) is made
/// with the lock let go ([`make_upload`]), so that a submission's [`take`]
/// is not held up by a creation; then the lock is taken again and the cut
/// made with the new memory, which replaces the current buffer only if that
/// still lacks room (another cut may have made one meanwhile; the spare is
/// let go after the lock). When `XIAOHU_UPLOAD_SINGLEFLIGHT` is on, concurrent
/// arena misses coalesce behind a per-kind ticket and recheck once before
/// allocating inline. Where an upload buffer of [`UPLOAD`] bytes is refused, one
/// of `len` may still be had.
fn upload(len: u64) -> Option<Cut> {
    let want = {
        let mut g = state();
        match g.get_or_insert_with(State::default).cut(len, None) {
            Ok((cut, _)) => return Some(cut),
            Err(want) => want,
        }
    };
    let (want, cut, ticket) = if matches!(want, Want::Upload) && crate::perf_flags::upload_singleflight() {
        recheck_after_upload_turn(
            want,
            || crate::staging::turn_upload_singleflight(UPLOAD_GATE),
            || {
                let mut g = state();
                g.get_or_insert_with(State::default).cut(len, None).map(|(cut, _)| cut)
            },
        )
    } else {
        (want, None, None)
    };
    if let Some(cut) = cut {
        return Some(cut);
    }
    let whole = matches!(want, Want::Own(_));
    let Some(made) = make_upload_or_owe(want) else {
        drop(ticket);
        return match (!whole).then(|| make_upload_or_owe(Want::Own(len)))? {
            Some(Made::Own(buffer, data)) => Some((buffer, 0, data)),
            _ => None,
        };
    };
    let mut g = state();
    let res = g.get_or_insert_with(State::default).cut(len, Some(made));
    let (cut, spare) = match res {
        Ok(res) => res,
        Err(_) => {
            drop(g);
            drop(ticket);
            return None;
        }
    };
    drop(g);
    drop(ticket);
    drop(spare);
    Some(cut)
}

/// `n` units from the first free run that has them.
fn take_units(free: &mut BTreeMap<u32, u32>, n: u32) -> Option<u32> {
    let (&first, &len) = free.iter().find(|&(_, &len)| len >= n)?;
    free.remove(&first);
    if len > n {
        free.insert(first + n, len - n);
    }
    Some(first)
}

/// Units `[first, first + n)` free again, joined with their neighbours.
fn give(free: &mut BTreeMap<u32, u32>, mut first: u32, mut n: u32) {
    if let Some((&a, &len)) = free.range(..first).next_back()
        && a + len == first
    {
        free.remove(&a);
        first = a;
        n += len;
    }
    if let Some(&len) = free.get(&(first + n)) {
        free.remove(&(first + n));
        n += len;
    }
    free.insert(first, n);
}

static SAID_SLOTS: std::sync::Once = std::sync::Once::new();
static SAID_BUFFER: std::sync::Once = std::sync::Once::new();
static SAID_UPLOAD: std::sync::Once = std::sync::Once::new();

fn said_once(once: &'static std::sync::Once, text: &'static str) {
    once.call_once(|| tracing::warn!("{text}"));
}

/// The title creates buffer object `object` (its vtable `vtable`, bind
/// `bind`) over `len` bytes of memory at `system` (`gbuf_create_resource`,
/// replaced by the front end). Memory in the arena gets a piece: its
/// address, which the object's +0x38 holds from now on, its bytes as they
/// are now on their way up. None for memory outside the arena, and
/// (counted) when the card or the range has no room: the buffer is then
/// served from title memory as any other.
pub fn make(object: usize, vtable: usize, system: usize, len: usize, bind: u16) -> Option<u64> {
    if RANGE[1].load(Relaxed) == 0 {
        return None;
    }
    if !crate::pager::in_arena(system, len.max(1)) {
        // The object was made before, over memory in the arena, and not
        // ended since: that piece is not its any more.
        if let Some(s) = state().as_mut()
            && let Some(old) = s.by_object.get(&object).copied()
        {
            s.release(old);
            add(REMADE, 1);
        }
        return None;
    }
    let _zone = xiaohu_tracy::zone!("pieces: made");
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    let kind = kind_of(vtable);
    let plen = (len as u64).max(1).next_multiple_of(UNIT);
    let (room, dropped) = {
        let mut g = state();
        let s = g.get_or_insert_with(State::default);
        let dropped = s.settle();
        // The same object made again with no end between: its piece is
        // not the title's any more.
        if let Some(&old) = s.by_object.get(&object) {
            s.release(old);
            add(REMADE, 1);
        }
        let meeting = s.overlaps_for_report(system, len);
        if !meeting.is_empty() {
            add(OVER_LIVE, 1);
            let twice: usize = meeting
                .iter()
                .filter_map(|a| s.pieces.get(a))
                .map(|p| (system + len).min(p.system + p.used).saturating_sub(system.max(p.system)))
                .max()
                .unwrap_or(0);
            add(OVER_BYTES, twice as u64);
            #[cfg(feature = "diagnostics")]
            for old in &meeting {
                if let Some(p) = s.pieces.get(old) {
                    made_over(*old, p, s.next_id, object, vtable, system, len, bind);
                }
            }
        }
        // (`Err`: with the lock let go.)
        let room = if crate::perf_flags::pieces_make_off_lock() { Err(s.ask(plen)) } else { Ok(s.room(plen)) };
        (room, dropped)
    };
    if !dropped.is_empty() {
        crate::host::drop_later(dropped);
    }
    let room = room.unwrap_or_else(|ask| room_off_lock(ask, plen, make_buffer, crate::sparse::Sparse::span));
    let Some((slot, offset, span)) = room else {
        add(REFUSED, 1);
        return None;
    };
    let address = slot_address(slot) + offset;
    let id = {
        let mut g = state();
        let s = g.get_or_insert_with(State::default);
        // (Made on another thread while the lock was let go: one piece an object.)
        if let Some(&old) = s.by_object.get(&object) {
            s.release(old);
            add(REMADE, 1);
        }
        s.next_id += 1;
        let id = s.next_id;
        s.pieces.insert(
            address,
            Piece {
                id,
                slot,
                offset,
                len: plen,
                system,
                used: len,
                object,
                bind,
                kind,
                written: false,
                span,
                #[cfg(feature = "diagnostics")]
                bound: 0,
            },
        );
        for part in system / REACH..=(system + len.max(1) - 1) / REACH {
            s.by_system.entry(part).or_default().push(address);
        }
        s.by_object.insert(object, address);
        id
    };
    add(MADE + kind as usize, 1);
    #[cfg(feature = "diagnostics")]
    made_bind(bind, kind, vtable);
    go_up(address, id, system, len, 0);
    add(MADE_BYTES, len as u64);
    #[cfg(feature = "diagnostics")]
    add(MADE_US, began.elapsed().as_micros() as u64);
    Some(address)
}

/// The piece made at `address` was not used after all (the title's
/// creation failed after it): released at once.
pub fn unmade(address: u64) {
    let mut g = state();
    if let Some(s) = g.as_mut() {
        s.release(address);
    }
}

/// The title ends buffer object `object`, whose memory is at `system`
/// (`gbuf_release`, before it runs): its piece is released. An object in
/// the arena with no piece is counted (one refused a piece, or one over a
/// piece's address: the compute graph's).
pub fn ended(object: usize, system: usize) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    match s.by_object.get(&object).copied() {
        Some(address) => {
            s.release(address);
            add(ENDED, 1);
        }
        None if crate::pager::in_arena(system, 1) => add(ENDED_NO_PIECE, 1),
        None => {}
    }
}

/// `len` bytes of the system copy at `system` go up to `at` bytes into the
/// piece `id` at `address`, queued for the next submission; dropped if the
/// piece is gone by then.
fn go_up(address: u64, id: u64, system: usize, len: usize, at: u64) {
    go_up_with(address, id, system, len, at, upload);
}

/// [`go_up`] with the bytes' upload memory from `upload`.
fn go_up_with(address: u64, id: u64, system: usize, len: usize, at: u64, upload: impl FnOnce(u64) -> Option<Cut>) {
    if len == 0 {
        return;
    }
    wait_for_room(len as u64);
    let Some((buffer, offset, data)) = upload(len as u64) else {
        add(NO_UPLOAD, 1);
        said_once(&SAID_UPLOAD, "pieces: no upload memory; a piece's bytes go up with a later submission (said once; counted)");
        let mut g = state();
        if let Some(s) = g.as_mut() {
            s.owed.push(Owed { address, id, at, len });
            HAS_OWED.store(true, Release);
        }
        release_room(g, len as u64);
        return;
    };
    // SAFETY: the upload memory cut for these `len` bytes.
    let into = unsafe { std::slice::from_raw_parts_mut(data, len) };
    let (ok, how) = read_system_copy(system, into);
    match how {
        SystemRead::InPlace => {
            add(IN_PLACE, 1);
            let count = IN_PLACE_TOTAL.fetch_add(1, Relaxed) + 1;
            let bytes = IN_PLACE_BYTES_TOTAL.fetch_add(len as u64, Relaxed) + len as u64;
            if count == 1 || (count >= 1024 && count.is_power_of_two()) {
                tracing::info!(
                    in_place = count,
                    faulted = IN_PLACE_FAULTED_TOTAL.load(Relaxed),
                    bytes,
                    "pieces: reading pager-arena system copies in place (XIAOHU_PIECES_READ_IN_PLACE)"
                );
            }
        }
        SystemRead::Faulted => {
            add(IN_PLACE_FAULTED, 1);
            IN_PLACE_FAULTED_TOTAL.fetch_add(1, Relaxed);
        }
        SystemRead::Guarded => {}
    }
    if !ok {
        add(UNREADABLE, 1);
    }
    let mut g = state();
    let s = g.get_or_insert_with(State::default);
    let Some(to) = s.pieces.get(&address).filter(|p| p.id == id).and_then(|p| Some((s.buffers.get(&p.slot)?.resource.clone(), p.offset)))
    else {
        release_room(g, len as u64);
        return;
    };
    let (to, offset_in) = to;
    s.copies.push(crate::host::CopyUp {
        class: crate::host::CopyClass::Pieces,
        to,
        from: buffer,
        offset,
        at: offset_in + at,
        len: len as u64,
    });
    HAS_COPIES.store(true, Release);
}

/// Whether bytes are owed now ([`Owed`]), those due included.
pub(crate) fn owes() -> bool {
    HAS_OWED.load(Acquire) || HAS_DUE.load(Acquire)
}

/// Whether [`pay_from_reserve`] has something to send.
pub(crate) fn is_due() -> bool {
    HAS_DUE.load(Acquire)
}

/// What is owed now is due: the submission that takes the copies next sends it
/// behind them. What a fill fails to send after that stays owed: a copy of the
/// same bytes queued before it may then be waiting for the next submission.
fn make_due() {
    if let Some(s) = state().as_mut() {
        HAS_OWED.store(false, Release);
        let mut owed = std::mem::take(&mut s.owed);
        s.due.append(&mut owed);
        HAS_DUE.store(!s.due.is_empty(), Release);
    }
}

/// Sends what is due through the reserve (`crate::upload_reserve`), under the
/// submission lock and behind the copies the submission took.
pub(crate) fn pay_from_reserve(rounds: &mut crate::upload_reserve::Rounds<'_>) {
    let due = {
        let mut g = state();
        HAS_DUE.store(false, Release);
        g.as_mut().map_or_else(Vec::new, |s| std::mem::take(&mut s.due))
    };
    for mut owed in due {
        while owed.len > 0 {
            // (Before the table's lock: a full reserve is sent and waited for.)
            let room = rounds.room(owed.len.min(OWED_PIECE));
            let n = room.len;
            let cut: Cut = (room.buffer, room.offset, room.data);
            let copy = {
                let g = state();
                g.as_ref().and_then(|s| owed_copy(s, &owed, n, cut))
            };
            let Some(copy) = copy else { break };
            rounds.push(copy);
            owed.at += n as u64;
            owed.len -= n;
        }
    }
}

/// The next `n` bytes of `owed` as the system copy holds them now, in the
/// upload memory `cut`, and their copy. `None` for a piece that is gone, and for
/// one a program was declared to write: its newer bytes may be on the card by
/// now.
fn owed_copy(s: &State, owed: &Owed, n: usize, cut: Cut) -> Option<crate::host::CopyUp> {
    let (buffer, offset, data) = cut;
    let p = s.pieces.get(&owed.address).filter(|p| p.id == owed.id && !p.written)?;
    let (system, at) = (p.system + owed.at as usize, p.offset + owed.at);
    let to = s.buffers.get(&p.slot)?.resource.clone();
    // SAFETY: the upload memory cut for these `n` bytes.
    let into = unsafe { std::slice::from_raw_parts_mut(data, n) };
    // (The piece lives, so its system copy is there. Read where it is, as
    // `PieceRead::with_source` asks under this lock.)
    let read = |from: *const u8, into: &mut [u8]| crate::safecopy::copy_known(from, into.as_mut_ptr(), into.len());
    if !read_piece_guarded(system as *const u8, into, read) {
        add(UNREADABLE, 1);
    }
    Some(crate::host::CopyUp { class: crate::host::CopyClass::Pieces, to, from: buffer, offset, at, len: n as u64 })
}

/// Sends what is owed ([`Owed`]); whether some of it still found no upload
/// memory. For the submission about to start, whose lists may read it.
pub(crate) fn pay_owed() -> bool {
    pay_owed_with(upload)
}

/// [`pay_owed`] with upload memory from `upload`, the shortest first. After a
/// refusal the rest stays owed without asking: each ask is an allocation the
/// host refuses.
fn pay_owed_with(mut upload: impl FnMut(u64) -> Option<Cut>) -> bool {
    if !HAS_OWED.load(Acquire) {
        return false;
    }
    let mut due = {
        let mut g = state();
        HAS_OWED.store(false, Release);
        g.as_mut().map_or_else(Vec::new, |s| std::mem::take(&mut s.owed))
    };
    due.sort_by_key(|o| o.len);
    let mut left = Vec::new();
    for owed in due {
        if left.is_empty() {
            left.extend(pay(owed, &mut upload));
        } else {
            left.push(owed);
        }
    }
    if left.is_empty() {
        return false;
    }
    if let Some(s) = state().as_mut() {
        s.owed.extend(left);
        HAS_OWED.store(true, Release);
    }
    true
}

/// Queues the bytes of `owed` as the system copy holds them now; what of it
/// found no upload memory. Each part is read and queued under the table's lock:
/// a fill of the same bytes on another thread is then either before the read,
/// or queued behind. Nothing where [`owed_copy`] finds none to send.
fn pay(mut owed: Owed, upload: &mut impl FnMut(u64) -> Option<Cut>) -> Option<Owed> {
    while owed.len > 0 {
        let n = owed.len.min(OWED_PIECE);
        let Some(cut) = upload(n as u64) else { return Some(owed) };
        let mut g = state();
        let s = g.as_mut()?;
        let copy = owed_copy(s, &owed, n, cut)?;
        s.copies.push(copy);
        s.bytes += n as u64;
        HAS_COPIES.store(true, Release);
        owed.at += n as u64;
        owed.len -= n;
    }
    None
}

/// Cumulative counts for `XIAOHU_PIECES_READ_IN_PLACE` INFO logging.
static IN_PLACE_TOTAL: AtomicU64 = AtomicU64::new(0);
static IN_PLACE_FAULTED_TOTAL: AtomicU64 = AtomicU64::new(0);
static IN_PLACE_BYTES_TOTAL: AtomicU64 = AtomicU64::new(0);

/// `XIAOHU_PIECES_READ_IN_PLACE` (alias `VICTORY_PIECES_READ_IN_PLACE`, default
/// OFF): read geometry piece system copies inside the pager arena directly with
/// VEH fault protection (`safecopy::copy_known`), falling back to
/// `host::read_title` only if a concurrent decommit faults.
fn pieces_read_in_place() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either(
            "XIAOHU_PIECES_READ_IN_PLACE",
            "VICTORY_PIECES_READ_IN_PLACE",
        )
        .unwrap_or(false);
        if on {
            tracing::info!(
                "pieces: in-place pager-arena system copy reads enabled (XIAOHU_PIECES_READ_IN_PLACE)"
            );
        }
        on
    })
}

/// How [`read_system_copy`] obtained a geometry piece's system bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SystemRead {
    /// Copied directly from the pager arena without entering the kernel.
    InPlace,
    /// In-place copy faulted under VEH and fell back to `host::read_title`.
    Faulted,
    /// Read directly via `host::read_title` (switch off or outside arena).
    Guarded,
}

/// Copies a piece's system bytes into `into`, optionally using VEH-protected
/// in-place reads when the source lies inside the pager arena.
fn read_system_copy(system: usize, into: &mut [u8]) -> (bool, SystemRead) {
    let try_in_place = pieces_read_in_place() && crate::pager::in_arena(system, into.len());
    read_system_copy_with(
        system,
        into,
        try_in_place,
        |src, dst, len| {
            #[cfg(feature = "diagnostics")]
            crate::regions::read_any(src as usize, len);
            crate::safecopy::copy_known(src, dst, len)
        },
        crate::host::read_title,
    )
}

fn read_system_copy_with(
    system: usize,
    into: &mut [u8],
    try_in_place: bool,
    in_place: impl FnOnce(*const u8, *mut u8, usize) -> bool,
    guarded: impl FnOnce(*const u8, &mut [u8]) -> bool,
) -> (bool, SystemRead) {
    let how = if !try_in_place {
        SystemRead::Guarded
    } else if in_place(system as *const u8, into.as_mut_ptr(), into.len()) {
        return (true, SystemRead::InPlace);
    } else {
        SystemRead::Faulted
    };
    (read_piece_guarded(system as *const u8, into, guarded), how)
}

/// Copies a piece's system bytes through `guarded`. If the read fails (for
/// example, a concurrent pager decommit), zeroes `into` so a live piece never
/// uploads a partial read beside stale recycled staging bytes.
#[inline]
fn read_piece_guarded(
    system: *const u8,
    into: &mut [u8],
    guarded: impl FnOnce(*const u8, &mut [u8]) -> bool,
) -> bool {
    let ok = guarded(system, into);
    if !ok {
        into.fill(0);
    }
    ok
}

/// Waits up to a second for room, then reserves `len` through preparation
/// and queueing until the copy is taken or cancelled.
fn wait_for_room(len: u64) {
    let bound = upload_bound();
    let mut g = state();
    let busy = |g: &Option<State>| g.as_ref().is_some_and(|s| s.bytes > 0 && s.bytes + len > bound);
    if busy(&g) {
        add(WAITS, 1);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while busy(&g) {
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                add(WAIT_TIMEOUTS, 1);
                break;
            }
            g = DRAINED.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
    g.get_or_insert_with(State::default).bytes += len;
}

fn release_room(mut g: std::sync::MutexGuard<'_, Option<State>>, len: u64) {
    if let Some(s) = g.as_mut() {
        s.bytes -= len;
        drop(g);
        DRAINED.notify_all();
    }
}

/// Lock-free fast-path predicate for [`take`]: skips locking [`STATE`] when no
/// copies wait, no resting entry has settled yet behind `finished`, and none has
/// got past its first step with the count of frames at `frame` ([`Resting`]).
#[inline]
fn take_can_skip(has_copies: bool, next_rest: u64, finished: u64, next_sent: u64, frame: u64) -> bool {
    !has_copies && next_rest > finished && next_sent > frame
}

/// The copies waiting for the submission about to start (`Host::pieces_send`,
/// ahead of its lists).
pub(crate) fn take() -> Vec<crate::host::CopyUp> {
    if pay_owed() && crate::upload_reserve::is_ready() {
        make_due();
    }
    if take_can_skip(
        HAS_COPIES.load(Acquire),
        NEXT_REST.load(Acquire),
        crate::host::submissions().1,
        NEXT_SENT.load(Acquire),
        crate::frame::global_plus_one(),
    ) {
        return Vec::new();
    }
    let (copies, dropped) = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return Vec::new() };
        let dropped = s.settle();
        let copies = std::mem::take(&mut s.copies);
        for c in &copies {
            s.bytes -= c.len;
        }
        HAS_COPIES.store(false, Release);
        (copies, dropped)
    };
    if !dropped.is_empty() {
        crate::host::drop_later(dropped);
    }
    if !copies.is_empty() {
        DRAINED.notify_all();
    }
    say_unsent();
    copies
}

/// These are committed whole [`LARGE`]-byte buffers, not unknown shared references.
/// Keep the reaper's actual byte admission limit; an oversized batch falls
/// back to dropping here, after the caller has released [`STATE`].
pub(crate) fn reap_empty_whole<T: Send + 'static>(buffers: Vec<T>) {
    let bytes = buffers.len().saturating_mul(LARGE as usize);
    crate::host::reap_now(bytes, buffers);
}

/// Releases large whole-committed geometry buffers that have held no piece for
/// [`EMPTY_MS`] outside [`STATE`], and once a minute logs what streamed
/// geometry holds ([`State::held_line`]).
pub(crate) fn trim_empty(now: u64) {
    const LINE_EVERY_MS: u64 = 60_000;
    static LAST_LINE: AtomicU64 = AtomicU64::new(0);
    let last = LAST_LINE.load(Relaxed);
    let log_due = now >= last + LINE_EVERY_MS
        && LAST_LINE.compare_exchange(last, now, Relaxed, Relaxed).is_ok();
    let (empty, line) = match STATE.try_lock() {
        Ok(mut g) => {
            let Some(s) = g.as_mut() else { return };
            let empty = s.take_empty(now);
            let line = (log_due && !s.buffers.is_empty()).then(|| s.held_line());
            (empty, line)
        }
        Err(_) => return,
    };
    if !empty.is_empty() {
        tracing::info!(
            "pieces: {} large buffer(s) of streamed geometry, {} MB, had no piece for {} s: given back",
            empty.len(),
            empty.len() as u64 * (LARGE >> 20),
            EMPTY_MS / 1000,
        );
        reap_empty_whole(empty);
    }
    if let Some(text) = line {
        tracing::info!("{text}");
    }
}

/// The line of [`UNSENT`]: at the first such release, and each time their count
/// has doubled.
fn say_unsent() {
    static SAID: AtomicU64 = AtomicU64::new(0);
    let (n, said) = (UNSENT[0].load(Relaxed), SAID.load(Relaxed));
    if n == 0 || n < said.saturating_mul(2) || SAID.compare_exchange(said, n, Relaxed, Relaxed).is_err() {
        return;
    }
    tracing::info!(
        "pieces: {n} released ({:.1} MB) since the start while lists handed over before had no number yet; their card \
         memory {} (XIAOHU_PIECE_REST)",
        UNSENT[1].load(Relaxed) as f64 / 1e6,
        if crate::perf_flags::piece_rest() {
            "rests until those lists have run"
        } else {
            "is given again without waiting for those lists"
        },
    );
}

/// The title finished writing a vertex copy whose vertex buffer uses `len`
/// bytes at `system` (`crate::streamed::filled`): those bytes of its pieces
/// go up again.
pub(crate) fn filled(system: usize, len: usize) {
    if RANGE[1].load(Relaxed) == 0 || len == 0 {
        return;
    }
    let found: Vec<(u64, u64, usize, usize, u64)> = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return };
        let (a, b) = (system, system + len);
        let meeting = s.meeting(a, b);
        meeting
            .into_iter()
            .filter_map(|address| {
                let p = s.pieces.get_mut(&address)?;
                #[cfg(feature = "diagnostics")]
                if p.bound != 0 {
                    add(FILLED_BOUND, 1);
                    p.bound = 0;
                }
                let from = a.max(p.system);
                let to = b.min(p.system + p.used);
                (to > from).then(|| (address, p.id, from, to - from, (from - p.system) as u64))
            })
            .collect()
    };
    if found.is_empty() {
        add(FILLS_NO_PIECE, 1);
    }
    for (address, id, from, n, at) in found {
        go_up(address, id, from, n, at);
        add(FILLS, 1);
        add(FILL_BYTES, n as u64);
    }
}

/// The streaming allocator takes the memory `[system, system + len)` back
/// (`crate::pager`): the pieces whose system copies meet it are released.
pub(crate) fn released(system: usize, len: usize) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    for address in s.meeting(system, system + len.max(1)) {
        s.release(address);
        add(RELEASED, 1);
    }
}

/// The host copy object of the buffer that holds `address`, a piece's
/// address (`crate::shadow` `found`, before anything else); None outside the
/// range or in a slot with no buffer.
#[track_caller]
pub(crate) fn answer(address: u64) -> Option<Arc<Shadow>> {
    if !holds(address, 1) {
        return None;
    }
    let shadow = SHADOWS.read().unwrap_or_else(|e| e.into_inner()).get(slot_of(address) as usize)?.clone();
    #[cfg(feature = "diagnostics")]
    {
        ANSWERED.note(std::panic::Location::caller(), 1);
        if let Some(s) = state().as_mut()
            && let Some(address) = s.at(address).map(|(a, _)| *a)
            && let Some(p) = s.pieces.get_mut(&address)
        {
            p.bound = crate::frame::global_plus_one();
        }
    }
    shadow
}

/// Diagnostics: an address of the arena reached the card with no piece
/// behind it (`crate::shadow` `found`): answered as any title memory, and
/// counted with its asker.
#[cfg(feature = "diagnostics")]
pub(crate) fn arena_asked(address: u64, at: &'static std::panic::Location<'static>) {
    ARENA_ASKERS.note(at, 1);
    let mut first = FIRST_ARENA.lock().unwrap_or_else(|e| e.into_inner());
    if first.len() < 8 && !first.contains(&(address >> 16)) {
        first.push(address >> 16);
    }
}

/// The system copy of piece address `address`: where the CPU finds the
/// bytes the piece was made from. None for an address with no live piece.
pub fn system(address: u64) -> Option<u64> {
    if !holds(address, 1) {
        return None;
    }
    let g = state();
    let (a, p) = g.as_ref()?.at(address)?;
    Some(p.system as u64 + (address - a))
}

/// Who reads at an address it was given ([`readable`]).
#[derive(Clone, Copy)]
pub(crate) enum Reader {
    /// A fill of constants or of a list's scratch memory (`HostList::defer_fill`).
    Fill = 0,
    /// A table's constant view off 256 bytes inside a piece (`crate::draw`).
    Constants = 1,
    /// Rectangle expansion (`crate::draw`).
    Rects = 2,
    /// The ray-tracing input's vertex header (`crate::rt`).
    Header = 3,
    /// The packed indices of format 53 (`crate::bvh`).
    PackedIndices = 4,
    /// A `Map` of a resource object at a piece (`crate::resource`).
    Map = 5,
}

#[cfg(feature = "diagnostics")]
const READERS: [&str; 6] = ["fills", "constant views", "rectangles", "vertex headers", "packed indices", "maps"];

/// Where the layer reads `[at, at + len)` (an address it was given): a
/// piece's system copy for a piece's address (counted by reader, and apart
/// where a program was declared to write the piece: its bytes on the card
/// are not the system copy's), else `at`.
pub(crate) fn readable(at: u64, len: u64, reader: Reader) -> u64 {
    #[cfg(test)]
    if matches!(reader, Reader::Fill) {
        test_support::FILL_READS.set(test_support::FILL_READS.get() + 1);
    }
    readable_piece(at, len, reader).0
}

/// The identity behind a system address recorded for a later CPU read.
#[derive(Clone, Copy)]
pub(crate) struct PieceRead {
    base: u64,
    id: u64,
    reader: Reader,
}

impl PieceRead {
    /// Leases the recorded bytes for the copy only. The pager calls
    /// [`released`] under its own lock before returning even a single slot.
    /// The copy must not take the pager lock or wait for a mapping change.
    pub(crate) fn with_source<T>(self, from: usize, len: usize, copy: impl FnOnce() -> Option<T>) -> Option<T> {
        let g = state();
        let p = g.as_ref()?.pieces.get(&self.base)?;
        // The aligned GPU allocation can extend past the actual system copy.
        if p.id != self.id || from.checked_sub(p.system)?.checked_add(len)? > p.used {
            return None;
        }
        // A shader write declared since lookup makes the card authoritative.
        if matches!(self.reader, Reader::Constants) && p.written {
            return None;
        }
        let result = copy();
        drop(g);
        result
    }
}

/// Like [`readable`], also recording the piece identity in the same lookup.
/// Constant views need an unwritten piece covering the entire system read.
pub(crate) fn readable_piece(at: u64, len: u64, reader: Reader) -> (u64, Option<PieceRead>) {
    if !holds(at, len) {
        return (at, None);
    }
    let g = state();
    let Some((a, p)) = g.as_ref().and_then(|s| s.at(at)) else {
        add(READ_NO_PIECE, 1);
        return (at, None);
    };
    let offset = at - a;
    if matches!(reader, Reader::Constants) {
        if p.written {
            crate::host::CARD_CONSTANTS[10].fetch_add(1, Relaxed);
            return (at, None);
        }
        if offset.checked_add(len).is_none_or(|end| end > p.used as u64) {
            return (at, None);
        }
    }
    let Some(from) = (p.system as u64).checked_add(offset) else { return (at, None) };
    add(READS + reader as usize, 1);
    if p.written {
        add(READS_WRITTEN + reader as usize, 1);
    }
    (from, Some(PieceRead { base: *a, id: p.id, reader }))
}

/// Shaders were declared to write `[address, address + len)`, piece
/// addresses (`Shadow::gpu_writes`): the piece is the GPU's from now on.
/// Counted by asker, kind and bind.
// Out of line on purpose: see the note on inlining at `[profile.release]` in Cargo.toml.
#[inline(never)]
#[track_caller]
pub(crate) fn gpu_written(address: u64, len: u64) {
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    let Some(a) = s.at(address).map(|(a, _)| *a) else {
        add(WRITES_NO_PIECE, 1);
        return;
    };
    let Some(p) = s.pieces.get_mut(&a) else { return };
    p.written = true;
    #[cfg(feature = "diagnostics")]
    {
        WRITERS.note(std::panic::Location::caller(), 1);
        add(WRITES + p.kind as usize, 1);
        add(WRITE_BYTES, len);
        let bind = p.bind;
        drop(g);
        let mut binds = WRITE_BINDS.lock().unwrap_or_else(|e| e.into_inner());
        *binds.entry(bind).or_default() += 1;
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = len;
}

/// A write the layer would make itself at a piece's address.
#[derive(Clone, Copy)]
pub(crate) enum Refused {
    /// The ray-tracing post-build size (`crate::rt`).
    PostBuild = 0,
    /// A list's write of a value (`crate::list` `defer_write_on`).
    ListWrite = 1,
    /// A title copy made in memory, to or from a piece (`crate::host`
    /// `copy_mapped`).
    TitleCopy = 2,
}

const REFUSALS: [&str; 3] = ["post-build sizes", "list writes", "title copies in memory"];

/// A write at a piece's address is refused: counted, the first of each
/// kind said.
pub(crate) fn refused(what: Refused, at: u64, len: u64) {
    add(REFUSED_WRITES + what as usize, 1);
    static SAID: [std::sync::Once; 3] = [const { std::sync::Once::new() }; 3];
    SAID[what as usize].call_once(|| {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            len,
            "pieces: a write of the layer's own at a piece's address is refused ({}; said once per kind, counted)",
            REFUSALS[what as usize]
        )
    });
}

/// A write of ours into title memory the layer makes for the card's work.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
pub(crate) enum Ours {
    /// A list's bottom-of-pipe write (`crate::queue`).
    BottomOfPipe = 0,
    /// A title copy carried out in memory (`crate::host` `copy_mapped`).
    TitleCopy = 1,
}

/// Diagnostics: a write of ours into `[at, at + len)` that meets a live
/// piece's system copy is counted (none expected: the piece does not see
/// it).
#[cfg(feature = "diagnostics")]
pub(crate) fn ours(at: usize, len: usize, kind: Ours) {
    if RANGE[1].load(Relaxed) == 0 || !crate::pager::in_arena(at, len.max(1)) {
        return;
    }
    let meets = state().as_ref().is_some_and(|s| !s.meeting(at, at + len.max(1)).is_empty());
    if meets {
        add(OURS + kind as usize, 1);
    }
}

/// The compute graph's source object `object` (`gbuf_uav_alias_slot_create_q`,
/// replaced by the front end) asks for `size` bytes over its buffer: its
/// piece's address, the memory the title's new buffer is made at. None
/// (counted) for a source with no piece; a size past the piece's end is
/// counted and the piece's address given.
pub fn alias_source(object: usize, size: u64) -> Option<u64> {
    if RANGE[1].load(Relaxed) == 0 {
        return None;
    }
    let g = state();
    let s = g.as_ref()?;
    let Some(&address) = s.by_object.get(&object) else {
        add(ALIAS_NO_PIECE, 1);
        return None;
    };
    if s.at(address).is_some_and(|(a, p)| address - a + size > p.len) {
        add(ALIAS_PAST_END, 1);
    }
    Some(address)
}

/// Diagnostics: the ray-tracing input reads the 32 bytes before the vertex
/// buffer at `vb` from `header` (`crate::rt`): counted when `vb` is a
/// piece's and the header lies outside that piece (the format's header is
/// shorter than the input reads).
// Out of line on purpose: see the note on inlining at `[profile.release]` in Cargo.toml.
#[inline(never)]
pub(crate) fn header(header: u64, vb: u64) {
    if !holds(vb, 1) {
        return;
    }
    let g = state();
    let Some(s) = g.as_ref() else { return };
    let same = match (s.at(header), s.at(vb)) {
        (Some((a, _)), Some((b, _))) => a == b,
        _ => false,
    };
    if !same {
        add(HEADER_OUTSIDE, 1);
    }
}

// ---- counts (diagnostics) ----

mod at {
    pub(super) const MADE: usize = 0; // by kind, 3
    pub(super) const MADE_BYTES: usize = 3;
    #[cfg(feature = "diagnostics")]
    pub(super) const MADE_US: usize = 4;
    pub(super) const OVER_LIVE: usize = 5;
    pub(super) const REFUSED: usize = 6;
    pub(super) const NO_SLOT: usize = 7;
    pub(super) const NO_BUFFER: usize = 8;
    pub(super) const LARGE_MADE: usize = 9;
    pub(super) const OWN_MADE: usize = 10;
    pub(super) const RELEASED: usize = 11;
    pub(super) const SETTLED: usize = 12;
    pub(super) const FILLS: usize = 13;
    pub(super) const FILL_BYTES: usize = 14;
    pub(super) const FILLS_NO_PIECE: usize = 15;
    #[cfg(feature = "diagnostics")]
    pub(super) const FILLED_BOUND: usize = 16;
    pub(super) const NO_UPLOAD: usize = 17;
    pub(super) const UNREADABLE: usize = 18;
    pub(super) const WAITS: usize = 19;
    pub(super) const WAIT_TIMEOUTS: usize = 20;
    pub(super) const READS: usize = 21; // by reader, 6
    pub(super) const READS_WRITTEN: usize = 27; // by reader, 6
    pub(super) const READ_NO_PIECE: usize = 33;
    #[cfg(feature = "diagnostics")]
    pub(super) const WRITES: usize = 34; // by kind, 3
    #[cfg(feature = "diagnostics")]
    pub(super) const WRITE_BYTES: usize = 37;
    pub(super) const WRITES_NO_PIECE: usize = 38;
    pub(super) const REFUSED_WRITES: usize = 39; // by kind, 3
    #[cfg(feature = "diagnostics")]
    pub(super) const OURS: usize = 42; // by kind, 2
    pub(super) const ALIAS_NO_PIECE: usize = 44;
    pub(super) const ALIAS_PAST_END: usize = 45;
    pub(super) const HEADER_OUTSIDE: usize = 46;
    #[cfg(feature = "diagnostics")]
    pub(super) const VERTEX_CONSTANT: usize = 47;
    pub(super) const UPLOADED: usize = 48;
    pub(super) const UPLOADED_BYTES: usize = 49;
    pub(super) const REMADE: usize = 50;
    pub(super) const OVER_BYTES: usize = 51;
    pub(super) const ENDED: usize = 52;
    pub(super) const ENDED_NO_PIECE: usize = 53;
    pub(super) const RECTS_GONE: usize = 54;
    pub(super) const IN_PLACE: usize = 55;
    pub(super) const IN_PLACE_FAULTED: usize = 56;
    #[cfg(feature = "diagnostics")]
    pub(super) const RELEASED_BOUND: usize = 57;
    pub(super) const COUNTS: usize = 58;
}
use at::*;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

/// The rectangle expansion found a piece's system copy gone at submission
/// (`crate::draw`): its vertices were zeroed.
pub(crate) fn rects_gone() {
    add(RECTS_GONE, 1);
}

/// The copies a submission sent up (`Host::pieces_send`).
pub(crate) fn sent(copies: &[crate::host::CopyUp]) {
    add(UPLOADED, copies.len() as u64);
    add(UPLOADED_BYTES, copies.iter().map(|c| c.len).sum());
}

/// Counts by where in our code they were asked: the place (a `&'static
/// Location` as an address, 0 while free) and its count. No lock.
#[cfg(feature = "diagnostics")]
struct Askers([(AtomicUsize, AtomicU64); 32]);

#[cfg(feature = "diagnostics")]
impl Askers {
    const fn new() -> Askers {
        Askers([const { (AtomicUsize::new(0), AtomicU64::new(0)) }; 32])
    }

    fn note(&self, at: &'static std::panic::Location<'static>, n: u64) {
        let key = std::ptr::from_ref(at) as usize;
        for slot in &self.0 {
            let held = slot.0.load(Relaxed);
            let ours = held == key
                || (held == 0 && slot.0.compare_exchange(0, key, Relaxed, Relaxed).map_or_else(|now| now == key, |_| true));
            if ours {
                slot.1.fetch_add(n, Relaxed);
                return;
            }
        }
    }

    /// The counts since the last take, largest first, as "where n".
    fn take(&self, frames: f64) -> (f64, String) {
        let mut v: Vec<(String, u64)> = self
            .0
            .iter()
            .filter_map(|slot| {
                let (key, n) = (slot.0.load(Relaxed), slot.1.swap(0, Relaxed));
                // SAFETY: a key is the address of the `&'static Location` it was stored from.
                (key != 0 && n > 0).then(|| (unsafe { &*(key as *const std::panic::Location<'static>) }.to_string(), n))
            })
            .collect();
        v.sort_by(|x, y| y.1.cmp(&x.1));
        let all = v.iter().map(|a| a.1).sum::<u64>() as f64 / frames;
        let named = v.iter().take(8).map(|(at, n)| format!("{at} {:.1}", *n as f64 / frames)).collect::<Vec<_>>().join(", ");
        (all, named)
    }
}

#[cfg(feature = "diagnostics")]
static ANSWERED: Askers = Askers::new();
#[cfg(feature = "diagnostics")]
static ARENA_ASKERS: Askers = Askers::new();
#[cfg(feature = "diagnostics")]
static WRITERS: Askers = Askers::new();
/// The first 64 KiB blocks of the arena asked for with no piece since the
/// last line.
#[cfg(feature = "diagnostics")]
static FIRST_ARENA: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// Pieces made by bind bit, since the last line.
#[cfg(feature = "diagnostics")]
static BIND_BITS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
/// Shader writes declared by the piece's bind, since the last line.
#[cfg(feature = "diagnostics")]
static WRITE_BINDS: Mutex<BTreeMap<u16, u64>> = Mutex::new(BTreeMap::new());
/// The classes of the pieces of kind "other" seen, each named once.
#[cfg(feature = "diagnostics")]
static OTHER_CLASSES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Diagnostics, since the start: buffer objects made over bytes of a live
/// piece, by whether the bytes are the first object's exactly or only meet
/// them, and by whether the first object's header is still as it was made.
#[cfg(feature = "diagnostics")]
static OVER: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The first of them, named.
#[cfg(feature = "diagnostics")]
static OVER_NAMED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Diagnostics: buffer object `object` is made over bytes of the live
/// piece `old` at `address`: counted by what the two are, the first 24
/// named with the title's chain at the second making. A live piece's
/// object was not ended by the title (`ended`); whether it is still there
/// is read from its header: its memory (+0x18) the piece's system copy
/// and, unless it is a constant buffer (whose +0x38 is a view record), its
/// +0x38 the piece's address. A header that changed is a placed object
/// whose chunk was used again with no end.
#[cfg(feature = "diagnostics")]
#[allow(clippy::too_many_arguments)]
fn made_over(address: u64, old: &Piece, made: u64, object: usize, vtable: usize, system: usize, len: usize, bind: u16) {
    let word = |at: usize| {
        let mut held = [0u8; 8];
        crate::host::read_title((old.object + at) as *const u8, &mut held).then(|| u64::from_le_bytes(held))
    };
    let as_made = word(0x18) == Some(old.system as u64) && (old.bind & 4 != 0 || word(0x38) == Some(address));
    let same_bytes = old.system == system && old.used == len;
    let case = usize::from(!same_bytes) * 2 + usize::from(!as_made);
    OVER[case].fetch_add(1, Relaxed);
    static NAMED: AtomicU64 = AtomicU64::new(0);
    if NAMED.fetch_add(1, Relaxed) < 24 {
        OVER_NAMED.lock().unwrap_or_else(|e| e.into_inner()).push(format!(
            "first: object {:#x} {:?} bind {:#x} memory {:#x}+{:#x} made {} makings ago, its header {}; second: \
             object {object:#x} {:?} bind {bind:#x} memory {system:#x}+{len:#x}; by {}",
            old.object,
            old.kind,
            old.bind,
            old.system,
            old.used,
            made.saturating_sub(old.id),
            if as_made { "as it was made" } else { "changed" },
            kind_of(vtable),
            crate::writers::chain_text(&crate::writers::title_chain()),
        ));
    }
}

/// Diagnostics: a piece made with bind `bind`: counted by bit; one with a
/// vertex or index bit and the constant-buffer bit (its +0x38 a record,
/// which the rewritten loads would bind as an address) is named once; a
/// class of kind "other" is named once.
#[cfg(feature = "diagnostics")]
fn made_bind(bind: u16, kind: Kind, vtable: usize) {
    for (bit, n) in BIND_BITS.iter().enumerate() {
        if bind >> bit & 1 != 0 {
            n.fetch_add(1, Relaxed);
        }
    }
    if bind & 3 != 0 && bind & 4 != 0 {
        add(VERTEX_CONSTANT, 1);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                bind = format_args!("{bind:#x}"),
                vtable = format_args!("{vtable:#x}"),
                "pieces: a buffer with a vertex or index bind and the constant-buffer bit has a piece; its +0x38 is a \
                 view record, which the root view loads take for an address (said once; counted)"
            )
        });
    }
    if kind == Kind::Other {
        let mut seen = OTHER_CLASSES.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.contains(&vtable) {
            seen.push(vtable);
            tracing::debug!(
                vtable = format_args!("{vtable:#x}"),
                bind = format_args!("{bind:#x}"),
                "pieces: a piece of a buffer object of another class than placed buffers and vertex buffers (said once \
                 per class)"
            );
        }
    }
}

/// The frame lines (diagnostics), with the range open.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if RANGE[1].load(Relaxed) == 0 {
        return;
    }
    let c: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let per = |i: usize| c[i] as f64 / frames;
    let mb = |i: usize| c[i] as f64 / 1e6 / frames;
    let (live, live_bytes, large, own, resting, waiting) = state().as_ref().map_or((0, 0, 0, 0, 0, 0), |s| {
        (
            s.pieces.len(),
            s.pieces.values().map(|p| p.len).sum::<u64>(),
            s.buffers.values().filter(|b| b.free.is_some()).count(),
            s.buffers.values().filter(|b| b.free.is_none()).count(),
            s.resting.len(),
            s.bytes,
        )
    });
    tracing::debug!(
        "  pieces per frame: made {:.2} placed, {:.2} vertex copies, {:.2} other ({:.2} MB, {:.2} ms on the making \
         threads); vertex copies' fills {:.2} ({:.3} MB), fills with no piece {:.2}; copies sent up {:.2} ({:.2} MB); \
         released by the allocator {:.2}, at their object's end {:.2} (ends of objects in the arena with no piece \
         {:.2}), at their object's making again {:.2}; spaces free again once the lists recorded before their \
         release have run {:.2}; buffer objects made over bytes a live piece has {:.2} ({:.3} MB of such bytes); large \
         buffers made {:.3}, own buffers made {:.3}; now \
         {live} pieces ({} MB), {large} large buffers, {own} own buffers, {resting} spaces waiting, {:.1} MB up \
         waiting; refused (served from title memory) {}: no slot {}, no buffer {}; upload memory refused {}, reads \
         not all there {}, in-place arena reads {:.2} (faulted {}), waits for upload memory {:.2} ({:.2} gave up after 1 s)",
        per(MADE),
        per(MADE + 1),
        per(MADE + 2),
        mb(MADE_BYTES),
        c[MADE_US] as f64 / 1e3 / frames,
        per(FILLS),
        mb(FILL_BYTES),
        per(FILLS_NO_PIECE),
        per(UPLOADED),
        mb(UPLOADED_BYTES),
        per(RELEASED),
        per(ENDED),
        per(ENDED_NO_PIECE),
        per(REMADE),
        per(SETTLED),
        per(OVER_LIVE),
        mb(OVER_BYTES),
        per(LARGE_MADE),
        per(OWN_MADE),
        live_bytes >> 20,
        waiting as f64 / 1e6,
        c[REFUSED],
        c[NO_SLOT],
        c[NO_BUFFER],
        c[NO_UPLOAD],
        c[UNREADABLE],
        per(IN_PLACE) + per(IN_PLACE_FAULTED),
        c[IN_PLACE_FAULTED],
        per(WAITS),
        per(WAIT_TIMEOUTS),
    );
    let n = crate::sparse::counts(crate::sparse::Class::Geometry);
    let mib = |b: u64| b as f64 / (1 << 20) as f64;
    // What the live pieces would hold with memory in steps of each size:
    // the steps any piece lies on (the pieces are in address order).
    const STEPS: [u64; 4] = [64 << 10, 256 << 10, 1 << 20, 4 << 20];
    let on_steps: [u64; 4] = state().as_ref().map_or([0; 4], |s| {
        let mut held = [0u64; 4];
        let mut next = [0u64; 4];
        for (&address, p) in &s.pieces {
            for (i, step) in STEPS.iter().enumerate() {
                let first = (address / step).max(next[i]);
                let end = (address + p.len).div_ceil(*step);
                if end > first {
                    held[i] += (end - first) * step;
                    next[i] = end;
                }
            }
        }
        held
    });
    tracing::debug!(
        "  pieces, the large buffers as reserved buffers with memory where pieces lie (tiled resources tier {}; from \
         tier 2): {} alive ({:.0} MB reserved, {:.1} MB with memory in {} chunks mapped); per frame: chunks mapped \
         {:.2}, unmapped {:.2}; since the start: pieces refused for \
         want of a chunk's memory {} (expected 0), large buffers made whole instead {}; the live pieces lie on {:.0} \
         MB in steps of 64 KiB, {:.0} of 256 KiB, {:.0} of 1 MiB, {:.0} of 4 MiB (own buffers with them)",
        n.tier,
        n.buffers,
        mib(n.reserved),
        mib(n.held),
        n.mapped,
        n.maps as f64 / frames,
        n.unmaps as f64 / frames,
        n.refused,
        n.whole,
        mib(on_steps[0]),
        mib(on_steps[1]),
        mib(on_steps[2]),
        mib(on_steps[3]),
    );
    let (answered, answerers) = ANSWERED.take(frames);
    let (arena, arena_askers) = ARENA_ASKERS.take(frames);
    let first: Vec<u64> = std::mem::take(&mut *FIRST_ARENA.lock().unwrap_or_else(|e| e.into_inner()));
    tracing::debug!(
        "  pieces per frame, lookups answered from pieces {answered:.0} ({answerers}; a bind kept by a draw's memo or \
         a staged view asks once); arena addresses with no piece \
         answered as title memory {arena:.1} ({arena_askers}; the first blocks: {})",
        first.iter().map(|b| format!("{:#x}", b << 16)).collect::<Vec<_>>().join(", "),
    );
    let (writes, writers) = WRITERS.take(frames);
    let binds: BTreeMap<u16, u64> = std::mem::take(&mut *WRITE_BINDS.lock().unwrap_or_else(|e| e.into_inner()));
    tracing::debug!(
        "  pieces per frame, shader writes declared into pieces {writes:.2} ({writers}; {:.2} MB), by kind {}, by bind \
         {}; into the range with no piece {:.2}",
        mb(WRITE_BYTES),
        KINDS.iter().enumerate().map(|(i, k)| format!("{k} {:.2}", per(WRITES + i))).collect::<Vec<_>>().join(", "),
        binds.iter().map(|(b, n)| format!("{b:#x} {:.2}", *n as f64 / frames)).collect::<Vec<_>>().join(", "),
        per(WRITES_NO_PIECE),
    );
    tracing::debug!(
        "  pieces per frame, the layer's reads at a piece's address, from its system copy: {}; of pieces a program was \
         declared to write (the card's bytes differ): {}; at an address of the range with no piece {:.2}; rectangles \
         whose system copy was gone at submission (not drawn) {:.2}; writes of ours refused (expected 0): {}; \
         writes of ours into a live piece's system copy (expected 0): bottom-of-pipe \
         {:.2}, title copies {:.2}",
        READERS.iter().enumerate().map(|(i, r)| format!("{r} {:.2}", per(READS + i))).collect::<Vec<_>>().join(", "),
        READERS
            .iter()
            .enumerate()
            .map(|(i, r)| format!("{r} {:.2}", per(READS_WRITTEN + i)))
            .collect::<Vec<_>>()
            .join(", "),
        per(READ_NO_PIECE),
        per(RECTS_GONE),
        REFUSALS.iter().enumerate().map(|(i, r)| format!("{r} {:.2}", per(REFUSED_WRITES + i))).collect::<Vec<_>>().join(", "),
        per(OURS),
        per(OURS + 1),
    );
    let bits: Vec<String> = BIND_BITS
        .iter()
        .enumerate()
        .filter_map(|(bit, n)| {
            let n = n.swap(0, Relaxed);
            (n > 0).then(|| format!("{:#x} {:.2}", 1u32 << bit, n as f64 / frames))
        })
        .collect();
    tracing::debug!(
        "  pieces per frame, the title's premises: pieces made by bind bit {}; with a vertex or index bit and the \
         constant-buffer bit {:.2} (expected 0); vertex copies filled again after a lookup answered from them {:.2} (expected 0); \
         pieces released within {REST_FRAMES} frames of a lookup answered from them {:.2}; \
         ray-tracing vertex headers outside the vertex buffer's piece {:.2}; compute graph sources with no piece \
         {:.2}, asking past their piece's end {:.2}",
        if bits.is_empty() { "none".to_owned() } else { bits.join(", ") },
        per(VERTEX_CONSTANT),
        per(FILLED_BOUND),
        per(RELEASED_BOUND),
        per(HEADER_OUTSIDE),
        per(ALIAS_NO_PIECE),
        per(ALIAS_PAST_END),
    );
    let over: Vec<u64> = OVER.iter().map(|n| n.load(Relaxed)).collect();
    if over.iter().any(|&n| n > 0) {
        tracing::debug!(
            "  pieces, buffer objects made over bytes of a live piece since the start: over the same bytes, the first \
             object's header as it was made {}, changed {}; over other bytes that meet them, as it was made {}, \
             changed {}",
            over[0],
            over[1],
            over[2],
            over[3],
        );
        for line in std::mem::take(&mut *OVER_NAMED.lock().unwrap_or_else(|e| e.into_inner())).iter() {
            tracing::debug!("  pieces, a buffer object made over bytes of a live piece: {line}");
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(crate) const ADDRESS: u64 = 1 << 46;
    static LOCK: Mutex<()> = Mutex::new(());
    thread_local! {
        pub(super) static FILL_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// Piece addresses with real release indexing, without a GPU upload.
    pub(crate) struct PieceRange {
        _lock: std::sync::MutexGuard<'static, ()>,
        #[cfg(feature = "diagnostics")]
        gone: u64,
    }

    impl PieceRange {
        pub(crate) fn new() -> Self {
            let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(RANGE[1].load(Relaxed), 0);
            assert!(state().is_none());
            FILL_READS.set(0);
            RANGE[0].store(ADDRESS, Relaxed);
            RANGE[1].store(UNIT, Relaxed);
            Self {
                _lock: lock,
                #[cfg(feature = "diagnostics")]
                gone: FRAME[RECTS_GONE].load(Relaxed),
            }
        }

        pub(crate) fn place(&self, bytes: &[u8]) {
            self.place_at(ADDRESS, bytes);
        }

        /// Install the first slot's backing buffer in a private test process.
        pub(crate) fn back_on_card(&self, size: u64) {
            open(ADDRESS as usize, LARGE as usize);
            let mut backing = State::default();
            assert_eq!(backing.new_buffer(1, size, false), Some(0));
            assert!(state().replace(backing).is_none());
        }

        /// Both table and root fills resolve their source on the recording
        /// thread in HostList::defer_fill, even for ordinary memory.
        pub(crate) fn fill_reads(&self) -> usize {
            FILL_READS.get()
        }

        /// Place another non-overlapping piece for release contention tests.
        pub(crate) fn place_at(&self, address: u64, bytes: &[u8]) {
            assert!(!bytes.is_empty());
            let len = (bytes.len() as u64).next_multiple_of(UNIT);
            let end = address - ADDRESS + len;
            if end > RANGE[1].load(Relaxed) {
                RANGE[1].store(end, Relaxed);
            }
            let system = bytes.as_ptr() as usize;
            let mut g = state();
            let s = g.get_or_insert_with(State::default);
            // Mock placements never submit uploads. Reuse the queue's storage
            // instead of retaining one entry per release for the entire run.
            const SETTLE_BATCH: usize = 1024;
            if s.resting.len() >= SETTLE_BATCH {
                s.resting.clear();
                s.note_next();
            }
            s.next_id += 1;
            let piece = Piece {
                id: s.next_id,
                slot: 0,
                offset: 0,
                len,
                system,
                used: bytes.len(),
                object: 0,
                bind: 0,
                kind: Kind::Other,
                written: false,
                span: None,
                #[cfg(feature = "diagnostics")]
                bound: 0,
            };
            assert!(s.pieces.insert(address, piece).is_none());
            for part in system / REACH..=(system + bytes.len() - 1) / REACH {
                s.by_system.entry(part).or_default().push(address);
            }
        }

        #[cfg(feature = "diagnostics")]
        pub(crate) fn gone(&self) -> u64 {
            FRAME[RECTS_GONE].load(Relaxed) - self.gone
        }
    }

    impl Drop for PieceRange {
        fn drop(&mut self) {
            RANGE[1].store(0, Relaxed);
            RANGE[0].store(0, Relaxed);
            // Drop the card buffer, queued uploads, and shadow outside both locks.
            let backing = state().take();
            if backing.as_ref().is_some_and(|s| !s.buffers.is_empty()) {
                let _shadows = std::mem::take(&mut *SHADOWS.write().unwrap_or_else(|e| e.into_inner()));
            }
            // Release pairs with take's Acquire loads of the queue mirrors.
            HAS_COPIES.store(false, Release);
            HAS_OWED.store(false, Release);
            HAS_DUE.store(false, Release);
            NEXT_REST.store(u64::MAX, Release);
            NEXT_SENT.store(u64::MAX, Release);
            drop(backing);
        }
    }

    use std::ffi::c_void;
    use std::sync::atomic::AtomicU32;

    use windows::Win32::Foundation::E_NOINTERFACE;
    use windows::core::{GUID, HRESULT, IUnknown_Vtbl, Interface};

    /// A resource for tests that only hold references to one and let them
    /// go. Never freed, so a reference too few is no use after free.
    #[repr(C)]
    struct Inert {
        calls: &'static IUnknown_Vtbl,
        references: AtomicU32,
    }

    static INERT: IUnknown_Vtbl = IUnknown_Vtbl {
        QueryInterface: no_interface,
        AddRef: add_reference,
        Release: release_reference,
    };

    unsafe extern "system" fn no_interface(_: *mut c_void, _: *const GUID, out: *mut *mut c_void) -> HRESULT {
        // SAFETY: the caller's place for the answer.
        unsafe { *out = std::ptr::null_mut() };
        E_NOINTERFACE
    }

    unsafe extern "system" fn add_reference(this: *mut c_void) -> u32 {
        // SAFETY: called through `INERT`, so on an `Inert`, which is never freed.
        let this = unsafe { &*this.cast::<Inert>() };
        this.references.fetch_add(1, Relaxed) + 1
    }

    unsafe extern "system" fn release_reference(this: *mut c_void) -> u32 {
        // SAFETY: as in `add_reference`.
        let this = unsafe { &*this.cast::<Inert>() };
        this.references.fetch_sub(1, Relaxed) - 1
    }

    /// An inert resource and its live reference count. Only clone and drop it.
    pub(crate) fn counted_resource() -> (ID3D12Resource, &'static AtomicU32) {
        let inert: &'static Inert = Box::leak(Box::new(Inert { calls: &INERT, references: AtomicU32::new(1) }));
        // SAFETY: an object whose first word is its table of calls, and whose
        // one reference goes to the result. These tests only clone and drop
        // it, which takes no call past `IUnknown`'s.
        let resource = unsafe { ID3D12Resource::from_raw(std::ptr::from_ref(inert).cast_mut().cast()) };
        (resource, &inert.references)
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{ADDRESS, PieceRange};
    use super::*;

    /// A released unit of large buffer 0.
    fn resting(frame: u64, sent: Option<u64>) -> Resting {
        Resting { frame, at: std::time::Instant::now(), sent, rest: Rest::Units(0, 0, 1, None) }
    }

    /// A list is handed over and stands at a wait, or its submission has no
    /// number yet, when the title releases a piece it reads.
    #[test]
    fn a_released_space_rests_until_a_list_not_counted_yet_has_run() {
        let _range = PieceRange::new();
        // Submission 7 was the last counted, and has finished.
        let at_release = (7, 7);
        let mut before = State::default();
        before.resting.push_back(resting(10, Some(7)));
        drop(before.settle_at(10, std::time::Instant::now(), true, at_release));
        assert!(before.resting.is_empty(), "the old rule gives the space again before the list is sent");

        let mut s = State::default();
        s.resting.push_back(resting(10, None));
        s.resting.push_back(resting(11, None));
        let now = std::time::Instant::now();
        drop(s.settle_at(10, now, true, at_release));
        assert_eq!(s.resting.len(), 2);
        // Released while the count stood two behind the frame being recorded
        // (12): at 12 that frame's lists are still being sent.
        drop(s.settle_at(12, now, false, (8, 8)));
        assert_eq!(s.resting.len(), 2);
        // The list goes as submission 8 and still runs when its frame is over;
        // the space waits for all that were sent by then.
        drop(s.settle_at(13, now, false, (9, 7)));
        assert_eq!(s.resting.iter().map(|r| r.sent).collect::<Vec<_>>(), [Some(9), None]);
        // The later release takes its first step while the earlier still waits.
        drop(s.settle_at(14, now, false, (10, 8)));
        assert_eq!(s.resting.iter().map(|r| r.sent).collect::<Vec<_>>(), [Some(9), Some(10)]);
        drop(s.settle_at(14, now, false, (10, 9)));
        assert_eq!(s.resting.len(), 1);
        drop(s.settle_at(14, now, false, (10, 10)));
        assert!(s.resting.is_empty());
    }

    #[test]
    fn a_released_space_does_not_rest_for_ever_where_no_frame_begins() {
        let _range = PieceRange::new();
        let mut s = State::default();
        s.resting.push_back(resting(10, None));
        let at = s.resting[0].at;
        drop(s.settle_at(10, at + REST_LONGEST / 2, false, (3, 3)));
        assert_eq!(s.resting.len(), 1);
        drop(s.settle_at(10, at + REST_LONGEST, false, (3, 3)));
        assert!(s.resting.is_empty());
    }

    /// A frame that takes long is not a load that presents nothing: its lists
    /// may be recorded and not sent.
    #[test]
    fn a_long_frame_does_not_end_the_rest() {
        let _range = PieceRange::new();
        let mut s = State::default();
        s.resting.push_back(resting(10, None));
        let at = s.resting[0].at;
        // As long as the longest frames seen, with nothing running.
        drop(s.settle_at(10, at + std::time::Duration::from_millis(950), false, (3, 3)));
        assert_eq!(s.resting.len(), 1);
        // Longer still, a list held or on its way; then one that runs.
        drop(s.settle_at(10, at + 2 * REST_LONGEST, true, (3, 3)));
        drop(s.settle_at(10, at + 2 * REST_LONGEST, false, (4, 3)));
        assert_eq!(s.resting.iter().map(|r| r.sent).collect::<Vec<_>>(), [None]);
    }

    #[test]
    fn a_release_does_not_take_the_submissions_counted_now() {
        let bytes = [0u8; 64];
        let range = PieceRange::new();
        range.place(&bytes);
        released(bytes.as_ptr() as usize, bytes.len());
        let g = state();
        let last = g.as_ref().unwrap().resting.back().expect("the space rests");
        assert_eq!(last.sent.is_none(), crate::perf_flags::piece_rest());
    }

    /// A buffer for `new` that no card holds.
    fn fresh(new: &New, sparse: Option<Arc<crate::sparse::Sparse>>) -> Fresh {
        let (resource, _) = super::test_support::counted_resource();
        let shadow = Arc::new(Shadow::pieces_at(resource.clone(), 0, slot_address(new.slot), new.size));
        Fresh { resource, sparse, shadow }
    }

    /// An open range of `slots` slots, and what keeps tests that count the
    /// staged views' changes away.
    fn open_range(slots: usize) -> (std::sync::MutexGuard<'static, ()>, PieceRange) {
        let counted = crate::descriptor::stage::EPOCH_NARROW_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let range = PieceRange::new();
        open(ADDRESS as usize, slots * LARGE as usize);
        (counted, range)
    }

    /// Whether another thread gets the table and the binds' copies now.
    fn others_go_on() -> bool {
        let (told, heard) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(state());
            drop(SHADOWS.write().unwrap_or_else(|e| e.into_inner()));
            let _ = told.send(());
        });
        heard.recv_timeout(std::time::Duration::from_secs(5)).is_ok()
    }

    fn ask(len: u64) -> Ask {
        state().get_or_insert_with(State::default).ask(len)
    }

    #[test]
    fn the_table_is_free_while_a_buffer_and_a_chunks_memory_are_made() {
        let _range = open_range(4);
        let sparse = crate::sparse::Sparse::for_test();
        let make = |new: &New| {
            assert!(others_go_on(), "the table waits for a buffer");
            Some(fresh(new, new.large.then(|| sparse.clone())))
        };
        // The chunk's memory is refused: the units are free again.
        let refused = room_off_lock(ask(3 * UNIT), 3 * UNIT, make, |_, at, len| {
            assert_eq!((at, len), (0, 3 * UNIT));
            assert!(others_go_on(), "the table waits for a chunk's memory");
            None
        });
        assert!(refused.is_none());
        {
            let g = state();
            let s = g.as_ref().unwrap();
            assert!(!s.making);
            assert_eq!(s.buffers[&0].free, Some(BTreeMap::from([(0, UNITS)])));
            assert_eq!(s.taken, [true, false, false, false]);
        }
        assert!(answer(ADDRESS).is_some_and(|copy| copy.span() == (ADDRESS, LARGE)));
        // A piece too long for it has slots of its own.
        let (slot, offset, span) = room_off_lock(ask(LARGE), LARGE, make, |_, _, _| None).expect("a buffer of its own");
        assert_eq!((slot, offset, span.is_none()), (1, 0, true));
        assert_eq!(state().as_ref().unwrap().taken, [true, true, true, false]);
    }

    #[test]
    fn makings_that_need_a_large_buffer_at_once_share_one() {
        let _range = open_range(2);
        let made = AtomicU64::new(0);
        let first = ask(UNIT);
        assert!(matches!(first, Ask::Make(New { large: true, .. })));
        assert!(matches!(ask(UNIT), Ask::Wait));
        let make = |new: &New| {
            made.fetch_add(1, Relaxed);
            Some(fresh(new, None))
        };
        let mut offsets = std::thread::scope(|scope| {
            let waiting = scope.spawn(|| room_off_lock(Ask::Wait, UNIT, make, |_, _, _| None).map(|r| r.1));
            let maker = scope.spawn(|| room_off_lock(first, UNIT, make, |_, _, _| None).map(|r| r.1));
            [waiting.join().unwrap(), maker.join().unwrap()]
        });
        offsets.sort_unstable();
        assert_eq!(offsets, [Some(0), Some(UNIT)]);
        assert_eq!(made.load(Relaxed), 1);
    }

    #[test]
    fn a_buffer_that_could_not_be_made_gives_its_slots_back() {
        let _range = open_range(2);
        assert!(room_off_lock(ask(UNIT), UNIT, |_| None, |_, _, _| None).is_none());
        // A panic in the making too: nobody waits for ever.
        let panicked = std::panic::catch_unwind(|| room_off_lock(ask(UNIT), UNIT, |_| panic!("refused"), |_, _, _| None));
        assert!(panicked.is_err());
        let g = state();
        let s = g.as_ref().unwrap();
        assert!(!s.making && s.buffers.is_empty());
        assert_eq!(s.taken, [false, false]);
    }

    #[test]
    fn take_keeps_uploads_still_being_prepared() {
        let _range = PieceRange::new();
        // Reserve directly to simulate two go_up calls before either queues its copy.
        wait_for_room(37);
        wait_for_room(19);
        // A settled release makes take visit STATE even with no queued copies.
        state().as_mut().unwrap().resting.push_back(resting(0, Some(0)));
        // Release pairs with take's Acquire load of the earliest release.
        NEXT_REST.store(0, Release);
        assert!(std::thread::spawn(|| take().is_empty()).join().unwrap());
        assert!(state().as_ref().unwrap().resting.is_empty());
        assert_eq!(state().as_ref().unwrap().bytes, 56);
        release_room(state(), 19);
        assert_eq!(state().as_ref().unwrap().bytes, 37);
        release_room(state(), 37);
        assert_eq!(state().as_ref().unwrap().bytes, 0);
    }

    #[test]
    fn bytes_that_find_no_upload_memory_are_owed_until_there_is_some() {
        let (to, _) = super::test_support::counted_resource();
        let (from, _) = super::test_support::counted_resource();
        let range = PieceRange::new();
        let mut bytes = vec![0x11u8; OWED_PIECE + 40];
        range.place(&bytes);
        let id = {
            let mut g = state();
            let s = g.as_mut().unwrap();
            s.buffers.insert(0, Buffer { resource: to, slots: 1, free: None, sparse: None, empty_since: None });
            s.pieces[&ADDRESS].id
        };
        let system = bytes.as_ptr() as usize;
        go_up_with(ADDRESS, id, system + 8, OWED_PIECE + 32, 8, |_| None);
        assert_eq!(state().as_ref().unwrap().bytes, 0, "nothing is waited for");
        // Refused again: it stays owed, and nothing goes up.
        assert!(pay_owed_with(|_| None));
        assert!(!HAS_COPIES.load(Acquire));
        // The title's bytes by then are what goes up.
        bytes.fill(0x22);
        let mut staging = vec![0u8; OWED_PIECE + 32];
        let base = staging.as_mut_ptr();
        let mut cut = 0;
        let paid = pay_owed_with(|len| {
            let at = cut;
            cut += len;
            // SAFETY: the cuts asked for add up to the owed bytes.
            Some((from.clone(), at, unsafe { base.add(at as usize) }))
        });
        assert!(!paid);
        assert!(!pay_owed_with(|_| panic!("nothing is owed any more")));
        let queued: Vec<_> = {
            let g = state();
            let s = g.as_ref().unwrap();
            assert_eq!(s.bytes, OWED_PIECE as u64 + 32);
            s.copies.iter().map(|c| (c.offset, c.at, c.len)).collect()
        };
        assert_eq!(queued, [(0, 8, OWED_PIECE as u64), (OWED_PIECE as u64, 8 + OWED_PIECE as u64, 32)]);
        assert!(staging.iter().all(|&b| b == 0x22));
    }

    #[test]
    fn due_bytes_go_through_the_reserve_and_later_ones_wait() {
        let (to, _) = super::test_support::counted_resource();
        let (from, _) = super::test_support::counted_resource();
        let range = PieceRange::new();
        let mut bytes = vec![0x11u8; 1000];
        range.place(&bytes);
        let id = {
            let mut g = state();
            let s = g.as_mut().unwrap();
            s.buffers.insert(0, Buffer { resource: to, slots: 1, free: None, sparse: None, empty_since: None });
            s.pieces[&ADDRESS].id
        };
        let system = bytes.as_ptr() as usize;
        go_up_with(ADDRESS, id, system + 8, 900, 8, |_| None);
        assert!(owes() && !is_due());
        make_due();
        assert!(owes() && is_due());
        // Refused after the submission took its copies: the next one's.
        go_up_with(ADDRESS, id, system, 4, 0, |_| None);
        bytes.fill(0x22);
        let mut memory = vec![0u8; 256];
        let data = memory.as_mut_ptr();
        let mut sent: Vec<(u64, u64)> = Vec::new();
        let mut send = |copies: Vec<crate::host::CopyUp>| {
            for c in copies {
                // SAFETY: the reserve's memory, `c.len` bytes from `c.offset`.
                let up = unsafe { std::slice::from_raw_parts(data.add(c.offset as usize), c.len as usize) };
                assert!(up.iter().all(|&b| b == 0x22), "the title's bytes by then");
                sent.push((c.at, c.len));
            }
        };
        let mut rounds = crate::upload_reserve::Rounds::new(from, data, 256, &mut send);
        pay_from_reserve(&mut rounds);
        rounds.flush();
        drop(rounds);
        assert_eq!(sent, [(8, 256), (264, 256), (520, 256), (776, 132)]);
        assert!(!is_due() && owes());
        let g = state();
        let s = g.as_ref().unwrap();
        assert_eq!(s.owed.iter().map(|o| (o.at, o.len)).collect::<Vec<_>>(), [(0, 4)]);
        assert_eq!(s.bytes, 0, "no room is held for what goes through the reserve");
    }

    #[test]
    fn owed_bytes_go_with_their_piece_and_not_over_a_programs() {
        let (to, _) = super::test_support::counted_resource();
        let (from, _) = super::test_support::counted_resource();
        let range = PieceRange::new();
        let bytes = [0x33u8; 2 * UNIT as usize];
        range.place_at(ADDRESS, &bytes[..64]);
        range.place_at(ADDRESS + UNIT, &bytes[UNIT as usize..UNIT as usize + 64]);
        {
            let mut g = state();
            let s = g.as_mut().unwrap();
            s.buffers.insert(0, Buffer { resource: to, slots: 1, free: None, sparse: None, empty_since: None });
            s.pieces.get_mut(&(ADDRESS + UNIT)).unwrap().written = true;
        }
        let id = |address: u64| state().as_ref().unwrap().pieces[&address].id;
        let (gone, written) = (id(ADDRESS), id(ADDRESS + UNIT));
        let system = bytes.as_ptr() as usize;
        go_up_with(ADDRESS, gone, system, 64, 0, |_| None);
        go_up_with(ADDRESS + UNIT, written, system + UNIT as usize, 64, 0, |_| None);
        released(system, 64);
        let mut staging = [0u8; 64];
        let data = staging.as_mut_ptr();
        assert!(!pay_owed_with(|_| Some((from.clone(), 0, data))));
        assert!(state().as_ref().unwrap().copies.is_empty());
    }

    #[test]
    #[ignore = "requires D3D12 upload and destination buffers"]
    fn take_releases_only_queued_bytes_after_a_stale_upload() {
        // Other hardware tests can drain the shared queue through Host::execute.
        if !in_test_child("pieces::tests::take_releases_only_queued_bytes_after_a_stale_upload") {
            return;
        }
        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no compatible D3D12 device");
            return;
        };
        let resource = host.uav_buffer(crate::hostmem::Pool::Geometry, UNIT).expect("piece buffer");
        let range = PieceRange::new();
        let bytes = [0x55u8; 64];
        range.place(&bytes);
        let id = {
            let mut g = state();
            let s = g.as_mut().unwrap();
            s.buffers.insert(0, Buffer { resource, slots: 1, free: None, sparse: None, empty_since: None });
            s.pieces[&ADDRESS].id
        };
        let from = bytes.as_ptr() as usize;
        wait_for_room(37);
        go_up(ADDRESS, id, from, 19, 0);
        go_up(ADDRESS, id - 1, from, 11, 0);
        go_up(ADDRESS, id, from + 19, 7, 19);
        assert_eq!(state().as_ref().unwrap().bytes, 63);
        let copies = take();
        assert_eq!(copies.iter().map(|c| c.len).collect::<Vec<_>>(), [19, 7]);
        assert_eq!(state().as_ref().unwrap().bytes, 37);
        release_room(state(), 37);
        assert_eq!(state().as_ref().unwrap().bytes, 0);
    }

    #[test]
    fn cancelling_an_upload_wakes_waiters_for_room() {
        let _range = PieceRange::new();
        let most = upload_bound();
        wait_for_room(37);
        wait_for_room(most - 37);
        // Holding STATE until the wait starts prevents a lost notification.
        let mut g = state();
        let cancel = std::thread::spawn(move || release_room(state(), most - 37));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while g.as_ref().unwrap().bytes == most {
            let left = until.saturating_duration_since(std::time::Instant::now());
            let (next, result) = DRAINED.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner());
            g = next;
            assert!(!result.timed_out(), "cancellation did not signal DRAINED");
        }
        assert_eq!(g.as_ref().unwrap().bytes, 37);
        drop(g);
        cancel.join().unwrap();
        release_room(state(), 37);
        assert_eq!(state().as_ref().unwrap().bytes, 0);
    }

    #[test]
    fn creation_only_queries_overlaps_for_diagnostics_but_release_always_finds_aliases() {
        let bytes = [0u8; 64];
        let range = PieceRange::new();
        range.place_at(ADDRESS + UNIT, &bytes[8..24]);
        range.place(&bytes[..16]);
        range.place_at(ADDRESS + 2 * UNIT, &bytes[16..]);
        let at = bytes.as_ptr() as usize + 15;
        {
            let g = state();
            let table = g.as_ref().unwrap();
            let aliases = [ADDRESS, ADDRESS + UNIT];
            assert_eq!(table.meeting(at, at + 1), aliases);
            for len in [0, 1] {
                let reported = table.overlaps_for_report(at, len);
                if cfg!(feature = "diagnostics") {
                    assert_eq!(reported, aliases);
                } else {
                    assert!(reported.is_empty());
                }
            }
        }
        released(at, 1);
        assert_eq!(system(ADDRESS), None);
        assert_eq!(system(ADDRESS + UNIT), None);
        assert_eq!(system(ADDRESS + 2 * UNIT), Some((at + 1) as u64));
    }

    /// cargo test --release -p xiaohu-gpu --lib piece_creation_scan -- --ignored --nocapture
    #[test]
    #[ignore = "synthetic cost of overlap queries for adjacent pieces"]
    fn piece_creation_scan() {
        use std::hint::black_box;

        let bytes = [0u8; 4096];
        let range = PieceRange::new();
        for (i, chunk) in bytes.chunks_exact(64).enumerate() {
            range.place_at(ADDRESS + i as u64 * UNIT, &chunk[..32]);
        }
        let g = state();
        let table = g.as_ref().unwrap();
        let at = bytes.as_ptr() as usize;
        for report_only in [false, true] {
            let start = std::time::Instant::now();
            for i in 0..4096 {
                let system = black_box(at + (i % 64) * 64 + 32);
                let found = if report_only {
                    table.overlaps_for_report(system, 32)
                } else {
                    table.meeting(system, system + 32)
                };
                black_box(found);
            }
            eprintln!("4096 overlap queries, report_only={report_only}: {:?}", start.elapsed());
        }
    }

    #[test]
    fn deferred_rect_read_holds_release_lock_through_copy_and_rejects_padding() {
        let bytes = [0x11; 64];
        let range = PieceRange::new();
        range.place(&bytes);
        let (from, piece) = readable_piece(ADDRESS + 16, 48, Reader::Rects);
        let piece = piece.expect("a live piece");
        let from = from as usize;
        let blocked = piece.with_source(from, 48, || {
            // A concurrent release must not get past the identity check.
            let probe = std::thread::spawn(|| {
                matches!(STATE.try_lock(), Err(std::sync::TryLockError::WouldBlock))
            });
            Some(probe.join().unwrap())
        });
        assert_eq!(blocked, Some(true));
        assert_eq!(piece.with_source(from, 49, || Some(())), None);
        released(from, 1);
        assert_eq!(piece.with_source(from, 48, || Some(())), None);
    }

    #[test]
    fn failed_piece_read_zeroes_partial_and_stale_staging_bytes() {
        let src = [0x5au8; 256];
        let mut staging = vec![0xddu8; src.len()];
        assert!(read_piece_guarded(src.as_ptr(), &mut staging, |_, dst| {
            dst.copy_from_slice(&src);
            true
        }));
        assert_eq!(staging, src);

        staging.fill(0xdd);
        assert!(!read_piece_guarded(src.as_ptr(), &mut staging, |_, dst| {
            dst[..64].fill(0xee);
            false
        }));
        assert_eq!(staging, vec![0u8; src.len()]);
    }

    #[test]
    fn system_copy_reads_in_place_when_enabled_and_falls_back_cleanly_on_fault() {
        let src: Vec<u8> = (0..4096usize).map(|i| (i ^ (i >> 8) ^ 0x3c) as u8).collect();
        let mut dst = vec![0xccu8; src.len()];

        // In-place success skips the guarded kernel fallback.
        let res = read_system_copy_with(
            src.as_ptr() as usize,
            &mut dst,
            true,
            |from, to, len| {
                // SAFETY: disjoint test slices of `len` bytes.
                unsafe { std::ptr::copy_nonoverlapping(from, to, len) };
                true
            },
            |_, _| panic!("guarded fallback must not run after in-place success"),
        );
        assert_eq!(res, (true, SystemRead::InPlace));
        assert_eq!(dst, src);

        // Partial write before fault is fully overwritten by guarded fallback.
        dst.fill(0xcc);
        let res = read_system_copy_with(
            src.as_ptr() as usize,
            &mut dst,
            true,
            |_, to, len| {
                // SAFETY: valid test destination slice.
                unsafe { std::ptr::write_bytes(to, 0xee, len / 2) };
                false
            },
            |from, into| {
                // SAFETY: valid test source slice matching `into.len()`.
                into.copy_from_slice(unsafe { std::slice::from_raw_parts(from, into.len()) });
                true
            },
        );
        assert_eq!(res, (true, SystemRead::Faulted));
        assert_eq!(dst, src);

        // If both in-place and guarded fail, staging bytes are zeroed.
        dst.fill(0xdd);
        let res = read_system_copy_with(
            src.as_ptr() as usize,
            &mut dst,
            true,
            |_, to, len| {
                // SAFETY: valid test destination slice.
                unsafe { std::ptr::write_bytes(to, 0xee, len / 2) };
                false
            },
            |_, into| {
                into[..128].fill(0xbb);
                false
            },
        );
        assert_eq!(res, (false, SystemRead::Faulted));
        assert_eq!(dst, vec![0u8; src.len()]);

        // Switch off / outside arena bypasses in-place completely.
        dst.fill(0xaa);
        let res = read_system_copy_with(
            src.as_ptr() as usize,
            &mut dst,
            false,
            |_, _, _| panic!("in-place must not run when disabled or outside arena"),
            |_, into| {
                into.copy_from_slice(&src);
                true
            },
        );
        assert_eq!(res, (true, SystemRead::Guarded));
        assert_eq!(dst, src);
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn real_decommitted_page_faults_in_place_and_recovers_after_recommit() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc,
            VirtualFree,
        };
        const PAGE: usize = 4096;
        // SAFETY: private 3-page reservation for this test.
        let base = unsafe {
            VirtualAlloc(std::ptr::null(), 3 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        }
        .cast::<u8>();
        assert!(!base.is_null());
        let expected: Vec<u8> = (0..3 * PAGE).map(|i| ((i * 7) ^ (i >> 6)) as u8).collect();
        // SAFETY: committed 3-page region.
        unsafe { std::ptr::copy_nonoverlapping(expected.as_ptr(), base, expected.len()) };

        let mut dst = vec![0xdd; 3 * PAGE];
        let run = |addr: usize, buf: &mut [u8]| {
            read_system_copy_with(addr, buf, true, crate::safecopy::copy_known, crate::host::read_title)
        };
        assert_eq!(run(base as usize, &mut dst), (true, SystemRead::InPlace));
        assert_eq!(dst, expected);

        // Decommit the middle page: in-place faults, guarded fails, destination zeroed.
        // SAFETY: decommitting our own middle page.
        assert_ne!(unsafe { VirtualFree(base.add(PAGE).cast(), PAGE, MEM_DECOMMIT) }, 0);
        assert_eq!(run(base as usize, &mut dst), (false, SystemRead::Faulted));
        assert_eq!(dst, vec![0u8; 3 * PAGE]);

        // Recommit the middle page (OS zeroes it) and confirm in-place succeeds again.
        // SAFETY: recommitting our own middle page.
        assert!(!unsafe { VirtualAlloc(base.add(PAGE).cast(), PAGE, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        assert_eq!(run(base as usize, &mut dst), (true, SystemRead::InPlace));
        assert_eq!(dst[..PAGE], expected[..PAGE]);
        assert_eq!(dst[PAGE..2 * PAGE], vec![0u8; PAGE]);
        assert_eq!(dst[2 * PAGE..], expected[2 * PAGE..]);

        // SAFETY: release our private reservation.
        assert_ne!(unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) }, 0);
    }

    #[test]
    fn take_fast_path_skips_only_when_no_copies_and_no_ready_rest() {
        let none = u64::MAX;
        assert!(take_can_skip(false, none, 0, none, 5));
        assert!(take_can_skip(false, none, 1_000_000, none, 5));
        assert!(take_can_skip(false, 42, 41, none, 5));
        assert!(!take_can_skip(false, 42, 42, none, 5));
        assert!(!take_can_skip(false, 42, 100, none, 5));
        assert!(!take_can_skip(true, none, 0, none, 5));
        assert!(!take_can_skip(true, 42, 10, none, 5));
        // A space whose lists have all been sent is looked at.
        assert!(take_can_skip(false, 42, 41, 6, 5));
        assert!(!take_can_skip(false, 42, 41, 5, 5));
    }

    #[test]
    fn upload_miss_rechecks_ring_and_falls_back_inline_after_turn_again() {
        let (want, cut, ticket) = recheck_after_upload_turn(
            "arena",
            || crate::staging::UploadTurn::Again,
            || Ok::<_, &str>(42),
        );
        assert_eq!(want, "arena");
        assert_eq!(cut, Some(42));
        assert!(ticket.is_none());

        let (want, cut, ticket) = recheck_after_upload_turn(
            "arena",
            || crate::staging::UploadTurn::Make(None),
            || Ok::<_, &str>(43),
        );
        assert_eq!(want, "arena");
        assert_eq!(cut, Some(43));
        assert!(ticket.is_none());

        let (want, cut, ticket) = recheck_after_upload_turn(
            "arena",
            || crate::staging::UploadTurn::Again,
            || Err::<u32, &str>("inline"),
        );
        assert_eq!(want, "inline");
        assert!(cut.is_none());
        assert!(ticket.is_none());

        let gate = crate::staging::UploadGate::new();
        let crate::staging::UploadTurn::Make(Some(tk)) =
            gate.turn_with("pieces-test", std::time::Duration::from_secs(1))
        else {
            panic!("test must acquire maker ticket");
        };
        let (want, cut, ticket) = recheck_after_upload_turn(
            "arena",
            || crate::staging::UploadTurn::Make(Some(tk)),
            || Err::<u32, &str>("still needs arena"),
        );
        assert_eq!(want, "still needs arena");
        assert!(cut.is_none());
        let ticket = ticket.expect("maker ticket stays alive across allocation");
        assert!(gate.try_ticket("pieces-test").is_none());
        drop(ticket);
        assert!(gate.try_ticket("pieces-test").is_some());
    }

    /// A large buffer committed whole goes once it was empty for [`EMPTY_MS`];
    /// a live piece in it, or a released piece still resting, keeps it.
    #[test]
    fn a_whole_buffer_with_no_piece_in_it_goes_after_a_while() {
        let _range = open_range(4);
        let before = held();
        let mut s = State { taken: vec![false; 4], ..State::default() };
        let new = s.reserve(1, LARGE, true).unwrap();
        s.install(&new, None);
        assert_eq!(held(), before, "no charge for a failed allocation");
        let new = s.reserve(1, LARGE, true).unwrap();
        s.install(&new, Some(fresh(&new, None)));
        assert_eq!(held(), [before[0], before[1] + 1, before[2] + 1]);

        let Ask::Units { slot, first, .. } = s.ask(4 * UNIT) else { panic!("piece fits") };
        assert_eq!((slot, first), (0, 0));
        let address = slot_address(slot);
        s.pieces.insert(
            address,
            Piece {
                id: 1,
                slot,
                offset: 0,
                len: 4 * UNIT,
                system: 0x1000,
                used: 4 * UNIT as usize,
                object: 1,
                bind: 0,
                kind: Kind::Placed,
                written: false,
                span: None,
                #[cfg(feature = "diagnostics")]
                bound: 0,
            },
        );
        assert_eq!(s.held_bytes(), [4 * UNIT, 0, 0]);
        assert!(s.take_empty(0).is_empty());
        assert!(s.take_empty(EMPTY_MS).is_empty(), "a live piece keeps the buffer");

        // Released while waiting for lists/submissions: its units are not free yet.
        let now_inst = std::time::Instant::now();
        s.pieces.remove(&address);
        s.resting.push_back(Resting {
            frame: 1,
            at: now_inst,
            sent: None,
            rest: Rest::Units(0, 0, 4, None),
        });
        assert_eq!(s.held_bytes(), [0, 4 * UNIT, 0]);
        assert!(s.take_empty(EMPTY_MS).is_empty());
        assert!(s.take_empty(3 * EMPTY_MS).is_empty(), "resting space keeps the buffer");

        // Moves to waiting for a submission, then settles once that submission finishes.
        let _ = s.settle_at(1 + REST_FRAMES, now_inst, true, (2, 1));
        assert_eq!(s.held_bytes(), [0, 0, 4 * UNIT]);
        assert!(s.take_empty(3 * EMPTY_MS).is_empty());
        let _ = s.settle_at(1 + REST_FRAMES, now_inst, false, (2, 2));
        assert_eq!(s.held_bytes(), [0, 0, 0]);

        let empty = 4 * EMPTY_MS;
        assert!(s.take_empty(empty).is_empty(), "starts the idle clock");
        assert!(s.take_empty(empty + EMPTY_MS - 1).is_empty(), "not empty long enough");

        // Reused between looks: idle clock resets.
        let (_, reused) = s.first_fit(2).expect("reused");
        give(s.buffers.get_mut(&0).unwrap().free.as_mut().unwrap(), reused, 2);
        assert!(s.take_empty(empty + EMPTY_MS).is_empty(), "reused resets empty_since");
        assert_eq!(s.take_empty(empty + 2 * EMPTY_MS).len(), 1);
        assert!(s.buffers.is_empty() && !s.taken[0], "slot is free for the next buffer");
        assert_eq!(held(), before);
    }
}
