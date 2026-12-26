//! Our implementation of the Xbox system API surface.
//!
//! A title imports from three kinds of DLLs, and each gets its own policy:
//!
//! | kind | examples | handled by |
//! |------|----------|------------|
//! | Windows API sets the console shares with PC | `api-ms-win-core-synch-*`, `ws2_32.dll` | host pass-through, overridden here where console behaviour differs (paths, memory) |
//! | console-only system APIs | `xgameruntime.dll`, `xmem.dll`, `d3d12_xs.dll` | implemented here, in [`modules`] |
//! | anything else | | an unimplemented-import stub from the loader |
//!
//! Resolution order for every import: an implementation in [`modules`],
//! then the host if [`HostPolicy`] allows that DLL, then `Missing`.

/// Asserts a struct's size and field offsets against the Xbox console ABI.
#[cfg(test)]
macro_rules! assert_layout {
    ($t:ty, $size:expr, { $($field:ident: $offset:expr),* $(,)? }) => {{
        assert_eq!(::core::mem::size_of::<$t>(), $size, "size of {}", stringify!($t));
        $(
            assert_eq!(
                ::core::mem::offset_of!($t, $field),
                $offset,
                "{}.{}",
                stringify!($t),
                stringify!($field)
            );
        )*
    }};
}

/// `println!` and `eprintln!` for this crate, over `xiaohu_core::out`: the
/// standard ones panic when the write fails (a closed pipe, a full disk),
/// which from a hook the title calls ends the game. Defined before the
/// modules, so every one of them says its lines through these. (Tests
/// keep the standard ones, whose lines the test harness captures.)
#[cfg(not(test))]
macro_rules! println {
    ($($line:tt)*) => {
        ::xiaohu_core::out::stdout(format_args!($($line)*))
    };
}
// (In some builds only the tests say a line to the standard error.)
#[cfg(not(test))]
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($line:tt)*) => {
        ::xiaohu_core::out::stderr(format_args!($($line)*))
    };
}

pub mod achievements;
pub mod fast_detail;
pub mod firstperson;
pub mod fresh_autosave;
pub mod fov;
pub mod gameclock;
mod movesteps;
pub mod title_limits;
pub mod title_presets;
mod host;
pub mod moment_feed;
pub mod one_game;
pub mod phone_photos;
pub mod mousehook;
#[cfg(windows)]
pub mod mod_audio;
pub mod screenfx;
pub mod sunreach;
pub mod modules;
pub mod inputnames;
pub mod inputrules;
mod registry;
mod export_counts;
pub mod playthroughs;
pub mod playtime;
pub mod first_move;
pub mod rainrange;
pub mod namehash;
pub mod runtime;
pub mod save_wait;
mod long_frame;
pub mod mapmouse;
pub mod memcheck;
pub mod saved_place;
pub mod scriptevents;
pub mod settings;
pub mod hair_shadows;
pub mod water_order;
pub mod spatial_fallback;
pub mod vehicle;
mod process_memory;
pub mod weather;
pub mod xbox_triggers;
pub mod actionnames;

pub use host::HostPolicy;
pub use registry::{HleExport, HleModule, registry};
pub use xiaohu_gpu::bvh;
pub use xiaohu_gpu::cardmem;
pub use xiaohu_gpu::cardzones;
pub use xiaohu_gpu::hwrt_policy;
pub use xiaohu_gpu::dlss;
pub use xiaohu_gpu::dlss_rr;
pub use xiaohu_gpu::dlssfg;
pub use xiaohu_gpu::framewarp;
pub use xiaohu_gpu::mfg;
pub use xiaohu_gpu::ffx;
pub use xiaohu_gpu::fsr;
pub use xiaohu_gpu::xess;
pub use xiaohu_gpu::sharpen;
pub use xiaohu_gpu::slfg;
pub use xiaohu_gpu::console;
pub use xiaohu_gpu::overlap;
pub use xiaohu_gpu::copyback;
pub use xiaohu_gpu::descriptor::translate_as_host;
pub use xiaohu_gpu::antilag2;
pub use xiaohu_gpu::reflex;
pub use xiaohu_gpu::xell;
pub use xiaohu_gpu::{
    fence::{
        AddressWaiterGuard, has_wait_on_address,
        register_address_waiter as register_fence_address_waiter, wait_on_address,
        write_wakes as fence_write_wakes,
    },
    fence_wake_direct, hitch_fence_wait, opt_fence_wait,
};
pub use modules::xmem::alias_pool_pages;
pub use xiaohu_gpu::title_wc_heap;
pub use xiaohu_gpu::wcdemand;
pub use xiaohu_gpu::descriptor::view_slot_freed;
pub use xiaohu_gpu::descriptor::view_slot_freeing;
pub use xiaohu_gpu::heapfeed;
pub use xiaohu_gpu::mips;
pub use xiaohu_gpu::slotfree;
#[cfg(feature = "diagnostics")]
pub use xiaohu_gpu::tableslots;
pub use xiaohu_gpu::rootsize;
pub use xiaohu_gpu::pager;
pub use xiaohu_gpu::pieces;
pub use xiaohu_gpu::streamed;
pub use xiaohu_gpu::tablefill;
pub use xiaohu_gpu::texevents;
pub use xiaohu_gpu::wcheap;

use xiaohu_loader::{ImportResolver, Provenance, Resolution};
use xiaohu_pe::ImportSymbol;

/// Resolves a title's imports against our runtime and the host.
#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        HleResolver { host }
    }

    /// Where an import would come from, without binding anything.
    pub fn classify(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(dll, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        // Ordinal imports look up `#n`.
        if let Some(address) = registry::lookup(dll, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        match self.host.resolve(dll, symbol) {
            Some(address) => Resolution::Found {
                address,
                provenance: Provenance::Host,
            },
            None => Resolution::Missing,
        }
    }
}

/// A hook's after stub (`mapmouse`, `vehicle`, `mousehook`) ran on a thread
/// with no call of the hooked function pending: the return address it would
/// put back is lost, so the title cannot go on. Said in the log and the
/// crash log before the process ends (`abort` runs no handler that would
/// write either, and a report of a silent exit has nothing to go on).
pub(crate) fn hook_return_lost(hook: &str) -> ! {
    let text = hook_return_lost_text(hook, std::thread::current().name());
    tracing::error!("{text}");
    xiaohu_loader::log_crash(&text);
    std::process::abort();
}

fn hook_return_lost_text(hook: &str, thread: Option<&str>) -> String {
    format!(
        "xiaohu: {hook} returned on thread {} with no call of it pending (its return address is lost); ending",
        thread.unwrap_or("?")
    )
}

#[cfg(test)]
mod hook_return_lost_tests {
    #[test]
    fn the_crash_log_names_the_hook_and_the_thread() {
        let text = super::hook_return_lost_text("the map camera hook", Some("title 7"));
        assert!(
            text.starts_with("xiaohu: the map camera hook returned on thread title 7 "),
            "{text}"
        );
        assert!(super::hook_return_lost_text("x", None).contains("thread ?"));
    }
}

#[cfg(test)]
mod hitch_all_switches_tests {
    #[test]
    fn hitch_switch_defaults() {
        const CHILD: &str = "XIAOHU_TEST_HITCH_ALL_DEFAULTS";
        const SWITCHES: [&str; 9] = [
            "XIAOHU_ALLOC_OFF_FRAME",
            "VICTORY_ALLOC_OFF_FRAME",
            "XIAOHU_SHARED_BUF_POOL",
            "VICTORY_SHARED_BUF_POOL",
            "XIAOHU_HEAP_PASS_PRERESOLVE",
            "XIAOHU_FILE_READ_FAST",
            "XIAOHU_ASYNC_PAGING",
            "XIAOHU_FENCE_WAKE_DIRECT",
            "XIAOHU_PIPELINE_AHEAD",
        ];

        if std::env::var(CHILD).as_deref() != Ok("1") {
            let test = std::thread::current().name().unwrap().to_owned();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &test]).env(CHILD, "1");
            for var in SWITCHES {
                child.env_remove(var);
            }
            assert!(
                child.status().unwrap().success(),
                "child process verifying the hitch switch defaults failed"
            );
            return;
        }

        for var in SWITCHES {
            assert!(
                std::env::var_os(var).is_none(),
                "{var} should be unset in default verification child"
            );
        }

        // Fresh process:
        // - XIAOHU_FILE_READ_FAST (3.2.3), XIAOHU_ASYNC_PAGING (3.2.4), and XIAOHU_SHARED_BUF_POOL are ON by default.
        // - XIAOHU_ALLOC_OFF_FRAME defaults to auto: OFF before adapter resolution or at <= 8 GB, ON at >= 10 GB (>= 9,216 MiB).
        // - XIAOHU_HEAP_PASS_PRERESOLVE is ON by default since 3.3.8; XIAOHU_FENCE_WAKE_DIRECT and XIAOHU_PIPELINE_AHEAD stay OFF.
        assert!(
            !xiaohu_gpu::alloc_off_frame(),
            "XIAOHU_ALLOC_OFF_FRAME must stay off before adapter VRAM resolution"
        );
        assert_eq!(
            xiaohu_gpu::decide_alloc_off_frame(None, Some(6_144)),
            (false, xiaohu_gpu::AllocOffFrameReason::AutoVramUnder10Gb),
            "XIAOHU_ALLOC_OFF_FRAME must resolve off by default on 6 GB cards"
        );
        assert_eq!(
            xiaohu_gpu::decide_alloc_off_frame(None, Some(8_192)),
            (false, xiaohu_gpu::AllocOffFrameReason::AutoVramUnder10Gb),
            "XIAOHU_ALLOC_OFF_FRAME must resolve off by default on 8 GB cards"
        );
        assert_eq!(
            xiaohu_gpu::decide_alloc_off_frame(None, Some(10_240)),
            (true, xiaohu_gpu::AllocOffFrameReason::AutoVramAtLeast10Gb),
            "XIAOHU_ALLOC_OFF_FRAME must resolve ON by default on 10 GB cards"
        );
        xiaohu_gpu::init_alloc_off_frame();
        assert!(
            xiaohu_gpu::resolve_alloc_off_frame(Some(12_288)),
            "XIAOHU_ALLOC_OFF_FRAME must resolve ON by default on 12 GB cards"
        );
        assert!(
            xiaohu_gpu::alloc_off_frame(),
            "XIAOHU_ALLOC_OFF_FRAME must stay ON after >= 10 GB resolution"
        );
        xiaohu_gpu::init_shared_buf_pool();
        assert!(
            xiaohu_gpu::shared_buf_pool(),
            "XIAOHU_SHARED_BUF_POOL must resolve ON by default on all cards"
        );
        assert!(
            xiaohu_gpu::heap_pass_preresolve(),
            "XIAOHU_HEAP_PASS_PRERESOLVE must resolve ON by default (3.3.8)"
        );
        assert!(
            crate::modules::files::init_file_read_fast(),
            "XIAOHU_FILE_READ_FAST must resolve ON by default (3.2.3)"
        );
        assert!(
            crate::modules::files::file_read_fast(),
            "XIAOHU_FILE_READ_FAST must stay ON by default (3.2.3)"
        );
        xiaohu_gpu::init_async_paging();
        assert!(
            xiaohu_gpu::async_paging(),
            "XIAOHU_ASYNC_PAGING must resolve ON by default (3.2.4)"
        );
        xiaohu_gpu::init_fence_wake_direct();
        assert!(
            !xiaohu_gpu::fence_wake_direct(),
            "XIAOHU_FENCE_WAKE_DIRECT must resolve off by default"
        );
        xiaohu_gpu::init_pipeline_ahead();
        assert!(
            !xiaohu_gpu::pipeline_ahead(),
            "XIAOHU_PIPELINE_AHEAD must resolve off by default"
        );
    }
}
