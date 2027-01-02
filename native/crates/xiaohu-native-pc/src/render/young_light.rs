//! The light around of a point that has had it for a few frames only is evened out with that round it (`XIAOHU_NATIVE_YOUNG_LIGHT=1`, off by itself; the part
//! `young_light`).
//!
//! Where a car has just been the road has no light of earlier frames. The title shows it this frame's few rays there, and mixes the next ones in one by one:
//! dark grain beside and under what drives for some six frames, in the shade above all, which the upscaler makes larger. Ours in the pack evens out the first
//! of them alone (`shaders/replace/light_nearby.hlsli`, `light_round`); this one goes on to the sixth, less and less (`light_young.hlsli`).
//!
//! It mends a second thing. In a frame at rest ([`super::gather_rest`]) such a point is given light from beside it and a count of 0 frames. The next whole frame
//! finds that, takes it for a light of its own, counts 1 and shows its few rays as they are: the evening out of the first frame never comes. Here it does, for
//! this one goes by the count.
//!
//! The program is the pack's own, made once more with a word (`-DXIAOHU_NATIVE_YOUNG_LIGHT`), and stands in for it ([`super::stand_in`]): no pack has to be
//! made anew, and the part can be held off and let go while the game runs. What it writes is laid out as the pack's, so either may follow the other.
//!
//! Its source is `shaders/programs/34fb51b8a0312e82.young.compute.hlsl`, which says how it is made. The file beside it is empty until somebody does, and then
//! nothing stands in.
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;

use super::gather_rest;
use super::pipelines::Made;
use super::plan::{Plan, Source};
use super::recorder::Recorder;
use super::stand_in::StandIn;
use crate::engine::parts::YOUNG_LIGHT;

const PROGRAM: &[u8] = include_bytes!("../../shaders/programs/34fb51b8a0312e82.young.dxil");
static YOUNG: StandIn = StandIn::new("the light around in its first frames", PROGRAM, gather_rest::MIXING_WANTS);
/// The word that says whether every other point has no light of this frame ([`super::half_gather`]).
const HALVES_AT: u32 = 7;

/// Why it is left out in this run, if so. `rays`: they find something; `steady`: another program is in the pack's place already
/// (`XIAOHU_NATIVE_STEADY_INDIRECT_LIGHT`), which has an evening out of its own.
fn refuses(program: &[u8], rays: bool, steady: bool) -> Option<&'static str> {
    if program.is_empty() {
        Some("shaders/programs/34fb51b8a0312e82.young.dxil was never compiled")
    } else if !rays {
        Some("ray tracing is off, and there our own estimate writes over this light")
    } else if steady {
        Some("XIAOHU_NATIVE_STEADY_INDIRECT_LIGHT or XIAOHU_NATIVE_STEADY_LEAVES is on, whose program is in the same place")
    } else {
        None
    }
}

fn is_there() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| {
        if !YOUNG_LIGHT.wanted() {
            return false;
        }
        let why = refuses(PROGRAM, super::light::rays(), super::renewed::steady_is_on());
        match why {
            Some(why) => YOUNG_LIGHT.is_not(why),
            None => YOUNG_LIGHT.is_there("the light around is evened out in its first six frames, not in the first alone"),
        }
        why.is_none()
    })
}

/// Whether the program of this sum is the one, and ours is to run in its place just now.
pub(super) fn of(hash: u64) -> bool {
    hash == gather_rest::MIXES && is_there() && YOUNG_LIGHT.works()
}

/// Whether the pack tells the program which points have no light. (One made before that word would leave it to chance.)
fn is_told(plan: &Plan) -> bool {
    plan.stages.first().and_then(|stage| stage.words.as_ref()).is_some_and(|words| words.from.contains(&(HALVES_AT, Source::Halves)))
}

impl Recorder {
    /// The mixing's dispatch, put together but not recorded: our program runs.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] and right before the dispatch itself.
    pub(super) unsafe fn evens_young_light(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made) {
        // (Until it is made, which takes a moment on a thread of its own, the pack's runs; and for good where it cannot be.)
        if is_told(&made.plan)
            && let Some(state) = YOUNG.of(&self.shared().device, made)
        {
            // SAFETY: a list of ours with this signature set; the state lives as long as the renderer, for `YOUNG` holds it.
            unsafe { list.SetPipelineState(&state) };
            self.forget_pipeline();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_stands_in_with_rays_and_alone() {
        assert_eq!(refuses(b"DXBC", true, false), None);
        for (program, rays, steady) in [(&b""[..], true, false), (b"DXBC", false, false), (b"DXBC", true, true)] {
            assert!(refuses(program, rays, steady).is_some());
        }
    }

    #[test]
    fn nothing_stands_in_where_nobody_asked() {
        if std::env::var_os("XIAOHU_NATIVE_YOUNG_LIGHT").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            assert!(!of(gather_rest::MIXES));
        }
        assert!(!of(0x2dc3_64df_5d32_78b8), "another program");
    }

    /// (Empty until somebody compiles it.)
    #[test]
    fn our_program_is_one_or_none() {
        assert!(PROGRAM.is_empty() || PROGRAM.starts_with(b"DXBC") && u32::from_le_bytes(PROGRAM[24..28].try_into().unwrap()) as usize == PROGRAM.len());
    }
}
