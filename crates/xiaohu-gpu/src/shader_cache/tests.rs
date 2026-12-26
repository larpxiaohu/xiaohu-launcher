use super::*;

#[test]
fn shader_writer_channel_bound_scales_with_ram() {
    let gib = 1u64 << 30;
    assert_eq!(resolve_shader_writer_channel_bound(Some(16 * gib)), 64);
    assert_eq!(resolve_shader_writer_channel_bound(Some(19 * gib)), 64);
    assert_eq!(resolve_shader_writer_channel_bound(Some(20 * gib)), 256);
    assert_eq!(resolve_shader_writer_channel_bound(Some(32 * gib)), 256);
    assert_eq!(resolve_shader_writer_channel_bound(Some(64 * gib)), 256);
    assert_eq!(resolve_shader_writer_channel_bound(None), 256);
    assert_eq!(resolve_shader_writer_channel_bound(Some(0)), 256);
}

#[test]
fn wait_pending_bounded_returns_promptly_when_empty_and_stops_at_budget() {
    let zero = AtomicU64::new(0);
    assert!(wait_pending_bounded(&zero, Duration::ZERO));
    assert!(wait_pending_bounded(&zero, Duration::from_secs(1)));

    let stuck = AtomicU64::new(3);
    assert!(!wait_pending_bounded(&stuck, Duration::ZERO));
    let started = std::time::Instant::now();
    assert!(!wait_pending_bounded(&stuck, Duration::from_millis(25)));
    assert!(started.elapsed() < Duration::from_millis(500));
}

fn base_settings<'a>(extra_switches: &'a BTreeMap<&'a str, Vec<u8>>) -> SettingsKeyInputs<'a> {
    SettingsKeyInputs {
        loop_limit: xiaohu_shader::emit::DEFAULT_LOOP_LIMIT,
        view_heap_limit: 1_000_000,
        view_title_limit: 500_000,
        host_uses_wave32: true,
        host_float_bits: 0,
        nvidia_user_zero: true,
        hw_rt: false,
        hw_rt_lift: true,
        hwrt_min_t: true,
        bvh_miss: true,
        amd_heap_index_split: false,
        amd_heap_first_lane: false,
        amd_coherent_views: false,
        amd_bvh_fences: false,
        amd_wave32_fallback: false,
        amd_wave32_lane_mask: true,
        amd_loop_exit: false,
        amd_join_edges: false,
        amd_scalar_clamp: false,
        amd_rq_lane_guard: false,
        shader_cfg_simplify: true,
        shader_float_bitcast_opt: true,
        shader_known_bits: false,
        shader_fp_clean: false,
        shader_fp_class: false,
        shader_wave_mem_opt: false,
        shader_wave_uniform: false,
        shader_plain_branch: false,
        defer_pixel_discards: false,
        amd_no_live_quads: None,
        intel_forms: 0,
        table_atomics_scope: None,
        shader_opt: 255,
        shader_d2: false,
        loop_report: false,
        mesh_edge_flags: false,
        ps_keep_waterfall_enabled: false,
        native_f16: false,
        host_f32tof16: false,
        barycentrics_emulated: false,
        early_depth_recover: false,
        extra_shader_fixes: false,
        sun_tile_pack: false,
        direct_bindings: 0,
        dxil_opt: None,
        sampler_sec_bias: None,
        user_data_dense: false,
        user_table_words: false,
        shift_words: false,
        user_table_hot: false,
        nvidia_promoted_zero: false,
        quad_mask_zero: false,
        deriv_lanes: false,
        road_sample_grad: false,
        mesh_fold: false,
        mesh_flat: false,
        extra_switches,
    }
}

#[test]
fn collect_extra_switches_omits_unset_and_normalized_switches() {
    let names = [
        "XIAOHU_SHADER_LOOP_LIMIT",
        "XIAOHU_SHADER_OPT",
        "XIAOHU_LOOP_REPORT",
        "XIAOHU_MESH_EDGE_FLAGS",
        "XIAOHU_HOST_NATIVE16",
        "XIAOHU_HOST_F32TOF16",
        "XIAOHU_DEFER_DISCARDS",
        "XIAOHU_DIRECT_BINDINGS",
        "VICTORY_DIRECT_BINDINGS",
        "XIAOHU_DXIL_OPT",
        "VICTORY_DXIL_OPT",
        "XIAOHU_EARLY_DEPTH_RECOVER",
        "VICTORY_EARLY_DEPTH_RECOVER",
        "XIAOHU_EXTRA_SHADER_FIXES",
        "VICTORY_EXTRA_SHADER_FIXES",
        "XIAOHU_SUN_TILE_PACK",
        "VICTORY_SUN_TILE_PACK",
        "XIAOHU_NVIDIA_USER_ZERO",
        "XIAOHU_NAN_SCRUB",
        "XIAOHU_TESS_MESH_FIX",
        "XIAOHU_USER_DATA_DENSE",
        "XIAOHU_USER_TABLE_WORDS",
        "XIAOHU_SHIFT_WORDS",
        "XIAOHU_WIDE_JOINS_ANY_GROUP",
    ];
    let got = collect_extra_switches(&names, |name| match name {
        "XIAOHU_SHADER_OPT" => Some(OsString::from("0")),
        "XIAOHU_MESH_EDGE_FLAGS" => Some(OsString::from("1")),
        "XIAOHU_HOST_NATIVE16" => Some(OsString::from("1")),
        "XIAOHU_HOST_F32TOF16" => Some(OsString::from("1")),
        "XIAOHU_DIRECT_BINDINGS" => Some(OsString::from("a")),
        "VICTORY_DIRECT_BINDINGS" => Some(OsString::from("a")),
        "XIAOHU_DXIL_OPT" => Some(OsString::from("barriers")),
        "VICTORY_DXIL_OPT" => Some(OsString::from("barriers")),
        "XIAOHU_EARLY_DEPTH_RECOVER" => Some(OsString::from("1")),
        "VICTORY_EARLY_DEPTH_RECOVER" => Some(OsString::from("1")),
        "XIAOHU_EXTRA_SHADER_FIXES" => Some(OsString::from("1")),
        "VICTORY_EXTRA_SHADER_FIXES" => Some(OsString::from("1")),
        "XIAOHU_SUN_TILE_PACK" => Some(OsString::from("1")),
        "VICTORY_SUN_TILE_PACK" => Some(OsString::from("1")),
        "XIAOHU_USER_DATA_DENSE" => Some(OsString::from("1")),
        "XIAOHU_USER_TABLE_WORDS" => Some(OsString::from("1")),
        "XIAOHU_SHIFT_WORDS" => Some(OsString::from("1")),
        "XIAOHU_WIDE_JOINS_ANY_GROUP" => Some(OsString::from("1")),
        "XIAOHU_NAN_SCRUB" => Some(OsString::from("")),
        _ => None,
    });
    assert!(xiaohu_shader::SWITCHES.contains(&"XIAOHU_WIDE_JOINS_ANY_GROUP"));
    assert_eq!(got.len(), 1);
    assert_eq!(got.get("XIAOHU_NAN_SCRUB").map(Vec::as_slice), Some(&[][..]));
    assert!(!got.contains_key("XIAOHU_WIDE_JOINS_ANY_GROUP"));
    assert!(!got.contains_key("XIAOHU_TESS_MESH_FIX"));
    assert!(!got.contains_key("XIAOHU_USER_DATA_DENSE"));
    assert!(!got.contains_key("XIAOHU_USER_TABLE_WORDS"));
    assert!(!got.contains_key("XIAOHU_SHIFT_WORDS"));
    assert!(!got.contains_key("XIAOHU_SHADER_OPT"));
    assert!(!got.contains_key("XIAOHU_MESH_EDGE_FLAGS"));
    assert!(!got.contains_key("XIAOHU_HOST_NATIVE16"));
    assert!(!got.contains_key("XIAOHU_HOST_F32TOF16"));
    assert!(!got.contains_key("XIAOHU_DIRECT_BINDINGS"));
    assert!(!got.contains_key("VICTORY_DIRECT_BINDINGS"));
    assert!(!got.contains_key("XIAOHU_DXIL_OPT"));
    assert!(!got.contains_key("VICTORY_DXIL_OPT"));
    assert!(!got.contains_key("XIAOHU_EARLY_DEPTH_RECOVER"));
    assert!(!got.contains_key("VICTORY_EARLY_DEPTH_RECOVER"));
    assert!(!got.contains_key("XIAOHU_EXTRA_SHADER_FIXES"));
    assert!(!got.contains_key("VICTORY_EXTRA_SHADER_FIXES"));
    assert!(!got.contains_key("XIAOHU_SUN_TILE_PACK"));
    assert!(!got.contains_key("VICTORY_SUN_TILE_PACK"));
}

#[test]
fn canonical_settings_digest_changes_on_effective_settings_and_extra_switches() {
    let empty = BTreeMap::new();
    let base = base_settings(&empty);
    let base_digest = settings_digest_from(&base);
    let base_build = build_digest_from(&BuildKeyInputs {
        sources_digest: [0x11u8; 32],
        settings: base,
    });
    assert_ne!(base_digest, base_build);

    let mut mesh = base;
    mesh.mesh_edge_flags = true;
    assert_ne!(settings_digest_from(&mesh), base_digest);

    let mut wf = base;
    wf.ps_keep_waterfall_enabled = true;
    assert_ne!(settings_digest_from(&wf), base_digest);

    let mut bary = base;
    bary.barycentrics_emulated = true;
    assert_ne!(settings_digest_from(&bary), base_digest);

    let mut early_depth = base;
    early_depth.early_depth_recover = true;
    assert_ne!(settings_digest_from(&early_depth), base_digest);

    let mut dxil_opt = base;
    dxil_opt.dxil_opt = Some("barriers");
    assert_ne!(settings_digest_from(&dxil_opt), base_digest);
    assert_ne!(
        build_digest_from(&BuildKeyInputs {
            sources_digest: [0x11u8; 32],
            settings: early_depth,
        }),
        base_build
    );

    let mut extra_fixes = base;
    extra_fixes.extra_shader_fixes = true;
    assert_ne!(settings_digest_from(&extra_fixes), base_digest);

    let mut sun_pack = base;
    sun_pack.sun_tile_pack = true;
    assert_ne!(settings_digest_from(&sun_pack), base_digest);
    assert_ne!(
        build_digest_from(&BuildKeyInputs {
            sources_digest: [0x11u8; 32],
            settings: sun_pack,
        }),
        base_build
    );

    let mut direct_a = base;
    direct_a.direct_bindings = 1;
    let mut direct_b = base;
    direct_b.direct_bindings = 2;
    assert_ne!(settings_digest_from(&direct_a), base_digest);
    assert_ne!(settings_digest_from(&direct_b), base_digest);

    let mut kb = base;
    kb.shader_known_bits = true;
    let kb_digest = settings_digest_from(&kb);
    assert_ne!(kb_digest, base_digest);

    let mut fp = base;
    fp.shader_fp_clean = true;
    let fp_digest = settings_digest_from(&fp);
    assert_ne!(fp_digest, base_digest);
    assert_ne!(fp_digest, kb_digest);

    let mut both = base;
    both.shader_known_bits = true;
    both.shader_fp_clean = true;
    let both_digest = settings_digest_from(&both);
    assert_ne!(both_digest, base_digest);
    assert_ne!(both_digest, kb_digest);
    assert_ne!(both_digest, fp_digest);

    let mut class = base;
    class.shader_fp_class = true;
    let class_digest = settings_digest_from(&class);
    assert_ne!(class_digest, base_digest);
    assert_ne!(class_digest, kb_digest);
    assert_ne!(class_digest, fp_digest);
    assert_ne!(class_digest, both_digest);
    let mut all3 = both;
    all3.shader_fp_class = true;
    assert_ne!(settings_digest_from(&all3), both_digest);
    assert_ne!(settings_digest_from(&all3), class_digest);
    let mut wave_mem = base;
    wave_mem.shader_wave_mem_opt = true;
    let wave_mem_digest = settings_digest_from(&wave_mem);
    assert_ne!(wave_mem_digest, base_digest);
    assert_ne!(wave_mem_digest, class_digest);
    let mut wave_uni = base;
    wave_uni.shader_wave_uniform = true;
    let wave_uni_digest = settings_digest_from(&wave_uni);
    assert_ne!(wave_uni_digest, base_digest);
    assert_ne!(wave_uni_digest, wave_mem_digest);
    assert_ne!(settings_digest_from(&direct_a), settings_digest_from(&direct_b));
    assert_ne!(
        build_digest_from(&BuildKeyInputs {
            sources_digest: [0x11u8; 32],
            settings: direct_a,
        }),
        base_build
    );
    assert_ne!(
        build_digest_from(&BuildKeyInputs {
            sources_digest: [0x11u8; 32],
            settings: direct_b,
        }),
        base_build
    );
    assert_ne!(
        build_digest_from(&BuildKeyInputs {
            sources_digest: [0x11u8; 32],
            settings: direct_a,
        }),
        build_digest_from(&BuildKeyInputs {
            sources_digest: [0x11u8; 32],
            settings: direct_b,
        })
    );
    let mut direct_and_dxil = direct_a;
    direct_and_dxil.dxil_opt = Some("barriers");
    assert_ne!(
        settings_digest_from(&direct_and_dxil),
        settings_digest_from(&direct_a)
    );
    assert_ne!(
        settings_digest_from(&direct_and_dxil),
        settings_digest_from(&dxil_opt)
    );
    assert_ne!(
        build_digest_from(&BuildKeyInputs {
            sources_digest: [0x11u8; 32],
            settings: dxil_opt,
        }),
        base_build
    );
    let mut sec_title = base;
    sec_title.sampler_sec_bias = Some("title");
    let mut sec_upscaler = base;
    sec_upscaler.sampler_sec_bias = Some("upscaler");
    assert_ne!(settings_digest_from(&sec_title), base_digest);
    assert_ne!(settings_digest_from(&sec_upscaler), base_digest);
    assert_ne!(settings_digest_from(&sec_title), settings_digest_from(&sec_upscaler));
    assert_ne!(
        build_digest_from(&BuildKeyInputs {
            sources_digest: [0x11u8; 32],
            settings: sec_title,
        }),
        base_build
    );
    assert_ne!(
        build_digest_from(&BuildKeyInputs {
            sources_digest: [0x11u8; 32],
            settings: sec_upscaler,
        }),
        base_build
    );

    let mut extra = BTreeMap::new();
    extra.insert("XIAOHU_NAN_SCRUB", b"1".to_vec());
    let with_extra = base_settings(&extra);
    assert_ne!(settings_digest_from(&with_extra), base_digest);

    // Length-prefixed framing distinguishes (k="AB", v="C") from (k="A", v="BC").
    let mut split_a = BTreeMap::new();
    split_a.insert("AB", b"C".to_vec());
    let mut split_b = BTreeMap::new();
    split_b.insert("A", b"BC".to_vec());
    assert_ne!(
        settings_digest_from(&base_settings(&split_a)),
        settings_digest_from(&base_settings(&split_b))
    );
}

fn dummy_host_shader(dxil: Vec<u8>) -> HostShader {
    HostShader {
        stage: HwStage::Cs,
        dxil,
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0, 0],
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        packed_shifts: false,
        promoted_cbvs: Vec::new(),
        promoted_srvs: Vec::new(),
    }
}

#[test]
fn encode_decode_roundtrips_promoted_cbvs_and_srvs() {
    let mut s = dummy_host_shader(vec![1, 2, 3, 4]);
    s.packed_shifts = true;
    s.promoted_cbvs.push(PromotedCbv {
        reg: 0,
        table_slot: 1,
        table_dword: 0,
    });
    s.promoted_srvs.push(PromotedSrv {
        reg: 0,
        table_slot: 1,
        table_dword: 8,
        dxil_kind: 2,
        elem_type: 9,
        shift_slot: u8::MAX,
    });
    s.promoted_srvs.push(PromotedSrv {
        reg: 1,
        table_slot: 1,
        table_dword: 16,
        dxil_kind: 11,
        elem_type: 0,
        shift_slot: 0,
    });
    let bytes = encode(&s);
    let back = decode(&bytes).expect("decode round-trip");
    assert!(back.packed_shifts);
    assert_eq!(back.promoted_cbvs, s.promoted_cbvs);
    assert_eq!(back.promoted_srvs, s.promoted_srvs);
}

#[test]
fn cached_coalesces_concurrent_misses_and_retries_errors() {
    use std::sync::atomic::AtomicUsize;
    use std::sync::Barrier;

    const WORKERS: usize = 8;
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "xiaohu-shader-coalesce-{}-{unique}",
        std::process::id()
    ));
    let _space_bypass = crate::cache_space::bypass_for_test_dir(&dir);
    let cache = Cache::open(&dir).unwrap();
    let build = [0x11u8; 32];
    let rules = [0x22u8; 32];
    let start = Barrier::new(WORKERS);
    let calls = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            let (cache, start, calls) = (&cache, &start, &calls);
            scope.spawn(move || {
                start.wait();
                let shader = cached(
                    cache,
                    "test.shader",
                    &build,
                    true,
                    false,
                    &rules,
                    b"same-container",
                    |c| {
                        calls.fetch_add(1, Ordering::Relaxed);
                        std::thread::sleep(Duration::from_millis(40));
                        Ok(dummy_host_shader(c.to_vec()))
                    },
                )
                .unwrap();
                assert_eq!(shader.dxil, b"same-container");
            });
        }
    });
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    // Failed translation must not poison the flight map and can be retried.
    let attempts = AtomicUsize::new(0);
    let err = cached(
        &cache,
        "test.shader",
        &build,
        true,
        false,
        &rules,
        b"retry-container",
        |_| {
            attempts.fetch_add(1, Ordering::Relaxed);
            Err("transient".to_owned())
        },
    );
    assert!(err.is_err());
    let ok = cached(
        &cache,
        "test.shader",
        &build,
        true,
        false,
        &rules,
        b"retry-container",
        |c| {
            attempts.fetch_add(1, Ordering::Relaxed);
            Ok(dummy_host_shader(c.to_vec()))
        },
    )
    .unwrap();
    assert_eq!(ok.dxil, b"retry-container");
    assert_eq!(attempts.load(Ordering::Relaxed), 2);

    flush_writer();
    let key = CacheKey::from_parts(
        "test.shader",
        SHADER_CACHE_VERSION,
        &[&build[..], &[1], &[0], &rules[..], b"same-container"],
    );
    assert!(!shader_flights().lock().unwrap().contains_key(&cache.path_for(&key)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[path = "../../../xiaohu-shader/tests/page_boundaries/dispatch.rs"]
mod page_boundary;

#[test]
#[ignore = "requires D3D12 with shader model 6.6"]
fn page_boundary_shader_cache_replays_dispatch() {
    use xiaohu_shader::emit::{self, host::Host};

    let host = Host::new().expect("D3D12 host");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("xiaohu-shader-boundary-{}-{unique}", std::process::id()));
    let _space_bypass = crate::cache_space::bypass_for_test_dir(&dir);
    let cache = Cache::open(&dir).expect("create empty shader cache");
    let lookup = |cache: &Cache, container: &[u8], translate: fn(&[u8]) -> Result<HostShader, String>| {
        let build = build();
        cached(
            cache,
            "shader.dxil",
            build,
            emit::host_uses_wave32(),
            emit::differs_by_diagnostics(container),
            &emit::rules_for(container),
            container,
            translate,
        )
        .expect("load shader translation")
    };

    let before = counts();
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |bytes| emit::translate(bytes).map_err(|e| e.to_string()))
    });
    assert_eq!(counts(), (before.0, before.1 + 1), "cold dispatch must translate");
    flush_writer();

    let cache = Cache::open(&dir).expect("reopen populated shader cache");
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |_| panic!("disk cache did not serve the translation"))
    });
    assert_eq!(counts(), (before.0 + 1, before.1 + 1), "warm dispatch must load from disk");
    std::fs::remove_dir_all(dir).expect("remove test shader cache");
}

#[test]
fn scoped_rules_invalidation_preserves_unaffected_cache_entries() {
    use std::sync::atomic::AtomicUsize;

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("xiaohu-shader-scoped-{}-{unique}", std::process::id()));
    let _space_bypass = crate::cache_space::bypass_for_test_dir(&dir);
    let cache = Cache::open(&dir).expect("open scoped cache");

    let stub = |tag: u8| -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: vec![0x44, 0x58, 0x42, 0x43, tag],
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0, 0],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            packed_shifts: false,
            promoted_cbvs: Vec::new(),
            promoted_srvs: Vec::new(),
        }
    };

    let build_digest = [0xAAu8; 32];
    let containers: [&[u8]; 4] = [
        b"bucket-rayquery",
        b"bucket-alike",
        b"bucket-own-bits",
        b"bucket-plain",
    ];
    let base_rules: [[u8; 32]; 4] = [[1u8; 32], [2u8; 32], [3u8; 32], [0u8; 32]];

    let run_pass = |rules: &[[u8; 32]; 4]| -> usize {
        let misses = AtomicUsize::new(0);
        for (i, &c) in containers.iter().enumerate() {
            let tag = i as u8;
            let got = cached(&cache, "shader.dxil", &build_digest, true, false, &rules[i], c, |_| {
                misses.fetch_add(1, Ordering::Relaxed);
                Ok(stub(tag))
            })
            .expect("cached lookup");
            assert_eq!(got.dxil, vec![0x44, 0x58, 0x42, 0x43, tag]);
        }
        flush_writer();
        misses.load(Ordering::Relaxed)
    };

    // Cold pass: all 4 entries miss.
    assert_eq!(run_pass(&base_rules), 4);
    // Warm pass: all 4 hit on disk.
    assert_eq!(run_pass(&base_rules), 0);

    // Independent change in each scoped bucket invalidates only that 1 entry; 3 remain warm.
    for bucket in 0..3 {
        let mut mutated = base_rules;
        mutated[bucket][0] ^= 0xFF;
        assert_eq!(run_pass(&mutated), 1, "bucket {bucket} flip must miss exactly 1 entry");
        // Immediate replay with the mutated rules is 100% warm again.
        assert_eq!(run_pass(&mutated), 0);
    }

    // Aux-only edit leaves both `build_digest` and `rules` unchanged: 0 misses.
    assert_eq!(run_pass(&base_rules), 0);
    std::fs::remove_dir_all(dir).expect("remove test scoped cache");
}

#[test]
fn committed_guard_changes_amd_digests_without_touching_nvidia() {
    let extra = BTreeMap::new();
    let nvidia = base_settings(&extra);
    let mut amd_guarded = base_settings(&extra);
    amd_guarded.intel_forms = xiaohu_shader::emit::INTEL_COMMITTED_GUARD;
    assert_eq!(nvidia.intel_forms, 0);
    assert_ne!(settings_digest_from(&nvidia), settings_digest_from(&amd_guarded));
    let sources_digest = [0x33u8; 32];
    assert_ne!(
        build_digest_from(&BuildKeyInputs { sources_digest, settings: nvidia }),
        build_digest_from(&BuildKeyInputs { sources_digest, settings: amd_guarded }),
    );
}

/// The settings part of the cache key as it was before the Intel group forms, for the settings
/// of a card of another maker: hashed here in the order the key always had, with the two forms
/// nowhere in it. An Intel card's key names each form.
#[test]
fn intel_group_forms_key_intel_cards_alone() {
    use xiaohu_shader::emit::{
        INTEL_COMMITTED_GUARD, INTEL_EVERY_THREAD_WAITS, INTEL_LDS_WAVE_FENCE, INTEL_MESH_FOLD,
        INTEL_TABLE_ATOMICS, parse_intel_group_forms,
    };
    let extra = BTreeMap::new();
    let digest = |forms: u8| {
        let mut settings = base_settings(&extra);
        settings.intel_forms = forms;
        settings_digest_from(&settings)
    };
    // What the forms add on NVIDIA (nothing before, nothing now) and on AMD (the guard alone).
    let others = parse_intel_group_forms(None, None, false);
    assert_eq!(others, 0);
    assert_eq!(digest(others), settings_digest_from(&base_settings(&extra)));
    assert_eq!(digest(INTEL_COMMITTED_GUARD | others), digest(INTEL_COMMITTED_GUARD));
    // An Intel card: each form gives a key of its own.
    let intel = INTEL_COMMITTED_GUARD | INTEL_TABLE_ATOMICS | INTEL_LDS_WAVE_FENCE;
    let keys = [
        digest(intel),
        digest(intel | INTEL_EVERY_THREAD_WAITS),
        digest(intel | INTEL_MESH_FOLD),
        digest(intel | INTEL_EVERY_THREAD_WAITS | INTEL_MESH_FOLD),
    ];
    for (k, a) in keys.iter().enumerate() {
        assert!(!keys[..k].contains(a), "form set {k} shares a key");
    }
    // The names stay out of the list every PC's keys hash.
    for name in ["XIAOHU_INTEL_EVERY_THREAD_WAITS", "XIAOHU_INTEL_MESH_FOLD"] {
        assert!(!xiaohu_shader::SWITCHES.contains(&name), "{name}");
    }
}

#[test]
fn shader_plain_branch_keys_only_when_active() {
    let extra = BTreeMap::new();
    let off = base_settings(&extra);
    let mut on = base_settings(&extra);
    on.shader_plain_branch = true;
    assert_ne!(settings_digest_from(&off), settings_digest_from(&on));
    let sources_digest = [0x44u8; 32];
    assert_ne!(
        build_digest_from(&BuildKeyInputs { sources_digest, settings: off }),
        build_digest_from(&BuildKeyInputs { sources_digest, settings: on }),
    );
    let raw = collect_extra_switches(
        &["XIAOHU_SHADER_PLAIN_BRANCH", "VICTORY_SHADER_PLAIN_BRANCH"],
        |_| Some(OsString::from("1")),
    );
    assert!(raw.is_empty());
}

#[test]
fn shader_d2_keys_only_when_active() {
    let extra = BTreeMap::new();
    let off = base_settings(&extra);
    let mut on = base_settings(&extra);
    on.shader_d2 = true;
    assert_ne!(settings_digest_from(&off), settings_digest_from(&on));
    let raw = collect_extra_switches(
        &["XIAOHU_SHADER_D2", "VICTORY_SHADER_D2"],
        |_| Some(OsString::from("1")),
    );
    assert!(raw.is_empty());
}

#[test]
fn native_f16_changes_both_translation_digests() {
    let extra = BTreeMap::new();
    let off = base_settings(&extra);
    let mut on = base_settings(&extra);
    on.native_f16 = true;
    assert_ne!(settings_digest_from(&off), settings_digest_from(&on));
    let sources_digest = [0x22u8; 32];
    assert_ne!(
        build_digest_from(&BuildKeyInputs { sources_digest, settings: off }),
        build_digest_from(&BuildKeyInputs { sources_digest, settings: on }),
    );
    let raw = collect_extra_switches(&["XIAOHU_HOST_NATIVE16"], |_| Some(OsString::from("1")));
    assert!(raw.is_empty());
}

#[test]
fn host_f32tof16_changes_both_translation_digests_and_legacy_mul_switches_are_noop() {
    let extra = BTreeMap::new();
    let off = base_settings(&extra);
    let mut on = base_settings(&extra);
    on.host_f32tof16 = true;
    assert_ne!(settings_digest_from(&off), settings_digest_from(&on));
    let sources_digest = [0x22u8; 32];
    assert_ne!(
        build_digest_from(&BuildKeyInputs { sources_digest, settings: off }),
        build_digest_from(&BuildKeyInputs { sources_digest, settings: on }),
    );
    let raw = collect_extra_switches(&["XIAOHU_HOST_F32TOF16"], |_| Some(OsString::from("1")));
    assert!(raw.is_empty());
    // Legacy no-op variables must not evict translations when users still set them.
    let legacy_noop_values = std::collections::HashMap::from([
        ("XIAOHU_IEEE_MUL", OsString::from("1")),
        ("XIAOHU_IEEE_MUL_KEEP", OsString::from("1")),
    ]);
    let legacy_noop_extra = collect_extra_switches(xiaohu_shader::SWITCHES, |name| {
        legacy_noop_values.get(name).cloned()
    });
    assert!(
        legacy_noop_extra.is_empty(),
        "legacy no-op float switches must not invalidate the shader cache: {legacy_noop_extra:?}"
    );
}

fn user_data_layout_digests(dense: Option<&str>, words: Option<&str>) -> ([u8; 32], [u8; 32]) {
    let sources_digest = [0x42u8; 32];
    let (user_data_dense, user_table_words) = xiaohu_shader::emit::user_data_layout_in(
        dense.map(std::ffi::OsStr::new),
        words.map(std::ffi::OsStr::new),
    );
    let env: std::collections::HashMap<&str, OsString> =
        [("XIAOHU_USER_DATA_DENSE", dense), ("XIAOHU_USER_TABLE_WORDS", words)]
            .into_iter()
            .filter_map(|(name, value)| Some((name, OsString::from(value?))))
            .collect();
    let extra = collect_extra_switches(xiaohu_shader::SWITCHES, |name| env.get(name).cloned());
    assert!(extra.is_empty(), "the layout switches' text is not in the key: {extra:?}");
    let settings = SettingsKeyInputs {
        user_data_dense,
        user_table_words,
        ..base_settings(&extra)
    };
    (
        settings_digest_from(&settings),
        build_digest_from(&BuildKeyInputs { sources_digest, settings }),
    )
}

#[test]
fn user_data_layout_changes_both_keys_and_list_words_need_the_dense_layout() {
    let sources_digest = [0x42u8; 32];
    let empty = BTreeMap::new();
    let base = base_settings(&empty);
    let digests = |settings: SettingsKeyInputs<'_>| {
        (
            settings_digest_from(&settings),
            build_digest_from(&BuildKeyInputs { sources_digest, settings }),
        )
    };
    let off = digests(base);
    let dense = digests(SettingsKeyInputs { user_data_dense: true, ..base });
    let both = SettingsKeyInputs { user_data_dense: true, user_table_words: true, ..base };
    let words = digests(both);
    let hot = digests(SettingsKeyInputs { user_table_hot: true, ..both });
    for (a, b) in [(off, dense), (off, words), (dense, words), (words, hot)] {
        assert_ne!(a.0, b.0);
        assert_ne!(a.1, b.1);
    }
    // Shift words work with every layout.
    for (with, layout) in [(off, base), (words, both)] {
        let shift = digests(SettingsKeyInputs { shift_words: true, ..layout });
        assert_ne!(shift.0, with.0);
        assert_ne!(shift.1, with.1);
    }
    // No list word is made without the dense layout: the same translations, the same key.
    assert_eq!(digests(SettingsKeyInputs { user_table_words: true, ..base }), off);
    // Ranking without list words to rank: the same translation, the same keys.
    assert_eq!(digests(SettingsKeyInputs { user_table_hot: true, ..base }), off);
}

#[test]
fn user_data_layout_switches_key_by_their_answer_not_their_text() {
    let sources_digest = [0x42u8; 32];
    let empty = BTreeMap::new();
    let base = base_settings(&empty);
    let off = user_data_layout_digests(None, None);
    let default = (
        settings_digest_from(&base),
        build_digest_from(&BuildKeyInputs { sources_digest, settings: base }),
    );
    assert_eq!(off, default, "unset keeps the default key");
    // Off however it is spelled, and list words without the dense layout (which make
    // none), keep the default key: the same translations as with both unset.
    for (dense, words) in [
        (Some("0"), None),
        (Some(""), None),
        (None, Some("0")),
        (Some(" OFF "), Some("no")),
        (Some("\"0\""), Some("false")),
        (None, Some("1")),
        (Some("false"), Some("on")),
    ] {
        assert_eq!(user_data_layout_digests(dense, words), off, "{dense:?}, {words:?}");
    }
    // One key for the dense layout alone, however it is spelled.
    let dense = user_data_layout_digests(Some("1"), None);
    assert_ne!(dense.0, off.0);
    assert_ne!(dense.1, off.1);
    for (d, w) in [
        (Some("on"), None),
        (Some(" Yes "), Some("0")),
        (Some("TRUE"), Some("")),
        (Some("\"1\""), Some("off")),
        // Not a switch word: read as on (with a warning), and keyed as on.
        (Some("2"), None),
    ] {
        assert_eq!(user_data_layout_digests(d, w), dense, "{d:?}, {w:?}");
    }
    // And one for the dense layout with list words.
    let words = user_data_layout_digests(Some("1"), Some("1"));
    for other in [off, dense] {
        assert_ne!(words.0, other.0);
        assert_ne!(words.1, other.1);
    }
    for (d, w) in [
        (Some("on"), Some("yes")),
        (Some(" 1"), Some("TRUE ")),
        (Some("\"on\""), Some("\"1\"")),
    ] {
        assert_eq!(user_data_layout_digests(d, w), words, "{d:?}, {w:?}");
    }
}

/// `host_shader_console_layout` makes the translations of replaced programs
/// inside `with_console_layout`, where `user_data_dense()` answers no, and the
/// cache key ([`build`], made once) is taken there when that is the first
/// translation. The key must still name the process's layout: under a default
/// key taken there, dense translations would be stored where a process without
/// the switch, and a replacement in it, would take them for console-layout ones.
/// With the switches unset both answers are off; the suite run with the
/// switches on checks the other side.
#[test]
fn the_key_records_the_process_layout_inside_a_console_layout_translation() {
    let read = || {
        with_current_settings(|s| (s.user_data_dense, s.user_table_words, settings_digest_from(s)))
    };
    let outside = read();
    let inside = xiaohu_shader::emit::with_console_layout(|| {
        assert!(!xiaohu_shader::emit::user_data_dense(), "the console layout is in force");
        read()
    });
    assert_eq!(inside, outside);
    assert_eq!((outside.0, outside.1), xiaohu_shader::emit::user_data_layout());
}

#[test]
fn shader_digest_keep_reuses_unchanged_and_retranslates_changed_across_builds() {
    use std::sync::atomic::AtomicUsize;

    let dir = std::env::temp_dir().join(format!(
        "xiaohu-shader-digest-keep-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _space_bypass = crate::cache_space::bypass_for_test_dir(&dir);
    let cache = Cache::open(&dir).unwrap();
    let settings_digest = [0x33u8; 32];
    let rules = [0x44u8; 32];
    let build_v1 = [0xA1u8; 32];
    let build_v2 = [0xB2u8; 32];

    let prog_same = b"console-container-unchanged";
    let prog_changed = b"console-container-changed";
    let prog_unlisted = b"console-container-unlisted";

    let shader_same = dummy_host_shader(b"DXIL-SAME-V1".to_vec());
    let shader_changed_v1 = dummy_host_shader(b"DXIL-CHANGED-V1".to_vec());
    let shader_changed_v2 = dummy_host_shader(b"DXIL-CHANGED-V2".to_vec());
    let shader_unlisted_v2 = dummy_host_shader(b"DXIL-UNLISTED-V2".to_vec());

    let d_same = digest_manifest::output_digest_of(&encode(&shader_same));
    let d_changed_v1 = digest_manifest::output_digest_of(&encode(&shader_changed_v1));
    let d_changed_v2 = digest_manifest::output_digest_of(&encode(&shader_changed_v2));

    let make_active = |d_changed: [u8; 16]| {
        let mut entries = vec![
            digest_manifest::DigestEntry {
                container_hash: *blake3::hash(prog_same).as_bytes(),
                base_digest: Some(d_same),
                quad_digest: None,
            },
            digest_manifest::DigestEntry {
                container_hash: *blake3::hash(prog_changed).as_bytes(),
                base_digest: Some(d_changed),
                quad_digest: None,
            },
        ];
        entries.sort_unstable_by_key(|e| e.container_hash);
        digest_manifest::ActiveDigestProfile {
            prev_sources: Vec::new(),
            profile: digest_manifest::DigestProfile {
                settings_digest,
                entries,
            },
        }
    };

    // Build 1 populates both programs into the disk cache via manifest v1.
    let active_v1 = make_active(d_changed_v1);
    let calls_v1 = AtomicUsize::new(0);
    let got_same_v1 = cached_with_manifest(
        &cache,
        "shader.dxil",
        &build_v1,
        true,
        false,
        &rules,
        prog_same,
        Some(&active_v1),
        &[],
        |_| false,
        |_, _, _| panic!("unexpected canary mismatch in v1"),
        |_| {
            calls_v1.fetch_add(1, Ordering::Relaxed);
            Ok(dummy_host_shader(b"DXIL-SAME-V1".to_vec()))
        },
    )
    .unwrap();
    assert_eq!(got_same_v1.dxil, b"DXIL-SAME-V1");
    let got_changed_v1 = cached_with_manifest(
        &cache,
        "shader.dxil",
        &build_v1,
        true,
        false,
        &rules,
        prog_changed,
        Some(&active_v1),
        &[],
        |_| false,
        |_, _, _| panic!("unexpected canary mismatch in v1"),
        |_| {
            calls_v1.fetch_add(1, Ordering::Relaxed);
            Ok(dummy_host_shader(b"DXIL-CHANGED-V1".to_vec()))
        },
    )
    .unwrap();
    assert_eq!(got_changed_v1.dxil, b"DXIL-CHANGED-V1");
    assert_eq!(calls_v1.load(Ordering::Relaxed), 2);
    flush_writer();

    // Build 2 (`build_v2 != build_v1`, AND changed `rules_v2 != rules` simulating a
    // no-op edit to a `scoped_sources()` file like `counted.rs`) with manifest v2:
    // - `prog_same` keeps its digest -> 0 translations (direct disk HIT even when `rules` changed!).
    // - `prog_changed` has a new digest -> misses cleanly and translates v2.
    // - `prog_unlisted` falls back cleanly to source-keyed v2 (`build_v2`).
    let rules_v2 = [0x99u8; 32];
    let active_v2 = make_active(d_changed_v2);
    let same_calls_v2 = AtomicUsize::new(0);
    let got_same_v2 = cached_with_manifest(
        &cache,
        "shader.dxil",
        &build_v2,
        true,
        false,
        &rules_v2,
        prog_same,
        Some(&active_v2),
        &[],
        |_| false,
        |_, _, _| panic!("unexpected canary mismatch"),
        |_| {
            same_calls_v2.fetch_add(1, Ordering::Relaxed);
            Ok(dummy_host_shader(b"SHOULD-NOT-RUN".to_vec()))
        },
    )
    .unwrap();
    assert_eq!(
        same_calls_v2.load(Ordering::Relaxed),
        0,
        "unchanged shader must hit disk cache across build and rules updates"
    );
    assert_eq!(got_same_v2.dxil, b"DXIL-SAME-V1");

    let changed_calls_v2 = AtomicUsize::new(0);
    let got_changed_v2 = cached_with_manifest(
        &cache,
        "shader.dxil",
        &build_v2,
        true,
        false,
        &rules_v2,
        prog_changed,
        Some(&active_v2),
        &[],
        |_| false,
        |_, _, _| panic!("unexpected canary mismatch"),
        |_| {
            changed_calls_v2.fetch_add(1, Ordering::Relaxed);
            Ok(dummy_host_shader(b"DXIL-CHANGED-V2".to_vec()))
        },
    )
    .unwrap();
    assert_eq!(changed_calls_v2.load(Ordering::Relaxed), 1, "changed shader must re-translate");
    assert_eq!(got_changed_v2.dxil, b"DXIL-CHANGED-V2");

    let unlisted_calls = AtomicUsize::new(0);
    let got_unlisted = cached_with_manifest(
        &cache,
        "shader.dxil",
        &build_v2,
        true,
        false,
        &rules_v2,
        prog_unlisted,
        Some(&active_v2),
        &[],
        |_| false,
        |_, _, _| panic!("unexpected canary mismatch"),
        |_| {
            unlisted_calls.fetch_add(1, Ordering::Relaxed);
            Ok(dummy_host_shader(shader_unlisted_v2.dxil.clone()))
        },
    )
    .unwrap();
    assert_eq!(unlisted_calls.load(Ordering::Relaxed), 1);
    assert_eq!(got_unlisted.dxil, b"DXIL-UNLISTED-V2");
    flush_writer();

    // Unlisted program is now cached under source-keyed v2 and hits on second lookup.
    let got_unlisted_hit = cached_with_manifest(
        &cache,
        "shader.dxil",
        &build_v2,
        true,
        false,
        &rules_v2,
        prog_unlisted,
        Some(&active_v2),
        &[],
        |_| false,
        |_, _, _| panic!("unexpected canary mismatch"),
        |_| {
            unlisted_calls.fetch_add(1, Ordering::Relaxed);
            Ok(dummy_host_shader(b"SHOULD-NOT-RUN".to_vec()))
        },
    )
    .unwrap();
    assert_eq!(unlisted_calls.load(Ordering::Relaxed), 1);
    assert_eq!(got_unlisted_hit.dxil, b"DXIL-UNLISTED-V2");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shader_digest_keep_rejects_tampered_disk_entry_and_trips_canary_on_mismatch() {
    use std::sync::atomic::AtomicBool;

    let dir = std::env::temp_dir().join(format!(
        "xiaohu-shader-digest-safety-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _space_bypass = crate::cache_space::bypass_for_test_dir(&dir);
    let cache = Cache::open(&dir).unwrap();
    let settings_digest = [0x55u8; 32];
    let rules = [0x66u8; 32];
    let build_id = [0x77u8; 32];
    let container = b"console-container-safety";

    let good = dummy_host_shader(b"DXIL-GOOD".to_vec());
    let bad_disk = dummy_host_shader(b"DXIL-TAMPERED".to_vec());
    let good_digest = digest_manifest::output_digest_of(&encode(&good));
    let key = digest_cache_key("shader.dxil", &good_digest);
    // Pre-plant a valid VSH1 entry whose bytes do NOT match `good_digest`.
    cache.write_bytes(&key, &encode(&bad_disk)).unwrap();

    let active_good = digest_manifest::ActiveDigestProfile {
        prev_sources: Vec::new(),
        profile: digest_manifest::DigestProfile {
            settings_digest,
            entries: vec![digest_manifest::DigestEntry {
                container_hash: *blake3::hash(container).as_bytes(),
                base_digest: Some(good_digest),
                quad_digest: None,
            }],
        },
    };
    let translated = AtomicBool::new(false);
    let res = cached_with_manifest(
        &cache,
        "shader.dxil",
        &build_id,
        true,
        false,
        &rules,
        container,
        Some(&active_good),
        &[],
        |_| false,
        |_, _, _| panic!("good translation should match manifest"),
        |_| {
            translated.store(true, Ordering::Relaxed);
            Ok(dummy_host_shader(b"DXIL-GOOD".to_vec()))
        },
    )
    .unwrap();
    assert!(
        translated.load(Ordering::Relaxed),
        "tampered disk entry must fail self-verification and re-translate"
    );
    assert_eq!(res.dxil, b"DXIL-GOOD");
    flush_writer();

    // Spot-check canary on a v3 HIT: if live translator disagrees with manifest's
    // expected digest, must trip canary and return fresh bytes (never stale disk entry).
    let hit_tripped = AtomicBool::new(false);
    let res_spot = cached_with_manifest(
        &cache,
        "shader.dxil",
        &build_id,
        true,
        false,
        &rules,
        container,
        Some(&active_good),
        &[],
        |_| true,
        |_, expected, actual| {
            assert_eq!(expected, &good_digest);
            assert_ne!(actual, expected);
            hit_tripped.store(true, Ordering::Relaxed);
        },
        |_| Ok(dummy_host_shader(b"DXIL-LIVE-DIFFERENT".to_vec())),
    )
    .unwrap();
    assert!(
        hit_tripped.load(Ordering::Relaxed),
        "spot-check canary mismatch on v3 hit must trip circuit breaker"
    );
    assert_eq!(res_spot.dxil, b"DXIL-LIVE-DIFFERENT");

    // Now simulate a manifest whose expected digest disagrees with translator output on miss:
    // canary must trip and entry must be stored under the source-keyed v2 fallback.
    let container_canary = b"console-container-canary";
    let wrong_digest = digest_manifest::output_digest_of(b"VSH1-WRONG-EXPECTATION");
    let active_wrong = digest_manifest::ActiveDigestProfile {
        prev_sources: Vec::new(),
        profile: digest_manifest::DigestProfile {
            settings_digest,
            entries: vec![digest_manifest::DigestEntry {
                container_hash: *blake3::hash(container_canary).as_bytes(),
                base_digest: Some(wrong_digest),
                quad_digest: None,
            }],
        },
    };
    let tripped = AtomicBool::new(false);
    let res_canary = cached_with_manifest(
        &cache,
        "shader.dxil",
        &build_id,
        true,
        false,
        &rules,
        container_canary,
        Some(&active_wrong),
        &[],
        |_| false,
        |_, expected, actual| {
            assert_eq!(expected, &wrong_digest);
            assert_ne!(actual, expected);
            tripped.store(true, Ordering::Relaxed);
        },
        |_| Ok(dummy_host_shader(b"DXIL-ACTUAL".to_vec())),
    )
    .unwrap();
    assert!(tripped.load(Ordering::Relaxed), "canary mismatch must trip circuit breaker");
    assert_eq!(res_canary.dxil, b"DXIL-ACTUAL");
    flush_writer();

    // Must NOT have poisoned the digest key, and MUST have written the fallback source key.
    let poisoned_key = digest_cache_key("shader.dxil", &wrong_digest);
    assert!(cache.read_bytes(&poisoned_key).is_none());
    let fallback_key = CacheKey::from_parts(
        "shader.dxil",
        SHADER_CACHE_VERSION,
        &[&build_id[..], &[1u8], &[0u8], &rules[..], container_canary],
    );
    assert!(cache.read_bytes(&fallback_key).is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shader_digest_keep_promotes_verified_v2_and_rejects_changed_v2() {
    use std::sync::atomic::AtomicUsize;

    let dir = std::env::temp_dir().join(format!(
        "xiaohu-shader-digest-v2-bridge-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _space_bypass = crate::cache_space::bypass_for_test_dir(&dir);
    let cache = Cache::open(&dir).unwrap();
    let settings_digest = [0x21u8; 32];
    let rules = [0x31u8; 32];
    let old_build = [0xA0u8; 32];
    let new_build = [0xB0u8; 32];

    let prog_same = b"console-v2-same";
    let prog_changed = b"console-v2-changed";
    let v_same = dummy_host_shader(b"DXIL-V2-IDENTICAL".to_vec());
    let v_old = dummy_host_shader(b"DXIL-V2-OLD".to_vec());
    let v_new = dummy_host_shader(b"DXIL-V2-NEW".to_vec());
    let d_same = digest_manifest::output_digest_of(&encode(&v_same));
    let d_new = digest_manifest::output_digest_of(&encode(&v_new));

    // Seed an existing v2 cache as written by a prior release (`old_build`).
    let v2_same_key = CacheKey::from_parts(
        "shader.dxil",
        SHADER_CACHE_VERSION,
        &[&old_build[..], &[1u8], &[0u8], &rules[..], prog_same],
    );
    let v2_changed_key = CacheKey::from_parts(
        "shader.dxil",
        SHADER_CACHE_VERSION,
        &[&old_build[..], &[1u8], &[0u8], &rules[..], prog_changed],
    );
    cache.write_bytes(&v2_same_key, &encode(&v_same)).unwrap();
    cache.write_bytes(&v2_changed_key, &encode(&v_old)).unwrap();

    let mut entries = vec![
        digest_manifest::DigestEntry {
            container_hash: *blake3::hash(prog_same).as_bytes(),
            base_digest: Some(d_same),
            quad_digest: None,
        },
        digest_manifest::DigestEntry {
            container_hash: *blake3::hash(prog_changed).as_bytes(),
            base_digest: Some(d_new),
            quad_digest: None,
        },
    ];
    entries.sort_unstable_by_key(|e| e.container_hash);
    let active = digest_manifest::ActiveDigestProfile {
        prev_sources: Vec::new(),
        profile: digest_manifest::DigestProfile {
            settings_digest,
            entries,
        },
    };

    // Unchanged shader promotes from v2 -> v3 with 0 translations.
    let same_calls = AtomicUsize::new(0);
    let got_same = cached_with_manifest(
        &cache,
        "shader.dxil",
        &new_build,
        true,
        false,
        &rules,
        prog_same,
        Some(&active),
        &[old_build],
        |_| false,
        |_, _, _| panic!("unexpected canary mismatch"),
        |_| {
            same_calls.fetch_add(1, Ordering::Relaxed);
            Ok(dummy_host_shader(b"SHOULD-NOT-TRANSLATE".to_vec()))
        },
    )
    .unwrap();
    assert_eq!(same_calls.load(Ordering::Relaxed), 0);
    assert_eq!(got_same.dxil, b"DXIL-V2-IDENTICAL");
    flush_writer();

    // Promoted v3 key now hits directly even with empty `prev_builds`.
    let got_same_v3 = cached_with_manifest(
        &cache,
        "shader.dxil",
        &new_build,
        true,
        false,
        &rules,
        prog_same,
        Some(&active),
        &[],
        |_| false,
        |_, _, _| panic!("unexpected canary mismatch"),
        |_| {
            same_calls.fetch_add(1, Ordering::Relaxed);
            Ok(dummy_host_shader(b"SHOULD-NOT-TRANSLATE".to_vec()))
        },
    )
    .unwrap();
    assert_eq!(same_calls.load(Ordering::Relaxed), 0);
    assert_eq!(got_same_v3.dxil, b"DXIL-V2-IDENTICAL");

    // Changed shader MUST reject the stale v2 entry (`v_old != d_new`) and re-translate.
    let changed_calls = AtomicUsize::new(0);
    let got_changed = cached_with_manifest(
        &cache,
        "shader.dxil",
        &new_build,
        true,
        false,
        &rules,
        prog_changed,
        Some(&active),
        &[old_build],
        |_| false,
        |_, _, _| panic!("unexpected canary mismatch"),
        |_| {
            changed_calls.fetch_add(1, Ordering::Relaxed);
            Ok(dummy_host_shader(b"DXIL-V2-NEW".to_vec()))
        },
    )
    .unwrap();
    assert_eq!(changed_calls.load(Ordering::Relaxed), 1);
    assert_eq!(got_changed.dxil, b"DXIL-V2-NEW");

    // Recent-sources sidecar roundtrip + dedup.
    record_recent_source(&dir, [0x01u8; 32]);
    record_recent_source(&dir, [0x02u8; 32]);
    record_recent_source(&dir, [0x01u8; 32]);
    assert_eq!(read_recent_sources(&dir), vec![[0x01u8; 32], [0x02u8; 32]]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn amd_scalar_clamp_and_rq_lane_guard_keep_nvidia_cache_key_unchanged() {
    let extra = BTreeMap::new();
    let base = base_settings(&extra);
    assert!(!base.amd_scalar_clamp);
    assert!(!base.amd_rq_lane_guard);

    let d_off = settings_digest_from(&base);

    let mut with_clamp = base;
    with_clamp.amd_scalar_clamp = true;
    let d_clamp = settings_digest_from(&with_clamp);
    assert_ne!(d_clamp, d_off, "amd_scalar_clamp=true must key separately");

    let mut with_rq = base;
    with_rq.amd_rq_lane_guard = true;
    let d_rq = settings_digest_from(&with_rq);
    assert_ne!(d_rq, d_off, "amd_rq_lane_guard=true must key separately");
    assert_ne!(d_rq, d_clamp, "each switch must produce a distinct digest");

    // Both XIAOHU_* and VICTORY_* names must be normalized out of extra_switches
    // so setting =0 on NVIDIA produces the exact same digest as unset.
    let names = [
        "XIAOHU_AMD_SCALAR_CLAMP",
        "VICTORY_AMD_SCALAR_CLAMP",
        "XIAOHU_AMD_RQ_LANE_GUARD",
        "VICTORY_AMD_RQ_LANE_GUARD",
    ];
    let got = collect_extra_switches(&names, |_| Some(OsString::from("0")));
    assert!(got.is_empty(), "normalized AMD switches must not leak into extra_switches: {got:?}");
}

#[test]
fn v9_nvflicker_switches_key_only_when_active_and_are_normalized() {
    let extra = BTreeMap::new();
    let base = base_settings(&extra);
    assert!(!base.nvidia_promoted_zero);
    assert!(!base.quad_mask_zero);
    assert!(!base.deriv_lanes);
    assert!(!base.road_sample_grad);
    assert!(!base.mesh_fold);
    assert!(!base.mesh_flat);

    let sources = [0x55u8; 32];
    let d_off = settings_digest_from(&base);
    let b_off = build_digest_from(&BuildKeyInputs {
        sources_digest: sources,
        settings: base,
    });

    let mut variants = Vec::new();
    for (label, mutate) in [
        ("nvidia_promoted_zero", (|s: &mut SettingsKeyInputs<'_>| s.nvidia_promoted_zero = true) as fn(&mut SettingsKeyInputs<'_>)),
        ("quad_mask_zero", |s: &mut SettingsKeyInputs<'_>| s.quad_mask_zero = true),
        ("deriv_lanes", |s: &mut SettingsKeyInputs<'_>| s.deriv_lanes = true),
        ("road_sample_grad", |s: &mut SettingsKeyInputs<'_>| s.road_sample_grad = true),
        ("mesh_fold", |s: &mut SettingsKeyInputs<'_>| s.mesh_fold = true),
        ("mesh_flat", |s: &mut SettingsKeyInputs<'_>| s.mesh_flat = true),
    ] {
        let mut s = base;
        mutate(&mut s);
        let d = settings_digest_from(&s);
        let b = build_digest_from(&BuildKeyInputs {
            sources_digest: sources,
            settings: s,
        });
        assert_ne!(d, d_off, "{label}=true must change settings_digest");
        assert_ne!(b, b_off, "{label}=true must change build_digest");
        for &(other_label, other_d) in &variants {
            assert_ne!(d, other_d, "{label} and {other_label} must produce distinct digests");
        }
        variants.push((label, d));
    }

    let names = [
        "XIAOHU_NVIDIA_PROMOTED_ZERO",
        "VICTORY_NVIDIA_PROMOTED_ZERO",
        "XIAOHU_QUAD_MASK_ZERO",
        "VICTORY_QUAD_MASK_ZERO",
        "XIAOHU_DERIV_LANES",
        "VICTORY_DERIV_LANES",
        "XIAOHU_ROAD_SAMPLE_GRAD",
        "VICTORY_ROAD_SAMPLE_GRAD",
        "XIAOHU_MESH_FOLD",
        "VICTORY_MESH_FOLD",
        "XIAOHU_MESH_FLAT",
    ];
    for val in ["0", "1"] {
        let got = collect_extra_switches(&names, |_| Some(OsString::from(val)));
        assert!(
            got.is_empty(),
            "normalized v9 nvflicker switches ({val}) must not leak into extra_switches: {got:?}"
        );
    }
}

#[test]
fn the_launchers_default_switch_does_not_change_the_manifest_profile() {
    let none = BTreeMap::new();
    let bare = profile_settings_digest_from(&base_settings(&none));
    assert_eq!(bare, settings_digest_from(&base_settings(&none)));

    let with = |pairs: &[(&'static str, &str)]| {
        let extra: BTreeMap<&str, Vec<u8>> =
            pairs.iter().map(|&(n, v)| (n, v.as_bytes().to_vec())).collect();
        profile_settings_digest_from(&base_settings(&extra))
    };
    assert_eq!(with(&[("VICTORY_NAN_SCRUB", "1")]), bare);
    assert_eq!(with(&[("XIAOHU_NAN_SCRUB", "1"), ("VICTORY_NAN_SCRUB", "1")]), bare);
    // Off, unknown words, and a default beside a value that wins over it: profiles of their own.
    let off = with(&[("VICTORY_NAN_SCRUB", "0")]);
    assert_ne!(off, bare);
    assert_ne!(with(&[("VICTORY_NAN_SCRUB", "")]), bare);
    let mixed = with(&[("XIAOHU_NAN_SCRUB", "0"), ("VICTORY_NAN_SCRUB", "1")]);
    assert_ne!(mixed, bare);
    assert_ne!(mixed, off);
    // Every other switch counts as it is written.
    assert_ne!(with(&[("XIAOHU_FAST_MED3", "0")]), bare);
    assert_ne!(with(&[("XIAOHU_FAST_MED3", "0"), ("VICTORY_NAN_SCRUB", "1")]), bare);
    // The keys on disk still see the text.
    let extra = BTreeMap::from([("VICTORY_NAN_SCRUB", b"1".to_vec())]);
    assert_ne!(settings_digest_from(&base_settings(&extra)), bare);
}

#[test]
fn only_the_named_older_releases_files_are_removed() {
    let dir = std::env::temp_dir().join(format!("xiaohu-shader-old-clean-{}", std::process::id()));
    let _space_bypass = crate::cache_space::bypass_for_test_dir(&dir);
    let cache = Cache::open(&dir).unwrap();
    let rules = [0x31u8; 32];
    let (older, old, beside, now) = ([0xA0u8; 32], [0xA1u8; 32], [0xA2u8; 32], [0xB0u8; 32]);
    let program = b"console-old-clean";
    let same = encode(&dummy_host_shader(b"DXIL-SAME".to_vec()));
    let kept = digest_cache_key("shader.dxil", &digest_manifest::output_digest_of(&same));
    let key_of = |build: &[u8; 32], container: &[u8]| {
        CacheKey::from_parts(
            "shader.dxil",
            SHADER_CACHE_VERSION,
            &[&build[..], &[1u8], &[0u8], &rules[..], container],
        )
    };
    for build in [&older, &old, &beside, &now] {
        cache.write_bytes(&key_of(build, program), &same).unwrap();
    }
    cache.write_bytes(&key_of(&old, b"another program"), &same).unwrap();
    cache.write_bytes(&kept, &same).unwrap();

    let dead: Vec<CacheKey> = [old, older].iter().map(|b| key_of(b, program)).collect();
    let mut left = 1;
    sweep(&cache, &dead, &mut left);
    assert_eq!(left, 0);
    assert!(cache.read_bytes(&key_of(&older, program)).is_some(), "the budget is kept");
    left = 10;
    sweep(&cache, &dead, &mut left);
    assert_eq!(left, 9, "a file already gone does not count");
    for (build, container, there) in [
        (&old, &program[..], false),
        (&older, &program[..], false),
        (&beside, &program[..], true),
        (&now, &program[..], true),
        (&old, &b"another program"[..], true),
    ] {
        assert_eq!(cache.read_bytes(&key_of(build, container)).is_some(), there);
    }
    assert!(cache.read_bytes(&kept).is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_kept_shader_the_translator_now_refuses_trips_the_canary() {
    use std::sync::atomic::AtomicBool;

    let dir = std::env::temp_dir().join(format!("xiaohu-shader-digest-err-{}", std::process::id()));
    let _space_bypass = crate::cache_space::bypass_for_test_dir(&dir);
    let cache = Cache::open(&dir).unwrap();
    let program = b"console-refused-now";
    let kept = encode(&dummy_host_shader(b"DXIL-KEPT".to_vec()));
    let expected = digest_manifest::output_digest_of(&kept);
    cache.write_bytes(&digest_cache_key("shader.dxil", &expected), &kept).unwrap();
    let active = digest_manifest::ActiveDigestProfile {
        prev_sources: Vec::new(),
        profile: digest_manifest::DigestProfile {
            settings_digest: [0x21u8; 32],
            entries: vec![digest_manifest::DigestEntry {
                container_hash: *blake3::hash(program).as_bytes(),
                base_digest: Some(expected),
                quad_digest: None,
            }],
        },
    };
    let tripped = AtomicBool::new(false);
    let got = cached_with_manifest(
        &cache,
        "shader.dxil",
        &[0xB0u8; 32],
        true,
        false,
        &[0x31u8; 32],
        program,
        Some(&active),
        &[],
        |_| true,
        |_, _, _| tripped.store(true, Ordering::Relaxed),
        |_| Err("refused".to_owned()),
    );
    assert!(got.is_err());
    assert!(tripped.load(Ordering::Relaxed));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_entry_kept_by_its_output_is_found_without_the_programs_rules() {
    let dir = std::env::temp_dir().join(format!(
        "xiaohu-shader-digest-rules-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _space_bypass = crate::cache_space::bypass_for_test_dir(&dir);
    let cache = Cache::open(&dir).unwrap();
    let kept = encode(&dummy_host_shader(b"DXIL-KEPT".to_vec()));
    let expected = digest_manifest::output_digest_of(&kept);
    cache.write_bytes(&digest_cache_key("shader.dxil", &expected), &kept).unwrap();
    let active = digest_manifest::ActiveDigestProfile {
        prev_sources: Vec::new(),
        profile: digest_manifest::DigestProfile {
            settings_digest: [0x21; 32],
            entries: vec![digest_manifest::DigestEntry {
                container_hash: *blake3::hash(b"listed").as_bytes(),
                base_digest: Some(expected),
                quad_digest: None,
            }],
        },
    };
    let asked = std::cell::Cell::new(0);
    let get = |container: &[u8], active| {
        cached_replacing(
            &cache,
            "shader.dxil",
            &[0xB0; 32],
            true,
            false,
            &|| {
                asked.set(asked.get() + 1);
                [0x31; 32]
            },
            container,
            active,
            &[],
            &[],
            |_| false,
            |_, _, _| panic!("unexpected canary mismatch"),
            |_| Ok(dummy_host_shader(b"DXIL-TRANSLATED".to_vec())),
        )
        .unwrap()
        .dxil
    };
    assert_eq!(get(b"listed", Some(&active)), b"DXIL-KEPT");
    assert_eq!(asked.get(), 0, "unpacking the program for its rules was not needed");
    // A program the list does not know, and any without a list, is found by them; asked once.
    assert_eq!(get(b"unlisted", Some(&active)), b"DXIL-TRANSLATED");
    assert_eq!(asked.get(), 1);
    assert_eq!(get(b"another", None), b"DXIL-TRANSLATED");
    assert_eq!(asked.get(), 2);
    flush_writer();
    let _ = std::fs::remove_dir_all(&dir);
}

/// What an update may never do: show a picture made by the translator before. Whatever that one
/// left on the disk, and under whatever name the new version can look, a program whose translation
/// changed is translated; one whose translation did not is not.
#[test]
fn a_changed_translation_is_made_anew_wherever_the_old_one_lies() {
    use std::sync::atomic::AtomicUsize;

    // The ordinary form, the quad mask variant, a replaced program's interface, list words.
    for id in ["shader.dxil", "shader-quad-mask.dxil", "shader-unlifted.dxil", "shader-list-words.dxil"] {
        for changed in [true, false] {
            // Which names the old bytes lie under: the older versions' (1), the new version's own
            // by its sources (2), the one the new list looks for (4).
            for places in 1..8u32 {
                let dir = std::env::temp_dir()
                    .join(format!("xiaohu-shader-anew-{}-{id}-{changed}-{places}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                let _space_bypass = crate::cache_space::bypass_for_test_dir(&dir);
                let cache = Cache::open(&dir).unwrap();
                let (older, oldest, now) = ([0xA0u8; 32], [0xA1u8; 32], [0xB0u8; 32]);
                let (rules, program) = ([0x31u8; 32], b"console program");
                let old = encode(&dummy_host_shader(b"OLD CODE".to_vec()));
                let new_code: &[u8] = if changed { b"NEW CODE" } else { b"OLD CODE" };
                let expected = digest_manifest::output_digest_of(&encode(&dummy_host_shader(new_code.to_vec())));
                let by_sources = |build: &[u8; 32]| {
                    CacheKey::from_parts(
                        id,
                        SHADER_CACHE_VERSION,
                        &[&build[..], &[1u8], &[0u8], &rules[..], &program[..]],
                    )
                };
                if places & 1 != 0 {
                    cache.write_bytes(&by_sources(&older), &old).unwrap();
                    cache.write_bytes(&by_sources(&oldest), &old).unwrap();
                }
                if places & 2 != 0 {
                    cache.write_bytes(&by_sources(&now), &old).unwrap();
                }
                if places & 4 != 0 {
                    cache.write_bytes(&digest_cache_key(id, &expected), &old).unwrap();
                }
                let active = digest_manifest::ActiveDigestProfile {
                    prev_sources: Vec::new(),
                    profile: digest_manifest::DigestProfile {
                        settings_digest: [0x21; 32],
                        entries: vec![digest_manifest::listed(blake3::hash(program).as_bytes(), id, expected)],
                    },
                };
                let calls = AtomicUsize::new(0);
                let ask = || {
                    cached_with_manifest(
                        &cache,
                        id,
                        &now,
                        true,
                        false,
                        &rules,
                        program,
                        Some(&active),
                        &[older, oldest],
                        |_| false,
                        |_, _, _| panic!("{id}: the list is right"),
                        |_| {
                            calls.fetch_add(1, Ordering::Relaxed);
                            Ok(dummy_host_shader(new_code.to_vec()))
                        },
                    )
                    .unwrap()
                    .dxil
                };
                let what = format!("{id}, changed {changed}, old files at {places}");
                assert_eq!(ask(), new_code, "{what}");
                // (a file by the new version's sources is not asked for where a list names the program)
                let made = usize::from(changed || places == 2);
                assert_eq!(calls.load(Ordering::Relaxed), made, "{what}");
                flush_writer();
                // The next start.
                assert_eq!(ask(), new_code, "{what}, again");
                assert_eq!(calls.load(Ordering::Relaxed), made, "{what}, again");
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }
}

/// The same with a list that is not of this translator: it says the old bytes are right. No list
/// of another build gets this far (`sources_mismatch`); if one did, the first program translated
/// or checked shows it.
#[test]
fn a_list_that_still_names_the_old_translation_is_found_out() {
    let dir = std::env::temp_dir().join(format!("xiaohu-shader-old-list-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let _space_bypass = crate::cache_space::bypass_for_test_dir(&dir);
    let cache = Cache::open(&dir).unwrap();
    let id = "shader-unlifted.dxil";
    let program = b"console program";
    let old = encode(&dummy_host_shader(b"OLD CODE".to_vec()));
    let expected = digest_manifest::output_digest_of(&old);
    let active = digest_manifest::ActiveDigestProfile {
        prev_sources: Vec::new(),
        profile: digest_manifest::DigestProfile {
            settings_digest: [0x21; 32],
            entries: vec![digest_manifest::listed(blake3::hash(program).as_bytes(), id, expected)],
        },
    };
    for on_disk in [false, true] {
        if on_disk {
            cache.write_bytes(&digest_cache_key(id, &expected), &old).unwrap();
        }
        let mut refused = false;
        let got = cached_with_manifest(
            &cache,
            id,
            &[0xB0; 32],
            true,
            false,
            &[0x31; 32],
            program,
            Some(&active),
            &[],
            |_| true,
            |_, _, _| refused = true,
            |_| Ok(dummy_host_shader(b"NEW CODE".to_vec())),
        )
        .unwrap();
        assert_eq!(got.dxil, b"NEW CODE", "on disk {on_disk}");
        assert!(refused, "on disk {on_disk}");
        flush_writer();
    }
    let _ = std::fs::remove_dir_all(&dir);
}
