//! Samples two direct calls in the retail lighting callback. Both use a recorder
//! loaded from the worker TLS slot. Their common binding helper (+0x4fa8620)
//! writes a binding and ORs dirty bits. Capturing all four possible slots also
//! covers the first helper's runtime slot selection (resource byte & 3).
use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use windows_sys::Win32::System::{
    Diagnostics::Debug::ReadProcessMemory,
    Threading::{GetCurrentProcess, GetCurrentThreadId},
};

static BASE: AtomicUsize = AtomicUsize::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static ARMED: AtomicBool = AtomicBool::new(false);
static COMPLETE: Mutex<Option<(u32, Observation, Observation)>> = Mutex::new(None);

#[derive(Clone, Copy, Debug)]
struct Observation {
    recorder: usize,
    // Each snapshot is (dirty bits, binding slots 0..3). None means unreadable.
    before: (Option<u64>, Option<[u64; 4]>),
    after: (Option<u64>, Option<[u64; 4]>),
}

thread_local! {
    static FIRST: Cell<Option<Observation>> = const { Cell::new(None) };
}

fn read<const N: usize>(address: usize) -> Option<[u64; N]> {
    let mut words = [0u64; N];
    let size = std::mem::size_of_val(&words);
    let mut copied = 0;
    // Copy through the OS: a changing or inaccessible source must not fault
    // the title, and a partial read must never be reported as a zero binding.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const _,
            words.as_mut_ptr().cast(),
            size,
            &mut copied,
        )
    };
    (ok != 0 && copied == size).then_some(words)
}

fn state(recorder: usize) -> (Option<u64>, Option<[u64; 4]>) {
    (
        read::<1>(recorder.wrapping_add(0x20)).map(|v| v[0]),
        read(recorder.wrapping_add(0x32160)),
    )
}

extern "system" fn bind(recorder: usize, index: i32) {
    // SAFETY: exact retail call +0x15b4ce2 supplies RCX and EDX. The callee
    // tail-calls +0x4fa8620 and the caller overwrites RAX immediately.
    let original: extern "system" fn(usize, i32) =
        unsafe { std::mem::transmute(BASE.load(Ordering::Acquire) + 0x52d22e0) };
    if !ACTIVE.load(Ordering::Acquire) {
        return original(recorder, index);
    }
    // Re-entry between the two sites invalidates the older pending sample.
    FIRST.set(None);
    let before = ARMED.swap(false, Ordering::Relaxed).then(|| state(recorder));
    original(recorder, index);
    if let Some(before) = before {
        FIRST.set(Some(Observation {
            recorder,
            before,
            after: state(recorder),
        }));
    }
}

extern "system" fn clear(recorder: usize) {
    // SAFETY: exact retail call +0x15b4d45 takes RCX alone and ignores its return.
    let original: extern "system" fn(usize) =
        unsafe { std::mem::transmute(BASE.load(Ordering::Acquire) + 0x4fa7ab0) };
    if !ACTIVE.load(Ordering::Acquire) {
        return original(recorder);
    }
    let first = FIRST.take();
    let before = first.map(|_| state(recorder));
    original(recorder);
    if let (Some(first), Some(before)) = (first, before) {
        let second = Observation {
            recorder,
            before,
            after: state(recorder),
        };
        if let Ok(mut slot) = COMPLETE.try_lock() {
            *slot = Some((unsafe { GetCurrentThreadId() }, first, second));
        }
    }
}

// SAFETY: site points at five readable bytes.
unsafe fn matches_site(site: *const u8, expected: &[u8; 5]) -> bool {
    unsafe { std::slice::from_raw_parts(site, 5) == expected }
}

#[cfg(test)]
#[test]
fn preflight_checks_the_whole_call() {
    let actual = [0xe8, 0, 1, 2, 3];
    assert!(unsafe { matches_site(actual.as_ptr(), &actual) });
    assert!(!unsafe { matches_site(actual.as_ptr(), &[0xe8, 0, 1, 2, 4]) });
}

pub fn install(hash: &str, base: usize) {
    if !xiaohu_gpu::diag_p1_ops() || hash != crate::hooks::RETAIL_BUILD {
        return;
    }
    // Its first_rt has the first of the two calls below.
    if crate::subrender::split_recording() {
        tracing::warn!("XIAOHU_DIAG_P1_OPS is left out: split recording (XIAOHU_REA_SCHED) is on and owns one of the same calls");
        return;
    }
    BASE.store(base, Ordering::Release);
    let sites = [
        (
            0x15b4ce2,
            [0xe8, 0xf9, 0xd5, 0xd1, 0x03],
            bind as *const () as usize,
        ),
        (
            0x15b4d45,
            [0xe8, 0x66, 0x2d, 0x9f, 0x03],
            clear as *const () as usize,
        ),
    ];
    if !sites.iter().all(|(site, bytes, _)| {
        // SAFETY: the hash identifies the mapped retail image before title startup.
        unsafe { matches_site((base + *site) as *const u8, bytes) }
    }) {
        tracing::warn!("P1 sampling call sites differ from the retail image");
        return;
    }
    for (site, bytes, hook) in sites {
        // SAFETY: checked retail build, loader verifies call bytes before startup.
        if let Err(error) = unsafe { xiaohu_loader::call_site(base + site, &bytes, hook) } {
            tracing::warn!(%error, site, "P1 operation sampling unavailable");
            return;
        }
    }
    let result = std::thread::Builder::new().name("p1-ops".into()).spawn(|| loop {
        ARMED.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_secs(1));
        let sample = COMPLETE.lock().unwrap().take();
        if let Some((tid, a, b)) = sample {
            tracing::info!(tid, bind_owner = a.recorder, bind_index = 1, bind_in = ?a.before,
                bind_out = ?a.after, clear_owner = b.recorder, clear_in = ?b.before, clear_out = ?b.after,
                "P1 operation sample");
        }
    });
    match result {
        Ok(_) => ACTIVE.store(true, Ordering::Release),
        Err(error) => tracing::warn!(%error, "P1 operation sampler unavailable"),
    }
}
