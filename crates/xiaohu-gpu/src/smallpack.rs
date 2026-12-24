//! Small host copies on 512 bytes instead of 64 KiB (`XIAOHU_SMALL_COPY_PACK`,
//! default off).
//!
//! **Why.** A D3D12 buffer is placed on 64 KiB, whatever its size. In the
//! world some 2,800 copies of buffer objects (`Shadow::uploaded_copy`, 70 MB
//! of bytes) took 239 MB of the card's memory, and some 3,400 copies of
//! buffers the GPU writes (`Shadow::owned_copy`, taken; 230 MB of bytes) took
//! 438 MB (diagnostics runs of 22 Dec 2026): nearly all of them are a few KiB.
//!
//! **How.** Each copy stays a buffer of its own, so states, barriers, views
//! and whoever keeps a buffer alive are as before: only its place is tighter.
//! Direct3D 12 allows that with *tight alignment* (Agility SDK 618 and a driver
//! that reports it: a buffer made with the flag may be placed on 256 bytes or
//! less). Without it nothing is packed. One large buffer with many copies in
//! it was tried before and refused: copies would then share one state, one
//! barrier and one lifetime.
//!
//! The places are on [`STEP`] (512 bytes): what a constant view (256) and a
//! texture copy's footprint (512) ask of an address holds as it did on
//! 64 KiB, and no two copies share a cache line. A copy has [`SLACK`] bytes
//! past its last one, which views reach on purpose (`crate::descriptor::host`
//! `VIEW_SLACK`).
//!
//! **When a place is used again.** Never before the card is done with what lay
//! there. Two things have to have happened, both:
//! 1. The host destroyed the buffer ([`Hold`], its private data, released
//!    then). A list that names a copy holds it until the list is reset behind
//!    its submission, a view slot holds the buffer until the slot is written
//!    anew and the submissions of then are done, an upload under way holds the
//!    copy until its submission is done, and the tables let a copy go through
//!    `crate::host::retire_release`.
//! 2. Every submission that had begun by then has finished on the card
//!    (`crate::host::reuse_stamp`), those on their way to their number too,
//!    whichever order they get it in. "Submission" below is such a stamp.
//!    The first upload of a new copy runs on the copy queue beside the
//!    submissions before it, so this is what keeps its bytes from changing
//!    under a list still running, were a holder ever missing from 1.
//!
//! A copy of a buffer the GPU writes ([`Class::Taken`]) starts zeroed and
//! nothing uploads all of it, so it only gets places never used before; its
//! heap goes back when all its copies are gone. A copy of a buffer object
//! ([`Class::Uploaded`]) is written whole by its first upload, with the zeros
//! past its end (`Shadow::needs_zero`), so its places are used again.
//!
//! **The lock.** [`PACKS`] is a leaf: nothing is called under it, neither the
//! host nor the layer. [`Hold::release`] runs wherever the last reference to a
//! buffer goes, and takes only that lock.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// What a copy is placed on.
const STEP: u64 = 512;
/// Bytes of a copy's buffer past the copy's last byte, at least.
const SLACK: u64 = 4096;
/// A heap's bytes.
const HEAP: u64 = 2 << 20;
/// The widest buffer packed: a heap holds at least eight.
const WIDEST: u64 = 256 << 10;
/// What a copy takes without packing is a multiple of this.
const WHOLE: u64 = 64 << 10;
/// A copy that packing would save less than this stays as it was.
const LEAST_SAVED: u64 = 8 << 10;

/// `D3D12_FEATURE_D3D12_TIGHT_ALIGNMENT`; its data is one 32-bit tier.
const FEATURE_TIGHT_ALIGNMENT: D3D12_FEATURE = D3D12_FEATURE(54);
/// `D3D12_RESOURCE_FLAG_USE_TIGHT_ALIGNMENT`.
const FLAG_TIGHT_ALIGNMENT: i32 = 0x400;
/// The alignment a packed buffer is said to need: the most one may ask for, and
/// what a constant view does. With none said the driver may take the buffer for
/// one on 8 bytes, which no such view may be of. Runtimes before Agility SDK
/// 619.4 want 0 here ([`supported`]).
const FLOOR: u64 = 256;

/// Whose copies a heap holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum Class {
    /// Copies of buffer objects: their places are used again.
    Uploaded = 0,
    /// Copies of buffers the GPU writes: a place is used once.
    Taken = 1,
}

/// The bytes the buffer of a copy of `len` bytes is made with when it is
/// packed; `None` for a copy to leave on 64 KiB.
fn width_for(len: u64) -> Option<u64> {
    let len = len.max(1);
    let width = len.checked_add(SLACK)?.checked_next_multiple_of(STEP)?;
    let whole = len.checked_next_multiple_of(WHOLE)?;
    (width <= WIDEST && width + LEAST_SAVED <= whole).then_some(width)
}

/// A place given back that the card may still be at.
struct Waiting {
    at: u64,
    len: u64,
    /// Free once this submission has finished.
    until: u64,
    /// Written over since ([`fill_used`], test only).
    filled: bool,
}

/// A heap and its places.
struct Chunk<H> {
    heap: H,
    /// The first byte no copy was ever placed at or after.
    unused_from: u64,
    /// Places free to be used again, by start (never two that touch).
    free: BTreeMap<u64, u64>,
    waiting: Vec<Waiting>,
    /// Copies in it now.
    live: usize,
    /// The last submission that may have used a copy that is gone.
    last: u64,
    /// The last sweep found it empty already.
    empty_before: bool,
}

/// Where a copy was placed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place<H> {
    heap: H,
    slot: usize,
    at: u64,
    /// No copy was placed there before: the heap's zeros are still there.
    fresh: bool,
}

impl<H> Chunk<H> {
    fn new(heap: H) -> Self {
        Self {
            heap,
            unused_from: 0,
            free: BTreeMap::new(),
            waiting: Vec::new(),
            live: 0,
            last: 0,
            empty_before: false,
        }
    }

    /// Frees the places whose submissions have finished; with `fill` those
    /// written over only.
    fn settle(&mut self, finished: u64, fill: bool) {
        let mut i = 0;
        while i < self.waiting.len() {
            if self.waiting[i].until <= finished && (self.waiting[i].filled || !fill) {
                let w = self.waiting.swap_remove(i);
                self.free_place(w.at, w.len);
            } else {
                i += 1;
            }
        }
    }

    /// Joins a free place with the free ones it touches.
    fn free_place(&mut self, mut at: u64, mut len: u64) {
        if let Some((&before, &n)) = self.free.range(..at).next_back()
            && before + n == at
        {
            self.free.remove(&before);
            at = before;
            len += n;
        }
        if let Some(n) = self.free.remove(&(at + len)) {
            len += n;
        }
        self.free.insert(at, len);
    }

    /// The smallest free place that takes `width` bytes.
    fn best(&self, width: u64) -> Option<(u64, u64)> {
        self.free.iter().map(|(&at, &len)| (at, len)).filter(|p| p.1 >= width).min_by_key(|p| p.1)
    }
}

/// The heaps of one class.
struct Pack<H> {
    /// A slot is empty once its heap is let go; copies name their heap by slot,
    /// and a heap goes only when it has none.
    chunks: Vec<Option<Chunk<H>>>,
    reuse: bool,
    /// Test only: a place is written over before it is used again.
    fill: bool,
    /// Copies alive, the bytes of their places, and what they would take on
    /// 64 KiB.
    alive: [u64; 3],
}

impl<H: Clone> Pack<H> {
    const fn new(reuse: bool) -> Self {
        Self { chunks: Vec::new(), reuse, fill: false, alive: [0; 3] }
    }

    /// A place of `width` bytes in the heaps there are: one used before where
    /// the class allows it, else one never used.
    fn take(&mut self, width: u64, whole: u64, finished: u64) -> Option<Place<H>> {
        debug_assert!(width != 0 && width.is_multiple_of(STEP) && width <= WIDEST);
        if self.reuse {
            let mut best: Option<(usize, u64, u64)> = None;
            for (slot, chunk) in self.chunks.iter_mut().enumerate() {
                let Some(chunk) = chunk else { continue };
                chunk.settle(finished, self.fill);
                if let Some((at, len)) = chunk.best(width)
                    && best.is_none_or(|b| len < b.2)
                {
                    best = Some((slot, at, len));
                }
            }
            if let Some((slot, at, len)) = best
                && let Some(Some(chunk)) = self.chunks.get_mut(slot)
            {
                chunk.free.remove(&at);
                if len > width {
                    chunk.free.insert(at + width, len - width);
                }
                return self.taken(slot, at, width, whole, false);
            }
        }
        let slot = self
            .chunks
            .iter()
            .position(|c| c.as_ref().is_some_and(|c| c.unused_from + width <= HEAP))?;
        let chunk = self.chunks[slot].as_mut()?;
        let at = chunk.unused_from;
        chunk.unused_from = at + width;
        self.taken(slot, at, width, whole, true)
    }

    fn taken(&mut self, slot: usize, at: u64, width: u64, whole: u64, fresh: bool) -> Option<Place<H>> {
        let chunk = self.chunks.get_mut(slot)?.as_mut()?;
        chunk.live += 1;
        chunk.empty_before = false;
        self.alive[0] += 1;
        self.alive[1] += width;
        self.alive[2] += whole;
        Some(Place { heap: chunk.heap.clone(), slot, at, fresh })
    }

    /// Adds a new, zeroed heap of [`HEAP`] bytes.
    fn add(&mut self, heap: H) {
        let chunk = Some(Chunk::new(heap));
        match self.chunks.iter().position(Option::is_none) {
            Some(slot) => self.chunks[slot] = chunk,
            None => self.chunks.push(chunk),
        }
    }

    /// A copy is gone; the card may use its place until submission `until`
    /// has finished.
    fn give(&mut self, slot: usize, at: u64, width: u64, whole: u64, until: u64) {
        let Some(Some(chunk)) = self.chunks.get_mut(slot) else {
            debug_assert!(false, "a place of a heap that is gone");
            return;
        };
        chunk.live -= 1;
        chunk.last = chunk.last.max(until);
        if self.reuse {
            chunk.waiting.push(Waiting { at, len: width, until, filled: false });
        }
        self.alive[0] -= 1;
        self.alive[1] -= width;
        self.alive[2] -= whole;
    }

    /// The places the card is done with that are still to be written over
    /// (`fill`), by heap; free once submission `writes`, which does it, has
    /// finished.
    fn to_fill(&mut self, finished: u64, writes: u64) -> Vec<(H, Vec<(u64, u64)>)> {
        let mut heaps = Vec::new();
        if !self.fill {
            return heaps;
        }
        for chunk in self.chunks.iter_mut().flatten() {
            let mut places = Vec::new();
            for w in chunk.waiting.iter_mut().filter(|w| !w.filled && w.until <= finished) {
                w.filled = true;
                w.until = writes;
                places.push((w.at, w.len));
            }
            if !places.is_empty() {
                chunk.last = chunk.last.max(writes);
                heaps.push((chunk.heap.clone(), places));
            }
        }
        heaps
    }

    /// Takes out the heaps that have had no copy for two sweeps and that no
    /// submission may still use.
    fn sweep(&mut self, finished: u64) -> Vec<H> {
        let mut gone = Vec::new();
        for slot in &mut self.chunks {
            let Some(chunk) = slot else { continue };
            if chunk.live != 0 || chunk.last > finished {
                chunk.empty_before = false;
            } else if !chunk.empty_before {
                chunk.empty_before = true;
            } else if let Some(chunk) = slot.take() {
                gone.push(chunk.heap);
            }
        }
        gone
    }

    fn heaps(&self) -> u64 {
        self.chunks.iter().flatten().count() as u64
    }
}

static PACKS: [Mutex<Pack<ID3D12Heap>>; 2] = [Mutex::new(Pack::new(true)), Mutex::new(Pack::new(false))];

fn pack(class: Class) -> MutexGuard<'static, Pack<ID3D12Heap>> {
    PACKS[class as usize].lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether packing is on, once somebody asked for the first copy: then the
/// alignment the buffers are made with ([`FLOOR`] or 0).
static ON: OnceLock<Option<u64>> = OnceLock::new();
/// Copies packed since the start, those of them in a place used before, and
/// copies left on 64 KiB because the host refused.
static MADE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Places written over ([`fill_used`]).
static FILLED: AtomicU64 = AtomicU64::new(0);

/// `XIAOHU_SMALL_COPY_PACK` (alias `VICTORY_SMALL_COPY_PACK`), default off,
/// on a device that places buffers tightly. Read once.
fn on() -> Option<u64> {
    *ON.get_or_init(|| {
        if !xiaohu_core::switch::on_either("XIAOHU_SMALL_COPY_PACK", "VICTORY_SMALL_COPY_PACK") {
            return None;
        }
        let answer = match crate::host::host() {
            Some(host) => supported(&host.device),
            None => Err("there is no device".to_owned()),
        };
        match &answer {
            Ok((floor, alignment)) => tracing::info!(
                floor,
                alignment,
                "small copies packed (XIAOHU_SMALL_COPY_PACK): on, on {STEP} bytes in heaps of {} MB",
                HEAP >> 20
            ),
            Err(why) => tracing::warn!(
                "small copies packed (XIAOHU_SMALL_COPY_PACK): asked for, but {why}: every copy stays on 64 KiB"
            ),
        }
        if answer.is_ok() {
            pack(Class::Uploaded).fill = crate::perf_flags::test_small_copy_fill();
        }
        answer.ok().map(|(floor, _)| floor)
    })
}

/// Whether packing is on, without asking ([`on`]).
fn packing() -> bool {
    matches!(ON.get(), Some(Some(_)))
}

/// The buffer of a packed copy; the places are on STEP, whatever `floor`.
fn desc(width: u64, floor: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: floor,
        Width: width,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAGS(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 | FLAG_TIGHT_ALIGNMENT),
        ..Default::default()
    }
}

/// The alignment to make packed buffers with and the one the device then asks
/// for, or why it cannot be.
fn supported(device: &ID3D12Device) -> Result<(u64, u64), String> {
    let mut tier = 0i32;
    // SAFETY: `tier` is writable and has the bytes this feature's data has.
    let asked = unsafe {
        device.CheckFeatureSupport(FEATURE_TIGHT_ALIGNMENT, (&raw mut tier).cast(), size_of_val(&tier) as u32)
    };
    if asked.is_err() {
        return Err("this Direct3D 12 runtime does not know tight alignment".to_owned());
    }
    if tier < 1 {
        return Err("the graphics driver has no tight alignment".to_owned());
    }
    accepted(|floor, width| {
        // SAFETY: a plain question about a whole description.
        let info = unsafe { device.GetResourceAllocationInfo(0, &[desc(width, floor)]) };
        (info.Alignment, info.SizeInBytes)
    })
}

/// [`supported`], with `ask`: the alignment and bytes the device wants for a
/// buffer made with a floor and a width.
fn accepted(ask: impl Fn(u64, u64) -> (u64, u64)) -> Result<(u64, u64), String> {
    let with = |floor: u64| -> Result<(u64, u64), String> {
        let mut most = 0;
        for width in [STEP, 9 * STEP, WIDEST] {
            let (alignment, size) = ask(floor, width);
            most = most.max(alignment);
            fits(alignment, size, width)?;
        }
        Ok((floor, most))
    };
    with(FLOOR).or_else(|_| with(0))
}

/// Whether a buffer of `width` bytes that asks for `alignment` and `size`
/// bytes can lie in a place of `width` bytes on [`STEP`].
fn fits(alignment: u64, size: u64, width: u64) -> Result<(), String> {
    if alignment != 0 && alignment <= STEP && STEP.is_multiple_of(alignment) && size <= width {
        Ok(())
    } else {
        Err(format!("the driver asks {size} bytes on {alignment} for a buffer of {width}"))
    }
}

/// A packed copy's buffer.
pub(crate) struct Packed {
    pub(crate) buffer: ID3D12Resource,
    /// The buffer's bytes.
    pub(crate) width: u64,
    /// Its place was never used before: every byte is zero.
    pub(crate) fresh: bool,
}

/// The buffer of a buffer object's copy of `len` bytes, in the common state;
/// `None` where it is to be made as before. Where it is not `fresh` the caller
/// writes all its bytes before anything reads it.
pub(crate) fn uploaded(len: u64) -> Option<Packed> {
    let floor = on()?;
    make(Class::Uploaded, len, floor, |host, heap, at, desc| {
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: a live heap of ours and a place in it no other buffer has.
        unsafe {
            host.device.CreatePlacedResource(heap, at, desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)?;
        }
        Ok(buffer)
    })
}

/// The buffer of the copy of a buffer of `len` bytes the GPU writes, zeroed,
/// made as `Host::owned_title_buffer` makes one; `None` where it is to be made
/// as before.
pub(crate) fn taken(len: u64) -> Option<Packed> {
    let floor = on()?;
    make(Class::Taken, len, floor, |host, heap, at, desc| {
        let device = host.device.cast::<ID3D12Device10>()?;
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: desc.Dimension,
            Alignment: desc.Alignment,
            Width: desc.Width,
            Height: desc.Height,
            DepthOrArraySize: desc.DepthOrArraySize,
            MipLevels: desc.MipLevels,
            Format: desc.Format,
            SampleDesc: desc.SampleDesc,
            Layout: desc.Layout,
            Flags: desc.Flags,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: as above.
        unsafe {
            device.CreatePlacedResource2(heap, at, &desc, D3D12_BARRIER_LAYOUT_UNDEFINED, None, None, &mut buffer)?;
        }
        Ok(buffer)
    })
}

fn make(
    class: Class,
    len: u64,
    floor: u64,
    create: impl FnOnce(&crate::host::Host, &ID3D12Heap, u64, &D3D12_RESOURCE_DESC) -> windows::core::Result<Option<ID3D12Resource>>,
) -> Option<Packed> {
    let width = width_for(len)?;
    let whole = len.max(1).next_multiple_of(WHOLE);
    let host = crate::host::host()?;
    let place = place(class, width, whole, || {
        let heap = host.buffer_heap(crate::hostmem::Pool::Copies, HEAP)?;
        // As the card heaps these copies lay in before: small, and read in
        // every frame, they are the last Windows should move out.
        crate::residency::set_heap(&host.device, &heap, crate::residency::Priority::Critical);
        Some(heap)
    })?;
    let made = {
        let _hitch = crate::hitch::alloc(crate::hitch::AllocKind::BufPlace);
        let _call = xiaohu_core::host_call::enter(xiaohu_core::host_call::HostCall::CreateResource);
        create(host, &place.heap, place.at, &desc(width, floor))
    };
    let buffer = match made {
        Ok(Some(buffer)) => buffer,
        made => {
            // No buffer lay there: nothing to wait for but what waited before.
            pack(class).give(place.slot, place.at, width, whole, crate::host::reuse_stamp());
            refused(&format!("{:?}", made.err()));
            return None;
        }
    };
    let hold = Box::into_raw(Box::new(Hold {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        class,
        slot: place.slot,
        at: place.at,
        width,
        whole,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let hold = unsafe { IUnknown::from_raw(hold.cast()) };
    // SAFETY: a plain call on a live buffer, which takes a reference of its own
    // and releases it when the host destroys the buffer.
    if let Err(error) = unsafe { buffer.SetPrivateDataInterface(&KEY, &hold) } {
        // The buffer first: its place is not another's while it exists.
        drop(buffer);
        drop(hold);
        refused(&error.to_string());
        return None;
    }
    MADE[0].fetch_add(1, Ordering::Relaxed);
    if !place.fresh {
        MADE[1].fetch_add(1, Ordering::Relaxed);
    }
    Some(Packed { buffer, width, fresh: place.fresh })
}

/// A place of `width` bytes, with a heap from `heap` where the ones there are
/// have none. The heap is made with no lock held: two threads may each make
/// one, and both are used.
fn place(class: Class, width: u64, whole: u64, heap: impl FnOnce() -> Option<ID3D12Heap>) -> Option<Place<ID3D12Heap>> {
    let finished = crate::host::reuse_finished();
    if let Some(place) = pack(class).take(width, whole, finished) {
        return Some(place);
    }
    let heap = heap()?;
    crate::host::name(&heap, || format!("small host copies, packed ({class:?})"));
    let mut pack = pack(class);
    pack.add(heap);
    pack.take(width, whole, finished)
}

fn refused(why: &str) {
    if MADE[2].fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::warn!("small copies packed: a buffer was refused its place ({why}): it is made on 64 KiB (said once; counted)");
    }
}

/// Once a second: lets the heaps go that no copy is in, behind the
/// submissions running.
pub(crate) fn trim() {
    if !packing() {
        return;
    }
    let finished = crate::host::reuse_finished();
    for class in [Class::Uploaded, Class::Taken] {
        let gone = pack(class).sweep(finished);
        for heap in gone {
            crate::host::retire_release(HEAP as usize, heap);
        }
    }
}

/// Test only (`XIAOHU_TEST_SMALL_COPY_FILL`): under the submission lock, ahead of
/// the lists of submission `number`, writes ones over the places that are to be
/// used again, while everything sent before may still run. By the rule nothing
/// reads there any more: what does reads no plausible old bytes but not-a-numbers
/// and numbers past every end, and so does what reads a new copy in such a place
/// before its first bytes.
pub(crate) fn fill_used(host: &crate::host::Host, number: u64) {
    static ONES: Mutex<Option<ID3D12Resource>> = Mutex::new(None);
    if !packing() || !crate::perf_flags::test_small_copy_fill() {
        return;
    }
    let (finished, writes) = (crate::host::reuse_finished(), crate::host::reuse_stamp());
    let heaps = pack(Class::Uploaded).to_fill(finished, writes);
    if heaps.is_empty() {
        return;
    }
    let mut ones = ONES.lock().unwrap_or_else(|e| e.into_inner());
    if ones.is_none() {
        *ones = host.upload_buffer(crate::hostmem::Pool::Upload, WIDEST).map(|(buffer, data)| {
            // SAFETY: the buffer's mapping, that many bytes.
            unsafe { std::ptr::write_bytes(data, 0xFF, WIDEST as usize) };
            buffer
        });
    }
    let Some(from) = ones.as_ref() else {
        tracing::warn!("test: no upload memory to write over used places with");
        return;
    };
    let (mut copies, mut over) = (Vec::new(), Vec::new());
    for (heap, places) in &heaps {
        let Some(to) = host.uav_buffer_from(heap, 0, HEAP) else { continue };
        copies.extend(places.iter().map(|&(at, len)| crate::host::CopyUp {
            class: crate::host::CopyClass::Object,
            to: to.clone(),
            from: from.clone(),
            offset: 0,
            at,
            len,
        }));
        over.push(to);
    }
    host.copy_send(number, &copies);
    FILLED.fetch_add(copies.len() as u64, Ordering::Relaxed);
    // Before their heaps, which stay two sweeps longer than this submission.
    crate::host::retire_references(over);
}

/// With the memory line (once a minute): what is packed, and what it saves.
pub(crate) fn line() {
    if !packing() {
        return;
    }
    let [up, taken] = [Class::Uploaded, Class::Taken].map(|class| {
        let pack = pack(class);
        (pack.alive, pack.heaps() * HEAP)
    });
    let mb = |bytes: u64| bytes >> 20;
    tracing::info!(
        "  small copies packed (XIAOHU_SMALL_COPY_PACK): buffer objects {} in {} MB of heaps ({} MB used), buffers the GPU writes \
         {} in {} MB ({} MB used); on 64 KiB each they would take {} MB: {} MB less on the card; since the start {} \
         packed, {} of them in a place used before, {} refused, {} places written over (test)",
        up.0[0],
        mb(up.1),
        mb(up.0[1]),
        taken.0[0],
        mb(taken.1),
        mb(taken.0[1]),
        mb(up.0[2] + taken.0[2]),
        mb((up.0[2] + taken.0[2]).saturating_sub(up.1 + taken.1)),
        MADE[0].load(Ordering::Relaxed),
        MADE[1].load(Ordering::Relaxed),
        MADE[2].load(Ordering::Relaxed),
        FILLED.load(Ordering::Relaxed),
    );
}

/// A packed buffer's place, given back when the host destroys the buffer:
/// private data of the buffer, a minimal COM object as `crate::heaps`' pieces
/// are.
#[repr(C)]
struct Hold {
    methods: &'static Methods,
    refs: AtomicU32,
    class: Class,
    slot: usize,
    at: u64,
    width: u64,
    whole: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Hold::query, add_ref: Hold::add_ref, release: Hold::release };

/// The key of a [`Hold`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x51c2_9be4_7f36_4d08_a2c7_e8d4_16f0_3b95);

impl Hold {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Hold`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Hold::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Hold`.
        unsafe { &*this.cast::<Hold>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Hold`.
        let left = unsafe { &*this.cast::<Hold>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `make`.
            let hold = unsafe { Box::from_raw(this.cast::<Hold>()) };
            // Asked before the lock: the place waits for what had begun by now.
            let until = crate::host::reuse_stamp();
            pack(hold.class).give(hold.slot, hold.at, hold.width, hold.whole, until);
        }
        left
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: u64 = 1 << 10;

    fn with_heap(reuse: bool) -> Pack<u32> {
        let mut pack = Pack::new(reuse);
        pack.add(1);
        pack
    }

    fn take(pack: &mut Pack<u32>, len: u64, finished: u64) -> Option<(Place<u32>, u64)> {
        let width = width_for(len).unwrap();
        pack.take(width, WHOLE, finished).map(|p| (p, width))
    }

    #[test]
    fn a_small_copy_keeps_its_slack_and_a_large_one_stays_on_64_kib() {
        for len in [0, 1, 511, 512, 4 * KIB, 5000, 51 * KIB, 70 * KIB, 200 * KIB] {
            let width = width_for(len).unwrap_or_else(|| panic!("{len} is packed"));
            assert!(width.is_multiple_of(STEP), "{len}");
            assert!(width >= len + SLACK, "{len}: views reach 4 KiB past the end");
            assert!(width + LEAST_SAVED <= len.max(1).next_multiple_of(WHOLE), "{len}");
        }
        // Nothing or too little to save, too wide, and no overflow.
        for len in [56 * KIB, 64 * KIB, 127 * KIB, 128 * KIB, 256 * KIB, 1 << 30, u64::MAX] {
            assert_eq!(width_for(len), None, "{len}");
        }
    }

    #[test]
    fn copies_lie_beside_each_other_and_never_over_each_other() {
        let mut pack = with_heap(true);
        let mut at = Vec::new();
        while let Some((p, width)) = take(&mut pack, 3 * KIB, 0) {
            assert!(p.fresh && p.at.is_multiple_of(STEP) && p.at + width <= HEAP);
            at.push((p.at, width));
        }
        // 7 KiB each: 292 in 2 MiB, where 64 KiB each gave 32.
        assert_eq!(at.len(), 292);
        assert!(at.windows(2).all(|w| w[0].0 + w[0].1 == w[1].0));
        assert_eq!(pack.alive, [292, 292 * 7 * KIB, 292 * WHOLE]);
    }

    /// The rule the card's hangs taught: bytes the card may still read are not
    /// given to another copy.
    #[test]
    fn a_place_is_used_again_only_behind_the_submissions_begun_by_then() {
        let mut pack = with_heap(true);
        let (first, width) = take(&mut pack, KIB, 0).unwrap();
        // Submission 7 may still read it.
        pack.give(first.slot, first.at, width, WHOLE, 7);
        for finished in [0, 5, 6] {
            let (other, _) = take(&mut pack, KIB, finished).unwrap();
            assert_ne!(other.at, first.at, "submission 7 is still running at {finished}");
            assert!(other.fresh);
        }
        let (again, _) = take(&mut pack, KIB, 7).unwrap();
        assert_eq!(again.at, first.at);
        assert!(!again.fresh, "its old bytes are still there: the caller zeroes what it does not write");
    }

    #[test]
    fn with_the_test_fill_a_place_is_written_over_before_it_is_used_again() {
        let mut pack = with_heap(true);
        pack.fill = true;
        let (first, width) = take(&mut pack, KIB, 0).unwrap();
        pack.give(first.slot, first.at, width, WHOLE, 7);
        assert!(pack.to_fill(6, 8).is_empty(), "submission 7 may still read it");
        assert_ne!(take(&mut pack, KIB, 7).unwrap().0.at, first.at, "it still has its old bytes");
        assert_eq!(pack.to_fill(7, 8), vec![(1, vec![(first.at, width)])]);
        assert!(pack.to_fill(7, 9).is_empty(), "once");
        assert_ne!(take(&mut pack, KIB, 7).unwrap().0.at, first.at, "submission 8 writes there");
        let (again, _) = take(&mut pack, KIB, 8).unwrap();
        assert_eq!((again.at, again.fresh), (first.at, false));
        // Off, nothing is written over.
        let mut pack = with_heap(true);
        let (first, width) = take(&mut pack, KIB, 0).unwrap();
        pack.give(first.slot, first.at, width, WHOLE, 7);
        assert!(pack.to_fill(7, 8).is_empty());
        assert_eq!(take(&mut pack, KIB, 7).unwrap().0.at, first.at);
    }

    #[test]
    fn a_buffer_the_gpu_writes_never_gets_a_used_place() {
        let mut pack = with_heap(false);
        let (first, width) = take(&mut pack, KIB, 0).unwrap();
        pack.give(first.slot, first.at, width, WHOLE, 1);
        let mut n = 0;
        while let Some((p, _)) = take(&mut pack, KIB, 100) {
            assert!(p.fresh && p.at >= width);
            n += 1;
        }
        assert_eq!(n, HEAP / width - 1);
    }

    #[test]
    fn free_places_that_touch_become_one() {
        let mut pack = with_heap(true);
        let places: Vec<_> = (0..4).map(|_| take(&mut pack, KIB, 0).unwrap()).collect();
        for i in [0, 2, 1] {
            let (p, width) = &places[i];
            pack.give(p.slot, p.at, *width, WHOLE, 1);
        }
        // 15 KiB together; the 10 this one takes, none of the three has alone.
        let (joined, width) = take(&mut pack, 6 * KIB, 1).unwrap();
        assert_eq!((joined.at, joined.fresh), (0, false));
        let (rest, _) = take(&mut pack, 512, 1).unwrap();
        assert_eq!((rest.at, rest.fresh), (width, false), "what is left over is used too");
    }

    #[test]
    fn a_heap_goes_when_it_is_empty_and_the_card_is_done() {
        for reuse in [true, false] {
            let mut pack = with_heap(reuse);
            let (p, width) = take(&mut pack, KIB, 0).unwrap();
            assert!(pack.sweep(9).is_empty() && pack.sweep(9).is_empty(), "a copy is in it");
            pack.give(p.slot, p.at, width, WHOLE, 9);
            assert!(pack.sweep(8).is_empty() && pack.sweep(8).is_empty(), "submission 9 is running");
            assert!(pack.sweep(9).is_empty(), "it is kept for one more sweep");
            assert_eq!(pack.sweep(9), vec![1]);
            assert_eq!(pack.heaps(), 0);
            assert!(take(&mut pack, KIB, 9).is_none());
            // Its slot is the next heap's.
            pack.add(2);
            let (p, _) = take(&mut pack, KIB, 9).unwrap();
            assert_eq!((p.heap, p.slot, p.at, p.fresh), (2, 0, 0, true));
        }
    }

    #[test]
    fn a_heap_taken_from_again_between_two_sweeps_stays() {
        let mut pack = with_heap(true);
        assert!(pack.sweep(0).is_empty());
        let (p, width) = take(&mut pack, KIB, 0).unwrap();
        pack.give(p.slot, p.at, width, WHOLE, 0);
        assert!(pack.sweep(0).is_empty());
        assert_eq!(pack.sweep(0), vec![1]);
    }

    /// Copies come and go beside a card that is some submissions behind: at no
    /// moment does a place overlap one alive, or one a running submission may
    /// still read.
    #[test]
    fn no_two_copies_share_bytes_while_the_card_may_read_either() {
        let mut pack: Pack<u32> = Pack::new(true);
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut random = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        // (slot, at, width, the last submission that may read it)
        let mut alive: Vec<(usize, u64, u64)> = Vec::new();
        let mut leaving: Vec<(usize, u64, u64, u64)> = Vec::new();
        let (mut heaps, mut used_again) = (0, 0);
        for started in 1..4000u64 {
            let finished = started.saturating_sub(1 + random(4));
            leaving.retain(|l| l.3 > finished);
            for _ in 0..random(4) {
                let width = width_for(random(50 * KIB)).unwrap();
                let place = pack.take(width, WHOLE, finished).unwrap_or_else(|| {
                    heaps += 1;
                    pack.add(heaps);
                    pack.take(width, WHOLE, finished).unwrap()
                });
                used_again += u32::from(!place.fresh);
                let clear = |slot: usize, at: u64, len: u64| {
                    slot != place.slot || at + len <= place.at || place.at + width <= at
                };
                assert!(place.at + width <= HEAP);
                assert!(alive.iter().all(|a| clear(a.0, a.1, a.2)));
                assert!(leaving.iter().all(|l| clear(l.0, l.1, l.2)));
                alive.push((place.slot, place.at, width));
            }
            while alive.len() > 200 || (!alive.is_empty() && random(3) == 0) {
                let (slot, at, width) = alive.swap_remove(random(alive.len() as u64) as usize);
                pack.give(slot, at, width, WHOLE, started);
                leaving.push((slot, at, width, started));
            }
        }
        assert!(used_again > 500, "{used_again}");
        assert_eq!(pack.alive[0], alive.len() as u64);
    }

    #[test]
    fn a_driver_that_asks_for_more_than_a_place_has_is_not_used() {
        assert!(fits(8, 5 * KIB, 5 * KIB).is_ok());
        assert!(fits(256, 5 * KIB, 5 * KIB).is_ok());
        assert!(fits(WHOLE, 5 * KIB, 5 * KIB).is_err(), "no tight alignment after all");
        assert!(fits(256, WHOLE, 5 * KIB).is_err());
        assert!(fits(0, 5 * KIB, 5 * KIB).is_err());
    }

    #[test]
    fn buffers_are_said_to_be_on_256_bytes_where_the_runtime_takes_that() {
        // It rounds a smaller answer up to what is said.
        assert_eq!(accepted(|floor, width| (floor.max(8), width)), Ok((256, 256)));
        // Before SDK 619.4 anything but 0 is refused: no size.
        assert_eq!(accepted(|floor, width| if floor == 0 { (8, width) } else { (WHOLE, u64::MAX) }), Ok((0, 8)));
        // The flag does nothing.
        assert!(accepted(|_, width| (WHOLE, width.next_multiple_of(WHOLE))).is_err());
        assert_eq!(desc(4608, FLOOR).Alignment, 256);
    }

    /// Seconds instead of a start of the game (`--ignored --nocapture`): whether
    /// this card's driver packs, and if so two buffers beside each other.
    #[test]
    #[ignore = "requires a hardware D3D12 adapter; says whether its driver has tight alignment"]
    fn this_driver_packs_or_says_why_not() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.unwrap();
        let device = device.unwrap();
        let floor = match supported(&device) {
            Ok((floor, alignment)) => {
                println!("packs: made for {floor} bytes, the driver asks for {alignment}");
                floor
            }
            Err(why) => {
                println!("does not pack: {why}");
                return;
            }
        };
        let heap_desc = D3D12_HEAP_DESC {
            SizeInBytes: HEAP,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        unsafe { device.CreateHeap(&heap_desc, &mut heap) }.unwrap();
        let heap = heap.unwrap();
        let width = width_for(1).unwrap();
        let at = |at: u64| {
            let mut buffer: Option<ID3D12Resource> = None;
            // SAFETY: a place in a live heap.
            unsafe {
                device.CreatePlacedResource(&heap, at, &desc(width, floor), D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)
            }
            .unwrap();
            buffer.unwrap()
        };
        let (a, b) = (at(0), at(width));
        // SAFETY: live buffers.
        let (a, b) = unsafe { (a.GetGPUVirtualAddress(), b.GetGPUVirtualAddress()) };
        assert_eq!(b - a, width);
        assert!(a.is_multiple_of(STEP) && b.is_multiple_of(STEP));
    }
}
