//! A stretch of the card's addresses that is dealt out in pieces, with memory behind those that are used ([`Field`]): the structures rays
//! are traced through, and what is kept beside them.
//!
//! A buffer takes addresses only. Memory of the card comes behind it by the block, each with a heap of its own, when a piece lies there, and
//! goes again some seconds after the last piece did. So the span can be as long as anybody ever wants, and a program that reads past a piece
//! reads nothing or something else of the same buffer, but never an address that is nobody's. Pieces are dealt out from the front, where
//! there is memory already if they fit, so what is used stays together and the blocks behind it run empty.
//!
//! On AMD's cards under Windows memory that is behind a block once stays there ([`keeps`]).
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::w;

use super::card;
use super::mapper::{Mapper, Row};
use super::promise;
use super::space::buffer_desc;
use crate::d3d::err;

const TILE: u64 = 64 << 10;
/// What has memory or has none: a heap. (Small, as pieces scatter: one keeps all of its block. A heap only the card sees takes 0.2 ms.)
const BLOCK: u64 = 2 << 20;
/// Pieces begin on multiples of this, as structures have to.
pub(super) const ALIGN: u64 = 256;
/// Frames after which no list uses what was given back any more.
pub(super) const FRAMES: u64 = 6;
/// Frames a block keeps its memory with nothing in it, if that is not too long ([`card::is_done_with`]). (Whoever drives through a town comes for it
/// again at once.)
const KEPT: u64 = 300;
/// Cards with at least this much effective dedicated memory keep empty ray-structure blocks mapped by default (`RT_STAYS_MAPPED`).
const ROOMY_CARD: u64 = 10 << 30;
/// Minimum DXGI budget headroom below which roomy non-Radeon cards reclaim empty ray-structure heaps (4K / OBS / second start).
const RECLAIM_BELOW: u64 = 384 << 20;
/// Maximum empty blocks unmapped and completed heaps released per frame when [`paced_free`] is active (ignored on `promise::is_in_doubt`).
const PACED_UNMAP: usize = 4;
const PACED_DROP: usize = 1;

/// `XIAOHU_NATIVE_FIELD_PACED_FREE=1` (off by default): caps empty ray-structure block unmaps (`<= 4`) and heap drops (`<= 1`) per frame outside `Field::books`.
fn paced_free() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_FIELD_PACED_FREE");
        if on {
            tracing::info!("PC renderer: paced ray-structure heap release active (<= {PACED_UNMAP} unmaps, <= {PACED_DROP} drop/frame; XIAOHU_NATIVE_FIELD_PACED_FREE=1)");
        }
        on
    })
}

fn paced_limits(paced: bool, in_doubt: bool) -> (usize, usize) {
    if paced && !in_doubt { (PACED_UNMAP, PACED_DROP) } else { (usize::MAX, usize::MAX) }
}

fn asked_keeps() -> Option<bool> {
    static ASKED: OnceLock<Option<bool>> = OnceLock::new();
    *ASKED.get_or_init(|| match std::env::var("XIAOHU_NATIVE_RT_STAYS_MAPPED").ok()?.trim() {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    })
}

fn keeps_always_for(asked: Option<bool>, radeon: bool, on_wine: bool) -> bool {
    asked.unwrap_or(radeon && !on_wine)
}

fn keeps_for(asked: Option<bool>, radeon: bool, on_wine: bool, effective_memory: u64) -> bool {
    asked.unwrap_or_else(|| (radeon && !on_wine) || effective_memory >= ROOMY_CARD)
}

/// Whether empty ray-structure blocks stay mapped in this frame: always on Radeon (`!on_wine`) or explicit `=1`;
/// on roomy (`>= 10 GiB`) non-Radeon cards only while memory is neither refused nor below [`RECLAIM_BELOW`].
fn stays_mapped_now(keeps: bool, keeps_always: bool, in_doubt: bool, budget_free: Option<u64>) -> bool {
    keeps && (keeps_always || (!in_doubt && budget_free.is_none_or(|free| free >= RECLAIM_BELOW)))
}

/// Whether no memory is taken from behind a field while it lives. Three of four runs on an RX 9060 XT ended with the card stopped where another
/// project took it from structures nothing used any more, and none of four where it stayed, for some 40 MB. Our classic engine leaves it there on
/// these cards, too; cards with >= 10 GiB effective memory also keep blocks mapped by default (`rp-soakfix`: 0 freezes in 10 min).
/// `XIAOHU_NATIVE_RT_STAYS_MAPPED`: `1` on every card, `0` on none.
fn keeps() -> bool {
    let effective_memory = card::get().map_or(0, |c| super::limit::of(c.memory));
    keeps_for(asked_keeps(), card::radeon().is_some(), crate::panels::on_wine(), effective_memory)
}

fn keeps_always() -> bool {
    keeps_always_for(asked_keeps(), card::radeon().is_some(), crate::panels::on_wine())
}

/// `XIAOHU_NATIVE_RAY_BLOCK_KB=512` (or 256, 1024; off by itself): smaller blocks, of which fewer stay half empty between structures that come and go. Each
/// is a heap, so there are up to eight times as many, made while a world loads, and the card may give them smaller pages of its own: rays may be slower
/// through them. Not where memory stays ([`keeps`]): what is empty there is not given back anyway.
fn block() -> u64 {
    static ASKED: OnceLock<u64> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let asked = std::env::var("XIAOHU_NATIVE_RAY_BLOCK_KB").ok();
        let bytes = block_of(asked.as_deref(), keeps());
        if bytes != BLOCK {
            tracing::info!("PC renderer: memory for ray structures comes by {} KiB and not by {} (XIAOHU_NATIVE_RAY_BLOCK_KB)", bytes >> 10, BLOCK >> 10);
        } else if asked.is_some() {
            tracing::info!("PC renderer: memory for ray structures comes by {} KiB as ever: XIAOHU_NATIVE_RAY_BLOCK_KB takes 256, 512 or 1024, and nothing where memory stays", BLOCK >> 10);
        }
        bytes
    })
}

/// The bytes of a block for what was `asked`: whole tiles, and a part of [`BLOCK`] it divides.
fn block_of(asked: Option<&str>, keeps: bool) -> u64 {
    match asked.and_then(|kib| kib.trim().parse::<u64>().ok()) {
        Some(kib @ (256 | 512 | 1024)) if !keeps => kib << 10,
        _ => BLOCK,
    }
}

/// See the module. Places are counted from its beginning.
pub(super) struct Field {
    device: ID3D12Device,
    /// [`keeps`].
    keeps: bool,
    /// [`keeps_always`]: true on Radeon (`!on_wine`) or explicit `=1`, where empty blocks must never unmap.
    keeps_always: bool,
    mapper: Arc<Mapper>,
    /// Present when the entire field lives in one placed buffer (`XIAOHU_NATIVE_RT_PLACED`) instead of a reserved tiled resource.
    placed_heap: Option<ID3D12Heap>,
    resource: ID3D12Resource,
    pub(super) va: u64,
    pub(super) span: u64,
    books: Mutex<Books>,
}

#[derive(Default)]
struct Block {
    heap: Option<ID3D12Heap>,
    /// How many pieces with memory lie in it, wholly or in part.
    pieces: u32,
}

/// What of a piece is given back.
#[derive(Clone, Copy, PartialEq)]
struct Of {
    addresses: bool,
    memory: bool,
}

#[derive(Default)]
struct Books {
    /// The bytes of a block: [`BLOCK`], or what [`block`] says. (Nought only in books that have no blocks.)
    block: u64,
    /// The frame that was begun last ([`Field::frame`]).
    now: u64,
    /// Addresses nobody has: where they begin and how many.
    free: BTreeMap<u64, u64>,
    /// Given back in which frame: where, how much, and what of it.
    leaving: VecDeque<(u64, u64, u64, Of)>,
    blocks: Box<[Block]>,
    /// Blocks whose last piece went, in which frame and when.
    empty: VecDeque<(u64, u32, Instant)>,
    /// Memory nothing leads to any more once the mapper has come so far.
    gone: VecDeque<(u64, ID3D12Heap)>,
    /// Bytes of addresses dealt out, and blocks with memory.
    taken: u64,
    backed: u64,
}

// SAFETY: D3D12 objects are free-threaded; the rest is a mutex.
unsafe impl Send for Field {}
// SAFETY: as above.
unsafe impl Sync for Field {}

impl Drop for Field {
    fn drop(&mut self) {
        self.mapper.settle();
    }
}

/// The blocks (of so many bytes each) some bytes lie in.
fn blocks_of(block: u64, at: u64, bytes: u64) -> std::ops::Range<usize> {
    (at / block) as usize..((at + bytes.max(1) - 1) / block) as usize + 1
}

impl Books {
    /// Addresses for a piece: the first place that is long enough and has memory already, else the first one. `behind`: the end
    /// of the last one that is long enough. (Not where there is memory already: that is among those that go soon.)
    fn addresses(&mut self, bytes: u64, behind: bool) -> Option<u64> {
        let within = |at: u64, len: u64| if behind { at + len - bytes } else { at };
        let fits = |(_, len): &(&u64, &u64)| **len >= bytes;
        let ready = |(at, _): &(&u64, &u64)| self.blocks.get(blocks_of(self.block, **at, bytes)).is_some_and(|b| b.iter().all(|b| b.heap.is_some()));
        // (Some thousands at the most, and few are taken in a frame.)
        let all = || self.free.iter().filter(fits);
        let found = if behind { all().next_back() } else { all().find(ready).or_else(|| all().next()) };
        let (&from, &len) = found?;
        let at = within(from, len);
        self.free.remove(&from);
        for (from, to) in [(from, at), (at + bytes, from + len)] {
            if to > from {
                self.free.insert(from, to - from);
            }
        }
        self.taken += bytes;
        Some(at)
    }

    fn join(&mut self, at: u64, bytes: u64) {
        self.taken -= bytes;
        let (mut at, mut len) = (at, bytes);
        if let Some((&before, &its)) = self.free.range(..at).next_back()
            && before + its == at
        {
            self.free.remove(&before);
            (at, len) = (before, its + len);
        }
        if let Some(its) = self.free.remove(&(at + len)) {
            len += its;
        }
        self.free.insert(at, len);
    }

    /// Blocks that were given memory for a piece that then had none: they go like those whose last piece went, unless something comes to lie there before.
    fn in_vain(&mut self, made: &[usize]) {
        self.empty.extend(made.iter().map(|&n| (self.now, n as u32, Instant::now())));
    }
}

impl Field {
    /// `span` bytes of addresses, of which the last tile is never dealt out. `structures`: rays are traced through what lies in it. Memory is
    /// put behind it through `mapper`, for which queues that run lists wait.
    pub(super) fn new(device: &ID3D12Device, mapper: &Arc<Mapper>, span: u64, structures: bool) -> Result<Field, String> {
        Field::by(device, mapper, span, structures, block())
    }

    /// [`Self::new`] with blocks of `block` bytes.
    fn by(device: &ID3D12Device, mapper: &Arc<Mapper>, span: u64, structures: bool, block: u64) -> Result<Field, String> {
        debug_assert!(block != 0 && block.is_multiple_of(TILE) && BLOCK.is_multiple_of(block));
        let desc = buffer_desc(span, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let state = if structures { D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE } else { D3D12_RESOURCE_STATE_COMMON };
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: plain creations and a query.
        unsafe {
            device.CreateReservedResource(&desc, state, None, &mut resource).map_err(err("a field's addresses"))?;
            let resource = resource.ok_or("no addresses for a field")?;
            // (For whoever looks at a capture.)
            let _ = resource.SetName(if structures { w!("structures for rays") } else { w!("beside the structures") });
            let books = Books {
                block,
                now: 0,
                free: BTreeMap::from([(0, span - TILE)]),
                leaving: VecDeque::new(),
                blocks: (0..span.div_ceil(block)).map(|_| Block::default()).collect(),
                empty: VecDeque::new(),
                gone: VecDeque::new(),
                taken: 0,
                backed: 0,
            };
            Ok(Field {
                device: device.clone(),
                keeps: keeps(),
                keeps_always: keeps_always(),
                mapper: mapper.clone(),
                placed_heap: None,
                va: resource.GetGPUVirtualAddress(),
                span,
                resource,
                books: Mutex::new(books),
            })
        }
    }

    /// Single placed buffer backed by one default heap of `span` bytes (`XIAOHU_NATIVE_RT_PLACED`),
    /// avoiding reserved resources and `UpdateTileMappings` altogether. The last tile is still kept unused.
    pub(super) fn new_placed(device: &ID3D12Device, mapper: &Arc<Mapper>, span: u64, structures: bool) -> Result<Field, String> {
        let span = span.max(2 * BLOCK).next_multiple_of(BLOCK);
        let desc = buffer_desc(span, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let state = if structures { D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE } else { D3D12_RESOURCE_STATE_COMMON };
        let hdesc = D3D12_HEAP_DESC {
            SizeInBytes: span,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED,
            ..Default::default()
        };
        let mut heap: Option<ID3D12Heap> = None;
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: plain heap + placed buffer creation and VA query.
        unsafe {
            device.CreateHeap(&hdesc, &mut heap).map_err(err("a placed field's heap"))?;
            let heap = heap.ok_or("no heap for a placed field")?;
            card::stays(device, &heap, true);
            device.CreatePlacedResource(&heap, 0, &desc, state, None, &mut resource).map_err(err("a placed field's buffer"))?;
            let resource = resource.ok_or("no buffer for a placed field")?;
            let _ = resource.SetName(if structures { w!("structures for rays (placed)") } else { w!("beside the structures (placed)") });
            let books = Books {
                block: BLOCK,
                now: 0,
                free: BTreeMap::from([(0, span - TILE)]),
                leaving: VecDeque::new(),
                blocks: Box::new([]),
                empty: VecDeque::new(),
                gone: VecDeque::new(),
                taken: 0,
                backed: 0,
            };
            Ok(Field {
                device: device.clone(),
                keeps: true,
                keeps_always: true,
                mapper: mapper.clone(),
                placed_heap: Some(heap),
                va: resource.GetGPUVirtualAddress(),
                span,
                resource,
                books: Mutex::new(books),
            })
        }
    }

    fn lock(&self) -> MutexGuard<'_, Books> {
        self.books.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn whole(bytes: u64) -> u64 {
        bytes.max(1).next_multiple_of(ALIGN)
    }

    /// A piece of the addresses, without memory. `None`: there is none that long.
    pub(super) fn take_bare(&self, bytes: u64) -> Option<u64> {
        self.lock().addresses(Self::whole(bytes), false)
    }

    /// A piece with memory behind it.
    pub(super) fn take(&self, bytes: u64) -> Result<u64, String> {
        // (The books are free while somebody else gives memory back: [`Self::frame`] needs them for that.)
        promise::again_in_words(|| self.take_now(bytes), || ())
    }

    /// The same for whoever can do without, or holds locks others need: where there is no memory just now nobody waits for it.
    pub(super) fn take_now(&self, bytes: u64) -> Result<u64, String> {
        self.with_memory(bytes, false)
    }

    /// The same at the other end of the addresses, for pieces that stay long: they lie together there.
    pub(super) fn take_behind(&self, bytes: u64) -> Result<u64, String> {
        self.with_memory(bytes, true)
    }

    fn with_memory(&self, bytes: u64, behind: bool) -> Result<u64, String> {
        let bytes = Self::whole(bytes);
        let mut b = self.lock();
        let at = b.addresses(bytes, behind).ok_or("a field has no piece that long")?;
        self.put_memory(&mut b, at, bytes).inspect_err(|_| b.join(at, bytes))?;
        Ok(at)
    }

    /// Memory stands behind these bytes until it is given back ([`Self::leave_memory`], once for each time).
    pub(super) fn back(&self, at: u64, bytes: u64) -> Result<(), String> {
        promise::again_in_words(|| self.put_memory(&mut self.lock(), at, bytes), || ())
    }

    /// Memory for a block of so many bytes.
    fn heap(&self, block: u64) -> Result<ID3D12Heap, String> {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: block,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED,
            ..Default::default()
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: a plain creation.
        unsafe { self.device.CreateHeap(&desc, &mut heap) }.map_err(err("a field's memory"))?;
        let heap = heap.ok_or("no memory for a field")?;
        card::stays(&self.device, &heap, true);
        Ok(heap)
    }

    fn put_memory(&self, b: &mut Books, at: u64, bytes: u64) -> Result<(), String> {
        if self.placed_heap.is_some() {
            return if at.saturating_add(bytes) <= self.span { Ok(()) } else { Err("past the end of a field".into()) };
        }
        let block = b.block;
        self.put_memory_of(b, at, bytes, || self.heap(block))
    }

    /// [`Self::put_memory`], with memory from `heap`.
    fn put_memory_of(&self, b: &mut Books, at: u64, bytes: u64, mut heap: impl FnMut() -> Result<ID3D12Heap, String>) -> Result<(), String> {
        let (block, blocks) = (b.block, blocks_of(b.block, at, bytes));
        if blocks.end > b.blocks.len() {
            return Err("past the end of a field".into());
        }
        let mut made = Vec::new();
        for n in blocks.clone() {
            if b.blocks[n].heap.is_some() {
                continue;
            }
            // (No piece lies in those before, so no piece that leaves would ever give them back.)
            let heap = heap().inspect_err(|_| b.in_vain(&made))?;
            self.map(block, n, Some(&heap));
            b.blocks[n].heap = Some(heap);
            b.backed += 1;
            made.push(n);
        }
        blocks.for_each(|n| b.blocks[n].pieces += 1);
        Ok(())
    }

    /// Puts a heap behind the `n`th block of so many bytes, or nothing: then it reads as noughts, and what is written there is lost.
    fn map(&self, block: u64, n: usize, heap: Option<&ID3D12Heap>) {
        let tiles = (block / TILE) as u32;
        self.mapper.map(&self.resource, heap, &[Row { to: n as u32 * tiles, from: 0, tiles }]);
    }

    /// Nobody asks for a piece any more; it is dealt out again when no list of this frame's (`now`) can use it.
    pub(super) fn leave(&self, at: u64, bytes: u64, now: u64) {
        self.lock().leaving.push_back((now, at, Self::whole(bytes), Of { addresses: true, memory: true }));
    }

    /// The same of a piece without memory ([`Self::take_bare`]).
    pub(super) fn leave_bare(&self, at: u64, bytes: u64, now: u64) {
        self.lock().leaving.push_back((now, at, Self::whole(bytes), Of { addresses: true, memory: false }));
    }

    /// The same of the memory alone ([`Self::back`]).
    pub(super) fn leave_memory(&self, at: u64, bytes: u64, now: u64) {
        self.lock().leaving.push_back((now, at, bytes, Of { addresses: false, memory: true }));
    }

    pub(super) fn frame(&self, now: u64) {
        let in_doubt = promise::is_in_doubt();
        let stays = stays_mapped_now(self.keeps, self.keeps_always, in_doubt, card::budget_free());
        let emergency = self.keeps && !stays;
        let (unmap_limit, drop_limit) = paced_limits(paced_free() || emergency, in_doubt);
        let mut dropped = Vec::new();
        {
            let mut b = self.lock();
            b.now = now;
            let block = b.block;
            while b.leaving.front().is_some_and(|(since, ..)| since + FRAMES <= now) {
                let (_, at, bytes, of) = b.leaving.pop_front().expect("just seen");
                if of.memory && self.placed_heap.is_none() {
                    for n in blocks_of(block, at, bytes) {
                        b.blocks[n].pieces -= 1;
                        if b.blocks[n].pieces == 0 {
                            b.empty.push_back((now, n as u32, Instant::now()));
                        }
                    }
                }
                if of.addresses {
                    b.join(at, bytes);
                }
            }
            if self.placed_heap.is_some() {
                return;
            }
            if stays {
                b.empty.clear();
            }
            let mut freed = Vec::new();
            if emergency {
                let count = b.blocks.len();
                for n in 0..count {
                    if freed.len() >= unmap_limit {
                        break;
                    }
                    if b.blocks[n].pieces == 0
                        && let Some(heap) = b.blocks[n].heap.take()
                    {
                        self.map(block, n, None);
                        b.backed -= 1;
                        freed.push(heap);
                    }
                }
                b.empty.clear();
            } else {
                while freed.len() < unmap_limit && b.empty.front().is_some_and(|&(since, _, at)| since + KEPT <= now || card::is_done_with(at)) {
                    let (since, n, _) = b.empty.pop_front().expect("just seen");
                    // (Used again since: if it ran empty again, that is written down behind this one.)
                    let again = b.empty.iter().any(|&(later, m, _)| m == n && later > since);
                    if b.blocks[n as usize].pieces == 0
                        && !again
                        && let Some(heap) = b.blocks[n as usize].heap.take()
                    {
                        self.map(block, n as usize, None);
                        b.backed -= 1;
                        freed.push(heap);
                    }
                }
            }
            if !freed.is_empty() {
                let sent = self.mapper.sent();
                b.gone.extend(freed.into_iter().map(|h| (sent, h)));
            }
            let done = self.mapper.done();
            while dropped.len() < drop_limit && b.gone.front().is_some_and(|(sent, _)| *sent <= done) {
                if let Some((_, heap)) = b.gone.pop_front() {
                    dropped.push(heap);
                }
            }
        }
        drop(dropped);
    }

    /// For the report of a lost card: the first tile of the block whose heap Windows means by `object`.
    pub(super) fn heap_there(&self, object: usize) -> Option<u32> {
        if self.placed_heap.as_ref().is_some_and(|heap| super::careful::is_same(heap, object)) {
            return Some(0);
        }
        // (Nobody waits for a lock when everything has stopped.)
        let books = self.books.try_lock().ok()?;
        let n = books.blocks.iter().position(|b| b.heap.as_ref().is_some_and(|heap| super::careful::is_same(heap, object)))?;
        Some(n as u32 * (books.block / TILE) as u32)
    }

    /// Bytes dealt out, and bytes of memory.
    pub(super) fn bytes(&self) -> (u64, u64) {
        let b = self.lock();
        (b.taken, if self.placed_heap.is_some() { self.span } else { b.backed * b.block })
    }

    /// The buffer itself, for copies.
    pub(super) fn resource(&self) -> &ID3D12Resource {
        &self.resource
    }

    /// Where the last piece that anybody has ends.
    pub(super) fn end(&self) -> u64 {
        self.lock().free.last_key_value().map_or(0, |(&at, _)| at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    #[test]
    fn blocks_are_smaller_only_where_that_is_asked_for_and_memory_goes_back() {
        let asked = [None, Some("512"), Some(" 256 "), Some("1024"), Some("300"), Some("0"), Some("2048"), Some("64"), Some("much")];
        assert_eq!(asked.map(|asked| block_of(asked, false) >> 10), [2048, 512, 256, 1024, 2048, 2048, 2048, 2048, 2048]);
        assert_eq!([Some("256"), Some("512"), Some("1024")].map(|asked| block_of(asked, true)), [BLOCK; 3], "where memory stays nothing is won");
        // Every size there is is whole tiles and divides the block of ever: a heap can lie behind it, and a field of whole blocks stays one.
        assert!([256u64, 512, 1024].iter().all(|kib| (kib << 10).is_multiple_of(TILE) && BLOCK.is_multiple_of(kib << 10)));
        let small = 512 << 10;
        assert_eq!([blocks_of(BLOCK, small - 256, 512), blocks_of(small, small - 256, 512), blocks_of(small, 0, 0), blocks_of(small, small, small)], [0..1, 0..2, 0..1, 1..2]);
        let Some(gpu) = Gpu::get() else { return };
        let f = Field::by(&gpu.device, &Mapper::new(&gpu.device).unwrap(), 64 << 20, false, small).expect("a field");
        // One piece over five blocks and one behind it. The first goes, and all of its blocks but the one they share.
        let (a, b) = (f.take(4 * small + 256).unwrap(), f.take(4096).unwrap());
        assert_eq!((a, b, f.bytes().1), (0, 4 * small + 256, 5 * small));
        gpu.write_buffer(f.resource(), b, &[7; 16]);
        f.leave(a, 4 * small + 256, 10);
        f.frame(10 + FRAMES);
        f.frame(10 + FRAMES + KEPT);
        assert_eq!(f.bytes(), (4096, if f.keeps { 5 * small } else { small }));
        assert_eq!(gpu.read_buffer(f.resource(), b, 16), [7; 16]);
        // What comes next lies in front again, with memory of its own behind it.
        let c = f.take(small + 8).unwrap();
        gpu.write_buffer(f.resource(), c + small, &[9; 8]);
        assert_eq!((c, gpu.read_buffer(f.resource(), c + small, 8)), (0, vec![9; 8]));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn pieces_have_memory_and_are_dealt_out_again_later() {
        let Some(gpu) = Gpu::get() else { return };
        let f = Field::new(&gpu.device, &Mapper::new(&gpu.device).unwrap(), 64 << 20, false).expect("a field");
        let a = f.take(100).unwrap();
        let b = f.take(TILE).unwrap();
        let c = f.take(BLOCK + 5).unwrap();
        assert_eq!((a, b, c), (0, 256, 256 + TILE), "one behind the other");
        assert_eq!(f.bytes(), (256 + TILE + BLOCK + 256, 2 * BLOCK));
        assert_eq!(f.end(), 256 + TILE + BLOCK + 256);
        // (So big a piece begins in the first block and ends in the second.)
        gpu.write_buffer(f.resource(), c + BLOCK - 8, &[1, 2, 3, 4, 5, 6, 7, 8]);
        gpu.write_buffer(f.resource(), b, &[9; 4]);
        assert_eq!(gpu.read_buffer(f.resource(), c + BLOCK - 8, 8), [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(gpu.read_buffer(f.resource(), b, 4), [9; 4]);
        // What is given back stays as it is for the lists of some frames, and joins its neighbours then.
        f.leave(b, TILE, 10);
        f.leave(a, 100, 10);
        f.frame(9 + FRAMES);
        assert_eq!(f.take(8).unwrap(), 512 + TILE + BLOCK);
        f.frame(10 + FRAMES);
        assert_eq!(f.take(256 + TILE).unwrap(), 0);
        // The last tile is nobody's, and what does not fit is refused.
        assert!(f.take(64 << 20).is_err());
        let rest = f.take_bare((31 << 20) - 3 * TILE).expect("addresses alone");
        assert_eq!(f.bytes().1, 2 * BLOCK, "no memory for them yet");
        f.back(rest + (20 << 20), 4096).unwrap();
        gpu.write_buffer(f.resource(), rest + (20 << 20), &[7; 16]);
        assert_eq!(gpu.read_buffer(f.resource(), rest + (20 << 20), 16), [7; 16]);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn on_amds_cards_memory_stays_and_is_used_again() {
        let Some(gpu) = Gpu::get() else { return };
        let was = card::TEST_RADEON.replace(Some(card::Radeon::Later));
        let f = Field::new(&gpu.device, &Mapper::new(&gpu.device).unwrap(), 64 << 20, true);
        card::TEST_RADEON.set(was);
        let f = f.expect("a field");
        let a = f.take(3 * BLOCK).unwrap();
        f.leave(a, 3 * BLOCK, 10);
        for now in [10 + FRAMES, 10 + FRAMES + KEPT, 10_000] {
            f.frame(now);
        }
        assert_eq!(f.bytes(), (0, 3 * BLOCK));
        assert!(f.lock().empty.is_empty());
        assert_eq!((f.take(2 * BLOCK).unwrap(), f.bytes().1), (a, 3 * BLOCK));
    }

    #[test]
    fn memory_goes_some_time_after_the_last_piece() {
        let Some(gpu) = Gpu::get() else { return };
        let f = Field::new(&gpu.device, &Mapper::new(&gpu.device).unwrap(), 64 << 20, false).expect("a field");
        let [low, high, last] = [BLOCK - 256, BLOCK, BLOCK / 2].map(|bytes| f.take(bytes).unwrap());
        assert_eq!((low, high, last, f.bytes().1), (0, BLOCK - 256, 2 * BLOCK - 256, 3 * BLOCK));
        gpu.write_buffer(f.resource(), high + 1024, &[5; 8]);
        f.leave(high, BLOCK, 100);
        f.frame(100 + FRAMES);
        // A smaller one fits in its place, where there is memory, so the first two blocks stay in use and the third does by the last piece.
        let small = f.take(4096).unwrap();
        assert_eq!(small, high);
        f.leave(last, BLOCK / 2, 101);
        f.frame(101 + FRAMES);
        f.frame(100 + FRAMES + KEPT);
        assert_eq!(f.bytes().1, 3 * BLOCK, "a moment too early");
        f.frame(101 + FRAMES + KEPT);
        assert_eq!(f.bytes(), (BLOCK - 256 + 4096, 2 * BLOCK));
        assert_eq!(gpu.read_buffer(f.resource(), 2 * BLOCK + 64, 4), [0; 4], "nothing is behind it");
        f.frame(102 + FRAMES + KEPT);
        assert!(f.lock().gone.is_empty(), "the heap is gone when the queue has come by");
        // What lies there next has memory again. A block that was used in between is not taken for empty since the first time.
        let again = f.take(2 * BLOCK).unwrap();
        gpu.write_buffer(f.resource(), again + BLOCK, &[6; 8]);
        assert_eq!(gpu.read_buffer(f.resource(), again + BLOCK, 8), [6; 8]);
        f.leave(again, 2 * BLOCK, 1000);
        f.frame(1000 + FRAMES);
        let third = f.take(2 * BLOCK).unwrap();
        assert_eq!(third, again);
        f.leave(third, 2 * BLOCK, 1200);
        f.frame(1200 + FRAMES);
        f.frame(1000 + FRAMES + KEPT);
        assert!(f.bytes().1 > 2 * BLOCK);
        f.frame(1200 + FRAMES + KEPT);
        assert_eq!(f.bytes(), (BLOCK - 256 + 4096, 2 * BLOCK));
        // Addresses alone, with memory for a part of them.
        let bare = f.take_bare(20 << 20).unwrap();
        f.back(bare + BLOCK, 100).unwrap();
        f.back(bare + BLOCK + 512, 100).unwrap();
        let with = f.bytes().1;
        f.leave_memory(bare + BLOCK, 100, 2000);
        f.frame(2000 + FRAMES);
        f.frame(2000 + FRAMES + KEPT);
        assert_eq!(f.bytes().1, with, "the other one is still there");
        f.leave_memory(bare + BLOCK + 512, 100, 2500);
        f.leave_bare(bare, 20 << 20, 2500);
        f.frame(2500 + FRAMES);
        f.frame(2500 + FRAMES + KEPT);
        assert_eq!(f.bytes(), (BLOCK - 256 + 4096, 2 * BLOCK));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn blocks_a_piece_got_in_vain_are_written_down_as_empty() {
        let mut b = Books { now: 7, ..Default::default() };
        b.empty.push_back((5, 9, Instant::now()));
        b.in_vain(&[]);
        assert_eq!(b.empty.len(), 1);
        // Behind those that ran empty before, by the frame there is now.
        b.in_vain(&[3, 4]);
        assert_eq!(b.empty.iter().map(|&(since, n, _)| (since, n)).collect::<Vec<_>>(), [(5, 9), (7, 3), (7, 4)]);
    }

    #[test]
    fn memory_that_does_not_suffice_for_a_piece_goes_again() {
        let Some(gpu) = Gpu::get() else { return };
        let mut f = Field::new(&gpu.device, &Mapper::new(&gpu.device).unwrap(), 64 << 20, false).expect("a field");
        // (On AMD's cards all of it stays.)
        f.keeps = false;
        f.frame(100);
        // The third of four blocks gets none.
        let short = |f: &Field| {
            let mut left = 2;
            f.put_memory_of(&mut f.lock(), 0, 4 * BLOCK, || {
                left -= 1;
                if left < 0 { Err("0x8007000E".into()) } else { f.heap(BLOCK) }
            })
        };
        assert!(short(&f).is_err());
        assert_eq!((f.bytes().1, f.lock().empty.len()), (2 * BLOCK, 2));
        // One of them is used before they go: that one stays.
        let a = f.take(100).unwrap();
        assert_eq!((a, f.bytes().1), (0, 2 * BLOCK));
        f.frame(100 + KEPT);
        assert_eq!(f.bytes().1, BLOCK);
        f.frame(101 + KEPT);
        assert!(f.lock().empty.is_empty());
        // And it goes in its turn.
        f.leave(a, 100, 500);
        f.frame(500 + FRAMES);
        f.frame(500 + FRAMES + KEPT);
        assert_eq!(f.bytes(), (0, 0));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn pieces_that_stay_lie_together_at_the_other_end() {
        let Some(gpu) = Gpu::get() else { return };
        let f = Field::new(&gpu.device, &Mapper::new(&gpu.device).unwrap(), 64 << 20, false).expect("a field");
        let end = (64 << 20) - TILE;
        let front = f.take(4096).unwrap();
        let [a, b, c] = [300, 4096, BLOCK].map(|bytes| f.take_behind(bytes).unwrap());
        assert_eq!((front, a, b, c), (0, end - 512, end - 512 - 4096, end - 512 - 4096 - BLOCK));
        assert_eq!(f.bytes(), (4096 + 512 + 4096 + BLOCK, 3 * BLOCK));
        gpu.write_buffer(f.resource(), b, &[7; 8]);
        assert_eq!(gpu.read_buffer(f.resource(), b, 8), [7; 8]);
        // What is free between them is used first, and by its end.
        f.leave(b, 4096, 1);
        f.frame(1 + FRAMES);
        assert_eq!((f.take_behind(1024).unwrap(), f.take(8192).unwrap()), (b + 3072, 4096));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn placed_field_works_without_reserved_tiles_on_warp_gbv() {
        let Some(gpu) = Gpu::warp_gbv() else { return };
        let f = Field::new_placed(&gpu.device, &Mapper::new(&gpu.device).unwrap(), 4 * BLOCK, false).expect("placed field");
        assert_eq!(f.span, 4 * BLOCK);
        assert_eq!(f.bytes(), (0, 4 * BLOCK));
        let a = f.take(4096).unwrap();
        let b = f.take(BLOCK + 256).unwrap();
        gpu.write_buffer(f.resource(), b + BLOCK - 8, &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(gpu.read_buffer(f.resource(), b + BLOCK - 8, 8), [1, 2, 3, 4, 5, 6, 7, 8]);
        f.leave(a, 4096, 10);
        f.frame(9 + FRAMES);
        assert_ne!(f.take(4096).unwrap(), a);
        f.frame(10 + FRAMES);
        assert_eq!(f.take(4096).unwrap(), a);
        let said = gpu.complaints();
        assert!(said.is_empty(), "WARP debug/GBV complaints: {}", said.join(" | "));
    }

    #[test]
    fn keeps_defaults_on_for_roomy_cards_and_paced_free_stays_opt_in() {
        if std::env::var_os("XIAOHU_NATIVE_FIELD_PACED_FREE").is_none() {
            assert!(!paced_free());
        }
        assert_eq!(paced_limits(true, false), (PACED_UNMAP, PACED_DROP));
        assert_eq!(paced_limits(true, true), (usize::MAX, usize::MAX));
        assert_eq!(paced_limits(false, false), (usize::MAX, usize::MAX));
        assert!(keeps_for(None, false, false, 12 << 30));
        assert!(keeps_for(None, false, false, 10 << 30));
        assert!(!keeps_for(None, false, false, 8 << 30));
        assert!(keeps_for(None, true, false, 8 << 30));
        assert!(!keeps_for(None, true, true, 8 << 30));
        assert!(!keeps_for(Some(false), false, false, 16 << 30));
        assert!(keeps_for(Some(true), false, false, 8 << 30));
        // Roomy non-Radeon cards stay mapped while headroom is healthy, but reclaim empty blocks on low budget or OOM retry.
        assert!(!keeps_always_for(None, false, false));
        assert!(keeps_always_for(None, true, false));
        assert!(keeps_always_for(Some(true), false, false));
        assert!(stays_mapped_now(true, false, false, None));
        assert!(stays_mapped_now(true, false, false, Some(1015 << 20)));
        assert!(stays_mapped_now(true, false, false, Some(RECLAIM_BELOW)));
        assert!(!stays_mapped_now(true, false, false, Some(RECLAIM_BELOW - 1)));
        assert!(!stays_mapped_now(true, false, true, Some(1015 << 20)));
        // Radeon (!on_wine) and explicit =1 stay mapped even under OOM retry.
        assert!(stays_mapped_now(true, true, true, Some(0)));
        assert!(!stays_mapped_now(false, false, false, Some(4096 << 20)));
    }
}
