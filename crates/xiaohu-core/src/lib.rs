//! Shared plumbing for every xiaohu crate and tool.
//!
//! * [`agility`]: Direct3D 12 runtimes, the Agility SDK's and Windows' own,
//!   and the one a test program that makes devices runs on.
//! * [`commit`]: Windows' commit limit: refusals recorded for the crash
//!   report, and the messages that say them.
//! * [`config`]: where the user's files live (never inside the repository).
//! * [`console_pace`]: one switch for five that let hidden work run 30 times
//!   a second.
//! * [`few_cores`]: fewer threads of ours on a PC with few cores.
//! * [`host_files`]: files another program holds, read-only copies, long paths.
//! * [`policy`]: the runtime half of rule #1, refusing to write
//!   game-derived data into the source tree.
//! * [`logging`]: one tracing setup for all binaries.
//! * [`out`]: console lines that do not panic when they cannot be written.
//! * [`runinfo`]: facts about the run that the log's summaries repeat.
//! * [`upscale`]: the render size while an upscaler answers, on the title's grid.

pub mod agility;
pub mod commit;
pub mod config;
pub mod console_pace;
pub mod critical_threads;
pub mod few_cores;
pub mod guests;
pub mod host_call;
pub mod host_files;
pub mod i18n;
pub mod logging;
pub mod menu_defaults;
pub mod mod_api;
pub mod out;
pub mod pad;
pub mod pipeline_in_flight;
pub mod policy;
pub mod queue_beside;
pub mod runinfo;
pub mod sim_pc;
pub mod switch;
#[cfg(any(test, feature = "test-support"))]
pub mod test_home;
pub mod threads;
pub mod tune;
pub mod version;
pub mod upscale;

pub use config::Config;
pub use policy::{PolicyError, ensure_outside_repo};
pub use version::VERSION;

/// Native ultrawide output selected and verified by the runner before GPU startup.
pub static NATIVE_OUTPUT: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
