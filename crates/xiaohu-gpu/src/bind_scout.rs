//! `XIAOHU_BIND_SCOUT`: a thread of ours that binds the pipelines in use over
//! and over on a list that is never sent, so that it, and not one of the
//! title's recorders, waits when the driver has something to finish at a bind.
//!
//! Measured (24 Dec 2026, `bind_watch`): in the first half minute of a world
//! binds of pipelines bound up to 500 times before take 5 to 12 ms, and two
//! recorders that bind the same one at once wait together. The driver
//! recompiles shaders in the background and, so it seems, puts the new version
//! in place at a bind. The recorders bind each pipeline once a frame or so; a
//! thread that goes round all of them every few milliseconds is mostly there
//! first. Only mesh pipelines: all 66 of the late long binds of that run
//! were theirs, and the round has to be short.
//!
//! A pipeline is gone round for [`KEEP`] from its first real bind. With none
//! left the thread sleeps. Off, one relaxed load a bind and no thread.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, ID3D12CommandAllocator, ID3D12Device, ID3D12GraphicsCommandList, ID3D12PipelineState,
};

/// How long after its first bind a pipeline is gone round.
const KEEP: Duration = Duration::from_secs(45);
/// Between two rounds.
const PAUSE: Duration = Duration::from_millis(1);
/// Between two looks for new pipelines while there are none.
const IDLE: Duration = Duration::from_millis(100);
/// A bind this long is one a recorder would have waited for.
const CAUGHT: Duration = Duration::from_millis(1);
const SAY_EVERY: Duration = Duration::from_secs(10);
/// Fewer hardware threads than this have none to spare for it.
const THREADS_LEAST: usize = 12;
/// Unset it is on from this many, with an NVIDIA card: what it was measured on.
const THREADS_BY_ITSELF: usize = 16;
const NVIDIA: u32 = 0x10de;

static STARTED: AtomicBool = AtomicBool::new(false);
static ENDED: AtomicBool = AtomicBool::new(false);
static NEW: Mutex<Vec<ID3D12PipelineState>> = Mutex::new(Vec::new());

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let threads = std::thread::available_parallelism().map_or(0, |n| n.get());
        let asked = std::env::var_os("XIAOHU_BIND_SCOUT").map(|_| xiaohu_core::switch::on("XIAOHU_BIND_SCOUT"));
        let on = decide(asked, crate::device::adapter_vendor_id(), threads);
        if on || asked.is_some() {
            tracing::info!(on, threads, chosen = asked.is_some(), "bind scout (XIAOHU_BIND_SCOUT)");
        }
        on
    })
}

fn decide(asked: Option<bool>, vendor: u32, threads: usize) -> bool {
    match asked {
        Some(asked) => asked && threads >= THREADS_LEAST,
        None => vendor == NVIDIA && threads >= THREADS_BY_ITSELF,
    }
}

/// A recorder binds `pso`; `seen` is the pipeline's own mark.
#[inline]
pub(crate) fn bound(seen: &AtomicBool, pso: &ID3D12PipelineState) {
    if !on() || seen.load(Relaxed) || seen.swap(true, Relaxed) || ENDED.load(Relaxed) {
        return;
    }
    NEW.lock().unwrap_or_else(|e| e.into_inner()).push(pso.clone());
    if !STARTED.swap(true, Relaxed)
        && let Err(e) = std::thread::Builder::new().name("xiaohu-bind-scout".into()).spawn(work)
    {
        ENDED.store(true, Relaxed);
        tracing::warn!("bind scout: no thread: {e}");
    }
}

/// What a while of rounds gave.
#[derive(Debug, Default, PartialEq, Eq)]
struct Told {
    rounds: u32,
    caught: u32,
    caught_for: Duration,
    longest: Duration,
}

impl Told {
    fn add(&mut self, took: Duration) {
        if took >= CAUGHT {
            self.caught += 1;
            self.caught_for += took;
        }
        self.longest = self.longest.max(took);
    }
}

/// Drops what is older than [`KEEP`].
fn still<T>(round: &mut Vec<(T, Instant)>, now: Instant) {
    round.retain(|(_, since)| now.saturating_duration_since(*since) < KEEP);
}

type Open = (ID3D12CommandAllocator, ID3D12GraphicsCommandList);

fn work() {
    let mut round: Vec<(ID3D12PipelineState, Instant)> = Vec::new();
    let mut open: Option<Open> = None;
    let (mut told, mut said) = (Told::default(), Instant::now());
    loop {
        let now = Instant::now();
        let new = std::mem::take(&mut *NEW.lock().unwrap_or_else(|e| e.into_inner()));
        round.extend(new.into_iter().map(|p| (p, now)));
        still(&mut round, now);
        if told.rounds > 0 && (round.is_empty() || now.saturating_duration_since(said) >= SAY_EVERY) {
            tracing::info!(
                pipelines = round.len(),
                rounds = told.rounds,
                caught = told.caught,
                caught_ms = format_args!("{:.1}", told.caught_for.as_secs_f64() * 1e3),
                longest_ms = format_args!("{:.1}", told.longest.as_secs_f64() * 1e3),
                "bind scout: binds of 1 ms or more that no recorder had to make"
            );
            (told, said) = (Told::default(), now);
        }
        if round.is_empty() {
            std::thread::sleep(IDLE);
            continue;
        }
        if let Err(e) = once(&round, &mut open, &mut told) {
            tracing::warn!("bind scout: ended: {e}");
            ENDED.store(true, Relaxed);
            NEW.lock().unwrap_or_else(|e| e.into_inner()).clear();
            return;
        }
        std::thread::sleep(PAUSE);
    }
}

/// An open list on the device the pipeline is of.
fn list_for(pso: &ID3D12PipelineState) -> windows::core::Result<Open> {
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain object creation; the list and its allocator are used by
    // the scout's thread alone.
    unsafe {
        pso.GetDevice(&mut device)?;
        let device = device.ok_or_else(windows::core::Error::empty)?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
        Ok((allocator, list))
    }
}

/// One round: every pipeline bound once on our list, which is closed and
/// begun anew and never sent.
fn once(round: &[(ID3D12PipelineState, Instant)], open: &mut Option<Open>, told: &mut Told) -> windows::core::Result<()> {
    if open.is_none() {
        let Some((first, _)) = round.first() else { return Ok(()) };
        *open = Some(list_for(first)?);
    }
    let Some((allocator, list)) = open.as_ref() else { return Ok(()) };
    for (pso, _) in round {
        let began = Instant::now();
        // SAFETY: an open list of this thread and a pipeline held by `round`.
        unsafe { list.SetPipelineState(pso) };
        told.add(began.elapsed());
    }
    told.rounds += 1;
    // SAFETY: the list was never sent, so the card has no use of the allocator.
    unsafe {
        list.Close()?;
        allocator.Reset()?;
        list.Reset(allocator, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_it_is_on_where_it_was_measured() {
        assert!(decide(None, NVIDIA, 16));
        assert!(!decide(None, NVIDIA, 12));
        assert!(!decide(None, 0x1002, 16));
        assert!(!decide(Some(false), NVIDIA, 32));
        assert!(decide(Some(true), 0x1002, 12));
        assert!(!decide(Some(true), NVIDIA, 8));
    }

    #[test]
    fn a_pipeline_is_gone_round_for_a_while_only() {
        let start = Instant::now();
        let mut round = vec![(1, start), (2, start + Duration::from_secs(20))];
        still(&mut round, start + Duration::from_secs(44));
        assert_eq!(round.len(), 2);
        still(&mut round, start + Duration::from_secs(46));
        assert_eq!(round.iter().map(|r| r.0).collect::<Vec<_>>(), [2]);
        still(&mut round, start + Duration::from_secs(66));
        assert!(round.is_empty());
    }

    #[test]
    fn only_binds_a_recorder_would_have_felt_count() {
        let mut told = Told::default();
        for us in [2, 900, 1_000, 8_000] {
            told.add(Duration::from_micros(us));
        }
        assert_eq!(told.caught, 2);
        assert_eq!(told.caught_for, Duration::from_millis(9));
        assert_eq!(told.longest, Duration::from_millis(8));
    }
}
