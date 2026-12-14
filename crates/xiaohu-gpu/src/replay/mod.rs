//! Deterministic compute replay lab (`XIAOHU_REPLAY_CAPTURE`,
//! `XIAOHU_REPLAY_CAPTURE_FRAME`, and `victory.exe replay-compute`).
//!
//! Captures the compute dispatches of a single frame (program containers,
//! dispatch dimensions, root constants, bound buffers/textures before dispatch,
//! and UAV outputs after dispatch) into a versioned `XRC1` bundle so shader
//! translation changes can be proven bit-exact and timed offline on D3D12
//! without launching the title.

pub mod format;
mod capture;
mod runner;

pub use capture::init_replay_capture;
pub(crate) use capture::{
    DispatchInput, ReplayToken, after, before, is_capturing, is_enabled, on_present, submitted,
};
pub use runner::{
    ByteDiff, ProgramReport, ReplayOptions, ReplayReport, format_report, run_cli, run_replay,
};
