//! `XIAOHU_RT_BIG_BATCHES`: the title hands over up to 64 ray-tracing bottom
//! levels in one call, not 16 (`xiaohu_game::bvh_batch` has why). Off, no byte
//! of the title is touched.

use xiaohu_game::bvh_batch;
use xiaohu_game::weather::PatchOutcome;

/// Changes the sites if the switch asks for it, the build is one we have them
/// for and the title's calls into its builder come to us. Call after the
/// builder's hooks and before the title runs.
pub fn install(blake3_hex: &str, base: usize, size: usize) {
    if xiaohu_core::switch::asked_either("XIAOHU_RT_BIG_BATCHES", "VICTORY_RT_BIG_BATCHES") != Some(true) {
        return;
    }
    if !xiaohu_gpu::bvh::is_hooked() || !xiaohu_shader::emit::hw_rt() {
        tracing::info!("hook: XIAOHU_RT_BIG_BATCHES left out: no ray tracing on the host");
        return;
    }
    let Some(sites) = bvh_batch::build(blake3_hex) else {
        tracing::warn!("hook: XIAOHU_RT_BIG_BATCHES left out: no sites for this build");
        return;
    };
    // SAFETY: the mapped title image of `size` bytes at `base`; no title thread runs yet.
    match unsafe { xiaohu_game::weather::apply(base, size, sites) } {
        PatchOutcome::Applied => tracing::info!(
            most = bvh_batch::BIG_BATCH,
            title = bvh_batch::TITLE_BATCH,
            "hook: XIAOHU_RT_BIG_BATCHES: more ray-tracing bottom levels in one call"
        ),
        PatchOutcome::Differs => {
            tracing::warn!("hook: XIAOHU_RT_BIG_BATCHES left out: not the code expected (nothing written)");
        }
        PatchOutcome::Failed(why) => {
            tracing::warn!("hook: XIAOHU_RT_BIG_BATCHES left out (put back): {why}");
        }
    }
}
