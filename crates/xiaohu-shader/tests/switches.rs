//! Every `XIAOHU_...` / `VICTORY_...` switch the translator reads must be part
//! of what a kept translation was made with: listed in `xiaohu_shader::SWITCHES`
//! (whose set values enter the shader cache key, the pipelines' warm-skip
//! manifest and the launcher's preload key), or named below with the reason its
//! effect already reaches those keys another way, or why it never changes the
//! emitted code.
//!
//! Here, not in `src/`: `lib.rs` is among the translator's sources, and a test
//! added to it would change the key of every kept translation.

use std::path::{Path, PathBuf};

/// Read by the translator, not in `SWITCHES`, and why that is safe.
const NOT_LISTED: &[(&str, &str)] = &[
    ("VICTORY_HW_RT", "alias; `emit::hw_rt()` is keyed by its answer (`SettingsKeyInputs::hw_rt`)"),
    ("VICTORY_HW_RT_LIFT", "alias; keyed by its answer (`SettingsKeyInputs::hw_rt_lift`)"),
    ("VICTORY_HWRT_MIN_T", "alias; keyed by its answer (`SettingsKeyInputs::hwrt_min_t`)"),
    ("VICTORY_BVH_MISS", "alias; keyed by its answer (`SettingsKeyInputs::bvh_miss`)"),
    ("XIAOHU_HOST_FLOAT", "keyed by its answer (`emit::host_float_bits`)"),
    ("VICTORY_HOST_FLOAT", "alias; keyed by its answer (`emit::host_float_bits`)"),
    ("XIAOHU_COMMITTED_GUARD", "keyed by its answer (`emit::intel_forms`)"),
    ("VICTORY_COMMITTED_GUARD", "alias; keyed by its answer (`emit::intel_forms`)"),
    ("XIAOHU_LDS_WAVE_FENCE", "keyed by its answer (`emit::intel_forms`)"),
    ("VICTORY_LDS_WAVE_FENCE", "alias; keyed by its answer (`emit::intel_forms`)"),
    // Not in `SWITCHES`: the launcher's key hashes every name there, set or not, so a new name
    // would change it on every maker's card.
    ("XIAOHU_INTEL_EVERY_THREAD_WAITS", "keyed by its answer (`emit::intel_forms`)"),
    ("VICTORY_INTEL_EVERY_THREAD_WAITS", "alias; keyed by its answer (`emit::intel_forms`)"),
    ("XIAOHU_INTEL_MESH_FOLD", "keyed by its answer (`emit::intel_forms`)"),
    ("VICTORY_INTEL_MESH_FOLD", "alias; keyed by its answer (`emit::intel_forms`)"),
    ("XIAOHU_NO_LIVE_QUADS", "keyed by its answer (`emit::amd_no_live_quads_key`)"),
    ("VICTORY_NO_LIVE_QUADS", "alias; keyed by its answer (`emit::amd_no_live_quads_key`)"),
    ("XIAOHU_NO_LIVE_QUADS_EXCEPT", "keyed per program by `emit::rules_for`"),
    ("VICTORY_NO_LIVE_QUADS_EXCEPT", "alias; keyed per program by `emit::rules_for`"),
    ("XIAOHU_TABLE_ATOMICS", "keyed by its answer (`emit::table_atomics_scope_key`)"),
    ("VICTORY_TABLE_ATOMICS", "alias; keyed by its answer (`emit::table_atomics_scope_key`)"),
    ("XIAOHU_SHADER_HOIST", "keyed by its answer (`emit::shader_opt`)"),
    ("VICTORY_SHADER_HOIST", "alias; keyed by its answer (`emit::shader_opt`)"),
    ("XIAOHU_INFLATE_FAST", "decompression speed only; the inflated bytes are the same"),
    ("VICTORY_INFLATE_FAST", "alias; decompression speed only"),
    ("XIAOHU_HW_RT_WHY", "log lines only"),
    ("VICTORY_HW_RT_WHY", "alias; log lines only"),
    ("XIAOHU_DXIL", "dumps of emitted modules only"),
];

/// Files only tests or the host test runner compile (as `tests/sources.rs`'s `AUX`).
const AUX: &[&str] = &[
    "accesses.rs",
    "emit/bary_gs.rs",
    "emit/buffer_tests.rs",
    "emit/host.rs",
    "emit/lower_tests.rs",
    "emit/rayquery_tests.rs",
    "emit/rect.rs",
    "emit/structural_tests.rs",
    "emit/tail_tests.rs",
    "emit/validator.rs",
    "places.rs",
];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The quoted `"XIAOHU_..."` / `"VICTORY_..."` names in `text`.
fn quoted_switches(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for prefix in ["\"XIAOHU_", "\"VICTORY_"] {
        let mut rest = text;
        while let Some(at) = rest.find(prefix) {
            let tail = &rest[at + 1..];
            let len = tail
                .bytes()
                .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
                .count();
            if tail.as_bytes().get(len) == Some(&b'"') {
                out.push(tail[..len].to_owned());
            }
            rest = &tail[len..];
        }
    }
    out
}

#[test]
fn every_switch_the_translator_reads_is_keyed() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    files.sort();
    let mut unkeyed = Vec::new();
    for path in &files {
        let name = path.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        if AUX.contains(&name.as_str()) || name.ends_with("_tests.rs") {
            continue;
        }
        let text = std::fs::read_to_string(path).unwrap();
        for switch in quoted_switches(&text) {
            // Switches of the tests inside a source's `#[cfg(test)]` module.
            if switch.starts_with("XIAOHU_TEST_") || switch.starts_with("VICTORY_TEST_") {
                continue;
            }
            if xiaohu_shader::SWITCHES.contains(&switch.as_str())
                || NOT_LISTED.iter().any(|(n, _)| *n == switch)
            {
                continue;
            }
            unkeyed.push(format!("{name}: {switch}"));
        }
    }
    unkeyed.sort();
    unkeyed.dedup();
    assert!(
        unkeyed.is_empty(),
        "switches the translator reads that no cache key sees; add them to `xiaohu_shader::SWITCHES` \
         (or to `NOT_LISTED` with the reason their effect is keyed): {unkeyed:?}"
    );
}

#[test]
fn not_listed_names_are_not_also_listed() {
    for (name, why) in NOT_LISTED {
        assert!(!why.trim().is_empty(), "{name}: no reason given");
        assert!(
            !xiaohu_shader::SWITCHES.contains(name),
            "{name}: in `SWITCHES` and in `NOT_LISTED`"
        );
    }
}
