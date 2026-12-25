//! Prepare device-wide objects during startup, before there is a title command list.
use std::sync::OnceLock;

pub(crate) fn prepare(mvfg_offered: bool) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !crate::perf_flags::prewarm_enabled(
        &ENABLED,
        "XIAOHU_UPSCALER_PREWARM",
        "prepare MVFG and sharpening pipelines at startup",
    ) {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    let started = std::time::Instant::now();
    if mvfg_offered {
        if let Err(reason) = crate::dlssfg::prewarm_first_present(host) {
            tracing::warn!(%reason, "frame generation startup preparation failed");
        }
        if let Err(reason) = crate::mvfg::prewarm(&host.device) {
            tracing::warn!(%reason, "MVFG startup preparation failed");
        }
    }
    if let Err(reason) = crate::sharpen::prewarm(&host.device) {
        tracing::warn!(%reason, "sharpening startup preparation failed");
    }
    if let Err(reason) = crate::upscale_sanitize::prewarm(&host.device) {
        tracing::warn!(%reason, "upscaler sanitize startup preparation failed");
    }
    tracing::info!(ms = started.elapsed().as_millis() as u64, "upscaler startup preparation finished");
}

/// Whether [`behind_loading`] is on (`XIAOHU_PASSES_AHEAD`, default on).
fn passes_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_alias(
        &ON,
        "XIAOHU_PASSES_AHEAD",
        "VICTORY_PASSES_AHEAD",
        "sharpening and the light's stand-in are made while the world loads, not in its first frame",
    )
}

/// NVIDIA cards alone: elsewhere no compile of ours is added beside the ones
/// the start makes (Intel's compiler takes one at a time, AMD's has crashed
/// under load), and the passes are made at their first use as before.
fn wanted_on(vendor: u32) -> bool {
    vendor == crate::hwrt_policy::NVIDIA_VENDOR_ID
}

/// Makes the passes a recording thread would else compile in the world's
/// first frames, or in play when the menu turns them on, on a thread of their
/// own, once: the sharpening (a median of 263 ms in 11 logs) and, without ray
/// tracing, the stand-in for the indirect light (278 ms in 8). Called while the
/// world loads, when the settings and the ray tracing choice are long made.
pub(crate) fn behind_loading() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // (No thread of the driver's at work when a test's process ends.)
        if cfg!(test) || !wanted_on(crate::intelgen::rules_vendor(crate::host::host_vendor())) || !passes_ahead() {
            return;
        }
        let spawned = std::thread::Builder::new().name("xiaohu-passes-ahead".into()).spawn(|| {
            let Some(host) = crate::host::host() else { return };
            let started = std::time::Instant::now();
            let light = crate::ambient::prewarm();
            let light_ms = started.elapsed().as_millis() as u64;
            let sharpening = crate::sharpen::prewarm(&host.device)
                .inspect_err(|error| tracing::warn!(%error, "sharpening not made ahead; it is made at its first use"))
                .is_ok();
            tracing::info!(
                light,
                light_ms,
                sharpening,
                ms = started.elapsed().as_millis() as u64,
                "passes of ours made while the world loads (XIAOHU_PASSES_AHEAD=0: at their first use)"
            );
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "no thread to make passes ahead; each is made at its first use");
        }
    });
}

/// Only publish successful speculative work. A transient startup failure must leave
/// first use free to try again with its normal failure reporting and fallback.
pub(crate) fn publish<T, E>(slot: &OnceLock<T>, make: impl FnOnce() -> Result<T, E>) -> Result<(), E> {
    if slot.get().is_none() {
        let _ = slot.set(make()?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_are_made_ahead_on_nvidia_alone() {
        assert!(wanted_on(0x10de));
        assert!(!wanted_on(0x1002));
        assert!(!wanted_on(0x8086));
        assert!(!wanted_on(0), "a vendor nobody knows yet");
    }

    #[test]
    fn startup_failure_leaves_first_use_free_to_retry() {
        let slot = OnceLock::new();
        assert_eq!(publish(&slot, || Err("out of memory")), Err("out of memory"));
        assert_eq!(slot.get(), None);
        assert_eq!(*slot.get_or_init(|| 42), 42);
    }

    #[test]
    fn startup_success_is_reused_by_first_use_and_repeated_prepare() {
        let slot = OnceLock::new();
        publish(&slot, || Ok::<_, ()>(42)).unwrap();
        publish(&slot, || -> Result<_, ()> { panic!("already prepared") }).unwrap();
        assert_eq!(*slot.get_or_init(|| panic!("already prepared")), 42);
    }
}
