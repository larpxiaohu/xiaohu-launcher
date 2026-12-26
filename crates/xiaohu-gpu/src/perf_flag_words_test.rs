//! Every on/off switch `perf_flags.rs` and `heapfeed.rs` read, through every
//! word `docs/environment-variables.md` gives a switch: the shipped reader of
//! each says on for an on word and off for an off word. Until 25 Dec 2026 some
//! sixty of them took `0` and `off` alone, and `=false` left them on.
//!
//! A new switch needs a row in [`SWITCHES`], or a reason in [`NOT_HERE`]:
//! `every_switch_read_here_is_put_through_the_words` names the one that is missing.

use super::*;
use std::process::Command;

/// The name, whether its `VICTORY_` name is read too, and its shipped reader.
type Row = (&'static str, bool, fn() -> bool);

/// What a reader says once the startup thread has read the switch.
fn after(init: fn(), read: fn() -> bool) -> bool {
    init();
    read()
}

#[rustfmt::skip]
const SWITCHES: &[Row] = &[
    ("XIAOHU_ALIAS_HDR_ISOLATE", true, || after(init_alias_hdr_isolate, alias_hdr_isolate)),
    ("XIAOHU_ALIAS_INIT", true, || after(init_alias_init, alias_init)),
    ("XIAOHU_ALIAS_LISTS_LET_GO", true, || after(init_alias_lists_let_go, alias_lists_let_go)),
    ("XIAOHU_ALIAS_REFRESH_EPOCH", true, || after(init_alias_refresh_epoch, alias_refresh_epoch)),
    ("XIAOHU_ALIAS_SHARE_BY_NEED", true, || after(init_alias_share_by_need, alias_share_by_need)),
    ("XIAOHU_ALIAS_SHARE_NARROW", true, || after(init_alias_share_narrow, alias_share_narrow)),
    ("XIAOHU_ALIAS_SHARE_STRICT", true, || resolve_alias_share_strict(Some(12_288))),
    ("XIAOHU_ALIAS_ZERO_TARGETS", true, || after(init_alias_zero_targets, alias_zero_targets)),
    ("XIAOHU_ALLOCATORS_LOCKFREE", true, allocators_lockfree),
    ("XIAOHU_ALLOC_OFF_FRAME", true, || resolve_alloc_off_frame(Some(12_288))),
    ("XIAOHU_AMBIENT_GATHER_TILE128", false, || after(init_ambient_gather_tile128, ambient_gather_tile128)),
    ("XIAOHU_ARCHIVE_PRECOMPILE", true, archive_precompile),
    ("XIAOHU_ASYNC_PAGING", false, || after(init_async_paging, async_paging)),
    ("XIAOHU_BARRIER_DIRTY_STAGES", true, || after(init_barrier_dirty_stages, barrier_dirty_stages)),
    ("XIAOHU_BARRIER_DROP_COVERED", true, || after(init_barrier_drop_covered, barrier_drop_covered)),
    ("XIAOHU_BARRIER_KEEP_INDIRECT_READS", true, || resolve_non_nvidia_hardening(0x10DE, false).1),
    ("XIAOHU_BARRIER_NARROW_BUFFERS", true, || after(init_barrier_narrow_buffers, barrier_narrow_buffers)),
    ("XIAOHU_BG_TEX_RETRY", true, bg_tex_retry),
    ("XIAOHU_BIND_BYTES_MASK_FAST", false, bind_bytes_mask_fast),
    ("XIAOHU_BIND_BYTE_VIEW_CACHE", false, bind_byte_view_cache),
    ("XIAOHU_BIND_FAST_LOOP", true, bind_fast_loop),
    ("XIAOHU_BIND_OWING_INLINE", false, bind_owing_inline),
    ("XIAOHU_BIND_PIPELINE_LOG_FAST", false, bind_pipeline_log_fast),
    ("XIAOHU_BIND_PSO_BATCH_KEEP", false, bind_pso_batch_keep),
    ("XIAOHU_BIND_PSO_FAST_CACHE", true, bind_pso_fast_cache),
    ("XIAOHU_BIND_RAW_CONST_CACHE", false, bind_raw_const_cache),
    ("XIAOHU_BIND_READ_SEEN_FAST", false, bind_read_seen_fast),
    ("XIAOHU_BIND_REBUILD_FAST", true, || bind_rebuild_fast().is_on()),
    ("XIAOHU_BIND_SETUP_FAST", true, || bind_setup_fast().is_on()),
    ("XIAOHU_BIND_STAGE_SKIP", true, || bind_stage_skip().is_on()),
    ("XIAOHU_BIND_TABLE_PLAN", true, || bind_table_plan().is_on()),
    ("XIAOHU_BIND_TLS_HOIST", false, bind_tls_hoist),
    ("XIAOHU_BLOBS_OLD_CLEAN", true, blobs_old_clean),
    ("XIAOHU_BLOCK_LAYOUT_COMPARE", false, || after(init_block_layout_compare, block_layout_compare)),
    ("XIAOHU_BTREE_RANGE_FAST", false, btree_range_fast),
    ("XIAOHU_BUF_COMMIT_POOL", false, buf_commit_pool),
    ("XIAOHU_BUILT_REUSE_FAST", false, built_reuse_fast),
    ("XIAOHU_BYTE_VIEW_WORD_HASH", false, byte_view_word_hash),
    ("XIAOHU_CACHE_KEY_SCOPED", true, cache_key_scoped),
    ("XIAOHU_CAPTURE_ASYNC", true, || after(init_capture_async, capture_async)),
    ("XIAOHU_CAPTURE_FULL", true, || after(init_capture_full, capture_full)),
    ("XIAOHU_CAPTURE_NOW_WATCH", true, capture_now_watch),
    ("XIAOHU_CARDMAP_BUF_POOL", true, || resolve_cardmap_buf_pool(Some(12_288))),
    ("XIAOHU_CARDMEM_FAST_LOWER", true, || after(init_cardmem_fast_lower, cardmem_fast_lower)),
    ("XIAOHU_CARD_BEFORE_COALESCE", true, card_before_coalesce),
    ("XIAOHU_CARD_CLOCKS", true, card_clocks),
    ("XIAOHU_CARD_DIRTY_FAST", true, opt_card_dirty_fast),
    ("XIAOHU_CARD_STAGING_32MB", true, || after(init_card_staging_32mb, card_staging_32mb) && resolve_card_staging(Some(8_192))),
    ("XIAOHU_CMD_ALLOC_SPARE", true, || after(init_cmd_alloc_spare, || cmd_alloc_spare() > 0)),
    ("XIAOHU_CMD_PREWARM", true, || after(init_cmd_prewarm, cmd_prewarm)),
    ("XIAOHU_COLD_SMOOTH", true, cold_smooth),
    ("XIAOHU_COMPILE_PERMITS", true, compile_permits),
    ("XIAOHU_COMPUTE_SPEC", true, || after(init_compute_spec, compute_spec)),
    ("XIAOHU_COPYBACK_FAST", true, copyback_fast),
    ("XIAOHU_COPYBACK_WROTE_NO_ALLOC", true, copyback_wrote_no_alloc),
    ("XIAOHU_COPY_PRE_SEND", true, copy_pre_send),
    ("XIAOHU_COPY_RUNS_FAST", true, copy_runs_fast),
    ("XIAOHU_COUNTERS_SWMR", true, counters_swmr),
    ("XIAOHU_CRITICAL_IDEAL_RETRY", false, critical_ideal_retry),
    ("XIAOHU_DEFER_EMPTY_DROPS", true, || after(init_defer_empty_drops, defer_empty_drops)),
    ("XIAOHU_DEFER_SAMPLER_PADDING", false, || after(init_defer_sampler_padding, defer_sampler_padding)),
    ("XIAOHU_DESC_HEAP_VIEW_INLINE", true, desc_heap_view_inline),
    ("XIAOHU_DESC_MAKE_FAST", true, desc_make_fast),
    ("XIAOHU_DESC_MIRROR_FAST", true, desc_mirror_fast),
    ("XIAOHU_DESC_PLACED_CACHE_FAST", true, desc_placed_cache_fast),
    ("XIAOHU_DESC_READ_YIELD", true, || after(init_desc_read_yield, desc_read_yield)),
    ("XIAOHU_DESC_RELEASE_BITMAP", true, desc_release_bitmap),
    ("XIAOHU_DESC_STRIPE_PAGE", true, desc_stripe_page),
    ("XIAOHU_DIAG_HLE_CALLS", false, diag_hle_calls),
    ("XIAOHU_DIAG_P1_OPS", false, diag_p1_ops),
    ("XIAOHU_DIAG_TOPOLOGY", false, diag_topology),
    ("XIAOHU_DISPATCH_FAST", true, dispatch_fast),
    ("XIAOHU_DLSS_PRECREATE", true, || after(init_dlss_precreate, dlss_precreate)),
    ("XIAOHU_DSTORAGE_BARRIER_PRIO", true, || after(init_dstorage_barrier_prio, dstorage_barrier_prio)),
    ("XIAOHU_DSTORAGE_LAND_PROTECT", true, || after(init_dstorage_land_protect, dstorage_land_protect)),
    ("XIAOHU_DSTORAGE_ZLIB_LRU", true, || after(init_dstorage_zlib_lru, dstorage_zlib_lru)),
    ("XIAOHU_ENDED_VIEWS", true, ended_views),
    ("XIAOHU_ENSURE_HEAPS_FAST", true, ensure_heaps_fast),
    ("XIAOHU_ENTRY_AHEAD", false, entry_ahead),
    ("XIAOHU_ENTRY_BINDS", false, entry_binds),
    ("XIAOHU_ENTRY_BINDS_COMPUTE", false, entry_binds_compute),
    ("XIAOHU_ENV_CACHE_FAST", true, env_cache_fast),
    ("XIAOHU_EPOCH_NARROW", true, epoch_narrow),
    ("XIAOHU_FAST_BARRIERS", true, || fast_barriers() == SwitchMode::On),
    ("XIAOHU_FAST_DISPATCH_MESH", false, opt_fast_dispatch_mesh),
    ("XIAOHU_FAST_HEAP_TABLES", false, fast_heap_tables),
    ("XIAOHU_FAST_INDIRECT", true, || fast_indirect() == SwitchMode::On),
    ("XIAOHU_FAST_PLACED_VIEW", true, || fast_placed_view() == SwitchMode::On),
    ("XIAOHU_FAST_REFRESH", true, || fast_refresh() == SwitchMode::On),
    ("XIAOHU_FAST_VIEW_COPY", true, || fast_view_copy() == SwitchMode::On),
    ("XIAOHU_FED_MAPPED", true, fed_mapped),
    ("XIAOHU_FED_SRV_SLOT_MAP", true, fed_srv_slot_map),
    ("XIAOHU_FEED_LANE_HANDOVER", true, feed_lane_handover),
    ("XIAOHU_FEED_LANE_NEAR", true, feed_lane_near),
    ("XIAOHU_FEED_RECORD_AHEAD", true, feed_record_ahead),
    ("XIAOHU_FEED_TAKE_ORDER", true, feed_take_order),
    ("XIAOHU_FENCE_WAKE_DIRECT", false, || after(init_fence_wake_direct, fence_wake_direct)),
    ("XIAOHU_FG_COMPACT", true, || after(init_fg_compact, fg_compact)),
    ("XIAOHU_FG_SKIP_UNUSED_CLOCK", false, || after(init_fg_skip_unused_clock, fg_skip_unused_clock)),
    ("XIAOHU_FILL_CLOSE_BATCH", false, fill_close_batch),
    ("XIAOHU_FIRST_START", true, first_start),
    ("XIAOHU_FIRST_USE_MANIFEST", true, first_use_manifest),
    ("XIAOHU_FSR_KEPT_TIMER", true, || after(init_fsr_kept_timer, fsr_kept_timer)),
    ("XIAOHU_FULL_VIEW_CLEAR", true, || after(init_full_view_clear, full_view_clear)),
    ("XIAOHU_HAIR_TABLE_SNAPSHOT", true, hair_table_snapshot),
    ("XIAOHU_HEAPFEED_TRIM_FAST", true, heapfeed_trim_fast),
    ("XIAOHU_HEAP_GROW_AHEAD", true, || after(init_heap_grow_ahead, heap_grow_ahead)),
    ("XIAOHU_HEAP_LATE_VIEWS", true, || heap_late_views() == LateViews::On),
    ("XIAOHU_HEAP_PARTS", false, heap_parts),
    ("XIAOHU_HEAP_PASS_BOUND_WATCH", false, heap_pass_bound_watch),
    ("XIAOHU_HEAP_PASS_CATCH_UP", true, || heap_pass_catch_up() != CatchUp::Off),
    ("XIAOHU_HEAP_PASS_CLAIM_EARLY", true, opt_heap_pass_claim_early),
    ("XIAOHU_HEAP_PASS_FAST", false, opt_heap_pass_fast),
    ("XIAOHU_HEAP_PASS_INCREMENTAL_SNAPSHOT", false, heap_pass_incremental_snapshot),
    ("XIAOHU_HEAP_PASS_INC_WATCH", true, || opt_heap_pass_inc_watch().is_on()),
    ("XIAOHU_HEAP_PASS_MIN_PAR", true, || opt_heap_pass_min_par().is_on()),
    ("XIAOHU_HEAP_PASS_NO_RENOTE", false, opt_heap_pass_no_renote),
    ("XIAOHU_HEAP_PASS_OPT", false, opt_heap_pass_opt),
    ("XIAOHU_HEAP_PASS_PARALLEL", false, opt_heap_pass_parallel),
    ("XIAOHU_HEAP_PASS_PRERESOLVE", true, heap_pass_preresolve),
    ("XIAOHU_HEAP_PASS_SLOT_BITMAP", false, heap_pass_slot_bitmap),
    ("XIAOHU_HEAP_PASS_SOURCES", false, heap_pass_sources),
    ("XIAOHU_HEAP_PASS_WAIT", true, heap_pass_wait),
    ("XIAOHU_HEAP_PASS_WATCH_INDEX", false, opt_heap_pass_watch_index),
    ("XIAOHU_HEAP_SPANS_BATCH_HOLD", false, heap_spans_batch_hold),
    ("XIAOHU_HELPER_PREWARM", true, || after(init_helper_prewarm, helper_prewarm)),
    ("XIAOHU_HITCH_SUBPHASE", true, || after(init_hitch_subphase, hitch_subphase)),
    ("XIAOHU_HITCH_WAITS", true, || after(init_hitch_waits, hitch_waits)),
    ("XIAOHU_HOLD_COPY_2WAY", true, hold_copy_2way),
    ("XIAOHU_HOLD_COPY_WIDE", false, opt_hold_copy_wide),
    ("XIAOHU_HOST_USES_FAST", true, host_uses_fast),
    ("XIAOHU_HYBRID_WORKERS", false, hybrid_workers_requested),
    ("XIAOHU_IDENTICAL_TABLE_FILL", false, identical_table_fill),
    ("XIAOHU_INDIRECT_CLAMP_NARROW", true, || after(init_indirect_clamp_narrow, indirect_clamp_narrow)),
    ("XIAOHU_INDIRECT_COALESCE", true, || after(init_indirect_coalesce, indirect_coalesce)),
    ("XIAOHU_INDIRECT_NO_ARC", false, opt_indirect_no_arc),
    ("XIAOHU_INDIRECT_SEPARATE_COUNT", true, || resolve_non_nvidia_hardening(0x10DE, false).0),
    ("XIAOHU_INDIRECT_STATE_CACHE", true, indirect_state_cache),
    ("XIAOHU_INSPECT_BUILT_FAST", true, inspect_built_fast),
    ("XIAOHU_KEEP_EMPTY_TEX_HEAPS", true, || after(init_keep_empty_tex_heaps, keep_empty_tex_heaps)),
    ("XIAOHU_KEPT_TRIM_BOUND", false, kept_trim_bound),
    ("XIAOHU_LATE_BOX_FLIGHT", true, late_box_flight),
    ("XIAOHU_LAZY_DEPTH_TWINS", true, || after(init_lazy_depth_twins, lazy_depth_twins)),
    ("XIAOHU_LIST_DETACH_BATCH", true, list_detach_batch),
    ("XIAOHU_LIST_DETACH_FAST", false, list_detach_fast),
    ("XIAOHU_LIST_ENTRY_FAST", false, list_entry_fast),
    ("XIAOHU_LIST_HOT_INLINE", true, list_hot_inline),
    ("XIAOHU_LIST_RECYCLE_FAST", true, list_recycle_fast),
    ("XIAOHU_LIST_STATE_UNLOCKED", false, list_state_unlocked),
    ("XIAOHU_LOADED_TEX_AHEAD", false, loaded_tex_ahead),
    ("XIAOHU_LOADED_TEX_BG", true, loaded_tex_bg),
    ("XIAOHU_MEMO_MASK_FAST", true, memo_mask_fast),
    ("XIAOHU_MESH_ORDER", true, mesh_order),
    ("XIAOHU_MESH_WARM", true, mesh_warm),
    ("XIAOHU_MESH_WARM_EARLY", true, || after(init_mesh_warm_early, mesh_warm_early)),
    ("XIAOHU_MESH_WARM_HOLD", true, mesh_warm_hold),
    ("XIAOHU_MIPS_WAVE_BARRIERS", true, || after(init_mips_wave_barriers, mips_wave_barriers)),
    ("XIAOHU_MIP_HANDLES_AHEAD", true, mip_handles_ahead),
    ("XIAOHU_MIP_MAKE_APART", true, mip_make_apart),
    ("XIAOHU_MIP_READ_ALLOC_AHEAD", false, mip_read_alloc_ahead),
    ("XIAOHU_MIP_READ_UNLOCKED", false, mip_read_unlocked),
    ("XIAOHU_MIP_READ_UPLOAD", true, mip_read_upload),
    ("XIAOHU_MIP_TEX_WAIT", true, mip_tex_wait),
    ("XIAOHU_MIRRORED_L0_POOL", true, mirrored_l0_pool),
    ("XIAOHU_MVFG_BIND_REUSE", false, mvfg_bind_reuse),
    ("XIAOHU_OPT_COPY_BATCH", false, opt_copy_batch),
    ("XIAOHU_OPT_DEDUP_FIXED_STATE", false, opt_dedup_fixed_state),
    ("XIAOHU_OPT_DRAW_BIND", true, opt_draw_bind),
    ("XIAOHU_OPT_FAST_PRESENT", false, opt_fast_present),
    ("XIAOHU_OPT_FENCE_WAIT", false, opt_fence_wait),
    ("XIAOHU_OPT_LIST_REUSE", false, opt_list_reuse),
    ("XIAOHU_OPT_RELEASE_HELD", false, opt_release_held),
    ("XIAOHU_OPT_SKIP_UNTOUCHED_LISTS", false, opt_skip_untouched_lists),
    ("XIAOHU_OPT_VIEW_MIRROR", false, opt_view_mirror),
    ("XIAOHU_OWN_LIST_KEEP", true, own_list_keep),
    ("XIAOHU_PAGER_SLOT_PROTECT", true, || after(init_pager_slot_protect, pager_slot_protect)),
    ("XIAOHU_PICKS_DENSE_SLOTS", true, picks_dense_slots),
    ("XIAOHU_PIECES_MAKE_OFF_LOCK", true, pieces_make_off_lock),
    ("XIAOHU_PIECE_REST", true, piece_rest),
    ("XIAOHU_PIPELINE_AHEAD", false, || after(init_pipeline_ahead, pipeline_ahead)),
    ("XIAOHU_PIPELINE_LATER", true, pipeline_later),
    ("XIAOHU_PIPELINE_READY_FAST", true, pipeline_ready_fast),
    ("XIAOHU_PIPELINE_RESOLVE_CACHE", false, pipeline_resolve_cache),
    ("XIAOHU_PIPELINE_STATIC_META", false, opt_pipeline_static_meta),
    ("XIAOHU_PLACED_SRV_FAST_NORM", false, placed_srv_fast_norm),
    ("XIAOHU_PLAN_CARD_FAST", true, plan_card_fast),
    ("XIAOHU_POOLED_COPY_ZERO", false, opt_pooled_copy_zero),
    ("XIAOHU_POOL_MAKE_APART", true, pool_make_apart),
    ("XIAOHU_POOL_OVERLAP_CHECK", true, pool_overlap_check),
    ("XIAOHU_POOL_PACK", true, || after(init_pool_pack, pool_pack)),
    ("XIAOHU_POOL_RETIRE_BY_LOOK", true, pool_retire_by_look),
    ("XIAOHU_POOL_SLOT_MARKS", true, pool_slot_marks),
    ("XIAOHU_PREPARE_MESH_FAST", true, prepare_mesh_fast),
    ("XIAOHU_PREPARE_SAME_NAMES", true, prepare_same_names),
    ("XIAOHU_PRERESOLVE_ASIDE", true, preresolve_aside),
    ("XIAOHU_PRERESOLVE_KEEPS_WRITTEN", true, preresolve_keeps_written),
    ("XIAOHU_PRERESOLVE_WORLD_GATE", true, || after(init_preresolve_world_gate, preresolve_world_gate)),
    ("XIAOHU_PRESSURE_NEW_SPELL", true, pressure_new_spell),
    ("XIAOHU_PRESSURE_STEP_TIME", true, pressure_step_time),
    ("XIAOHU_PREWARM_XMA_CODEBOOKS", false, prewarm_xma_codebooks),
    ("XIAOHU_RAW_AT_LIST_HELD", false, raw_at_list_held),
    ("XIAOHU_READABLE_FAST", true, readable_fast),
    ("XIAOHU_READS_OWED_HOIST", true, reads_owed_hoist),
    ("XIAOHU_READ_ENTRY_CACHED_RECORD", true, read_entry_cached_record),
    ("XIAOHU_RECORDER_FAST", true, recorder_fast),
    ("XIAOHU_RECORDER_FAST_CHECK", true, || recorder_fast_check() > 0),
    ("XIAOHU_REFLEX_CPU_PAUSE", true, reflex_cpu_pause),
    ("XIAOHU_REFLEX_HARDEN", true, reflex_harden),
    ("XIAOHU_REGIONS_SPAN_INDEX", false, opt_regions_span_index),
    ("XIAOHU_REGIONS_TAKEN_FAST", false, regions_taken_fast),
    ("XIAOHU_RETIRE_COM_BATCH", true, || opt_retire_com_batch().is_on()),
    ("XIAOHU_RETIRE_COM_NO_BOX", true, retire_com_no_box),
    ("XIAOHU_REUSE_COPY_BOUNCE", false, || after(init_reuse_copy_bounce, reuse_copy_bounce)),
    ("XIAOHU_RT_DROP_STALE", true, rt_drop_stale),
    ("XIAOHU_RT_POST_SCOPED_BARRIERS", true, || after(init_rt_post_scoped_barriers, rt_post_scoped_barriers)),
    ("XIAOHU_RT_READ_IN_PLACE", true, rt_read_in_place),
    ("XIAOHU_RT_SHADOW_PRODUCT", true, || after(init_rt_shadow_product, rt_shadow_product)),
    ("XIAOHU_RUN_DEFERRED_BATCH_TIME", true, run_deferred_batch_time),
    ("XIAOHU_SAFECOPY_SMALL", false, safecopy_small),
    ("XIAOHU_SAMPLER_SANITIZE", true, || after(init_sampler_sanitize, sampler_sanitize)),
    ("XIAOHU_SCOPED_BARRIERS", true, || after(init_scoped_barriers, scoped_barriers)),
    ("XIAOHU_SCRATCH_ON_CARD", true, || after(init_scratch_on_card, scratch_on_card)),
    ("XIAOHU_SCRATCH_PREWARM", true, || resolve_scratch_prewarm(Some(12_288))),
    ("XIAOHU_SEEN_CLEAR_FAST", true, seen_clear_fast),
    ("XIAOHU_SEEN_PACKED", false, seen_packed),
    ("XIAOHU_SEEN_READY_FAST", true, seen_ready_fast),
    ("XIAOHU_SENT_CONSTS_FAST", true, sent_consts_fast),
    ("XIAOHU_SENT_INLINE", true, sent_inline),
    ("XIAOHU_SET_TABLE_FAST", true, set_table_fast),
    ("XIAOHU_SHADER_DIGEST_KEEP", true, shader_digest_keep),
    ("XIAOHU_SHADER_OLD_CLEAN", true, shader_old_clean),
    ("XIAOHU_SHADOW_AUG_DIRECT", true, shadow_aug_direct),
    ("XIAOHU_SHADOW_AUG_TREE", false, opt_shadow_aug_tree),
    ("XIAOHU_SHADOW_HASH_BIND_ONCE", false, shadow_hash_bind_once),
    ("XIAOHU_SHADOW_INDEX_KEEP", false, opt_shadow_index_keep),
    ("XIAOHU_SHADOW_KEPT_ALL", true, shadow_kept_all),
    ("XIAOHU_SHADOW_TLS", true, shadow_tls),
    ("XIAOHU_SHARED_BUF_POOL", true, || after(init_shared_buf_pool, shared_buf_pool)),
    ("XIAOHU_SINGLE_RANGE_CURSOR", true, single_range_cursor),
    ("XIAOHU_SKIP_FRESH_STATE_CLEAR", true, || opt_skip_fresh_state_clear().is_on()),
    ("XIAOHU_SKIP_UNREGISTERED_HEAP_SNAPSHOT", true, || after(init_skip_unregistered_heap_snapshot, skip_unregistered_heap_snapshot)),
    ("XIAOHU_SLOT_FREE_APART", true, slot_free_apart),
    ("XIAOHU_SLOT_TAKE_OVER", true, slot_take_over),
    ("XIAOHU_SMALL_CARD_STREAM_GUARD", true, || after(init_small_card_stream_guard, small_card_stream_guard)),
    ("XIAOHU_SMALL_TEX_ALIGN", true, || after(init_small_tex_align, small_tex_align)),
    ("XIAOHU_SPECIALIZE_WRITEBACK_HOOK", false, crate::heapfeed::specialize_writeback_hook),
    ("XIAOHU_SPLIT_ROOT_REUSE", false, split_root_reuse),
    ("XIAOHU_STAGE_KEPT_LAYOUT", false, stage_kept_layout),
    ("XIAOHU_STAGE_LIVE_AND_SHARD_FAST", true, stage_live_and_shard_fast),
    ("XIAOHU_STAGE_RANGED_FAST", true, stage_ranged_fast),
    ("XIAOHU_STAGE_RANGED_ORDERED", true, stage_ranged_ordered),
    ("XIAOHU_STAGE_REAP_WEIGHTED", true, stage_reap_weighted),
    ("XIAOHU_STAGING_KEEP", true, staging_keep),
    ("XIAOHU_STAND_PREFETCH", true, || after(init_stand_prefetch, stand_prefetch)),
    ("XIAOHU_STAND_SINGLE_READ", true, stand_single_read),
    ("XIAOHU_STATE_CLEAR_FAST", false, state_clear_fast),
    ("XIAOHU_STATE_CLEAR_TRIM", true, state_clear_trim),
    ("XIAOHU_STREAM_FAST", true, || after(init_stream_fast, stream_fast)),
    ("XIAOHU_SUBMIT_REUSE_RANGES", false, submit_reuse_ranges),
    ("XIAOHU_SUBMIT_UPCAST", false, submit_upcast),
    ("XIAOHU_SWEEP_BUDGET", true, || after(init_sweep_budget, || sweep_budget_us() > 0)),
    ("XIAOHU_TABLEFILL_SIMD", true, tablefill_simd),
    ("XIAOHU_TABLE_TWO_LAYOUTS", true, table_two_layouts),
    ("XIAOHU_TABLE_WORD_INTERN", true, || after(init_table_word_intern, table_word_intern)),
    ("XIAOHU_TARGET_HEAP_RANGES", false, opt_target_heap_ranges),
    ("XIAOHU_TEXEVENTS_DEFER_BLOCKED", true, || after(init_texevents_defer_blocked, texevents_defer_blocked)),
    ("XIAOHU_TEXEVENTS_FILTER", true, texevents_filter),
    ("XIAOHU_TEXEVENTS_HOLD_SINGLE_LOOKUP", true, texevents_hold_single_lookup),
    ("XIAOHU_TEXEVENTS_NOT_SHOWN_FAST", true, texevents_not_shown_fast),
    ("XIAOHU_TEXTURE_FOOTPRINT_FAST", true, texture_footprint_fast),
    ("XIAOHU_TEXTURE_RANGE_BOUNDS", false, texture_range_bounds),
    ("XIAOHU_TEXTURE_STATED_FAST", true, texture_stated_fast),
    ("XIAOHU_TEX_AHEAD", true, tex_ahead),
    ("XIAOHU_TEX_AHEAD_EARLY", true, tex_ahead_early),
    ("XIAOHU_TEX_OBJ_AHEAD", true, || resolve_tex_obj_ahead().is_enabled()),
    ("XIAOHU_TEX_REFILL_DEDUP", true, || after(init_tex_refill_dedup, tex_refill_dedup)),
    ("XIAOHU_TEX_SKIP_IDLE", true, tex_skip_idle),
    ("XIAOHU_TEX_WORKER_POOLS", true, || after(init_tex_worker_pools, tex_worker_pools)),
    ("XIAOHU_THIN_EARLY_LARGE", true, || after(init_thin_early_large, thin_early_large)),
    ("XIAOHU_THIN_POOL_SPLIT", true, || after(init_thin_pool_split, thin_pool_split)),
    ("XIAOHU_THIN_TAIL_BOOST", true, || after(init_thin_tail_boost, thin_tail_boost)),
    ("XIAOHU_TITLE_DEPTH_KEYS", true, title_depth_keys),
    ("XIAOHU_TRIM_BUDGET_ON_DEMAND", false, trim_budget_on_demand),
    ("XIAOHU_TWIN_SCRATCH", true, || after(init_twin_scratch, twin_scratch)),
    ("XIAOHU_UPLOADED_COPY_POOLED", false, opt_uploaded_copy_pooled),
    ("XIAOHU_UPLOAD_HEAP_AHEAD", false, upload_heap_ahead),
    ("XIAOHU_UPLOAD_HEAP_KEEP", true, || after(init_upload_heap_keep, upload_heap_keep)),
    ("XIAOHU_UPLOAD_HEAP_STOCK", false, upload_heap_stock),
    ("XIAOHU_UPLOAD_READERS_SHARE", true, upload_readers_share),
    ("XIAOHU_UPLOAD_RESERVE", true, upload_reserve),
    ("XIAOHU_UPLOAD_SINGLEFLIGHT", true, upload_singleflight),
    ("XIAOHU_UPLOAD_STOCK_EARLY", true, upload_stock_early),
    ("XIAOHU_USER_DATA_FAST", true, user_data_fast),
    ("XIAOHU_USER_DATA_RUNS", false, user_data_runs),
    ("XIAOHU_VEC_PRESIZE_FAST", false, vec_presize_fast),
    ("XIAOHU_VIEW_ENTRY_CACHED_RAW", true, view_entry_cached_raw),
    ("XIAOHU_VIEW_KEEPS_TARGET", true, view_keeps_target),
    ("XIAOHU_VRAM_STOCK", true, || after(init_vram_stock, vram_stock)),
    ("XIAOHU_VRAM_WATERMARKS", true, || after(init_vram_watermarks, vram_watermarks)),
    ("XIAOHU_VSYNC_DIVISOR_HOLD", true, || after(init_vsync_divisor_hold, vsync_divisor_hold)),
    ("XIAOHU_WARM_DRAWN_FIRST", true, warm_drawn_first),
    ("XIAOHU_WARM_MAP_CARRY", true, warm_map_carry),
    ("XIAOHU_WARM_SIBLINGS", true, || after(init_warm_siblings, warm_siblings)),
    ("XIAOHU_WARM_WORKERS_SCALE", true, warm_workers_scale),
    ("XIAOHU_WATCH_INDEX_NO_STALL", true, || after(init_watch_index_no_stall, watch_index_no_stall)),
    ("XIAOHU_WATCH_INDEX_REUSE", true, watch_index_reuse),
    ("XIAOHU_WINDOW_FENCE", true, window_fence),
    ("XIAOHU_WINDOW_MAKE_APART", true, window_make_apart),
    ("XIAOHU_WRITE_PIN", true, write_pin),
];

/// Names read here that are no plain switch, or say nothing by themselves.
const NOT_HERE: &[(&str, &str)] = &[
    ("XIAOHU_CPU_FAST", "the default of 13 rows above; its own test"),
    ("XIAOHU_DIRECT_BINDINGS_FAST", "off without XIAOHU_DIRECT_BINDINGS"),
    ("XIAOHU_HEAP_CHECK", "diagnostics builds only"),
    ("XIAOHU_HITCH_EXPLAIN", "read by its own module; set beside the rows that need it"),
    ("XIAOHU_LOCK_CEILING", "a level, only named in the log here"),
    ("XIAOHU_OPT_RECORD_PRIORITY", "0, off, 1, on, ab"),
    ("XIAOHU_REFLEX_FEED", "off beside XIAOHU_REFLEX_CPU_PAUSE"),
    ("XIAOHU_SUBMIT_SWEEP_BUDGET", "microseconds"),
    ("XIAOHU_UPLOAD_PREP_OFFTHREAD", "off for good"),
];

const ON: [&str; 8] = ["1", "on", "true", "yes", "ON", "True", " yes ", "\"1\""];
const OFF: [&str; 8] = ["0", "off", "false", "no", "OFF", "False", " no ", "\"0\""];

#[test]
fn every_switch_takes_every_documented_word() {
    // Which names the child finds the word under, and what every reader must say.
    const CHILD: &str = "XIAOHU_TEST_SWITCH_WORDS";
    const EXPECT: &str = "XIAOHU_TEST_SWITCH_WORDS_EXPECT";
    let rows = || SWITCHES.iter().copied().chain(crate::heapfeed::SWITCHES.map(|(name, read)| (name, true, read)));
    let alias = |name: &str| name.replacen("XIAOHU_", "VICTORY_", 1);
    let Ok(by) = std::env::var(CHILD) else {
        let test = std::thread::current().name().unwrap().to_owned();
        let words = ON.map(|w| (w, "1")).into_iter().chain(OFF.map(|w| (w, "0")));
        for (word, expect) in words {
            for by in ["XIAOHU_", "VICTORY_"] {
                let mut child = Command::new(std::env::current_exe().unwrap());
                for (name, _) in std::env::vars_os() {
                    let ours = name.to_str().is_some_and(|n| n.starts_with("XIAOHU_") || n.starts_with("VICTORY_"));
                    if ours {
                        child.env_remove(name);
                    }
                }
                for (name, ..) in rows() {
                    child.env(name.replacen("XIAOHU_", by, 1), word);
                }
                child.env("XIAOHU_HITCH_EXPLAIN", word);
                child.args(["--exact", &test, "--nocapture"]).env(CHILD, by).env(EXPECT, expect);
                assert!(child.status().unwrap().success(), "a switch does not take {word:?} by its {by} name");
            }
        }
        return;
    };
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    let wrong: Vec<String> = rows()
        .filter(|&(_, aliased, read)| (by == "XIAOHU_" || aliased) && read() != expect)
        .map(|(name, ..)| if by == "XIAOHU_" { name.to_owned() } else { alias(name) })
        .collect();
    assert!(wrong.is_empty(), "not {}: {}", if expect { "on" } else { "off" }, wrong.join(", "));
}

/// What came with 3.7.0 and no run of the game has shown yet: the name and what
/// its shipped reader says where nobody asks. The same as without it, 3.6's way.
#[rustfmt::skip]
const UNPROVEN: &[(&str, fn() -> bool)] = &[
    ("XIAOHU_AMD_GUARD_WAITS", crate::amdgen::amd_guard_waits),
    ("XIAOHU_CARD_CLOCK_LEAN", crate::host::card_clock_lean),
    ("XIAOHU_FG_COME_BACK", || crate::fgroom::on_for(None, false)),
    ("XIAOHU_FG_SAVED_X", crate::cardmem::mvfg_by_pictures),
    ("XIAOHU_IDLE_RELEASE_APART", || crate::host::idle_release_apart_of(None)),
    ("XIAOHU_LOADING_FPS", || crate::loading_rest::fps_of(None).is_some()),
    ("XIAOHU_MINIMISED_FPS", || crate::minimised::fps_of(None).is_some()),
    ("XIAOHU_MIP_MAKE_APART", mip_make_apart),
    ("XIAOHU_MIP_TEX_WAIT", mip_tex_wait),
    ("XIAOHU_OWNED_UPLOAD_SLOTS", || crate::shadow::parse_upload_slots(None).is_some()),
    ("XIAOHU_PAGER_COMMIT_APART", crate::pager::commit_apart),
    ("XIAOHU_PIECES_MAKE_OFF_LOCK", pieces_make_off_lock),
    ("XIAOHU_PLACED_FREE_UNLOCKED", crate::pager::placed_free_unlocked),
    ("XIAOHU_POOL_MAKE_APART", pool_make_apart),
    ("XIAOHU_POOL_RETIRE_BY_LOOK", pool_retire_by_look),
    ("XIAOHU_POOL_SLOT_MARKS", pool_slot_marks),
    ("XIAOHU_PREPARE_FREE_HUNG", crate::pipeline::frees_hung),
    ("XIAOHU_PRESSURE_NEW_SPELL", pressure_new_spell),
    ("XIAOHU_PRESSURE_STEP_TIME", pressure_step_time),
    ("XIAOHU_RT_DROP_STALE", rt_drop_stale),
    ("XIAOHU_SLOT_FREE_APART", slot_free_apart),
    ("XIAOHU_SLOT_TAKE_OVER", slot_take_over),
    ("XIAOHU_SL_FG_ROOM", crate::cardmem::streamline_counts),
    ("XIAOHU_SL_REFLEX_FPS", crate::reflex::limits_through_streamline),
    ("XIAOHU_STAGING_KEEP", staging_keep),
    ("XIAOHU_STAGE_RANGED_ORDERED", stage_ranged_ordered),
    ("XIAOHU_TEX_SKIP_IDLE", tex_skip_idle),
    ("XIAOHU_VIEW_KEEPS_TARGET", view_keeps_target),
    ("XIAOHU_WC_HEAP_APART", crate::wcdemand::apart),
    ("XIAOHU_WIDE_FADES", crate::planes::wide_fades),
    ("XIAOHU_WINDOW_MAKE_APART", window_make_apart),
    ("XIAOHU_WRITE_PIN", write_pin),
];

/// (Nothing sets them in a test run.)
#[test]
fn what_has_not_been_run_is_off_until_asked_for() {
    let on: Vec<&str> = UNPROVEN.iter().filter(|(_, read)| read()).map(|row| row.0).collect();
    assert!(on.is_empty(), "on, though nobody asks: {on:?}");
    // What is the other way round: 3.6 makes these.
    assert!(crate::mvfg::reads_bare(), "the picture without the interface, for MVFG too");
    for mb in [None, Some(4_096), Some(7_895), Some(12_010)] {
        assert_eq!(decide_card_staging(card_staging_said(None, None), mb), (true, "on"), "{mb:?}");
    }
}

#[test]
fn heap_parts_can_be_for_uploads_alone() {
    let of = |text: &str| heap_parts_in(Some(std::ffi::OsStr::new(text)));
    assert_eq!((of("upload"), of(" Upload "), of("1"), of("0")), (HeapParts::Uploads, HeapParts::Uploads, HeapParts::Both, HeapParts::Off));
    // (A word nobody knows is read as on, as for every switch: `switch::value_on`.)
    assert_eq!((heap_parts_in(None), of(""), of("some")), (HeapParts::Off, HeapParts::Off, HeapParts::Both));
}

/// The table says of each of them that it is off.
#[test]
fn the_table_says_that_what_has_not_been_run_is_off() {
    let table = include_str!("../../../docs/environment-variables.md");
    let others = ["XIAOHU_AMD_WHOLE_TILES", "XIAOHU_DSTORAGE_JOIN_PACKED", "XIAOHU_PASSES_ASIDE", "XIAOHU_RT_MAX_BATCH"];
    for name in UNPROVEN.iter().map(|row| row.0).chain(others) {
        let row = table.lines().find(|line| line.starts_with(&format!("| `{name}` |"))).expect(name);
        assert_eq!(row.split(" | ").nth(2), Some("`0` (off)"), "{name}");
    }
}

#[test]
fn every_switch_read_here_is_put_through_the_words() {
    let sources =
        [include_str!("perf_flags.rs"), include_str!("heapfeed.rs"), include_str!("heapfeed_lanes.rs")];
    let known = |name: &str| {
        SWITCHES.iter().any(|row| row.0 == name)
            || crate::heapfeed::SWITCHES.iter().any(|row| row.0 == name)
            || NOT_HERE.iter().any(|row| row.0 == name)
            || name.starts_with("XIAOHU_TEST_")
    };
    let mut missing = std::collections::BTreeSet::new();
    let mut found = 0;
    for line in sources.iter().flat_map(|s| s.lines()) {
        let code = line.split("//").next().unwrap_or_default();
        // A name is a string of its own: between two quotes, nothing beside it.
        for text in code.split('"').skip(1).step_by(2) {
            let name = text.starts_with("XIAOHU_")
                && text.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            if name {
                found += 1;
                if !known(text) {
                    missing.insert(text);
                }
            }
        }
    }
    assert!(found > 300, "only {found} names: the scan reads nothing");
    assert!(missing.is_empty(), "give each a row in SWITCHES, or a reason in NOT_HERE: {missing:?}");
}
