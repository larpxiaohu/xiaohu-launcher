//! Shipped chronological first-use pipeline manifest (`XIAOHU_FIRST_USE_MANIFEST`,
//! default OFF) and session-to-manifest builder (`export-first-use`).
//!
//! Unlike `shaders/common-pipelines.txt` (which is alphabetically sorted and
//! carries no compute/first-use ordering), `shaders/first-use-pipelines.txt`
//! preserves the exact chronological first-use order of:
//! - `draw <32-hex>`: graphics/mesh pipelines in first-draw order (boot/splash/
//!   menu -> loading -> world entry -> roaming),
//! - `compute <32-hex>`: actually-dispatched compute pipelines (separating
//!   dispatched computes from never-dispatched permutations),
//! - `quad <32-hex>`: quad-mask variant base keys in first-use order.
//!
//! When `XIAOHU_FIRST_USE_MANIFEST=1` (or `=<path>`), fresh installs and cold
//! caches without local `drawn-pipelines.txt` / `dispatched-pipelines.txt` can
//! compile boot graphics, dispatched computes, and first-minute world graphics
//! in first-use order before unranked or never-dispatched pipelines.
//!
//! When `XIAOHU_FIRST_USE_MANIFEST` is off (default), the built-in manifest is
//! never parsed and zero heap memory is allocated.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::perf_flags::FirstUseManifestMode;

const BUILTIN_FIRST_USE_MANIFEST: &str =
    include_str!("../../../../shaders/first-use-pipelines.txt");
const FIRST_USE_MANIFEST_REL: &str = "shaders/first-use-pipelines.txt";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FirstUseManifest {
    pub(crate) source: &'static str,
    pub(crate) draw_order: Vec<String>,
    pub(crate) draw_ranks: HashMap<String, usize>,
    pub(crate) compute_order: Vec<String>,
    pub(crate) compute_ranks: HashMap<String, usize>,
    pub(crate) quad_order: Vec<String>,
    pub(crate) quad_ranks: HashMap<String, usize>,
}

impl FirstUseManifest {
    pub(crate) fn push_draw(&mut self, key: String) {
        if !self.draw_ranks.contains_key(&key) {
            let rank = self.draw_order.len();
            self.draw_ranks.insert(key.clone(), rank);
            self.draw_order.push(key);
        }
    }

    pub(crate) fn push_compute(&mut self, key: String) {
        if !self.compute_ranks.contains_key(&key) {
            let rank = self.compute_order.len();
            self.compute_ranks.insert(key.clone(), rank);
            self.compute_order.push(key);
        }
    }

    pub(crate) fn push_quad(&mut self, key: String) {
        if !self.quad_ranks.contains_key(&key) {
            let rank = self.quad_order.len();
            self.quad_ranks.insert(key.clone(), rank);
            self.quad_order.push(key);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FirstUseExportStats {
    pub draws: usize,
    pub computes: usize,
    pub quads: usize,
    pub bytes: usize,
}

fn is_hex32(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parses chronological first-use manifest lines into `out`, deduplicating
/// while preserving earliest occurrence order.
///
/// Supports tagged lines (`draw <32-hex>`, `compute <32-hex>`, `quad <32-hex>`)
/// and bare `<32-hex>` lines (treated as `draw`, so a raw `drawn-pipelines.txt`
/// can also be supplied directly).
pub(crate) fn parse_first_use_manifest(text: &str, out: &mut FirstUseManifest) {
    for line in text.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        if let Some(rest) = s.strip_prefix("draw ") {
            let k = rest.trim();
            if is_hex32(k) {
                out.push_draw(k.to_ascii_lowercase());
            }
        } else if let Some(rest) = s.strip_prefix("compute ") {
            let k = rest.trim();
            if is_hex32(k) {
                out.push_compute(k.to_ascii_lowercase());
            }
        } else if let Some(rest) = s.strip_prefix("quad ") {
            let k = rest.trim();
            if is_hex32(k) {
                out.push_quad(k.to_ascii_lowercase());
            }
        } else if is_hex32(s) {
            out.push_draw(s.to_ascii_lowercase());
        }
    }
}

/// Reads a session key-list file (`drawn-pipelines.txt`, `dispatched-pipelines.txt`,
/// or `quad-pipelines.txt`) preserving chronological line order, ignoring blank
/// lines/comments, and dropping any torn trailing partial hex key.
pub(crate) fn parse_ordered_key_bytes(bytes: &[u8]) -> Vec<String> {
    let start = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let tail = &bytes[start..];
    let partial = !tail.is_empty() && tail.len() < 32 && tail.iter().all(u8::is_ascii_hexdigit);
    let whole = if partial { start } else { bytes.len() };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in bytes[..whole].split(|&b| b == b'\n') {
        let Ok(s) = std::str::from_utf8(line) else {
            continue;
        };
        let key = s.trim();
        if is_hex32(key) {
            let lower = key.to_ascii_lowercase();
            if seen.insert(lower.clone()) {
                out.push(lower);
            }
        }
    }
    out
}

/// Formats `manifest` into the canonical shipped `first-use-pipelines.txt`
/// text representation, preserving exact first-use ordering in each section.
pub(crate) fn format_first_use_manifest(manifest: &FirstUseManifest) -> String {
    let cap = 512
        + manifest.draw_order.len() * 38
        + manifest.compute_order.len() * 41
        + manifest.quad_order.len() * 38;
    let mut body = String::with_capacity(cap);
    body.push_str("# Shipped first-use pipeline manifest in chronological first-use order.\n");
    body.push_str("# Format: card- and driver-independent 32-hex lowercase pipeline keys (BLAKE3 of\n");
    body.push_str("# shader stages + graphics state; no paths or names):\n");
    body.push_str("#   draw <32-hex>      graphics/mesh pipeline in chronological first-draw order\n");
    body.push_str("#   compute <32-hex>   dispatched compute pipeline\n");
    body.push_str("#   quad <32-hex>      quad-mask variant base key in first-use order\n");
    body.push_str("# Regenerate from a cache folder: victory.exe export-first-use --cache <cache-dir> --out shaders/first-use-pipelines.txt\n");
    body.push_str(&format!(
        "# Entries: {} draw, {} compute, {} quad.\n",
        manifest.draw_order.len(),
        manifest.compute_order.len(),
        manifest.quad_order.len()
    ));
    for k in &manifest.draw_order {
        body.push_str("draw ");
        body.push_str(k);
        body.push('\n');
    }
    for k in &manifest.compute_order {
        body.push_str("compute ");
        body.push_str(k);
        body.push('\n');
    }
    for k in &manifest.quad_order {
        body.push_str("quad ");
        body.push_str(k);
        body.push('\n');
    }
    body
}

/// Builds a clean, deduplicated, chronological `first-use-pipelines.txt` from
/// one or more session cache folders (`drawn-pipelines.txt`,
/// `dispatched-pipelines.txt`, `quad-pipelines.txt`) merged with any existing
/// first-use manifest files (`include_files`). Earliest occurrence wins.
pub fn export_first_use_manifest(
    cache_dirs: &[PathBuf],
    include_files: &[PathBuf],
    out: &Path,
) -> Result<FirstUseExportStats, String> {
    let mut manifest = FirstUseManifest::default();

    for f in include_files {
        let text = std::fs::read_to_string(f)
            .map_err(|e| format!("could not read {}: {e}", f.display()))?;
        parse_first_use_manifest(&text, &mut manifest);
    }

    for root in cache_dirs {
        let pdir = if root.join("pipelines").is_dir() {
            root.join("pipelines")
        } else {
            root.clone()
        };
        if let Ok(bytes) = std::fs::read(pdir.join("drawn-pipelines.txt")) {
            for k in parse_ordered_key_bytes(&bytes) {
                manifest.push_draw(k);
            }
        }
        if let Ok(bytes) = std::fs::read(pdir.join("dispatched-pipelines.txt")) {
            for k in parse_ordered_key_bytes(&bytes) {
                manifest.push_compute(k);
            }
        }
        if let Ok(bytes) = std::fs::read(pdir.join("quad-pipelines.txt")) {
            for k in parse_ordered_key_bytes(&bytes) {
                manifest.push_quad(k);
            }
        }
    }

    let body = format_first_use_manifest(&manifest);
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    std::fs::write(out, body.as_bytes())
        .map_err(|e| format!("could not write {}: {e}", out.display()))?;
    Ok(FirstUseExportStats {
        draws: manifest.draw_order.len(),
        computes: manifest.compute_order.len(),
        quads: manifest.quad_order.len(),
        bytes: body.len(),
    })
}

/// Merges local chronological draw order with shipped first-use draw ranks:
/// local draws keep ranks `0..local.len()` and shipped draws not yet in local
/// follow in their exact shipped chronological order. On a fresh cache
/// (`local.is_empty()`), this returns the shipped ranks directly.
pub(crate) fn merge_draw_ranks(
    local_drawn: &[String],
    shipped: &FirstUseManifest,
) -> HashMap<String, usize> {
    let mut ranks = HashMap::with_capacity(local_drawn.len() + shipped.draw_order.len());
    let mut next = 0usize;
    for key in local_drawn {
        if !ranks.contains_key(key) {
            ranks.insert(key.clone(), next);
            next += 1;
        }
    }
    for key in &shipped.draw_order {
        if !ranks.contains_key(key) {
            ranks.insert(key.clone(), next);
            next += 1;
        }
    }
    ranks
}

fn find_external_first_use_file() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join(FIRST_USE_MANIFEST_REL));
        candidates.push(dir.join("first-use-pipelines.txt"));
        if let Some(p1) = dir.parent() {
            candidates.push(p1.join(FIRST_USE_MANIFEST_REL));
            if let Some(p2) = p1.parent() {
                candidates.push(p2.join(FIRST_USE_MANIFEST_REL));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(FIRST_USE_MANIFEST_REL));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Active shipped first-use manifest, loaded lazily ONLY when
/// `XIAOHU_FIRST_USE_MANIFEST` is enabled. Returns `None` when off.
pub(super) fn active() -> Option<&'static FirstUseManifest> {
    if !crate::perf_flags::first_use_manifest() {
        return None;
    }
    static MANIFEST: OnceLock<FirstUseManifest> = OnceLock::new();
    Some(MANIFEST.get_or_init(|| {
        let mut m = FirstUseManifest::default();
        match crate::perf_flags::first_use_manifest_mode() {
            FirstUseManifestMode::Off => {
                m.source = "off";
            }
            FirstUseManifestMode::File(path) => {
                if let Ok(text) = std::fs::read_to_string(path) {
                    parse_first_use_manifest(&text, &mut m);
                    m.source = "file";
                } else {
                    tracing::warn!(
                        path = %path.display(),
                        "pipelines (XIAOHU_FIRST_USE_MANIFEST): explicit file unreadable; falling back to built-in manifest"
                    );
                    parse_first_use_manifest(BUILTIN_FIRST_USE_MANIFEST, &mut m);
                    m.source = "builtin_fallback";
                }
            }
            FirstUseManifestMode::Default => {
                if let Some(ext) = find_external_first_use_file()
                    && let Ok(text) = std::fs::read_to_string(&ext)
                {
                    parse_first_use_manifest(&text, &mut m);
                    m.source = "external+builtin";
                } else {
                    m.source = "builtin";
                }
                parse_first_use_manifest(BUILTIN_FIRST_USE_MANIFEST, &mut m);
            }
        }
        m
    }))
}

pub(super) static STAT_BOOT_QUEUED: AtomicU64 = AtomicU64::new(0);
pub(super) static STAT_DRAW_ORDERED: AtomicU64 = AtomicU64::new(0);
pub(super) static STAT_COMPUTE_PRIORITIZED: AtomicU64 = AtomicU64::new(0);
pub(super) static STAT_QUADS_QUEUED: AtomicU64 = AtomicU64::new(0);
pub(super) static STAT_LISTED_ORDERED: AtomicU64 = AtomicU64::new(0);

/// Logs one INFO summary line proving `XIAOHU_FIRST_USE_MANIFEST` ran and
/// reporting its counts (silent when off).
pub(super) fn summary_line(when: &str) {
    let Some(m) = active() else {
        return;
    };
    tracing::info!(
        when,
        source = m.source,
        manifest_draws = m.draw_order.len(),
        manifest_computes = m.compute_order.len(),
        manifest_quads = m.quad_order.len(),
        boot_queued = STAT_BOOT_QUEUED.load(Ordering::Relaxed),
        draw_ordered = STAT_DRAW_ORDERED.load(Ordering::Relaxed),
        compute_prioritized = STAT_COMPUTE_PRIORITIZED.load(Ordering::Relaxed),
        quads_queued = STAT_QUADS_QUEUED.load(Ordering::Relaxed),
        listed_ordered = STAT_LISTED_ORDERED.load(Ordering::Relaxed),
        "pipelines (XIAOHU_FIRST_USE_MANIFEST): summary"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(n: u8) -> String {
        format!("{n:032x}")
    }

    #[test]
    fn builtin_shipped_manifest_parses_cleanly_in_order() {
        let mut m = FirstUseManifest::default();
        parse_first_use_manifest(BUILTIN_FIRST_USE_MANIFEST, &mut m);
        assert!(
            !m.draw_order.is_empty(),
            "shipped first-use manifest must include chronological draw keys"
        );
        assert!(
            !m.compute_order.is_empty(),
            "shipped first-use manifest must include dispatched compute keys"
        );
        assert!(
            !m.quad_order.is_empty(),
            "shipped first-use manifest must include quad keys"
        );
        assert_eq!(m.draw_order.len(), m.draw_ranks.len());
        assert_eq!(m.compute_order.len(), m.compute_ranks.len());
        assert_eq!(m.quad_order.len(), m.quad_ranks.len());
        // Verify rank indices match vector order exactly.
        for (idx, k) in m.draw_order.iter().enumerate() {
            assert_eq!(m.draw_ranks.get(k), Some(&idx));
        }
    }

    #[test]
    fn parse_ordered_key_bytes_preserves_order_dedups_and_drops_torn_tail() {
        let (a, b, c) = (hex(0x0c), hex(0x01), hex(0x07));
        let raw = format!("# comment\n{a}\n\n{b}\n{a}\n{}\n{c}\n0123abcd", b.to_ascii_uppercase());
        assert_eq!(parse_ordered_key_bytes(raw.as_bytes()), vec![a, b, c]);
    }

    #[test]
    fn export_first_use_manifest_preserves_session_chronology_and_roundtrips() {
        let root = std::env::temp_dir().join(format!(
            "xiaohu-first-use-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let c1 = root.join("session1").join("pipelines");
        let c2 = root.join("session2").join("pipelines");
        std::fs::create_dir_all(&c1).unwrap();
        std::fs::create_dir_all(&c2).unwrap();

        let (d1, d2, d3, d4) = (hex(0xf1), hex(0x10), hex(0xaa), hex(0x02));
        let (cs1, cs2, cs3) = (hex(0xc1), hex(0xc2), hex(0xc3));
        let (q1, q2) = (hex(0xe1), hex(0xe2));

        // Session 1 has d1 -> d2 -> d3 (non-alphabetical!) plus a torn tail.
        std::fs::write(
            c1.join("drawn-pipelines.txt"),
            format!("{d1}\n{d2}\n{d3}\n{d1}\nabc123"),
        )
        .unwrap();
        std::fs::write(c1.join("dispatched-pipelines.txt"), format!("{cs2}\n{cs1}\n")).unwrap();
        std::fs::write(c1.join("quad-pipelines.txt"), format!("{q2}\n{q1}\n")).unwrap();

        // Session 2 repeats d2 and adds d4, cs3.
        std::fs::write(c2.join("drawn-pipelines.txt"), format!("{d2}\n{d4}\n")).unwrap();
        std::fs::write(c2.join("dispatched-pipelines.txt"), format!("{cs1}\n{cs3}\n")).unwrap();

        let out = root.join("first-use-pipelines.txt");
        let stats =
            export_first_use_manifest(&[root.join("session1"), root.join("session2")], &[], &out)
                .unwrap();
        assert_eq!(stats.draws, 4);
        assert_eq!(stats.computes, 3);
        assert_eq!(stats.quads, 2);

        let text = std::fs::read_to_string(&out).unwrap();
        let mut parsed = FirstUseManifest::default();
        parse_first_use_manifest(&text, &mut parsed);

        // Must preserve exact chronological order, NEVER alphabetical!
        assert_eq!(parsed.draw_order, vec![d1.clone(), d2.clone(), d3.clone(), d4.clone()]);
        assert_eq!(parsed.compute_order, vec![cs2, cs1, cs3]);
        assert_eq!(parsed.quad_order, vec![q2, q1]);

        // Merging on a fresh cache (no local drawn history) uses shipped ranks directly.
        let fresh = merge_draw_ranks(&[], &parsed);
        assert_eq!(fresh.get(&d1), Some(&0));
        assert_eq!(fresh.get(&d2), Some(&1));
        assert_eq!(fresh.get(&d3), Some(&2));
        assert_eq!(fresh.get(&d4), Some(&3));

        // Merging when local history has [d3] puts local first, then remaining shipped in order.
        let partial = merge_draw_ranks(std::slice::from_ref(&d3), &parsed);
        assert_eq!(partial.get(&d3), Some(&0));
        assert_eq!(partial.get(&d1), Some(&1));
        assert_eq!(partial.get(&d2), Some(&2));
        assert_eq!(partial.get(&d4), Some(&3));

        let _ = std::fs::remove_dir_all(&root);
    }
}
