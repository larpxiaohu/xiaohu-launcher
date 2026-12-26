//! `XIAOHU_FG_BESIDE` (alias `VICTORY_FG_BESIDE`, live as `fg_beside` in
//! `XIAOHU_AT`), default off: frame generation at 2x by DLSS or by MVFG is
//! evaluated on a compute queue of its own beside the first lists of the
//! title's next frame, and the picture it makes is shown behind the list the
//! switch names.
//!
//! Why (X-ray, 25 Dec 2026): the evaluation holds the graphics queue for
//! 1.51 ms a frame of the title's, and the 2.5 ms behind it, the start of the
//! next frame (copies, culling, shadows), fill 27 to 34 % of the card's
//! thread slots. NGX takes any queue that is not a copy queue (`nvsdk_ngx.h`,
//! `InCmdList`). Measured on 25 Dec (DLSS, turning on the spot): 0.73 ms a
//! frame of the title's. MVFG's passes are ours: dispatches and copies between
//! textures of ours, in states a compute list may name; the copy of a depth
//! texture on such a list was tried on the card with the debug layer (no word
//! of it, every texel the same).
//!
//! On the card, frame N presented, `k` the switch's number:
//! - graphics: copies the title's picture N, signals the presenting fence,
//!   goes on with the title's frame N+1;
//! - compute: waits for that value, evaluates, signals [`Gate`]'s fence;
//! - graphics, behind list `k` of frame N+1: waits for the evaluation, shows
//!   the generated picture N. The title's own N goes behind its list as ever
//!   (`XIAOHU_FG_EVEN_SHOW`, whose controller finds the new middle).
//!
//! So the pictures keep their order and come later by about what `k` lists
//! take the card, not by half a frame.
//!
//! What the evaluation reads and writes is ours alone: the kept picture, the
//! generated one, the copies of depth and motion vectors. The graphics queue
//! touches them again only behind [`behind`]: before a picture is shown,
//! before the next one is copied, and before a list of the title's that
//! writes the copies ([`written_by`]). A queue that takes no wait or signal
//! ends the program, as everywhere in [`crate::host`]: nothing goes on past a
//! wait that was not placed.

use super::*;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_QUEUE_DESC, ID3D12CommandQueue,
};

/// `1` / `on`: behind the generator's usual list ([`usual`]).
const ON: u32 = 1;
/// The latest list the switch takes (a frame has some 200).
const MOST: u32 = 200;
/// Nobody has said so far: the environment does.
const UNSAID: u32 = u32::MAX;

/// The list the generated picture goes behind where none was named: about as
/// many as the card needs for the evaluation beside them. (DLSS holds the card
/// for 1.5 ms, MVFG for some 0.4.)
fn usual(generator: Generator) -> u32 {
    if generator == Generator::Mvfg { 40 } else { 56 }
}

static ASKED: AtomicU32 = AtomicU32::new(UNSAID);
/// The compute queue or a list could not be made: the graphics queue
/// evaluates for the rest of the run.
static BROKEN: AtomicBool = AtomicBool::new(false);

static FRAMES: AtomicU64 = AtomicU64::new(0);
static BY_LIST: AtomicU64 = AtomicU64::new(0);
static BY_TIME: AtomicU64 = AtomicU64::new(0);
static OTHERWISE: AtomicU64 = AtomicU64::new(0);

/// The switch's word: 0 off, [`ON`], else the list the generated picture goes
/// behind.
fn parse(word: &str) -> Option<u32> {
    match word.trim().to_ascii_lowercase().as_str() {
        "" | "0" | "off" | "false" | "no" => Some(0),
        "1" | "on" | "true" | "yes" => Some(ON),
        other => other.parse().ok().filter(|n| (2..=MOST).contains(n)),
    }
}

/// The list asked for (0: off, [`ON`]: the usual one).
pub(super) fn asked() -> u32 {
    let said = ASKED.load(Relaxed);
    if said != UNSAID {
        return said;
    }
    let word = env_var("VICTORY_FG_BESIDE", "XIAOHU_FG_BESIDE");
    let list = word.as_deref().map_or(Some(0), parse).unwrap_or_else(|| {
        tracing::warn!(?word, "XIAOHU_FG_BESIDE: not 0, 1 or a list from 2 to {MOST}; off");
        0
    });
    // (The frame plan may have said otherwise meanwhile.)
    if ASKED.compare_exchange(UNSAID, list, Relaxed, Relaxed).is_ok() {
        tracing::info!(
            list,
            "frame generation: DLSS and MVFG 2x evaluated on a compute queue beside the next frame, the picture shown behind this list (XIAOHU_FG_BESIDE; 0 = off, 1 = the usual one)"
        );
    }
    ASKED.load(Relaxed)
}

/// The frame plan's `fg_beside`; false: not a word of it.
pub(super) fn ask(word: &str) -> bool {
    let Some(list) = parse(word) else { return false };
    ASKED.store(list, Relaxed);
    tracing::info!(list, "frame generation: XIAOHU_FG_BESIDE from now on");
    true
}

/// What stands against it for this frame, of what the presenting side knows.
#[derive(Clone, Copy)]
pub(super) struct Case {
    pub(super) generator: Generator,
    /// Pictures generated to this frame, and made room for.
    pub(super) each: u32,
    pub(super) planned: u32,
    /// Made and evaluated on the graphics queue before.
    pub(super) feature: bool,
    /// A colour without the interface is read: written again without asking
    /// whether an evaluation still reads it.
    pub(super) hudless: bool,
    /// The title's picture goes behind a list of the next frame with a deep
    /// queue: only then are there lists in front of the generated one.
    pub(super) lists: bool,
}

/// The list the generated picture goes behind, or `None`: the graphics queue
/// evaluates as ever. `kept`: the list of the title's own picture; the
/// generated one stays in the first half of the way to it.
fn list_for(asked: u32, case: Case, kept: u32) -> Option<u32> {
    let fits = asked != 0
        && matches!(case.generator, Generator::Dlss | Generator::Mvfg)
        && case.each == 1
        && case.planned == 1
        && case.feature
        && !case.hudless
        && case.lists
        && kept != EVEN_SHOW_NO_LIST
        && kept >= 4;
    let list = if asked == ON { usual(case.generator) } else { asked };
    fits.then(|| list.min(kept / 2))
}

/// [`list_for`] with what the process has besides. `kept` is asked only where
/// the rest fits.
pub(super) fn takes(host: &Host, case: Case, kept: impl FnOnce() -> Option<u32>) -> Option<u32> {
    let asked = asked();
    if asked == 0 {
        return None;
    }
    // (MVFG copies a depth texture on the compute queue: tried on this maker's cards alone, and
    // Vulkan, which Proton runs it on, takes such a copy on a graphics queue only.)
    let free = !BROKEN.load(Relaxed)
        && (case.generator != Generator::Mvfg
            || (crate::host::host_vendor() == crate::hwrt_policy::NVIDIA_VENDOR_ID && !host.is_vkd3d_proton()))
        && !fence_spacing_enabled()
        && !midframe_on(host)
        && !crate::presentq::asked()
        && !crate::framewarp::asked();
    let list = free.then(kept).flatten().and_then(|kept| list_for(asked, case, kept));
    if list.is_none() {
        OTHERWISE.fetch_add(1, Relaxed);
    }
    list
}

/// How long the generated picture waits for its list at most, from the
/// title's present: four fifths of the way to where the card was done with the last
/// one, so that a title that sends nothing does not hold it. At most three
/// quarters of a frame, which is before the title's own picture is due: with
/// half a frame (10.7 ms) one picture in three or four went by its time on
/// 25 Dec, some 2 ms before its list came and 8.6 before the card was done
/// with it.
pub(super) fn longest(depth_us: u64, interval: Duration) -> Duration {
    const LEAST: Duration = Duration::from_millis(3);
    Duration::from_micros(depth_us.saturating_mul(4) / 5).clamp(LEAST, (interval * 3 / 4).max(LEAST))
}

/// The evaluation sent last, and whether the graphics queue waits for it.
struct Gate<F = ID3D12Fence> {
    fence: F,
    sent: u64,
    waited: u64,
}

/// An evaluation went to the queue of `fence`, to be over at `sent`. For a moment
/// there can be two sides (the title's frame reset drains one while a present
/// makes another, and puts the drained one back or not), so the gate goes with
/// the fence that is signalled: a value of one on the other is never reached. The
/// evaluation of the other side is not lost with it: each is sent behind a list
/// of the graphics queue that was itself put [`behind`] the one before.
fn evaluated<F: Clone + PartialEq>(gate: &mut Option<Gate<F>>, fence: &F, sent: u64) {
    match gate {
        Some(gate) if gate.fence == *fence => gate.sent = sent,
        _ => *gate = Some(Gate { fence: fence.clone(), sent, waited: 0 }),
    }
}

/// Taken with [`PRESENTING`] or the submission lock held, or neither; the
/// queues' own locks are taken inside it.
static GATE: Mutex<Option<Gate>> = Mutex::new(None);
/// The graphics queue has not been told to wait for the evaluation sent last.
static UNWAITED: AtomicBool = AtomicBool::new(false);

/// Whether a queue has to be told to wait for `sent` where the fence says
/// `done`: not where it is over, and not where the device is gone (it runs
/// nothing more, takes no wait, and the host says so itself).
fn owed(done: u64, sent: u64) -> bool {
    !fence_device_removed(done) && !fence_reached(done, sent)
}

/// The graphics queue's next work goes behind the evaluation sent last.
/// One load where it does already.
pub(super) fn behind(host: &Host) {
    if !UNWAITED.load(Acquire) {
        return;
    }
    let mut gate = held(&GATE);
    if let Some(gate) = gate.as_mut()
        && gate.waited < gate.sent
    {
        // SAFETY: our live fence.
        if owed(unsafe { gate.fence.GetCompletedValue() }, gate.sent) {
            host.queue_behind(crate::queues::GRAPHICS, &gate.fence, gate.sent);
        }
        gate.waited = gate.sent;
    }
    UNWAITED.store(false, Release);
}

/// [`behind`] for another queue than the graphics queue, whose own wait says
/// nothing of this one: asked of the fence each time.
fn another_behind(host: &Host, queue: usize) {
    if let Some(gate) = held(&GATE).as_ref() {
        // SAFETY: our live fence.
        if owed(unsafe { gate.fence.GetCompletedValue() }, gate.sent) {
            host.queue_behind(queue, &gate.fence, gate.sent);
        }
    }
}

/// The host lists that write the copies of depth and motion vectors and were
/// not sent yet.
struct Writers {
    lists: CopyWaits,
    /// One did not fit in: from then on any list can be one.
    lost: bool,
}

impl Writers {
    const fn new() -> Self {
        Writers { lists: CopyWaits::new(), lost: false }
    }

    fn note(&mut self, host: usize, title: usize) {
        self.lost |= !self.lists.register(host, title, 1);
    }

    /// Whether one of the lists `sent` says are about to go to a queue is one.
    fn take(&mut self, sent: impl Fn(usize) -> bool) -> bool {
        (self.lists.take_max(sent) != 0) | self.lost
    }

    fn any(&self) -> bool {
        self.lost || !self.lists.0.is_empty()
    }
}

static WRITERS: Mutex<Writers> = Mutex::new(Writers::new());
static WRITERS_ANY: AtomicBool = AtomicBool::new(false);

/// `list`, a host list of title list `key`, writes a pair of copies. Noted with
/// the switch off as well: it can be turned on between the recording of a list
/// and its sending, and there is one pair of copies for all frames.
pub(super) fn written_by(key: usize, list: &HostList) {
    let mut writers = held(&WRITERS);
    writers.note(list.list.as_raw() as usize, key);
    WRITERS_ANY.store(true, Relaxed);
}

/// The title submitted `lists`.
pub(super) fn handed_over(lists: &[This]) {
    if WRITERS_ANY.load(Relaxed) {
        let mut writers = held(&WRITERS);
        for &list in lists {
            writers.lists.hand_over(list as usize);
        }
    }
}

/// The title threw its list `key` away before it was submitted.
pub(super) fn discarded(key: usize) {
    if WRITERS_ANY.load(Relaxed) {
        let mut writers = held(&WRITERS);
        writers.lists.discard(key);
        WRITERS_ANY.store(writers.any(), Relaxed);
    }
}

/// Before `runs` go to host queue `queue`: behind the evaluation, where one of
/// them writes what it reads. One load where none does. (Today the title's
/// upscaler dispatch stands in a list of its graphics queue.)
pub(crate) fn before(host: &Host, queue: usize, runs: &[&HostList]) {
    if !WRITERS_ANY.load(Relaxed) {
        return;
    }
    let writes = {
        let mut writers = held(&WRITERS);
        let writes = writers.take(|host| runs.iter().any(|run| run.list.as_raw() as usize == host));
        WRITERS_ANY.store(writers.any(), Relaxed);
        writes
    };
    if !writes {
        return;
    }
    if queue == crate::queues::GRAPHICS {
        behind(host);
    } else {
        another_behind(host, queue);
    }
}

/// The compute queue and its lists. The fence is [`GATE`]'s too.
pub(super) struct Side {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    sent: u64,
    event: HANDLE,
    deferred: Option<(u64, Drained)>,
    lists: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList, u64)>,
    /// What the lists name, until the fence passes the value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// MVFG's descriptor tables those lists name. The ring of tables is one for
    /// both queues, and so is its order: an evaluation here waits for the
    /// graphics queue's lists before it, and that queue's next evaluation is
    /// behind this one ([`behind`]), so the oldest tables are free first.
    tables: crate::mvfg::Ledger,
}

impl Side {
    fn new(host: &Host) -> windows::core::Result<Self> {
        // SAFETY: plain object creation on the live host device.
        // ([`GATE`] stays with what was sent last until something is sent here.)
        unsafe {
            Ok(Side {
                queue: host.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                    ..Default::default()
                })?,
                fence: host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                sent: 0,
                event: CreateEventW(None, false, false, None)?,
                deferred: None,
                lists: Vec::new(),
                retiring: Vec::new(),
                tables: Default::default(),
            })
        }
    }

    /// Lets go of what finished lists named.
    pub(super) fn reap(&mut self) {
        // SAFETY: our fence.
        let done = unsafe { self.fence.GetCompletedValue() };
        if !fence_device_removed(done) {
            let_go_finished(&mut self.retiring, done);
        }
    }

    /// MVFG's tables lists of this queue still name.
    pub(super) fn tables_in_use(&mut self) -> u32 {
        // SAFETY: our fence.
        self.tables.in_use(unsafe { self.fence.GetCompletedValue() })
    }

    /// The list sent last took `tables` of MVFG's.
    pub(super) fn hold_tables(&mut self, tables: u32) {
        self.tables.hold(self.sent, tables);
    }

    /// Records with `record`, which says whether the list is to run, and runs
    /// it once the graphics queue has signalled `after`. `keep` lives until it
    /// has run. An error or `false` back: nothing went to the queue.
    fn run(
        &mut self,
        host: &Host,
        after: (&ID3D12Fence, u64),
        keep: Box<dyn std::any::Any + Send>,
        record: impl FnOnce(&ID3D12GraphicsCommandList) -> bool,
    ) -> windows::core::Result<bool> {
        self.reap();
        // SAFETY: our fence; the list taken has run (its value is reached) and
        // is closed before it is handed over; `after` is a live fence whose
        // value the graphics queue was already told to signal.
        unsafe {
            let done = self.fence.GetCompletedValue();
            if fence_device_removed(done) {
                return Err(windows::Win32::Foundation::E_FAIL.into());
            }
            let index = match self.lists.iter().position(|(_, _, sent)| *sent <= done) {
                Some(index) => index,
                None => {
                    let allocator: ID3D12CommandAllocator =
                        host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)?;
                    let list: ID3D12GraphicsCommandList =
                        host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None)?;
                    list.Close()?;
                    self.lists.push((allocator, list, 0));
                    self.lists.len() - 1
                }
            };
            let (allocator, list, sent) = &mut self.lists[index];
            allocator.Reset()?;
            list.Reset(&*allocator, None)?;
            let runs = record(list);
            list.Close()?;
            if !runs {
                return Ok(false);
            }
            let list = list.cast()?;
            // Held over all of it, so that nobody waits for a value whose
            // signal is not on the queue.
            let mut gate = held(&GATE);
            self.queue.Wait(after.0, after.1)?;
            self.sent += 1;
            *sent = self.sent;
            self.queue.ExecuteCommandLists(&[Some(list)]);
            // (On a removed device nothing waits for it: [`owed`].)
            if let Err(error) = self.queue.Signal(&self.fence, self.sent)
                && !fence_device_removed(self.fence.GetCompletedValue())
            {
                crate::host::fail(format_args!("frame generation's compute queue took no signal ({error})"));
            }
            evaluated(&mut gate, &self.fence, self.sent);
            UNWAITED.store(true, Release);
        }
        self.retiring.push((self.sent, keep));
        Ok(true)
    }

    /// Whether every evaluation here is over.
    pub(super) fn wait(&mut self) -> Drained {
        let (fence, event, sent) = (&self.fence, self.event, self.sent);
        wait_for_lists(
            sent,
            &mut self.deferred,
            // SAFETY: our live fence.
            || unsafe { fence.GetCompletedValue() },
            |ms| {
                // SAFETY: our live fence and its auto-reset event.
                unsafe {
                    ResetEvent(event).ok()?;
                    fence.SetEventOnCompletion(sent, event).ok()?;
                    Some(WaitSlice::from_win32(WaitForSingleObject(event, ms)))
                }
            },
        )
    }
}

impl Drop for Side {
    fn drop(&mut self) {
        // Never close a handle the fence may still signal.
        // SAFETY: our fence and our event, unused from here on.
        unsafe {
            if fence_reached(self.fence.GetCompletedValue(), self.sent) {
                let _ = CloseHandle(self.event);
            }
        }
    }
}

impl Presenting {
    /// Whether there is a compute side; made at its first use.
    pub(super) fn has_side(&mut self, host: &Host) -> bool {
        if self.side.is_none() {
            match Side::new(host) {
                Ok(side) => {
                    tracing::info!(
                        "frame generation: compute queue made, 2x by DLSS or MVFG runs beside the title's next frame (XIAOHU_FG_BESIDE)"
                    );
                    self.side = Some(side);
                }
                Err(error) => {
                    broken(format_args!("no compute queue: {error}"));
                    return false;
                }
            }
        }
        true
    }

    /// Runs `record` on the compute queue behind the list of ours sent last.
    /// A failure back: nothing runs there, the frame's own picture is shown.
    pub(super) fn run_beside(
        &mut self,
        host: &Host,
        keep: Box<dyn std::any::Any + Send>,
        record: impl FnOnce(&ID3D12GraphicsCommandList) -> bool,
    ) -> Result<(), String> {
        let Some(side) = self.side.as_mut() else { return Err("no compute queue".to_owned()) };
        match side.run(host, (&self.fence, self.sent), keep, record) {
            Ok(true) => {
                FRAMES.fetch_add(1, Relaxed);
                Ok(())
            }
            // (Why is its caller's to say.)
            Ok(false) => Err("the evaluation was not recorded".to_owned()),
            Err(error) => {
                broken(format_args!("a list for the compute queue failed: {error}"));
                Err(format!("a list for the compute queue failed ({error})"))
            }
        }
    }
}

/// The evaluation goes back to the graphics queue for the rest of the run.
fn broken(why: std::fmt::Arguments<'_>) {
    BROKEN.store(true, Relaxed);
    tracing::warn!("frame generation: {why}; pictures are generated on the graphics queue (XIAOHU_FG_BESIDE)");
}

/// The generated picture was shown behind its list, or by its time.
pub(super) fn shown(by_list: bool) {
    if by_list { &BY_LIST } else { &BY_TIME }.fetch_add(1, Relaxed);
}

/// With the even-show statistics, where any frame came here.
pub(super) fn report() {
    let [frames, by_list, by_time, otherwise] = [&FRAMES, &BY_LIST, &BY_TIME, &OTHERWISE].map(|n| n.swap(0, Relaxed));
    if frames + otherwise != 0 {
        tracing::info!(
            list = asked(),
            frames,
            shown_behind_list = by_list,
            shown_by_time = by_time,
            on_the_graphics_queue = otherwise,
            "frame generation: evaluated beside the next frame (XIAOHU_FG_BESIDE)"
        );
    }
}

impl Pictures {
    /// On the graphics queue, behind the copy of the title's picture (left
    /// readable by compute): the generated ones as the evaluation writes them.
    /// A compute list cannot name [`PICTURE_REST`], so both moves are the
    /// graphics queue's. [`Pictures::with_compute`] is set once the list ran.
    pub(super) fn leave_to_compute(&self, list: &ID3D12GraphicsCommandList) {
        let moves: Vec<_> = self
            .generated
            .iter()
            .map(|g| transition(g, PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
            .collect();
        // SAFETY: an open list of ours and textures of ours at rest.
        unsafe { list.ResourceBarrier(&moves) };
    }

    /// On the graphics queue, behind the evaluation ([`behind`]): takes the
    /// pictures back to their state of rest, if they were left to it.
    /// [`Pictures::with_compute`] goes once the list ran.
    pub(super) fn settle(&self, list: &ID3D12GraphicsCommandList) {
        // (Under `PRESENTING`, as every list of ours is recorded.)
        if !self.with_compute.load(Relaxed) {
            return;
        }
        let mut moves: Vec<_> = self
            .generated
            .iter()
            .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, PICTURE_REST))
            .collect();
        moves.push(transition(&self.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST));
        // SAFETY: an open list of ours; the states `leave_to_compute` and the
        // copy ahead of it left, which the evaluation keeps.
        unsafe { list.ResourceBarrier(&moves) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FITS: Case = Case { generator: Generator::Dlss, each: 1, planned: 1, feature: true, hudless: false, lists: true };

    #[test]
    fn the_word_is_off_the_usual_list_or_a_list() {
        for word in ["", "0", "off", " OFF ", "false", "no"] {
            assert_eq!(parse(word), Some(0), "{word:?}");
        }
        for word in ["1", "on", "true", "yes"] {
            assert_eq!(parse(word), Some(ON), "{word:?}");
        }
        assert_eq!(parse("2"), Some(2));
        assert_eq!(parse("200"), Some(200));
        for word in ["201", "-1", "x", "1.5"] {
            assert_eq!(parse(word), None, "{word:?}");
        }
    }

    #[test]
    fn it_runs_for_dlss_and_mvfg_at_2x_with_lists_to_go_behind_alone() {
        assert_eq!(list_for(40, FITS, 127), Some(40));
        assert_eq!(list_for(0, FITS, 127), None);
        // Never past half the way to the title's own picture.
        assert_eq!(list_for(80, FITS, 127), Some(63));
        assert_eq!(list_for(40, FITS, 3), None);
        assert_eq!(list_for(40, FITS, EVEN_SHOW_NO_LIST), None);
        for case in [
            Case { generator: Generator::Fsr, ..FITS },
            Case { each: 2, ..FITS },
            Case { planned: 2, ..FITS },
            Case { feature: false, ..FITS },
            Case { hudless: true, ..FITS },
            Case { lists: false, ..FITS },
        ] {
            assert_eq!(list_for(40, case, 127), None);
        }
    }

    #[test]
    fn without_a_number_each_generator_has_its_own_list() {
        let mvfg = Case { generator: Generator::Mvfg, ..FITS };
        assert_eq!((list_for(ON, FITS, 127), list_for(ON, mvfg, 127)), (Some(56), Some(40)));
        assert_eq!((list_for(28, FITS, 127), list_for(28, mvfg, 127)), (Some(28), Some(28)));
        assert_eq!(list_for(ON, mvfg, 60), Some(30));
        // The finer form's picture without the interface is written again unasked.
        assert_eq!(list_for(ON, Case { hudless: true, ..mvfg }, 127), None);
    }

    /// MVFG's ring of tables with evaluations on either queue in turn: a table is
    /// not handed out again while the list that names it can still run, though
    /// each queue counts by a fence of its own.
    #[test]
    fn tables_taken_on_both_queues_are_never_handed_out_twice() {
        use crate::mvfg::{Ledger, Pick, pick};
        const RING: u64 = 96;
        let (mut graphics, mut compute) = (Ledger::default(), Ledger::default());
        // What was sent, in the order the card runs it: the queue, its fence's
        // value, the ring's place of its table.
        let mut flying: VecDeque<(usize, u64, u64)> = VecDeque::new();
        let (mut sent, mut done, mut next) = ([0u64; 2], [0u64; 2], 0u64);
        let mut full = 0;
        for frame in 0..1000u64 {
            // The card stands for a while, then catches up.
            let most = if frame % 300 < 200 { 200 } else { 2 };
            while flying.len() > most {
                let (queue, value, _) = flying.pop_front().unwrap();
                done[queue] = value;
            }
            match pick(graphics.in_use(done[0]) + compute.in_use(done[1]), 1, false) {
                Pick::Full => full += 1,
                taken => {
                    let place = next % RING;
                    next += u64::from(taken.tables());
                    assert!(flying.iter().all(|&(_, _, held)| held != place), "frame {frame}");
                    let queue = usize::from(frame % 7 < 4);
                    sent[queue] += 1;
                    let ledger = if queue == 1 { &mut compute } else { &mut graphics };
                    ledger.hold(sent[queue], taken.tables());
                    flying.push_back((queue, sent[queue], place));
                }
            }
        }
        assert!(full > 0 && next > 3 * RING);
    }

    /// The side a frame reset could not drain is put back over a newer one: what
    /// it sends next is waited for on its own fence.
    #[test]
    fn the_gate_goes_with_the_fence_that_is_signalled() {
        let mut gate: Option<Gate<&str>> = None;
        let is = |gate: &Option<Gate<&'static str>>| gate.as_ref().map(|g| (g.fence, g.sent, g.waited));
        evaluated(&mut gate, &"old", 5_000);
        gate.as_mut().unwrap().waited = 5_000;
        evaluated(&mut gate, &"old", 5_001);
        assert_eq!(is(&gate), Some(("old", 5_001, 5_000)));
        // A newer side begins to count at 1, below what was waited for.
        evaluated(&mut gate, &"new", 1);
        assert_eq!(is(&gate), Some(("new", 1, 0)));
        gate.as_mut().unwrap().waited = 1;
        evaluated(&mut gate, &"old", 5_002);
        assert_eq!(is(&gate), Some(("old", 5_002, 0)));
    }

    /// The switch turned on between the recording of the next frame's list and
    /// its sending: the list is known as a writer all the same.
    #[test]
    fn a_list_recorded_before_the_switch_is_turned_on_still_waits() {
        let mut writers = Writers::new();
        // Recorded while the switch is off (nothing asks for it), submitted by
        // the title, its recording of the frame after thrown away.
        writers.note(0x10, 1);
        writers.lists.hand_over(1);
        writers.note(0x20, 1);
        writers.lists.discard(1);
        assert!(!writers.take(|host| host == 0x20), "never sent, forgotten");
        assert!(writers.any());
        assert!(!writers.take(|host| host == 0x30), "another list");
        assert!(writers.take(|host| host == 0x10), "waits for the evaluation");
        assert!(!writers.any());
        assert!(!writers.take(|host| host == 0x10), "once");
    }

    #[test]
    fn with_too_many_writers_never_sent_every_list_waits() {
        let mut writers = Writers::new();
        for list in 0..COPY_WAITS_MOST {
            writers.note(list + 1, list + 1);
        }
        assert!(!writers.take(|host| host == 0x1000));
        writers.note(0x1000, 0x1000);
        assert!(writers.take(|host| host == 0x1000) && writers.take(|_| false) && writers.any());
    }

    #[test]
    fn no_queue_is_told_to_wait_for_what_is_over_or_on_a_removed_device() {
        assert!(owed(4, 5));
        assert!(!owed(5, 5) && !owed(6, 5));
        assert!(!owed(u64::MAX, 5));
    }

    /// The title's picture of the frame before still waits as list `k` comes:
    /// nothing is disarmed, and the generated one goes right behind it.
    #[test]
    fn an_older_picture_in_front_does_not_disarm_the_newer_frame() {
        let now = Instant::now();
        let word = AtomicU64::new(0);
        let mut pacer = EvenShowPacer::new();
        let (_, epoch) = even_show_harvest_and_count_word(&word);
        let mut targets = [0; EVEN_SHOW_PLACES];
        targets[0] = 127;
        pacer.arm_first(epoch, 7, targets, 40);
        assert_eq!(even_show_arm_for_epoch_word(&word, epoch, 40), EvenShowArm::Armed);
        let later = now + Duration::from_millis(9);
        let mut waiting = VecDeque::from([(6, 1, now), (7, 0, later), (7, 1, later)]);
        // List 40 comes before the pacer has shown frame 6's own picture.
        assert_eq!(even_show_claim_split_word(&word, 48), Some((40, epoch, 40)));
        let front = waiting.front().map(|w| (w.0, w.1));
        assert_eq!(pacer.at_list(front), AtList::BehindOlder);
        due_behind_older(waiting.iter_mut().map(|w| (w.0, w.1, &mut w.2)), 7, now);
        assert!(pacer.waits_for_first(7), "still armed");
        // The pacer: frame 6's own, then frame 7's generated one, both due.
        let shown = |w: &(u64, u32, Instant)| (w.2, if w.1 == 0 { Shown::Generated(0) } else { Shown::Kept });
        let (older, skipped) = take_due_with(&mut waiting, now, shown);
        assert_eq!((older.map(|w| (w.0, w.1)), skipped), (Some((6, 1)), 0));
        assert!(pacer.armed_for_newer(6), "its showing leaves the lists alone");
        let (first, skipped) = take_due_with(&mut waiting, now, shown);
        assert_eq!((first.map(|w| (w.0, w.1)), skipped), (Some((7, 0)), 0));
        assert_eq!(pacer.at_list(Some((7, 0))), AtList::Take);
        // The title's own keeps its list, counted from the title's present.
        assert_eq!(pacer.place_sent(0, 1), Some(127));
        assert_eq!(MidframePacked::decode(word.load(Relaxed)).lists, 40);
        assert_eq!(pacer.at_list(waiting.front().map(|w| (w.0, w.1))), AtList::Take);
        // Without this switch an older picture in front ends it, as before.
        pacer.arm(epoch, 7, targets);
        assert_eq!(pacer.at_list(Some((6, 1))), AtList::Gone);
        assert_eq!(pacer.at_list(None), AtList::Gone);
    }

    /// The list came while the pacer held the locks with the frame before's own picture: the
    /// title's thread gave up, and the picture goes as soon as the pacer looks again.
    #[test]
    fn a_picture_whose_list_nobody_took_is_seen_by_the_pacer() {
        let word = AtomicU64::new(0);
        let mut pacer = EvenShowPacer::new();
        let came = |pacer: &EvenShowPacer| pacer.first_list_came(MidframePacked::decode(word.load(Relaxed)));
        let (_, epoch) = even_show_harvest_and_count_word(&word);
        let mut targets = [0; EVEN_SHOW_PLACES];
        targets[0] = 127;
        pacer.arm_first(epoch, 7, targets, 40);
        assert_eq!(even_show_arm_for_epoch_word(&word, epoch, 40), EvenShowArm::Armed);
        assert!(!came(&pacer));
        assert_eq!(even_show_claim_split_word(&word, 39), None);
        assert!(!came(&pacer), "one list short");
        // The title's thread claims it, and shows nothing.
        assert_eq!(even_show_claim_split_word(&word, 8), Some((1, epoch, 40)));
        assert!(came(&pacer));
        pacer.first_came = true;
        assert!(!came(&pacer), "said once");
        // The pacer shows it: the title's own waits for its list, and nothing else is due.
        assert_eq!(pacer.place_sent(0, 1), Some(127));
        assert!(!came(&pacer));
        // Neither for a frame without a list for its first picture, nor in another frame's count.
        pacer.arm(epoch, 8, targets);
        assert!(!came(&pacer) && !pacer.first_came);
        pacer.arm_first(epoch.wrapping_add(1), 9, targets, 40);
        assert!(!came(&pacer));
        pacer.disarm();
        assert!(!came(&pacer));
    }

    /// The switch turned off while the title's own picture went behind the last lists.
    #[test]
    fn without_a_first_list_the_kept_place_comes_back_at_once() {
        let mut pacer = EvenShowPacer::new();
        let targets = [150; EVEN_SHOW_PLACES];
        for off in [|p: &mut EvenShowPacer| p.arm(1, 2, [150; EVEN_SHOW_PLACES]), |p: &mut EvenShowPacer| p.reset_controllers()] {
            pacer.arm_first(1, 1, targets, 56);
            pacer.splits[0][0].bps = 9_700;
            pacer.arm_first(1, 1, targets, 56);
            assert_eq!(pacer.splits[0][0].bps, 9_700);
            off(&mut pacer);
            assert_eq!((pacer.splits[0][0].bps, pacer.first_later), (EVEN_SHOW_SPLIT_MAX_BPS, false));
        }
    }

    #[test]
    fn a_picture_does_not_wait_for_a_list_past_three_quarters_of_a_frame() {
        let frame = Duration::from_millis(22);
        assert_eq!(longest(8_000, frame), Duration::from_micros(6_400));
        assert_eq!(longest(60_000, frame), Duration::from_micros(16_500));
        // 25 Dec: 17 ms deep, the list came 9 to 11 ms behind the present.
        assert_eq!(longest(17_000, Duration::from_micros(21_300)), Duration::from_micros(13_600));
        assert_eq!(longest(0, frame), Duration::from_millis(3));
        assert_eq!(longest(8_000, Duration::from_millis(4)), Duration::from_millis(3));
    }

    /// The generated picture's list, then the title's own, in one frame's count.
    #[test]
    fn the_generated_picture_goes_behind_its_list_and_the_titles_own_behind_the_next() {
        let word = AtomicU64::new(0);
        let mut pacer = EvenShowPacer::new();
        let (_, epoch) = even_show_harvest_and_count_word(&word);
        let mut targets = [0; EVEN_SHOW_PLACES];
        targets[0] = 127;
        pacer.arm_first(epoch, 7, targets, 40);
        assert!(pacer.waits_for_first(7) && !pacer.waits_for_first(8));
        assert!(pacer.armed_for_newer(6) && !pacer.armed_for_newer(7));
        assert_eq!(even_show_arm_for_epoch_word(&word, epoch, 40), EvenShowArm::Armed);
        assert_eq!(even_show_claim_split_word(&word, 30), None);
        assert_eq!(even_show_claim_split_word(&word, 30), Some((10, epoch, 40)));
        assert_eq!(pacer.armed_list(0), Some(40));
        let next = pacer.place_sent(0, 1).expect("the title's own picture waits for its list");
        assert_eq!((next, pacer.armed_place), (127, 1));
        assert_eq!(pacer.armed_list(1), Some(127));
        assert!(!pacer.waits_for_first(7));
        assert_eq!(even_show_arm_for_epoch_word(&word, epoch, next as usize), EvenShowArm::Armed);
        // The 20 lists behind the split are counted by the caller's next look.
        assert_eq!(even_show_claim_split_word(&word, 20), None);
        assert_eq!(even_show_claim_split_word(&word, 100), Some((67, epoch, 127)));
        assert_eq!(pacer.place_sent(1, 1), None);
        // Without it a frame is armed as before.
        pacer.arm(epoch, 9, targets);
        assert!(!pacer.waits_for_first(9) && !pacer.armed_for_newer(8));
        assert_eq!((pacer.armed_place, pacer.armed_list(1)), (1, Some(127)));
    }
}
