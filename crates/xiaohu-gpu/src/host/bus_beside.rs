//! `XIAOHU_BUS_BESIDE=1`: big textures cross the bus on a copy queue while the
//! graphics queue draws.
//!
//! A copy between a texture on the card and a buffer in the PC's memory runs at
//! the speed of the bus, and on the graphics queue nothing else runs beside it:
//! the planes of a playing video (3.3 MB) stood there for 125 to 200 us a frame,
//! the water's height maps on their way to the title's CPU for 140 us.
//!
//! Each such copy is cut in two at a buffer on the card ([`CARD`] bytes, shared
//! by all of them, [`Ring`]). The half on the card stays on the graphics queue,
//! at the place and between the barriers the whole copy had: some 10 us. The
//! half over the bus goes to a copy queue, from buffer to buffer. No texture and
//! no layout is ever seen by a copy queue, so no reader or writer of a texture
//! gets another order than before.
//!
//! - [`UP`]: the bytes of textures (`Host::object_send`, `Host::texture_drain`,
//!   `Host::mips_send`) go to the card on the layer's copy queue, ahead of the
//!   submission they belong to; the graphics queue goes behind them, as every
//!   submission does for its buffers (`Host::behind_copies`).
//! - [`DOWN`]: the textures the title's CPU reads (`crate::copyback::buffers`)
//!   go to their read-back buffers on a copy queue of their own, behind the
//!   submission that wrote them. That submission has landed only when they are
//!   there ([`ran`]), so the title is told of it no earlier than its bytes.
//!
//! With the ring full, or for small copies, the whole copy runs where it ran.
//! NVIDIA cards under Windows only: nowhere else measured. Live by `bus_beside=`
//! in `XIAOHU_AT` (`0` to `3`, the sum of the parts), `bus_up=` and `bus_down=`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, Once, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

use super::{CopyClass, CopyUp, Host, fail, finished, keep_copy, name, submit_command_list};

pub(crate) const UP: u8 = 1;
pub(crate) const DOWN: u8 = 2;
const BOTH: u8 = UP | DOWN;
/// [`NOW`] before the switch was read.
const UNREAD: u8 = 0x80;

/// The buffer on the card. The cap of the kept textures (`crate::mips`) is
/// lower by as much, so the layer takes no more of the card's memory.
pub(crate) const CARD: u64 = 24 << 20;
/// Smaller copies take their few microseconds where they are: two queue calls
/// and a fence cost as much.
const EACH_LEAST: u64 = 64 << 10;
const ALL_LEAST: u64 = 256 << 10;
/// D3D12's alignment of a texture's bytes in a buffer.
const PLACEMENT: u64 = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as u64;

static NOW: AtomicU8 = AtomicU8::new(UNREAD);

fn asked_at_start() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_BUS_BESIDE", "VICTORY_BUS_BESIDE").unwrap_or(false)
    })
}

fn fits() -> bool {
    super::host_vendor() == crate::hwrt_policy::NVIDIA_VENDOR_ID && !super::on_wine()
}

fn now() -> u8 {
    match NOW.load(Relaxed) {
        UNREAD => {
            let start = if asked_at_start() && fits() { BOTH } else { 0 };
            // A word that came in between stands.
            NOW.compare_exchange(UNREAD, start, Relaxed, Relaxed).map_or_else(|word| word, |_| start)
        }
        now => now,
    }
}

/// What the kept textures leave free for [`CARD`].
pub(crate) fn card_at_start() -> u64 {
    if asked_at_start() && fits() { CARD } else { 0 }
}

/// `now` with what `what=value` of `XIAOHU_AT` asks; `None`: not a value of it.
fn asked(now: u8, what: &str, value: &str) -> Option<u8> {
    let part = match what {
        "bus_beside" => return value.parse().ok().filter(|v| *v <= BOTH),
        "bus_up" => UP,
        "bus_down" => DOWN,
        _ => return None,
    };
    match value {
        "1" => Some(now | part),
        "0" => Some(now & !part),
        _ => None,
    }
}

pub(crate) fn ask(what: &str, value: &str) -> bool {
    let Some(next) = asked(now(), what, value).filter(|_| fits()) else {
        return false;
    };
    NOW.store(next, Relaxed);
    true
}

/// Pieces of the buffer on the card, handed out in a circle: each is free again
/// once the submission it was taken for has finished.
struct Ring {
    size: u64,
    /// Where the next piece begins.
    next: u64,
    /// (submission, begin, end), oldest first.
    used: VecDeque<(u64, u64, u64)>,
}

impl Ring {
    fn take(&mut self, number: u64, len: u64, finished: u64) -> Option<u64> {
        while self.used.front().is_some_and(|u| u.0 <= finished) {
            self.used.pop_front();
        }
        if len == 0 || len > self.size {
            return None;
        }
        let len = len.next_multiple_of(PLACEMENT);
        let at = match self.used.front() {
            None => 0,
            // The free part is one piece, up to the oldest.
            Some(&(_, oldest, _)) if self.next <= oldest => {
                if len > oldest - self.next {
                    return None;
                }
                self.next
            }
            // It is the end of the buffer and its beginning.
            Some(_) if len <= self.size - self.next => self.next,
            Some(&(_, oldest, _)) if len <= oldest => 0,
            Some(_) => return None,
        };
        if at + len > self.size {
            return None;
        }
        self.next = at + len;
        self.used.push_back((number, at, at + len));
        Some(at)
    }
}

/// The copies down that may still run: (value of the graphics queue's fence
/// behind the submission they belong to, value of theirs), oldest first.
#[derive(Default)]
struct Open(VecDeque<(u64, u64)>);

impl Open {
    fn done(&mut self, reached: u64) {
        while self.0.front().is_some_and(|o| o.1 <= reached) {
            self.0.pop_front();
        }
    }

    /// How far the graphics queue has got, counting a submission only when its
    /// copies down have run too.
    fn held(&self, graphics: u64) -> u64 {
        self.0.front().map_or(graphics, |o| graphics.min(o.0 - 1))
    }

    /// The value to wait for before the submission at `target` has landed.
    fn before(&self, target: u64) -> Option<u64> {
        self.0.iter().rev().find(|o| o.0 <= target).map(|o| o.1)
    }
}

pub(crate) struct Made {
    /// The copy queue of [`DOWN`]: it waits for the graphics queue, which the
    /// other one must never do (its uploads would come late).
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    sent: AtomicU64,
    open: Mutex<Open>,
    card: ID3D12Resource,
    ring: Mutex<Ring>,
}

impl Made {
    fn open(&self) -> MutexGuard<'_, Open> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if !open.0.is_empty() {
            // SAFETY: a plain query. (A removed device answers the highest value.)
            open.done(unsafe { self.fence.GetCompletedValue() });
        }
        open
    }

    fn take(&self, number: u64, len: u64) -> Option<u64> {
        let at = self.ring.lock().unwrap_or_else(|e| e.into_inner()).take(number, len, finished());
        if at.is_none() {
            count(FULL, 0);
        }
        at
    }

    pub(crate) fn card(&self) -> &ID3D12Resource {
        &self.card
    }

    /// Room on the card for copies down of `lens` bytes each (`None`: not one of
    /// those), for submission `number`; `None` where the whole copy is better.
    pub(crate) fn places(&self, number: u64, lens: &[Option<u64>]) -> Vec<Option<u64>> {
        if !worth(lens.iter().copied().flatten()) {
            return vec![None; lens.len()];
        }
        lens.iter().map(|len| self.take(number, (*len)?)).collect()
    }
}

fn worth(lens: impl Iterator<Item = u64>) -> bool {
    lens.filter(|len| big(*len)).sum::<u64>() >= ALL_LEAST
}

/// Whether a copy of `len` bytes is one to cut in two.
pub(crate) fn big(len: u64) -> bool {
    len >= EACH_LEAST
}

static MADE: OnceLock<Option<Made>> = OnceLock::new();

/// What `part` needs, if it is on. It is made on a thread of its own at the
/// first ask, so that no frame waits; until then the copies run whole.
fn part(part: u8, host: &Host) -> Option<&'static Made> {
    if now() & part == 0 {
        return None;
    }
    if let Some(made) = MADE.get() {
        return made.as_ref();
    }
    static ASKED: Once = Once::new();
    ASKED.call_once(|| {
        let device = host.device.clone();
        let _ = std::thread::Builder::new().name("xiaohu-bus".into()).spawn(move || {
            let made = make(&device);
            match &made {
                Ok(_) => tracing::info!(card_mb = CARD >> 20, "textures over the bus beside the draws (XIAOHU_BUS_BESIDE)"),
                Err(e) => tracing::warn!(
                    error = %e,
                    "textures over the bus beside the draws: off, its queue or buffer could not be made (XIAOHU_BUS_BESIDE)"
                ),
            }
            let _ = MADE.set(made.ok());
        });
    });
    None
}

pub(crate) fn down(host: &Host) -> Option<&'static Made> {
    part(DOWN, host)
}

fn make(device: &ID3D12Device) -> windows::core::Result<Made> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: CARD,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut card: Option<ID3D12Resource> = None;
    // SAFETY: plain creations.
    let (queue, fence) = unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut card)?;
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COPY,
            ..Default::default()
        })?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        (queue, fence)
    };
    let card = card.ok_or_else(windows::core::Error::empty)?;
    crate::hostmem::committed(crate::hostmem::Pool::Copies, &heap, &card);
    name(&card, || "textures on their way over the bus".into());
    Ok(Made {
        queue,
        fence,
        sent: AtomicU64::new(0),
        open: Mutex::default(),
        card,
        ring: Mutex::new(Ring { size: CARD, next: 0, used: VecDeque::new() }),
    })
}

/// The value `graphics` of the graphics queue's fence, or the one before the
/// first submission whose copies down are still under way.
pub(super) fn ran(graphics: u64) -> u64 {
    match MADE.get() {
        Some(Some(made)) => made.open().held(graphics),
        _ => graphics,
    }
}

/// The graphics queue has reached `target`: the fence and value the copies down
/// of the submissions up to there still wait for, if they do.
pub(super) fn landing_waits(target: u64) -> Option<(&'static ID3D12Fence, u64)> {
    let made = MADE.get()?.as_ref()?;
    let value = made.open().before(target)?;
    Some((&made.fence, value))
}

/// Whether a copy down may still be writing a read-back buffer.
pub(crate) fn still_open() -> bool {
    matches!(MADE.get(), Some(Some(made)) if !made.open().0.is_empty())
}

/// Copies down of one submission: (read-back buffer, where on the card, bytes).
pub(crate) struct Down(pub(crate) Vec<(ID3D12Resource, u64, u64)>);

fn rows(footprint: &D3D12_SUBRESOURCE_FOOTPRINT) -> u64 {
    let DXGI_FORMAT(format) = footprint.Format;
    // The block formats: BC1 to BC5, BC6H and BC7.
    let blocks = matches!(format, 70..=84 | 94..=99);
    u64::from(if blocks { footprint.Height.div_ceil(4) } else { footprint.Height })
}

/// Where the bytes of `footprints` lie in their buffer: (from, end), the last
/// row at its whole pitch.
pub(super) fn span<'a>(footprints: impl Iterator<Item = &'a D3D12_PLACED_SUBRESOURCE_FOOTPRINT>) -> Option<(u64, u64)> {
    footprints
        .map(|f| {
            let bytes = u64::from(f.Footprint.RowPitch) * rows(&f.Footprint) * u64::from(f.Footprint.Depth);
            (f.Offset, f.Offset + bytes)
        })
        .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
}

/// An upload's bytes: the buffer they lie in, from, end.
pub(super) type Bytes = Option<(ID3D12Resource, u64, u64)>;

impl Host {
    /// Ahead of submission `number`'s textures: those of `uploads` worth it are
    /// sent to the card on the copy queue, and the graphics queue goes behind
    /// them. The buffer they are in then, and per upload how far its bytes moved
    /// (from, to); the others (`None`) stay where they are. The caller keeps the
    /// buffers they come from until the submission has finished. Called under
    /// the submission lock, before the list that reads them goes to the graphics
    /// queue.
    pub(super) fn bus_up(
        &self,
        number: u64,
        uploads: impl FnOnce() -> Vec<Bytes>,
    ) -> Option<(ID3D12Resource, Vec<Option<(u64, u64)>>)> {
        let made = part(UP, self)?;
        if crate::texevents::arena_on_card() {
            return None;
        }
        let uploads = uploads();
        if !worth(uploads.iter().flatten().map(|(_, from, end)| end - from)) {
            return None;
        }
        let mut copies = Vec::new();
        let places: Vec<Option<(u64, u64)>> = uploads
            .iter()
            .map(|upload| {
                let (buffer, from, end) = upload.as_ref().filter(|(_, from, end)| big(end - from))?;
                // SAFETY: a live buffer. (It may end with the last row's texels,
                // short of its pitch.)
                let len = unsafe { buffer.GetDesc() }.Width.min(*end).checked_sub(*from)?;
                let at = made.take(number, end - from)?;
                copies.push(CopyUp {
                    class: CopyClass::Object,
                    to: made.card.clone(),
                    from: buffer.clone(),
                    offset: *from,
                    at,
                    len,
                });
                Some((*from, at))
            })
            .collect();
        if copies.is_empty() {
            return None;
        }
        count(SENT_UP, copies.iter().map(|c| c.len).sum());
        self.copy_send(number, &copies);
        self.behind_copies(crate::queues::GRAPHICS);
        Some((made.card.clone(), places))
    }

    /// The copies down of submission `number`, which the graphics queue has run
    /// at `fence`. Called under the submission lock, before the submission is in
    /// the line of those that land.
    pub(super) fn bus_down(&self, number: u64, fence: u64, down: &Down) {
        let Some(Some(made)) = MADE.get() else { return };
        let Some((lease, list)) = self.copy_list() else {
            fail(format_args!("no list for the copies to the PC's memory"));
        };
        let value = made.sent.load(Relaxed) + 1;
        // SAFETY: a list open on this thread's allocator; the read-back buffers
        // live until the submission has landed, which `open` holds back until
        // these have run; the fence's value is signalled behind lists already
        // on the graphics queue, which never waits for a later one of ours.
        let sent = unsafe {
            crate::submitzones::host(|| -> windows::core::Result<()> {
                for (to, at, len) in &down.0 {
                    list.CopyBufferRegion(to, 0, &made.card, *at, *len);
                }
                list.Close()?;
                let list = submit_command_list(&list)?;
                made.queue.Wait(&self.fences[crate::queues::GRAPHICS], fence)?;
                made.queue.ExecuteCommandLists(&[Some(list)]);
                made.open.lock().unwrap_or_else(|e| e.into_inner()).0.push_back((fence, value));
                made.queue.Signal(&made.fence, value)
            })
        };
        if let Err(e) = sent {
            fail(format_args!("the copies to the PC's memory could not be sent ({e})"));
        }
        made.sent.store(value, Ordering::Release);
        keep_copy(number, (lease, list));
        count(SENT_DOWN, down.0.iter().map(|d| d.2).sum());
    }

    /// Host queue `queue` goes behind every copy down sent so far: it is about
    /// to write a buffer one of them may still be writing.
    pub(super) fn bus_after_down(&self, queue: usize) {
        let Some(Some(made)) = MADE.get() else { return };
        let value = made.sent.load(Ordering::Acquire);
        // SAFETY: our queue and fence, at a value whose signal is on its queue.
        if let Err(e) = self.with_queue(queue, |q| unsafe { q.Wait(&made.fence, value) }) {
            fail(format_args!("a host queue could not be told to wait for the copies to the PC's memory ({e})"));
        }
        if queue == crate::queues::COMPUTE {
            self.covers.lock().unwrap_or_else(|e| e.into_inner()).worked();
        }
    }
}

const SENT_UP: usize = 0;
const SENT_DOWN: usize = 1;
/// No room on the card: the copy ran whole.
const FULL: usize = 2;
static COUNTS: [[AtomicU64; 2]; 3] = [const { [const { AtomicU64::new(0) }; 2] }; 3];

fn count(what: usize, bytes: u64) {
    COUNTS[what][1].fetch_add(bytes, Relaxed);
    let n = COUNTS[what][0].fetch_add(1, Relaxed) + 1;
    if n.is_power_of_two() {
        let [up, down, full] = [SENT_UP, SENT_DOWN, FULL].map(|i| COUNTS[i][0].load(Relaxed));
        let [up_mb, down_mb] = [SENT_UP, SENT_DOWN].map(|i| COUNTS[i][1].load(Relaxed) >> 20);
        tracing::info!(up, up_mb, down, down_mb, full, "textures over the bus beside the draws, so far (XIAOHU_BUS_BESIDE)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_set_the_parts() {
        assert_eq!(asked(0, "bus_beside", "3"), Some(BOTH));
        assert_eq!(asked(BOTH, "bus_beside", "0"), Some(0));
        assert_eq!(asked(DOWN, "bus_up", "1"), Some(BOTH));
        assert_eq!(asked(BOTH, "bus_down", "0"), Some(UP));
        for (what, value) in [("bus_beside", "4"), ("bus_up", "2"), ("bus_down", "on"), ("bus", "1")] {
            assert_eq!(asked(0, what, value), None);
        }
    }

    #[test]
    fn no_two_pieces_in_use_share_a_byte() {
        let mut ring = Ring { size: 64 << 10, next: 0, used: VecDeque::new() };
        let (mut seed, mut refused, mut wrapped) = (7u64, 0, 0);
        for number in 1..20_000u64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let len = 1 + (seed >> 33) % (24 << 10);
            let finished = number.saturating_sub(1 + (seed >> 20) % 4);
            let before = ring.next;
            match ring.take(number, len, finished) {
                Some(at) => {
                    assert_eq!(at % PLACEMENT, 0);
                    assert!(at + len <= ring.size);
                    wrapped += usize::from(at < before);
                    let mut others = ring.used.iter().take(ring.used.len() - 1);
                    assert!(others.all(|u| at + len <= u.1 || u.2 <= at));
                }
                None => refused += 1,
            }
        }
        assert!(refused > 0 && wrapped > 0);
        assert_eq!(ring.take(30_000, (64 << 10) + 1, 29_999), None);
        assert_eq!(ring.take(30_000, 64 << 10, 29_999), Some(0));
        assert_eq!(ring.take(30_001, 1, 29_999), None);
    }

    #[test]
    fn a_submission_lands_only_behind_its_copies_down() {
        let mut open = Open::default();
        assert_eq!(open.held(9), 9);
        open.0.extend([(10, 1), (14, 2)]);
        // Those before it land, it and those behind it do not.
        assert_eq!((open.held(8), open.held(12), open.held(20)), (8, 9, 9));
        assert_eq!((open.before(9), open.before(10), open.before(13), open.before(14)), (None, Some(1), Some(1), Some(2)));
        open.done(1);
        assert_eq!((open.held(12), open.held(20)), (12, 13));
        // A removed device's fence.
        open.done(u64::MAX);
        assert_eq!((open.held(20), open.before(20)), (20, None));
    }

    #[test]
    fn the_span_of_an_upload_holds_every_row() {
        let part = |offset, format, width, height, pitch| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: offset,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT(format),
                Width: width,
                Height: height,
                Depth: 1,
                RowPitch: pitch,
            },
        };
        // R8, then two levels of BC7 behind another texture's bytes.
        assert_eq!(span([part(0, 61, 1920, 1088, 2048)].iter()), Some((0, 2048 * 1088)));
        let levels = [part(5120, 98, 64, 64, 256), part(5120 + 4096, 98, 32, 32, 256)];
        assert_eq!(span(levels.iter()), Some((5120, 5120 + 4096 + 2048)));
        assert_eq!(span([].iter()), None);
    }

    #[test]
    fn small_copies_stay_whole() {
        assert!(!worth([63 << 10; 16].into_iter()));
        assert!(!worth([128 << 10].into_iter()));
        assert!(worth([128 << 10, 1, 128 << 10].into_iter()));
    }

    fn reached(fence: &ID3D12Fence, value: u64) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        // SAFETY: a plain query.
        while unsafe { fence.GetCompletedValue() } < value {
            assert!(std::time::Instant::now() < until, "the card did not get there");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Bytes go up by one half, over the card, and down by the other; the
    /// submission has not landed while the way down is shut.
    #[test]
    #[ignore = "requires an NVIDIA D3D12 adapter; run in isolation"]
    fn bytes_go_up_and_down_on_hardware() {
        const LEN: u64 = 1 << 20;
        let host = crate::host::host().expect("a D3D12 device");
        assert!(ask("bus_beside", "3"), "not an NVIDIA card");
        while part(UP, host).is_none() {
            assert!(MADE.get().is_none_or(Option::is_some), "no queue or buffer");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let made = MADE.get().and_then(Option::as_ref).unwrap();
        let (source, data) = host.upload_buffer(crate::hostmem::Pool::Upload, LEN + 4096).unwrap();
        let between = host.uav_buffer(crate::hostmem::Pool::Copies, LEN).unwrap();
        // SAFETY: a mapped upload buffer of that size.
        let bytes = unsafe { std::slice::from_raw_parts_mut(data, (LEN + 4096) as usize) };
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = ((i as u32).wrapping_mul(2654435761) >> 24) as u8;
        }
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        // SAFETY: a plain query of a live buffer.
        let desc = D3D12_RESOURCE_DESC { Width: LEN, Flags: D3D12_RESOURCE_FLAG_NONE, ..unsafe { between.GetDesc() } };
        let (mut back, mut at_back): (Option<ID3D12Resource>, _) = (None, std::ptr::null_mut());
        // SAFETY: plain creations; a gate only this test opens.
        let gate: ID3D12Fence = unsafe {
            let state = D3D12_RESOURCE_STATE_COPY_DEST;
            host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut back).unwrap();
            back.as_ref().unwrap().Map(0, None, Some(&mut at_back)).unwrap();
            let gate = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            made.queue.Wait(&gate, 1).unwrap();
            gate
        };
        let mut submitted = super::super::lock_submitted(&host.submitted);
        let number = finished() + 1;
        let whole = || vec![None, Some((source.clone(), 4096, 4096 + LEN))];
        let (card, places) = host.bus_up(number, whole).expect("sent up");
        assert_eq!((places[0], places[1].map(|p| p.0)), (None, Some(4096)));
        let up = places[1].unwrap().1;
        let down = made.places(number, &[Some(LEN)])[0].unwrap();
        for (to, at, from, offset) in [(&between, 0, &card, up), (&card, down, &between, 0)] {
            let (lease, list) = host.small_list().unwrap();
            // SAFETY: an open list and live buffers.
            unsafe {
                list.CopyBufferRegion(to, at, from, offset, LEN);
                list.Close().unwrap();
                let list = submit_command_list(&list).unwrap();
                host.with_queue(crate::queues::GRAPHICS, |q| q.ExecuteCommandLists(&[Some(list)]));
            }
            super::super::keep_small(number, (lease, list), Vec::new());
        }
        let fence = host.signal(&mut submitted, crate::queues::GRAPHICS).unwrap();
        host.bus_down(number, fence, &Down(vec![(back.clone().unwrap(), down, LEN)]));
        reached(&host.fences[crate::queues::GRAPHICS], fence);
        assert_eq!(ran(fence), fence - 1, "landed ahead of its copies down");
        let (behind, value) = landing_waits(fence).expect("something to wait for");
        assert!(still_open());
        // SAFETY: our fence.
        unsafe { gate.Signal(1) }.unwrap();
        reached(behind, value);
        assert_eq!((ran(fence), landing_waits(fence).is_none(), still_open()), (fence, true, false));
        // SAFETY: mapped, and the copy has run.
        let got = unsafe { std::slice::from_raw_parts(at_back.cast::<u8>(), LEN as usize) };
        assert!(got == &bytes[4096..], "other bytes came down");
        // SAFETY: a plain query.
        unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
    }
}
