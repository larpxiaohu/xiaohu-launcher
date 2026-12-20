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
