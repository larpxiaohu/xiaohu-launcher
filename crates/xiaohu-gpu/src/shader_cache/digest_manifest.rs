//! Per-program verified shader output-digest manifest (`XSD1`) for
//! `XIAOHU_SHADER_DIGEST_KEEP=1`.
//!
//! Each manifest binds a set of per-profile `(container_hash -> expected 128-bit
//! VSH1 output digest)` tables to:
//! 1. The exact BLAKE3 digest of all `xiaohu-shader` translator sources
//!    (`xiaohu_shader::manifest_sources()`), `SHADER_CACHE_FORMAT_TAG`, and
//!    `xiaohu-shader`'s transitive `Cargo.lock` dependency closure.
//! 2. The exact 32-byte `shader_cache::settings_digest()` of each profile.
//! 3. A trailing 16-byte BLAKE3 integrity checksum over the entire file.
//!
//! At runtime, reads self-verify `blake3(vsh1_bytes)[..16] == expected_digest`
//! before decoding, and misses run a canary check that trips and disables the
//! manifest for the rest of the process if any newly translated output ever
//! disagrees with the manifest.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::SHADER_CACHE_FORMAT_TAG;

const MANIFEST_MAGIC: &[u8; 4] = b"XSD1";
const MANIFEST_VERSION: u32 = 1;
const SOURCES_DOMAIN: &[u8] = b"xiaohu-shader-digest-sources-v2\n";
const PROFILE_SETTINGS_DOMAIN: &[u8] = b"xiaohu-shader-digest-profile-v1\n";
const RECORD_BYTES: usize = 32 + 4 + 16 + 16;
const CHECKSUM_BYTES: usize = 16;

const FLAG_HAS_BASE: u32 = 1 << 0;
const FLAG_HAS_QUAD: u32 = 1 << 1;
const FLAG_VALID_MASK: u32 = FLAG_HAS_BASE | FLAG_HAS_QUAD;

/// Compiled-in manifest bytes (empty until release staging embeds a verified
/// manifest; runtime also supports external verified manifests via
/// `XIAOHU_SHADER_DIGEST_MANIFEST` or `<exe_dir>/shader-digests.bin`).
const EMBEDDED_MANIFEST: &[u8] = &[];

/// Shader translation variant covered by the output-digest manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestVariant {
    Base,
    Quad,
}

impl DigestVariant {
    pub(crate) fn from_cache_id(id: &str) -> Option<Self> {
        match id {
            "shader.dxil" => Some(Self::Base),
            "shader-quad-mask.dxil" => Some(Self::Quad),
            _ => None,
        }
    }
}

/// One program's expected 128-bit `VSH1` output digest(s) for a specific profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DigestEntry {
    pub container_hash: [u8; 32],
    pub base_digest: Option<[u8; 16]>,
    pub quad_digest: Option<[u8; 16]>,
}

/// One profile table keyed by `shader_cache::settings_digest()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestProfile {
    pub settings_digest: [u8; 32],
    /// Sorted strictly ascending by `container_hash`.
    pub entries: Vec<DigestEntry>,
}

/// Decoded `XSD1` output-digest manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestManifest {
    pub sources_digest: [u8; 32],
    pub profiles: Vec<DigestProfile>,
}

impl DigestProfile {
    pub fn lookup(&self, container_hash: &[u8; 32], variant: DigestVariant) -> Option<[u8; 16]> {
        let idx = self
            .entries
            .binary_search_by_key(container_hash, |e| e.container_hash)
            .ok()?;
        let entry = &self.entries[idx];
        match variant {
            DigestVariant::Base => entry.base_digest,
            DigestVariant::Quad => entry.quad_digest,
        }
    }
}

/// Computes the 128-bit `VSH1` output digest for encoded shader cache bytes.
#[inline]
pub(crate) fn output_digest_of(vsh1_bytes: &[u8]) -> [u8; 16] {
    let full = blake3::hash(vsh1_bytes);
    let mut out = [0u8; 16];
    out.copy_from_slice(&full.as_bytes()[..16]);
    out
}

/// Deterministic 32-byte digest binding a manifest to this exact translator
/// build: all `xiaohu_shader::manifest_sources()` (core, scoped, synth GS, and
/// all `by_hash` rule data), `SHADER_CACHE_FORMAT_TAG`, `diagnostics` feature
/// state, and `xiaohu-shader`'s transitive `Cargo.lock` dependency closure.
pub fn current_translator_sources_digest() -> [u8; 32] {
    static DIGEST: OnceLock<[u8; 32]> = OnceLock::new();
    *DIGEST.get_or_init(|| {
        let lock = crate::pipeline::lock_closure::xiaohu_shader_lock_closure();
        compute_translator_sources_digest(
            xiaohu_shader::manifest_sources(),
            &lock.digest,
            cfg!(feature = "diagnostics"),
        )
    })
}

pub(crate) fn compute_translator_sources_digest(
    manifest_sources: &[&str],
    lock_closure_digest: &[u8; 32],
    diagnostics: bool,
) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(SOURCES_DOMAIN);
    h.update(&[u8::from(diagnostics)]);
    h.update(&(SHADER_CACHE_FORMAT_TAG.len() as u64).to_le_bytes());
    h.update(SHADER_CACHE_FORMAT_TAG);
    h.update(&(manifest_sources.len() as u64).to_le_bytes());
    for src in manifest_sources {
        h.update(&(src.len() as u64).to_le_bytes());
        h.update(src.as_bytes());
    }
    h.update(lock_closure_digest);
    *h.finalize().as_bytes()
}

/// Complete profile settings digest for `XSD1` manifest selection: mixes
/// `shader_cache::settings_digest()` together with per-host and per-program
/// translation inputs that affect emitted `VSH1` bytes (`wave_lane_count_min`,
/// `XIAOHU_WIDE_JOINS_ANY_GROUP`, `no_live_quads_except_key`, vendor/Wine
/// flags, and `sites::counted`), without altering legacy `shaders/` v2 keys.
pub(crate) fn current_profile_settings_digest() -> [u8; 32] {
    let base = super::settings_digest();
    let nlq_except = xiaohu_shader::emit::no_live_quads_except_key();
    compute_profile_settings_digest(
        &base,
        xiaohu_shader::emit::wave_lane_count_min(),
        xiaohu_core::switch::exact_on("XIAOHU_WIDE_JOINS_ANY_GROUP", "1"),
        nlq_except.as_deref(),
        xiaohu_shader::emit::host_is_amd(),
        xiaohu_shader::emit::host_is_intel(),
        xiaohu_shader::emit::host_on_wine(),
        xiaohu_shader::emit::sites::counted(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_profile_settings_digest(
    base_settings_digest: &[u8; 32],
    wave_lane_count_min: u32,
    wide_joins_any_group: bool,
    no_live_quads_except: Option<&str>,
    host_is_amd: bool,
    host_is_intel: bool,
    host_on_wine: bool,
    sites_counted: bool,
) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(PROFILE_SETTINGS_DOMAIN);
    h.update(base_settings_digest);
    h.update(&wave_lane_count_min.to_le_bytes());
    h.update(&[
        u8::from(wide_joins_any_group),
        u8::from(host_is_amd),
        u8::from(host_is_intel),
        u8::from(host_on_wine),
        u8::from(sites_counted),
    ]);
    match no_live_quads_except {
        Some(except) => {
            h.update(&[1]);
            h.update(&(except.len() as u64).to_le_bytes());
            h.update(except.as_bytes());
        }
        None => {
            h.update(&[0]);
        }
    }
    *h.finalize().as_bytes()
}

/// Encodes `manifest` into the canonical `XSD1` binary format with a trailing
/// 16-byte BLAKE3 integrity checksum. Rejects unsorted or duplicate entries.
pub fn encode_manifest(manifest: &DigestManifest) -> Result<Vec<u8>, String> {
    let total_entries: usize = manifest.profiles.iter().map(|p| p.entries.len()).sum();
    let mut out = Vec::with_capacity(
        4 + 4 + 32 + 4 + manifest.profiles.len() * 36 + total_entries * RECORD_BYTES + CHECKSUM_BYTES,
    );
    out.extend_from_slice(MANIFEST_MAGIC);
    out.extend_from_slice(&MANIFEST_VERSION.to_le_bytes());
    out.extend_from_slice(&manifest.sources_digest);
    let profile_count =
        u32::try_from(manifest.profiles.len()).map_err(|_| "too many profiles".to_owned())?;
    out.extend_from_slice(&profile_count.to_le_bytes());

    for profile in &manifest.profiles {
        out.extend_from_slice(&profile.settings_digest);
        let entry_count =
            u32::try_from(profile.entries.len()).map_err(|_| "too many entries".to_owned())?;
        out.extend_from_slice(&entry_count.to_le_bytes());

        let mut prev: Option<[u8; 32]> = None;
        for entry in &profile.entries {
            if prev.is_some_and(|p| entry.container_hash <= p) {
                return Err("manifest entries must be strictly sorted by container_hash".to_owned());
            }
            prev = Some(entry.container_hash);

            let mut flags = 0u32;
            let base = if let Some(d) = entry.base_digest {
                flags |= FLAG_HAS_BASE;
                d
            } else {
                [0u8; 16]
            };
            let quad = if let Some(d) = entry.quad_digest {
                flags |= FLAG_HAS_QUAD;
                d
            } else {
                [0u8; 16]
            };
            if flags == 0 {
                return Err("manifest entry has neither base nor quad digest".to_owned());
            }
            out.extend_from_slice(&entry.container_hash);
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&base);
            out.extend_from_slice(&quad);
        }
    }

    let checksum = blake3::hash(&out);
    out.extend_from_slice(&checksum.as_bytes()[..CHECKSUM_BYTES]);
    Ok(out)
}

/// Decodes and integrity-verifies an `XSD1` binary manifest.
pub fn decode_manifest(bytes: &[u8]) -> Result<DigestManifest, String> {
    if bytes.len() < 4 + 4 + 32 + 4 + CHECKSUM_BYTES {
        return Err("manifest truncated".to_owned());
    }
    let body_len = bytes.len() - CHECKSUM_BYTES;
    let expected_sum = blake3::hash(&bytes[..body_len]);
    if expected_sum.as_bytes()[..CHECKSUM_BYTES] != bytes[body_len..] {
        return Err("manifest integrity checksum mismatch".to_owned());
    }

    let mut cur = &bytes[..body_len];
    fn take<'a>(cur: &mut &'a [u8], n: usize) -> Result<&'a [u8], String> {
        let (head, rest) = cur
            .split_at_checked(n)
            .ok_or_else(|| "unexpected end of manifest".to_owned())?;
        *cur = rest;
        Ok(head)
    }
    let take_u32 = |cur: &mut &[u8]| -> Result<u32, String> {
        Ok(u32::from_le_bytes(take(cur, 4)?.try_into().unwrap()))
    };
    let take_32 = |cur: &mut &[u8]| -> Result<[u8; 32], String> {
        Ok(take(cur, 32)?.try_into().unwrap())
    };
    let take_16 = |cur: &mut &[u8]| -> Result<[u8; 16], String> {
        Ok(take(cur, 16)?.try_into().unwrap())
    };

    if take(&mut cur, 4)? != MANIFEST_MAGIC {
        return Err("invalid manifest magic".to_owned());
    }
    let version = take_u32(&mut cur)?;
    if version != MANIFEST_VERSION {
        return Err(format!("unsupported manifest version {version}"));
    }
    let sources_digest = take_32(&mut cur)?;
    let profile_count = take_u32(&mut cur)? as usize;
    if profile_count > 1024 {
        return Err(format!("excessive profile count {profile_count}"));
    }

    let mut profiles = Vec::with_capacity(profile_count);
    for _ in 0..profile_count {
        let settings_digest = take_32(&mut cur)?;
        let entry_count = take_u32(&mut cur)? as usize;
        let needed = entry_count
            .checked_mul(RECORD_BYTES)
            .ok_or_else(|| "entry count overflow".to_owned())?;
        if cur.len() < needed {
            return Err("truncated profile entries".to_owned());
        }
        let mut entries = Vec::with_capacity(entry_count);
        let mut prev: Option<[u8; 32]> = None;
        for _ in 0..entry_count {
            let container_hash = take_32(&mut cur)?;
            if prev.is_some_and(|p| container_hash <= p) {
                return Err("unsorted or duplicate container_hash in manifest".to_owned());
            }
            prev = Some(container_hash);
            let flags = take_u32(&mut cur)?;
            if flags == 0 || (flags & !FLAG_VALID_MASK) != 0 {
                return Err(format!("invalid entry flags {flags:#x}"));
            }
            let raw_base = take_16(&mut cur)?;
            let raw_quad = take_16(&mut cur)?;
            entries.push(DigestEntry {
                container_hash,
                base_digest: ((flags & FLAG_HAS_BASE) != 0).then_some(raw_base),
                quad_digest: ((flags & FLAG_HAS_QUAD) != 0).then_some(raw_quad),
            });
        }
        profiles.push(DigestProfile {
            settings_digest,
            entries,
        });
    }

    if !cur.is_empty() {
        return Err(format!("{} trailing bytes in manifest", cur.len()));
    }

    Ok(DigestManifest {
        sources_digest,
        profiles,
    })
}

/// Runtime state of the active per-program digest profile.
pub(crate) struct ActiveDigestProfile {
    pub(crate) settings_digest: [u8; 32],
    pub(crate) profile: DigestProfile,
}

static ACTIVE_STATE: OnceLock<ActiveState> = OnceLock::new();
static MANIFEST_TRIPPED: AtomicBool = AtomicBool::new(false);
static DIGEST_HITS: AtomicU64 = AtomicU64::new(0);
static DIGEST_MISSES: AtomicU64 = AtomicU64::new(0);
static DIGEST_FALLBACK: AtomicU64 = AtomicU64::new(0);
static DIGEST_CORRUPT_REJECTED: AtomicU64 = AtomicU64::new(0);
static DIGEST_CANARY_TRIPS: AtomicU64 = AtomicU64::new(0);
static SUMMARY_LOGGED: AtomicBool = AtomicBool::new(false);

struct ActiveState {
    status: &'static str,
    source: String,
    active: Option<ActiveDigestProfile>,
}

fn manifest_override_path() -> Option<PathBuf> {
    let raw = std::env::var_os("XIAOHU_SHADER_DIGEST_MANIFEST")
        .filter(|v| !v.is_empty())
        .or_else(|| {
            std::env::var_os("VICTORY_SHADER_DIGEST_MANIFEST").filter(|v| !v.is_empty())
        });
    raw.map(PathBuf::from)
}

fn default_sidecar_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join("shader-digests.bin");
    candidate.is_file().then_some(candidate)
}

fn load_manifest_bytes() -> Option<(String, Vec<u8>)> {
    if let Some(path) = manifest_override_path() {
        return match std::fs::read(&path) {
            Ok(bytes) => Some((path.display().to_string(), bytes)),
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "shader cache (XIAOHU_SHADER_DIGEST_KEEP): could not read manifest file"
                );
                None
            }
        };
    }
    if let Some(path) = default_sidecar_path()
        && let Ok(bytes) = std::fs::read(&path)
    {
        return Some((path.display().to_string(), bytes));
    }
    if !EMBEDDED_MANIFEST.is_empty() {
        return Some(("embedded".to_owned(), EMBEDDED_MANIFEST.to_vec()));
    }
    None
}

fn select_matching_profile(
    bytes: &[u8],
    expected_sources: &[u8; 32],
    live_settings: &[u8; 32],
) -> Result<ActiveDigestProfile, &'static str> {
    let manifest = decode_manifest(bytes).map_err(|_| "invalid_manifest")?;
    if &manifest.sources_digest != expected_sources {
        return Err("sources_mismatch");
    }
    let profile = manifest
        .profiles
        .into_iter()
        .find(|p| &p.settings_digest == live_settings)
        .ok_or("settings_mismatch")?;
    Ok(ActiveDigestProfile {
        settings_digest: *live_settings,
        profile,
    })
}

/// Returns the active verified digest profile if `XIAOHU_SHADER_DIGEST_KEEP=1`,
/// the manifest matches this exact build and live settings, and no canary has
/// tripped.
pub(crate) fn active_profile() -> Option<&'static ActiveDigestProfile> {
    if !crate::perf_flags::shader_digest_keep() || MANIFEST_TRIPPED.load(Ordering::Acquire) {
        return None;
    }
    let state = ACTIVE_STATE.get_or_init(|| {
        if cfg!(feature = "diagnostics") {
            let st = ActiveState {
                status: "diagnostics_build",
                source: "none".to_owned(),
                active: None,
            };
            tracing::info!(
                status = st.status,
                entries = 0usize,
                "shader cache (XIAOHU_SHADER_DIGEST_KEEP): digest manifest inactive"
            );
            return st;
        }
        let Some((source, bytes)) = load_manifest_bytes() else {
            let st = ActiveState {
                status: "no_manifest",
                source: "none".to_owned(),
                active: None,
            };
            tracing::info!(
                status = st.status,
                entries = 0usize,
                "shader cache (XIAOHU_SHADER_DIGEST_KEEP): digest manifest inactive"
            );
            return st;
        };
        let expected_sources = current_translator_sources_digest();
        let live_settings = current_profile_settings_digest();
        match select_matching_profile(&bytes, &expected_sources, &live_settings) {
            Ok(active) => {
                let entries = active.profile.entries.len();
                tracing::info!(
                    status = "active",
                    source = %source,
                    entries,
                    "shader cache (XIAOHU_SHADER_DIGEST_KEEP): verified output-digest manifest active"
                );
                ActiveState {
                    status: "active",
                    source,
                    active: Some(active),
                }
            }
            Err(reason) => {
                tracing::info!(
                    status = reason,
                    source = %source,
                    entries = 0usize,
                    "shader cache (XIAOHU_SHADER_DIGEST_KEEP): digest manifest rejected; falling back to source-keyed cache"
                );
                ActiveState {
                    status: reason,
                    source,
                    active: None,
                }
            }
        }
    });
    if MANIFEST_TRIPPED.load(Ordering::Acquire) {
        return None;
    }
    state.active.as_ref()
}

#[inline]
pub(crate) fn note_digest_hit() {
    DIGEST_HITS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_digest_miss() {
    DIGEST_MISSES.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_digest_fallback() {
    DIGEST_FALLBACK.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_digest_corrupt_rejected() {
    DIGEST_CORRUPT_REJECTED.fetch_add(1, Ordering::Relaxed);
}

/// Trips the global canary circuit breaker when a freshly translated shader
/// disagrees with the manifest's expected digest.
pub(crate) fn trip_canary(container_hash: &[u8; 32], expected: &[u8; 16], actual: &[u8; 16]) {
    let trips = DIGEST_CANARY_TRIPS.fetch_add(1, Ordering::Relaxed) + 1;
    let first = !MANIFEST_TRIPPED.swap(true, Ordering::AcqRel);
    if first {
        tracing::warn!(
            container = %blake3::Hash::from_bytes(*container_hash).to_hex(),
            expected = %format_hex16(expected),
            actual = %format_hex16(actual),
            trips,
            "shader cache (XIAOHU_SHADER_DIGEST_KEEP): canary digest mismatch; disabling manifest for this run and falling back to source-keyed cache"
        );
    }
}

/// Logs one summary INFO line per run (when `XIAOHU_SHADER_DIGEST_KEEP=1`)
/// reporting hit/miss/fallback/canary counts.
pub(crate) fn log_summary_once() {
    if !crate::perf_flags::shader_digest_keep() {
        return;
    }
    if SUMMARY_LOGGED.swap(true, Ordering::AcqRel) {
        return;
    }
    let (status, source, entries) = match ACTIVE_STATE.get() {
        Some(st) => (
            if MANIFEST_TRIPPED.load(Ordering::Acquire) {
                "tripped"
            } else {
                st.status
            },
            st.source.as_str(),
            st.active.as_ref().map_or(0, |a| a.profile.entries.len()),
        ),
        None => ("unused", "none", 0),
    };
    tracing::info!(
        status,
        source,
        entries,
        digest_hits = DIGEST_HITS.load(Ordering::Relaxed),
        digest_misses = DIGEST_MISSES.load(Ordering::Relaxed),
        fallback_source = DIGEST_FALLBACK.load(Ordering::Relaxed),
        corrupt_rejected = DIGEST_CORRUPT_REJECTED.load(Ordering::Relaxed),
        canary_trips = DIGEST_CANARY_TRIPS.load(Ordering::Relaxed),
        "shader cache (XIAOHU_SHADER_DIGEST_KEEP): digest manifest summary"
    );
}

fn format_hex16(bytes: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

/// Statistics returned by [`build_manifest_from_shaders_file`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManifestBuildStats {
    pub total_containers: usize,
    pub base_ok: usize,
    pub base_err: usize,
    pub quad_ok: usize,
    pub quad_err: usize,
    pub output_bytes: usize,
}

/// Translates every unique shader container in `shaders_bin` (`created-shaders.bin`)
/// under the current process's live hardware settings, computes verified 128-bit
/// `VSH1` output digests, and writes an `XSD1` manifest to `out_path`.
pub fn build_manifest_from_shaders_file(
    shaders_bin: &Path,
    out_path: &Path,
    include_quad: bool,
    jobs: usize,
) -> Result<ManifestBuildStats, String> {
    if cfg!(feature = "diagnostics") {
        return Err("shader-digest-manifest is not supported on diagnostics builds".to_owned());
    }
    // Initialize the live host GPU adapter and view-heap limits so the
    // manifest's profile settings digest and translated `VSH1` bytes match
    // `victory run` and `victory preload` identically.
    if crate::host::host().is_none() {
        return Err(
            "could not initialize Direct3D 12 host device for shader digest manifest".to_owned(),
        );
    }
    crate::descriptor::host::probe_view_limit();
    let raw = std::fs::read(shaders_bin)
        .map_err(|e| format!("failed to read {}: {e}", shaders_bin.display()))?;
    let containers = crate::pipeline::created::unique_containers_from_bytes(&raw);
    let total_containers = containers.len();
    let live_settings = current_profile_settings_digest();
    let sources_digest = current_translator_sources_digest();

    let workers = jobs.max(1).min(total_containers.max(1));
    let chunk_size = total_containers.div_ceil(workers).max(1);

    let mut all_entries: Vec<DigestEntry> = Vec::with_capacity(total_containers);
    let mut base_ok = 0usize;
    let mut base_err = 0usize;
    let mut quad_ok = 0usize;
    let mut quad_err = 0usize;

    if !containers.is_empty() {
        let chunks: Vec<_> = std::thread::scope(|s| {
            let mut handles = Vec::new();
            let mut offset = 0usize;
            while offset < containers.len() {
                let end = (offset + chunk_size).min(containers.len());
                let slice = &containers[offset..end];
                handles.push(s.spawn(move || {
                    let mut entries = Vec::with_capacity(slice.len());
                    let mut b_ok = 0usize;
                    let mut b_err = 0usize;
                    let mut q_ok = 0usize;
                    let mut q_err = 0usize;
                    for &(full_hash, bytes) in slice {
                        let base_digest = match xiaohu_shader::emit::translate(bytes) {
                            Ok(shader) => {
                                b_ok += 1;
                                let encoded = super::encode(&shader);
                                Some(output_digest_of(&encoded))
                            }
                            Err(_) => {
                                b_err += 1;
                                None
                            }
                        };
                        let quad_digest = if include_quad
                            && base_digest.is_some()
                            && is_pixel_container(bytes)
                        {
                            match xiaohu_shader::emit::translate_quad_masked(bytes) {
                                Ok(shader) => {
                                    q_ok += 1;
                                    let encoded = super::encode(&shader);
                                    Some(output_digest_of(&encoded))
                                }
                                Err(_) => {
                                    q_err += 1;
                                    None
                                }
                            }
                        } else {
                            None
                        };
                        if base_digest.is_some() || quad_digest.is_some() {
                            entries.push(DigestEntry {
                                container_hash: *full_hash.as_bytes(),
                                base_digest,
                                quad_digest,
                            });
                        }
                    }
                    (entries, b_ok, b_err, q_ok, q_err)
                }));
                offset = end;
            }
            handles
                .into_iter()
                .map(|h| h.join().expect("manifest worker panicked"))
                .collect()
        });

        for (entries, b_ok, b_err, q_ok, q_err) in chunks {
            all_entries.extend(entries);
            base_ok += b_ok;
            base_err += b_err;
            quad_ok += q_ok;
            quad_err += q_err;
        }
    }

    all_entries.sort_unstable_by_key(|e| e.container_hash);
    all_entries.dedup_by_key(|e| e.container_hash);

    let manifest = DigestManifest {
        sources_digest,
        profiles: vec![DigestProfile {
            settings_digest: live_settings,
            entries: all_entries,
        }],
    };
    let encoded = encode_manifest(&manifest)?;
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp_os = out_path.as_os_str().to_os_string();
    tmp_os.push(format!(".tmp-{}-{seq}", std::process::id()));
    let tmp = PathBuf::from(tmp_os);
    if let Err(e) = std::fs::write(&tmp, &encoded) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to write {}: {e}", tmp.display()));
    }
    if let Err(e) = std::fs::rename(&tmp, out_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "failed to rename {} -> {}: {e}",
            tmp.display(),
            out_path.display()
        ));
    }

    Ok(ManifestBuildStats {
        total_containers,
        base_ok,
        base_err,
        quad_ok,
        quad_err,
        output_bytes: encoded.len(),
    })
}

fn is_pixel_container(container: &[u8]) -> bool {
    let Ok(c) = xiaohu_shader::Container::parse(container) else {
        return false;
    };
    let Some(part) = c.part(xiaohu_shader::FourCC::DXIL) else {
        return false;
    };
    let Ok(programs) = xiaohu_shader::native_programs(part.data) else {
        return false;
    };
    programs.iter().any(|p| p.stage == xiaohu_shader::HwStage::Ps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest(sources: [u8; 32], settings: [u8; 32]) -> DigestManifest {
        let mut entries = vec![
            DigestEntry {
                container_hash: *blake3::hash(b"prog-a").as_bytes(),
                base_digest: Some(output_digest_of(b"VSH1-output-a")),
                quad_digest: Some(output_digest_of(b"VSH1-output-a-quad")),
            },
            DigestEntry {
                container_hash: *blake3::hash(b"prog-b").as_bytes(),
                base_digest: Some(output_digest_of(b"VSH1-output-b")),
                quad_digest: None,
            },
        ];
        entries.sort_unstable_by_key(|e| e.container_hash);
        DigestManifest {
            sources_digest: sources,
            profiles: vec![DigestProfile {
                settings_digest: settings,
                entries,
            }],
        }
    }

    #[test]
    fn manifest_roundtrip_lookup_and_tamper_rejection() {
        let src = [0x11u8; 32];
        let cfg = [0x22u8; 32];
        let m = sample_manifest(src, cfg);
        let bytes = encode_manifest(&m).unwrap();
        let decoded = decode_manifest(&bytes).unwrap();
        assert_eq!(decoded, m);

        let active = select_matching_profile(&bytes, &src, &cfg).unwrap();
        let ha = *blake3::hash(b"prog-a").as_bytes();
        let hb = *blake3::hash(b"prog-b").as_bytes();
        let hc = *blake3::hash(b"prog-unlisted").as_bytes();
        assert_eq!(
            active.profile.lookup(&ha, DigestVariant::Base),
            Some(output_digest_of(b"VSH1-output-a"))
        );
        assert_eq!(
            active.profile.lookup(&ha, DigestVariant::Quad),
            Some(output_digest_of(b"VSH1-output-a-quad"))
        );
        assert_eq!(
            active.profile.lookup(&hb, DigestVariant::Base),
            Some(output_digest_of(b"VSH1-output-b"))
        );
        assert_eq!(active.profile.lookup(&hb, DigestVariant::Quad), None);
        assert_eq!(active.profile.lookup(&hc, DigestVariant::Base), None);

        // Source mismatch MUST reject (prevents stale manifest after any translator edit).
        assert_eq!(
            select_matching_profile(&bytes, &[0x99u8; 32], &cfg).err(),
            Some("sources_mismatch")
        );
        // Settings mismatch MUST reject (prevents cross-profile mismatch).
        assert_eq!(
            select_matching_profile(&bytes, &src, &[0x88u8; 32]).err(),
            Some("settings_mismatch")
        );
        // Any single bit flip anywhere in the manifest MUST fail integrity checksum.
        let mut tampered = bytes.clone();
        tampered[40] ^= 0x01;
        assert_eq!(
            select_matching_profile(&tampered, &src, &cfg).err(),
            Some("invalid_manifest")
        );
    }

    #[test]
    fn translator_sources_digest_changes_on_source_lock_or_diagnostics_change() {
        let lock_a = [0x01u8; 32];
        let lock_b = [0x02u8; 32];
        let d0 = compute_translator_sources_digest(&["fn a() {}", "fn b() {}"], &lock_a, false);
        let d_src =
            compute_translator_sources_digest(&["fn a() {}", "fn b() { /* edit */ }"], &lock_a, false);
        let d_lock = compute_translator_sources_digest(&["fn a() {}", "fn b() {}"], &lock_b, false);
        let d_diag = compute_translator_sources_digest(&["fn a() {}", "fn b() {}"], &lock_a, true);
        assert_ne!(d0, d_src);
        assert_ne!(d0, d_lock);
        assert_ne!(d_src, d_lock);
        assert_ne!(d0, d_diag);
    }

    #[test]
    fn profile_settings_digest_tracks_narrow_wave_and_per_program_switches() {
        let base = [0x42u8; 32];
        let d0 = compute_profile_settings_digest(&base, 32, false, None, false, false, false, false);
        assert_ne!(
            d0,
            compute_profile_settings_digest(&base, 16, false, None, false, false, false, false),
            "wave_lane_count_min must partition digest manifest profiles"
        );
        assert_ne!(
            d0,
            compute_profile_settings_digest(&base, 32, true, None, false, false, false, false),
            "XIAOHU_WIDE_JOINS_ANY_GROUP must partition digest manifest profiles"
        );
        assert_ne!(
            d0,
            compute_profile_settings_digest(
                &base,
                32,
                false,
                Some("5630e9f88a7bf24d"),
                false,
                false,
                false,
                false
            ),
            "XIAOHU_NO_LIVE_QUADS_EXCEPT must partition digest manifest profiles"
        );
        assert_ne!(
            d0,
            compute_profile_settings_digest(&base, 32, false, None, true, false, false, false)
        );
        assert_ne!(
            d0,
            compute_profile_settings_digest(&base, 32, false, None, false, true, false, false)
        );
        assert_ne!(
            d0,
            compute_profile_settings_digest(&base, 32, false, None, false, false, true, false)
        );
        assert_ne!(
            d0,
            compute_profile_settings_digest(&base, 32, false, None, false, false, false, true)
        );
    }
}
