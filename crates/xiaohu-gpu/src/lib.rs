//! D3D12.X on host D3D12.
//!
//! D3D12.X records commands from code inlined into the title, which writes
//! packets into the command list while its put pointer is below a limit and
//! calls the list's method otherwise. Our lists keep the limits at zero, so
//! every command arrives here as a call, to be run on host D3D12. The
//! title's GPU addresses are CPU addresses (console memory is unified).
//!
//! [`device`] is the device object titles create, [`dxgi`] its adapter side,
//! [`resource`] heaps and resources, [`fence`] fences, [`queue`] command
//! queues, [`list`] command allocators and lists, [`descriptor`]
//! descriptor heaps, [`root`] root signatures, [`query`] query heaps,
//! [`signature`] command signatures, [`pipeline`] pipeline states,
//! [`frame`] frame pacing, [`object`] what all console graphics objects
//! share, [`console`] which console model the title sees. Planned:
//! `present` (swap chain).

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

mod lockzone;
mod submitzones;
pub mod framewaits;
pub mod mainwake;
#[cfg(feature = "aftermath")]
mod aftermath;
#[cfg(all(windows, target_arch = "x86_64"))]
mod affinity;
#[cfg(all(windows, target_arch = "x86_64"))]
pub use affinity::set_preload_cores;
pub use outputrate::{main_screen_hz, shown_screen_hz};
mod alloc_bg;
mod allocators;
mod cardmap_pool;
mod ceiling;
mod ambient;
mod gi_fill;
mod light_check;
pub mod gi_fresh;
mod lane_guard;
mod lanes;
pub mod lite_cache;
mod long_first;
pub mod refl_calm;
pub mod refl_record;
pub mod brain_marks;
pub(crate) mod amdgen;
pub(crate) mod intelgen;
pub mod antilag2;
mod askwhy;
mod root_sig_fallback;
mod texheap;
mod barriers;
mod discard_zero;
pub use discard_zero::{DiscardZeroMode, enable_native_scene_fallback, init_discard_zero};
mod byteviews;
mod pix;
mod made;
mod heaps;
mod sparse;
mod adapter_ids;
mod admission;
pub mod cardmem;
mod commit_pressure;
mod cardclock;
mod drivercache;
mod hostmem;
mod poolheap;
mod poolsrv;
mod placedrt;
mod ownedslab;
mod smallpack;
mod ngxmem;
mod copyheaps;
mod hairtables;
pub mod heapfeed;
/// What ends the host's render passes, counted.
#[cfg(feature = "diagnostics")]
mod passes;
/// Whole frames in the order recorded and submitted, as text.
#[cfg(feature = "diagnostics")]
mod framerec;
pub mod pager;
pub mod pieces;
/// Streamed mip levels on the card, under handles (in the title's memory's place).
pub mod mips;
mod bufobj;
/// The title's freed view slots, held back from its pool while lists in flight can name them.
pub mod slotfree;
/// Diagnostics: what each host descriptor shows, and those that show a destroyed object.
mod shows;
/// Diagnostics: the slots a material's texture-index table names, by what each names.
#[cfg(feature = "diagnostics")]
pub mod tableslots;
pub mod bvh;
pub mod dlss;
pub mod dlss_nr;
pub mod dlss_rr;
pub mod dlssfg;
pub mod framewarp;
pub mod mfg;
pub mod slfg;
pub mod ffx;
pub mod fsr;
pub mod xell;
pub mod xess;
mod fgroom;
mod fsrfg;
pub mod present_trace;
mod presentq;
mod mvfg;
mod upscale_mask;
mod upscale_sanitize;
mod upscaler_prewarm;
mod cache_space;
pub mod cache_turns;
pub mod rests;
pub mod turns;
mod fuse_groups;
mod group_vote;
pub mod guard;
pub mod brain;
pub mod load_governor;
pub mod tuner;
pub use cache_space::init_cache_disk_reserve;
pub mod capture;
pub mod console;
pub mod copyback;
#[cfg(feature = "diagnostics")]
mod constcheck;
mod frameplan;
#[cfg(feature = "diagnostics")]
pub mod passrec;
#[cfg(feature = "diagnostics")]
mod copystat;
/// The diagnostics build's counting allocator, for the binary to wrap its
/// own in.
#[cfg(feature = "diagnostics")]
pub use copystat::Counting;
pub mod descriptor;
mod devloss;
pub mod device;
pub mod dred_after_hang;
pub use dred_after_hang::{DredAfterHangOutcome, init as init_dred_after_hang};
mod draw;
mod drawpairs;
mod latency;
mod later;
mod over_loads;
mod slowtrace;
mod loadwatch;
pub use loadwatch::{
    LoadState, boosting, init_load_boost, load_boost, load_state, storage_drive, storage_full, storage_idle,
    storage_ran, storage_readers, storage_waited, title_asks_for_files, want_load_state,
};
mod bind_scout;
mod bind_watch;
mod hitch;
mod hitch_light;
mod hitch_more;
mod hitch_subphase;
mod hitch_maps;
mod hitch_waits;
mod frame_links;
mod freeze;
mod long_frames;
mod threads_look;
pub mod late;
pub mod tick_trace;
mod picturewatch;

/// Said by a storage reader at its start (`crate::ceiling`,
/// `XIAOHU_LOCK_CEILING`): it lands streamed textures.
pub fn lands_textures() {
    ceiling::joins(ceiling::Work::Lands);
}
pub use hitch_more::audio_open as hitch_audio_open;
pub use hitch_subphase::note_guest_thread as hitch_note_guest_thread;
pub use hitch_waits::{
    WaitKind, WaitSignaller, lookup_signaller as hitch_wait_signaller,
    might_be_longest as hitch_waits_might_be_longest, note_signalled as hitch_wait_signalled,
    record_handle_wait as hitch_wait_handle, record_wait as hitch_wait_record,
    scope as hitch_wait_scope,
};
pub use hitch::{
    FileReadSource, audio as hitch_audio, fence_wait as hitch_fence_wait,
    file_read as hitch_file_read, file_read_of as hitch_file_read_of,
};
mod perf_flags;
pub use perf_flags::{ALLOC_OFF_FRAME_MIN_VRAM_MB, AllocOffFrameReason, CardmapBufPoolReason, NonNvidiaHardeningReason, ScratchPrewarmReason, SharedBufPoolReason, TexObjAheadMode, alias_hdr_isolate, alias_init, alias_lists_let_go, alias_refresh_epoch, alias_share_by_need, alias_share_narrow, alias_share_strict, alias_zero_targets, alloc_off_frame, async_paging, barrier_dirty_stages, barrier_drop_covered, barrier_keep_indirect_reads, barrier_narrow_buffers, capture_async, capture_full, card_staging_32mb, cardmap_buf_pool, cardmem_fast_lower, cmd_alloc_spare, cmd_prewarm, compute_spec, critical_ideal_retry, decide_alloc_off_frame, decide_cardmap_buf_pool, decide_non_nvidia_hardening, decide_scratch_prewarm, defer_empty_drops, diag_hle_calls, diag_p1_ops, diag_topology, direct_bindings_fast, dlss_precreate, dstorage_barrier_prio, dstorage_land_protect, dstorage_zlib_lru, effective_sweep_budget_us, fence_wake_direct, fg_compact, fsr_kept_timer, full_view_clear, heap_grow_ahead, heap_grow_ahead_watermark_pct, heap_pass_preresolve, helper_prewarm, hitch_subphase, hitch_waits, hybrid_workers_requested, indirect_clamp_narrow, indirect_coalesce, indirect_separate_count, init_alias_hdr_isolate, init_alias_init, init_alias_lists_let_go, init_alias_refresh_epoch, init_alias_share_by_need, init_alias_share_narrow, init_alias_share_strict, init_alias_zero_targets, init_alloc_off_frame, init_ambient_gather_tile128, init_async_paging, init_barrier_dirty_stages, init_barrier_drop_covered, init_barrier_narrow_buffers, init_block_layout_compare, init_capture_async, init_capture_full, init_card_staging_32mb, init_cardmap_buf_pool, init_cardmem_fast_lower, init_cmd_alloc_spare, init_cmd_prewarm, init_compute_spec, init_defer_empty_drops, init_defer_sampler_padding, init_desc_read_yield, init_direct_bindings_fast, init_dlss_precreate, init_dstorage_barrier_prio, init_dstorage_land_protect, init_dstorage_zlib_lru, init_fence_wake_direct, init_fg_compact, init_fg_skip_unused_clock, init_fsr_kept_timer, init_full_view_clear, init_heap_grow_ahead, init_helper_prewarm, init_hitch_subphase, init_hitch_waits, init_indirect_clamp_narrow, init_indirect_coalesce, init_keep_empty_tex_heaps, init_lazy_depth_twins, init_mesh_warm_early, init_mips_wave_barriers, init_pager_slot_protect, init_pipeline_ahead, init_pool_pack, init_preresolve_world_gate, init_reflex_feed, init_reuse_copy_bounce, init_rt_post_scoped_barriers, init_rt_shadow_product, init_sampler_sanitize, init_scoped_barriers, init_scratch_on_card, init_scratch_prewarm, init_shared_buf_pool, init_skip_unregistered_heap_snapshot, init_small_card_stream_guard, init_small_tex_align, init_stand_prefetch, init_stream_fast, init_submit_sweep_budget, init_sweep_budget, init_table_word_intern, init_tex_obj_ahead, init_tex_refill_dedup, init_tex_worker_pools, init_texevents_defer_blocked, init_thin_early_large, init_thin_pool_split, init_thin_tail_boost, init_twin_scratch, init_upload_heap_keep, init_upload_prep_offthread, init_vram_stock, init_vram_watermarks, init_vsync_divisor_hold, init_warm_siblings, init_watch_index_no_stall, keep_empty_tex_heaps, lazy_depth_twins, maybe_log_stream_fast_summary, mesh_warm_early, mesh_warm_early_cap, note_stream_fast_direct_mip_read, note_stream_fast_mask_completion, note_stream_fast_zlib_direct_retry, opt_fence_wait, pager_slot_protect, pipeline_ahead, pool_pack, preresolve_world_gate, prewarm_xma_codebooks, resolve_alloc_off_frame, resolve_cardmap_buf_pool, resolve_non_nvidia_hardening, resolve_scratch_prewarm, rt_post_scoped_barriers, rt_shadow_product, sampler_sanitize, scoped_barriers, scratch_on_card, scratch_prewarm, shared_buf_pool, small_card_stream_guard, small_tex_align, stream_fast, submit_sweep_budget_us, sweep_budget_us, table_word_intern, tex_obj_ahead, tex_refill_dedup, tex_worker_pools, texevents_defer_blocked, thin_pool_split, twin_scratch, upload_heap_keep, upload_prep_offthread, vram_stock, vram_watermarks, vsync_divisor_hold, warm_siblings, watch_index_no_stall};
mod resident_words;
pub mod dxgi;
pub use alloc_bg::init_test_free_ram;
pub use dxgi::init_simulate_vram;
mod vram_governor;
pub use vram_governor::{init_vram_governor, vram_governor_enabled};
mod vram_stock;
mod upload_keep;
mod upload_prep;
pub mod fence;
pub mod frame;
mod finals;
pub mod cardzones;
pub mod vis_audit;
pub mod unseen;
mod tight_cull;
mod tight_trial;
mod fillclose;
mod formatviews;
pub mod gtx;
mod halves;
pub mod hdr;
mod hdrshot;
pub(crate) mod hudless;
pub mod hwrt_policy;
mod host;
pub mod nvapi;
mod indirect;
mod indirect_batch;
mod indirect_coalesce;
mod indirect_gate;
mod indirect_prof;
mod mesh_rest;
pub mod list;
#[cfg(feature = "diagnostics")]
mod loopreport;
mod longrun;
pub mod moment;
pub mod object;
pub mod overlay;
mod output_mode;
mod outputrate;
pub mod overlap;
mod cullfirst;
pub mod depth_pixel;
pub mod rayless_hits;
pub mod pipeline;
mod primitive;
pub mod query;
pub mod queue;
mod queue_beside;
mod fill_waits;
mod queues;
mod ray_counters;
mod queuestand;
mod ram_back;
mod ramtrim;
pub use ramtrim::init_ram_trim;
mod bgwork;
pub use bgwork::init_bg_commit;
mod record_stats;
mod reflect_fast;
pub mod reflex;
pub mod regions;
pub mod replay;
pub use replay::init_replay_capture;
mod residency;
pub mod resource;
mod ring;
mod roomy_card;
pub mod root;
pub mod rootsize;
mod rt;
pub use rt::configure_rt_fast_barriers as init_rt_fast_barriers;
mod rt_flags;
pub use rt_flags::{init_rt_fast_trace, init_rt_tlas_fast_build};
pub mod rt_shadow_composite;
pub mod sampler;
mod screenpath;
pub mod shader_cache;
pub mod shader_replace;
pub mod sharpen;
pub mod stabilise;
mod memory;
mod minimised;
pub mod loading_rest;
mod memdiag;
mod shadow;
mod safecopy;
mod staging;
mod upload_reserve;
#[cfg(feature = "diagnostics")]
mod nullviews;
#[cfg(feature = "diagnostics")]
mod skinstat;
pub mod signature;
pub mod texevents;
#[cfg(feature = "diagnostics")]
mod pickwatch;
#[cfg(feature = "diagnostics")]
mod texlevels;
pub mod nvheap;
pub mod tdr;
mod texture;
mod live_words;
mod twin_late;
mod titleviews;
pub mod planes;
mod stall;
pub mod streamed;
pub mod tablefill;
mod vkqueue;
mod vmcalls;
mod watch;
pub mod wcheap;
pub mod wcdemand;
pub mod ontouch;
mod work_queue;
#[cfg(feature = "diagnostics")]
mod writers;

pub use ambient::{PictureSwitch, picture_switches};
pub use perf_flags::{
    CpuFastMode, CpuFastReport, CpuFastSwitch, CpuSwitchSource, cpu_fast_report,
    format_cpu_fast_in_effect, format_cpu_fast_start_line, log_cpu_fast_switches,
};
pub use host::{
    AllocatorCommit, TitleMemorySnapshot, WindowChoice, WindowMessageHandler, alt_enter, apply_host_f32tof16,
    apply_host_native16, apply_window_icon, card_mapped_path, dispatch_presenter_message,
    dxgi_budget_mb, erase_background, forget_title_window, is_intel, is_noted_title_window,
    is_title_window, native16_env_override, note_title_window, on_allocator_commit, on_alt_enter,
    on_every_report, on_failure, on_frame_thread, on_presenter_message, on_report, on_screen_filled,
    on_texture_thread, on_title_memory, on_window_close, on_wine, presentation_hwnd, probe_device_f32tof16,
    probe_device_native16, raytracing_tier_current, raytracing_tier_text, refit_window, report_removed_device,
    set_window_choice, window_choice, window_destroyed, with_per_monitor_dpi,
};
pub use stall::watch_boot;
pub use output_mode::{screen_pixels, set_default_present_cap, set_output_sizes, set_present_size};
pub use planes::present_picture_rect_norm;
pub use hostmem::title_wc_heap;
pub use drivercache::shutdown as shutdown_driver_cache_trim;
pub use titleviews::title_memory_view;

#[doc(hidden)]
pub fn manifest_pipeline_sources() -> &'static [(&'static str, &'static str)] {
    pipeline::PIPELINE_SOURCES
}
/// For the runtime's changes of mapping (`xiaohu-hle` xmem): `f`, a call
/// that maps (`unmap` false) or takes away (true) a view of title memory,
/// timed with our own memory-map calls in diagnostics builds.
pub fn mapping_call<T>(unmap: bool, f: impl FnOnce() -> T) -> T {
    let _zone = if unmap {
        xiaohu_tracy::zone!("title memory: unmap a view")
    } else {
        xiaohu_tracy::zone!("title memory: map a view")
    };
    vmcalls::timed(f, |_| if unmap { vmcalls::Vm::Unmap } else { vmcalls::Vm::Map })
}
/// The runtime's memory-map calls other than mapping a view into a
/// placeholder and taking one away ([`mapping_call`]).
#[derive(Clone, Copy)]
pub enum MappingCall {
    /// Splitting a placeholder around a range before mapping a view there,
    /// or joining the placeholders a range lies over.
    Split,
}
/// For the runtime's other memory-map calls: `f`, a call of kind `kind`,
/// timed with our own memory-map calls in diagnostics builds; `ok` says
/// whether it did what it was asked (a split that failed is counted apart).
pub fn mapping_call_of<T>(kind: MappingCall, f: impl FnOnce() -> T, ok: impl FnOnce(&T) -> bool) -> T {
    let _zone = match kind {
        MappingCall::Split => xiaohu_tracy::zone!("title memory: split a placeholder"),
    };
    vmcalls::timed(f, |r| match kind {
        MappingCall::Split if ok(r) => vmcalls::Vm::Split,
        MappingCall::Split => vmcalls::Vm::SplitFailed,
    })
}
/// Diagnostics, for the runtime's changes of mapping: counts `n` under
/// `what` (0 scattered mappings, 1 their pages, 2 their runs of addresses
/// that follow one another, 3 pages mapped where they are shown already,
/// 4 placeholder splits not made as the range was known to be one
/// placeholder, 5 of those mappings failing all the same).
pub fn mapping_note(what: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    vmcalls::mapping_note(what, n);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (what, n);
}
/// Where a change of title memory's mapping comes from ([`mapping_change`]).
#[derive(Clone, Copy)]
pub enum MappingOrigin {
    /// `XMemMapPhysicalPages` called by `XMemMapPhysicalPagesScatter`, page
    /// by page.
    Scatter,
    /// `XMemMapPhysicalPages` called by the title, returning to `at`; the
    /// title's image is at `image` (0 unknown).
    Title { at: usize, image: usize },
}
/// Diagnostics: one change of title memory's mapping from `origin`, mapping
/// (`map`) or clearing `pages` pages.
pub fn mapping_change(origin: MappingOrigin, map: bool, pages: u64) {
    #[cfg(feature = "diagnostics")]
    vmcalls::mapping_change(origin, map, pages);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (origin, map, pages);
}
pub use watch::{
    ViewShort, kernel_write_begins, kernel_wrote, title_memory_reading, title_memory_remapped,
    title_memory_remapping,
    title_memory_view_again, title_memory_view_call, title_memory_view_cut, title_memory_view_short,
};

/// Frame tag used by mod camera callbacks on the title publisher and draw paths.
pub fn editor_view_frame() -> u64 { queue::presented().saturating_add(1) }

pub use draw::camera_override::title_camera_pose;

/// Starts the periodic memory diagnostics worker before title/present threads begin
/// when opt-in `XIAOHU_MEM_DIAG` / `XIAOHU_LOG_MEMORY_MAP` is enabled.
/// Returns `true` without spawning any thread when memory diagnostics are disabled,
/// or `false` if enabled and the worker could not be created.
pub fn start_memory_diagnostics() -> bool {
    if !memdiag::enabled() {
        return true;
    }
    memdiag::start()
}

/// Serializes D3D12 WARP (`D3D10Warp.dll`) device lifetimes across parallel
/// unit tests in this crate. Concurrent WARP devices in the same process
/// intermittently access-violate (`0xc0000005`) inside `D3D10Warp.dll`.
///
/// Callers must ensure all COM objects created on the WARP device are dropped
/// before releasing the returned guard.
#[cfg(test)]
pub(crate) fn warp_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static WARP_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    WARP_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
xiaohu_core::agility_for_tests!();

#[cfg(test)]
mod warp_lock_tests {
    /// A test that makes a software device without [`crate::warp_test_lock`]
    /// ends the whole test program now and then, in whatever test runs beside
    /// it. Counted in the sources, file by file: a lock for every place that
    /// asks for the software adapter.
    #[test]
    fn every_software_device_is_made_under_the_lock() {
        fn walk(dir: &std::path::Path, asked: &mut usize, without: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).expect("the crate's sources") {
                let path = entry.expect("a directory entry").path();
                if path.is_dir() {
                    walk(&path, asked, without);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).expect("a source file");
                    let asks = text.matches(concat!(".EnumWarp", "Adapter()")).count();
                    let locks = text.matches(concat!("crate::warp_", "test_lock()")).count();
                    *asked += asks;
                    if asks > locks {
                        without.push(format!("{}: {asks} asked for, {locks} locks", path.display()));
                    }
                }
            }
        }
        let (mut asked, mut without) = (0, Vec::new());
        walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut asked, &mut without);
        assert!(asked > 0, "the search finds the places at all");
        assert!(without.is_empty(), "software devices made without the lock: {without:#?}");
    }
}
