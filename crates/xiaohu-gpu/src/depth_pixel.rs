//! Mesh pipelines that only write depth get an empty pixel program on Arc A
//! cards (`XIAOHU_DEPTH_ONLY_PIXELS`, on for Alchemist and the graphics of
//! Meteor and Arrow Lake processors under Windows; alias
//! `VICTORY_DEPTH_ONLY_PIXELS`).
//!
//! The title draws its shadow maps with mesh pipelines without a pixel
//! program. D3D12 allows that, but on an Arc A750 (driver 32.0.101.9261) a
//! captured sun shadow map held nothing but the draws that have one (plants):
//! 1,360 draws of buildings, walls and ground had left no depth, so the sun
//! went through walls. With a pixel program bound that reads and writes
//! nothing the depth is the same by definition: such a program neither kills
//! pixels nor changes their depth.
//!
//! The pipeline's name on disk carries [`STATE_MARK`], and the keys of
//! prepared shaders a part of their own, only where this is on.

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::D3D12_SHADER_BYTECODE;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_UNKNOWN};

const NAME: &str = "XIAOHU_DEPTH_ONLY_PIXELS";
const ALIAS: &str = "VICTORY_DEPTH_ONLY_PIXELS";

/// What a pipeline's state description ends with when it has the empty pixel program.
const STATE_MARK: &str = " empty pixels";

/// As asked, else on for a card of this maker and device that needs it, not under Wine.
fn on_for(asked: Option<&str>, vendor: u32, device_id: u32, wine: bool) -> bool {
    crate::intelgen::parse_intel_bool_val(asked, !wine && crate::host::is_xe_hpg_device(vendor, device_id))
}

/// [`on_for`] on the card of this run. Asks the adapter, not the device made on it, so that the
/// keys made before there is one come out the same.
fn on_here(asked: Option<&str>) -> bool {
    let (vendor, device_id) = crate::dxgi::selected_adapter().map_or((0, 0), |a| (a.vendor_id, a.device_id));
    on_for(asked, vendor, device_id, crate::host::on_wine())
}

/// Whether depth-only mesh pipelines get the empty pixel program in this run.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var(NAME)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var(ALIAS).ok());
        let on = on_here(asked.as_deref());
        if on {
            tracing::info!(
                "pipelines: mesh pipelines that only write depth get an empty pixel program \
                 (XIAOHU_DEPTH_ONLY_PIXELS=0 leaves them without)"
            );
        }
        on
    })
}

/// Whether a mesh pipeline of `stages` stages with depth format `depth` gets it: one without a
/// pixel program that has a depth target.
fn takes(on: bool, stages: usize, depth: DXGI_FORMAT) -> bool {
    on && stages == 1 && depth != DXGI_FORMAT_UNKNOWN
}

/// [`takes`] in this run.
pub(crate) fn taken_by(stages: usize, depth: DXGI_FORMAT) -> bool {
    takes(stages == 1 && on(), stages, depth)
}

/// A pipeline's state description, marked where it has the empty pixel program (`taken`).
pub(crate) fn described(state: std::borrow::Cow<'_, str>, taken: bool) -> std::borrow::Cow<'_, str> {
    if !taken {
        return state;
    }
    let mut owned = state.into_owned();
    owned.push_str(STATE_MARK);
    std::borrow::Cow::Owned(owned)
}

/// The empty pixel program, made once by the translator's own writer.
pub(crate) fn code() -> D3D12_SHADER_BYTECODE {
    static CODE: OnceLock<Vec<u8>> = OnceLock::new();
    let code = CODE.get_or_init(xiaohu_shader::emit::host::empty_ps);
    D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() }
}

/// What the key of prepared shaders adds: nothing where this is off, so that the key of every
/// other PC stays as it was.
#[must_use]
pub fn key_part(xiaohu: Option<&str>, victory: Option<&str>) -> Option<&'static str> {
    let asked = xiaohu.filter(|v| !v.trim().is_empty()).or(victory);
    on_here(asked).then_some("depth_only_pixels=1\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_D32_FLOAT;

    #[test]
    fn on_for_arc_a_cards_under_windows_only_unless_asked() {
        const INTEL: u32 = 0x8086;
        for a_card in [0x56a0, 0x56a1, 0x56a2, 0x56a5, 0x7d55] {
            assert!(on_for(None, INTEL, a_card, false), "{a_card:#x}");
            assert!(on_for(Some(""), INTEL, a_card, false), "{a_card:#x}");
            assert!(!on_for(None, INTEL, a_card, true), "{a_card:#x} under Wine");
            assert!(!on_for(Some("0"), INTEL, a_card, false), "{a_card:#x} asked off");
        }
        for (vendor, device_id) in [(INTEL, 0xe20b), (INTEL, 0x64a0), (0x10de, 0x2786), (0x1002, 0x7590), (0, 0)] {
            assert!(!on_for(None, vendor, device_id, false), "{vendor:#x} {device_id:#x}");
            assert!(on_for(Some("1"), vendor, device_id, false), "{vendor:#x} {device_id:#x} asked on");
        }
    }

    #[test]
    fn only_a_pipeline_with_depth_and_no_pixel_program_takes_it() {
        assert!(takes(true, 1, DXGI_FORMAT_D32_FLOAT));
        assert!(!takes(true, 2, DXGI_FORMAT_D32_FLOAT), "has a pixel program");
        assert!(!takes(true, 1, DXGI_FORMAT_UNKNOWN), "writes no depth");
        assert!(!takes(false, 1, DXGI_FORMAT_D32_FLOAT), "off");
    }

    #[test]
    fn the_name_on_disk_changes_only_where_it_is_taken() {
        use std::borrow::Cow;
        assert_eq!(described(Cow::Borrowed("state"), false), "state");
        assert_eq!(described(Cow::Borrowed("state"), true), "state empty pixels");
    }

    #[test]
    fn the_program_is_a_container_the_debug_layer_would_take() {
        let code = code();
        assert!(code.BytecodeLength > 32);
        // SAFETY: `code` points at the bytes a static holds.
        let bytes = unsafe { std::slice::from_raw_parts(code.pShaderBytecode.cast::<u8>(), code.BytecodeLength) };
        assert_eq!(&bytes[..4], b"DXBC");
        assert!(bytes[4..20].iter().any(|&b| b != 0), "its digest is set");
    }
}
