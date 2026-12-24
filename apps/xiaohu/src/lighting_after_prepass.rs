//! Give the worker that just signalled the depth prepass first claim on queued lighting.
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

const TITLE_HASH: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const JOBS: usize = 0x9C3_BE60;
const STRIDE: usize = 0x30;
const CAP: usize = 128;
static BASE: AtomicUsize = AtomicUsize::new(0);
thread_local! { static POPPED_PREPASS: Cell<bool> = const { Cell::new(false) }; }

pub fn install(hash: &str, base: usize) {
    if !hash.eq_ignore_ascii_case(TITLE_HASH)
        || !xiaohu_core::switch::opt_in("XIAOHU_LIGHTING_AFTER_PREPASS")
    {
        return;
    }
    // Its pop_lock has the same call, and orders the ready jobs itself.
    if crate::subrender::split_recording() {
        tracing::warn!("XIAOHU_LIGHTING_AFTER_PREPASS is left out: split recording (XIAOHU_REA_SCHED) is on and owns the same call");
        return;
    }
    BASE.store(base, Ordering::Release);
    // Only the worker's lock call immediately before its pop. Coordinator
    // enqueues, signals, joins and submits continue through native code.
    let patch = unsafe {
        xiaohu_loader::call_site(
            base + 0x43C_42AC,
            &[0xE8, 0x8F, 0x73, 0xAD, 0],
            worker_lock as *const () as usize,
        )
    };
    match patch {
        Ok(()) => tracing::info!("lighting after depth prepass enabled"),
        Err(e) => tracing::warn!("lighting after depth prepass hook unavailable: {e}"),
    }
}

// The job pointers come from the native queue under its mutex. The title
// initializes the phase number before publishing the pointer.
unsafe fn phase(job: usize) -> u32 {
    unsafe { ((job + 8) as *const u32).read() }
}

extern "system" fn worker_lock(mutex: usize) -> usize {
    let base = BASE.load(Ordering::Acquire);
    let lock: extern "system" fn(usize) -> usize =
        unsafe { std::mem::transmute(base + 0x4E9_B640) };
    let result = lock(mutex);
    // The native pop increments head (mod 128), takes that slot and unlocks.
    // Between two pops on this thread it finishes the job and signals its
    // done event. A null sentinel clears the flag before the next batch.
    unsafe {
        let ring = &mut *((base + 0x9C3_BA30) as *mut [usize; CAP]);
        let head = ((base + 0x9C3_BE4C) as *const u32).read() as usize;
        let count = ((base + 0x9C3_BE50) as *const u32).read() as usize;
        let front = (head + 1) % CAP;
        POPPED_PREPASS.with(|last| {
            if last.replace(false) && (2..=CAP).contains(&count) {
                promote(base + JOBS, ring, front, count);
            }
            let next = ring[front];
            last.set(next != 0 && phase(next) == 65);
        });
    }
    result
}

// SAFETY: the caller holds the native queue lock, and jobs points to the
// batch's fixed array. Only phase numbers and queued phase records are read.
unsafe fn promote(jobs: usize, ring: &mut [usize; CAP], front: usize, count: usize) {
    // A sentinel proves that all jobs in this batch have been published.
    if ring[(front + count - 1) % CAP] != 0 {
        return;
    }
    let queued = (0..count)
        .take_while(|i| ring[(front + i) % CAP] != 0)
        .count();
    // Two queued stop tokens guarantee another worker for earlier slots
    // if lighting has to wait for the coordinator to grant pages.
    if queued < 2 || count - queued < 2 {
        return;
    }
    // All earlier pops were FIFO until this batch's unique prepass ended.
    // The last real queue entry thus bounds the initialized job slots.
    let last_job = ring[(front + queued - 1) % CAP];
    let Some(offset) = last_job.checked_sub(jobs) else {
        return;
    };
    if offset % STRIDE != 0 || offset / STRIDE >= CAP {
        return;
    }
    let prepasses = (0..=offset / STRIDE)
        .filter(|i| unsafe { phase(jobs + i * STRIDE) } == 65)
        .take(2)
        .count();
    if prepasses != 1 {
        return;
    }
    for i in 0..queued {
        let job = ring[(front + i) % CAP];
        if unsafe { phase(job) } != 1 {
            continue;
        }
        // phase+0 is the native prerequisite pointer. Never move a
        // lighting job with an outstanding or unknown prerequisite.
        let record = unsafe { (job as *const usize).read() };
        if i == 0 || record == 0 || unsafe { (record as *const usize).read() } != 0 {
            return;
        }
        for j in (1..=i).rev() {
            ring[(front + j) % CAP] = ring[(front + j - 1) % CAP];
        }
        ring[front] = job;
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_requires_a_single_prepass_ready_lighting_and_two_workers() {
        // Mirror the six native words per job with initialized, aligned storage.
        for (extra_prepass, prerequisite, stop_tokens, expected) in [
            (false, 0usize, 2, true),
            (true, 0, 2, false),
            (false, 1, 2, false),
            (false, 0, 1, false),
            (false, 0, 0, false),
        ] {
            let mut jobs = [[0usize; 6]; 6];
            let base = jobs.as_ptr() as usize;
            for (job, id) in
                jobs.iter_mut()
                    .zip([65, if extra_prepass { 65 } else { 3 }, 4, 5, 1, 6])
            {
                job[0] = &prerequisite as *const usize as usize;
                job[1] = id;
            }
            let front = CAP - 1;
            let mut ring = [0usize; CAP];
            let pending = [
                base + 2 * STRIDE,
                base + 3 * STRIDE,
                base + 4 * STRIDE,
                base + 5 * STRIDE,
            ];
            for (i, job) in pending.iter().enumerate() {
                ring[(front + i) % CAP] = *job;
            }
            let original = ring;
            unsafe { promote(base, &mut ring, front, pending.len() + stop_tokens) };
            let mut want = original;
            if expected {
                want[front] = pending[2];
                want[0] = pending[0];
                want[1] = pending[1];
            }
            assert_eq!(ring, want);
        }
    }

    #[test]
    fn first_lighting_controls_handoff_at_every_ring_position() {
        let ready = 0usize;
        let blocked = 1usize;
        let ready_record = &ready as *const usize as usize;
        let blocked_record = &blocked as *const usize as usize;

        // Slot zero was consumed. Both lighting slots in the pending suffix
        // have distinct job pointers, even when they share a ready record.
        for (consumed, first_record, order) in [
            (65, ready_record, [2, 1, 3, 4]),
            (65, blocked_record, [1, 2, 3, 4]),
            (65, 0, [1, 2, 3, 4]),
            (7, ready_record, [1, 2, 3, 4]),
        ] {
            let mut jobs = [[0usize; STRIDE / std::mem::size_of::<usize>()]; 5];
            for (job, phase) in jobs.iter_mut().zip([consumed, 8, 1, 1, 9]) {
                job[0] = ready_record;
                job[1] = phase;
            }
            jobs[2][0] = first_record;
            let base = jobs.as_ptr() as usize;
            for front in 0..CAP {
                // Inactive slots retain a valid stale pointer. Comparing the
                // whole ring also checks those slots and both stop tokens.
                let mut ring = [base; CAP];
                let mut expected = ring;
                for (i, slot) in order.into_iter().enumerate() {
                    ring[(front + i) % CAP] = base + (i + 1) * STRIDE;
                    expected[(front + i) % CAP] = base + slot * STRIDE;
                }
                for i in [4, 5] {
                    ring[(front + i) % CAP] = 0;
                    expected[(front + i) % CAP] = 0;
                }
                unsafe { promote(base, &mut ring, front, 6) };
                assert_eq!(
                    ring, expected,
                    "front={front}, consumed={consumed}, first_record={first_record}"
                );
            }
        }
    }
}
