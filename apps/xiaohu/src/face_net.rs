//! `XIAOHU_FACE_NET_HZ`: the title's neural net for faces runs this often a
//! second for each face, not once a frame (`xiaohu_game::face_net` has how
//! the title does it). Off, nothing is placed.

use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use xiaohu_game::face_net::{self, FaceNet, Rate};

/// The queueing function as it was.
static QUEUE: AtomicUsize = AtomicUsize::new(0);
/// The image's base, the table and the rate asked for (none: only the load
/// governor's), set before the hook is placed.
static PLACED: OnceLock<(usize, FaceNet, Option<u32>, Instant)> = OnceLock::new();
static RATE: Mutex<Rate> = Mutex::new(Rate::new());
/// Faces that ran and faces that kept the shape they had.
static RAN: AtomicU64 = AtomicU64::new(0);
static KEPT: AtomicU64 = AtomicU64::new(0);

/// Places the hook if the switch asks for it and the build is one we have the
/// table for. Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let raw = xiaohu_core::console_pace::said(&["XIAOHU_FACE_NET_HZ"], xiaohu_core::console_pace::HZ);
    if raw.is_none() && !xiaohu_gpu::load_governor::on() {
        return;
    }
    let hz = raw.as_deref().and_then(face_net::parse_hz);
    if raw.is_some() && hz.is_none() {
        tracing::info!(value = ?raw, "faces: XIAOHU_FACE_NET_HZ is not a rate from 10 to 120: the net runs every frame");
        return;
    }
    let Some(table) = face_net::build(blake3_hex) else {
        tracing::warn!("hook: XIAOHU_FACE_NET_HZ left out: no table for this build; the net runs every frame");
        return;
    };
    let (at, expected) = table.done_test;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`;
    // the bytes lie in its code.
    let found = unsafe { std::slice::from_raw_parts((base + at) as *const u8, expected.len()) };
    if found != expected {
        tracing::warn!("hook: XIAOHU_FACE_NET_HZ left out: title+{at:#x} is not the code expected; the net runs every frame");
        return;
    }
    let _ = PLACED.set((base, table, hz, Instant::now()));
    // SAFETY: as above, and no title code runs yet; the hook has the
    // function's signature.
    match unsafe {
        xiaohu_loader::detour(base + table.queue.rva, table.queue.entry, table.queue.rip_relative, queued as *const () as usize, &QUEUE)
    } {
        Ok(()) => tracing::info!(?hz, "hook: the net for faces at title+{:#x}: each face at most this often a second (None: as the load governor says)", table.queue.rva),
        Err(e) => tracing::warn!("hook: XIAOHU_FACE_NET_HZ left out: title+{:#x} not placed: {e}", table.queue.rva),
    }
}

/// In place of `queue(net, input, output)`: the function, then the job's
/// "done" byte if the face is not due.
extern "system" fn queued(net: usize, input: usize, output: usize) -> u32 {
    // SAFETY: `net` lies inside the face's object, which holds the ticket; the
    // caller writes the new one after this call.
    let last_ticket = unsafe { ((net + face_net::NET_LAST_TICKET) as *const u32).read() };
    // SAFETY: the function as it was, with its three arguments.
    let original: extern "system" fn(usize, usize, usize) -> u32 = unsafe { std::mem::transmute(QUEUE.load(Ordering::Acquire)) };
    let ticket = original(net, input, output);
    let Some((base, table, asked, since)) = PLACED.get() else { return ticket };
    let Some(hz) = xiaohu_gpu::load_governor::rate(xiaohu_gpu::load_governor::Work::Faces, *asked) else { return ticket };
    let period_us = 1_000_000 / u64::from(hz);
    // SAFETY: two dwords of the title's image, which it writes atomically; the
    // function just read both itself.
    let (filling, before) = unsafe {
        (
            (*((base + table.filling) as *const AtomicU32)).load(Ordering::Acquire),
            (*((base + table.tickets_before) as *const AtomicU32)).load(Ordering::Acquire),
        )
    };
    let Some(job) = face_net::job_at(table, filling, before, ticket) else { return ticket };
    let job = base + job;
    // SAFETY: `net` is the argument the function read its first pointer from,
    // and it lies inside the face's object, which holds the place; the job is
    // in the image's list, and this call alone writes it until the lists
    // change over, which the title does when no job is being queued.
    let (model, place, queued_model) = unsafe {
        (
            (net as *const usize).read(),
            ((net + face_net::NET_OUTPUT_PLACE) as *const u32).read(),
            (job as *const usize).read(),
        )
    };
    if queued_model != model {
        return ticket;
    }
    // SAFETY: the count of the other list stays as it is until the lists change
    // over; the places are the title's own table, whose entry for this face the
    // caller has just read for this job (`0x6E9730`).
    let (last_jobs, places, first) = unsafe {
        (
            (*((base + face_net::jobs_of_last_list(table, filling)) as *const AtomicU32)).load(Ordering::Acquire),
            ((base + table.places) as *const u32).read(),
            ((base + table.places + 8) as *const usize).read(),
        )
    };
    if place >= places || first == 0 {
        return ticket;
    }
    // SAFETY: as above; `place` is one of the table's.
    let start = unsafe { ((first + place as usize * face_net::PLACE_SIZE + face_net::PLACE_START) as *const u32).read() };
    let asked_last = face_net::asked_last(before, last_jobs, last_ticket);
    let now_us = since.elapsed().as_micros() as u64;
    let run = match RATE.lock() {
        Ok(mut rate) => rate.runs_now_in_turn((net, model, place, start), asked_last, (filling, before), now_us, period_us, || {
            xiaohu_gpu::turns::may_rest(xiaohu_gpu::turns::Rest::Faces)
        }),
        Err(_) => true,
    };
    if run {
        RAN.fetch_add(1, Ordering::Relaxed);
        return ticket;
    }
    // SAFETY: as above.
    unsafe { (*((job + face_net::JOB_DONE) as *const AtomicU8)).store(1, Ordering::Release) };
    let kept = KEPT.fetch_add(1, Ordering::Relaxed) + 1;
    if kept == 1 || kept.is_multiple_of(1_000) {
        tracing::info!(ran = RAN.load(Ordering::Relaxed), kept, "faces: the net left out for a face that is not due (XIAOHU_FACE_NET_HZ)");
    }
    ticket
}
