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
const MANIFEST_VERSION_V1: u32 = 1;
const MANIFEST_VERSION: u32 = 2;
const MAX_PREV_SOURCES: usize = 32;
const SOURCES_DOMAIN: &[u8] = b"xiaohu-shader-digest-sources-v4\n";
const PROFILE_SETTINGS_DOMAIN: &[u8] = b"xiaohu-shader-digest-profile-v3\n";
/// How the translator reads its switches (`xiaohu-core`): outside the
/// translator's own sources, and a workspace crate has no checksum in
/// `Cargo.lock`, so its text is bound here.
const SWITCH_READER: &str = include_str!("../../../xiaohu-core/src/switch.rs");
/// How a translation is written to disk and read back (`encode`, `decode`). A
/// list holds digests of written bytes, so one made by another writer must not
/// be taken, whether or not `SHADER_CACHE_FORMAT_TAG` was raised with the
/// change. Only the list is bound to this text; no file's name holds it.
const ENTRY_CODE: &str = include_str!("../shader_cache.rs");
/// Kept beside the shaders once a canary has refused a manifest: the build and
/// the profile it was refused for, the newest pair first. Those pairs stay off
/// on later starts too.
const REFUSED_FILE: &str = "digest-refused.bin";
const REFUSAL_BYTES: usize = 64;
/// More pairs than one PC has settings and versions in use.
const MAX_REFUSALS: usize = 32;
const CORPUS_DIGEST_DOMAIN: &[u8] = b"xiaohu-shader-digest-corpus-v1\n";
const RECORD_BYTES: usize = 32 + 4 + 16 + 16;
const CHECKSUM_BYTES: usize = 16;

/// Number of small-container manifest hits spot-checked against live
/// translation per process so even a 100%-hit run verifies translator parity.
const CANARY_SPOT_CHECK_BUDGET: u64 = 4;
const CANARY_SPOT_CHECK_MAX_CONTAINER_BYTES: usize = 64 * 1024;
/// One small program in this many is up for a spot check, other ones at every
/// start ([`spot_check_pick`]): the first ones a start asks for are always the
/// same, so without it the same four would be checked for ever.
const CANARY_SPOT_CHECK_ONE_IN: u64 = 64;

const RUSTC_VERSION: &str = env!("XIAOHU_RUSTC_VERSION");
const SCOPED_BUILD_CONFIG: &str = env!("XIAOHU_SCOPED_BUILD_CONFIG");

const FLAG_HAS_BASE: u32 = 1 << 0;
const FLAG_HAS_QUAD: u32 = 1 << 1;
const FLAG_VALID_MASK: u32 = FLAG_HAS_BASE | FLAG_HAS_QUAD;

/// Compiled-in manifest bytes (empty until release staging embeds a verified
/// manifest; runtime also supports external verified manifests via
/// `XIAOHU_SHADER_DIGEST_MANIFEST` or `<exe_dir>/shader-digests.bin`).
const EMBEDDED_MANIFEST: &[u8] = &[];

/// Whether shaders are kept over an update where nobody set a switch. Turned
/// to `true`, together with the row in `docs/environment-variables.md`, once a
/// start after a real update has shown it; a build without a list beside it
/// keys everything as before either way.
pub const KEEP_BY_DEFAULT: bool = false;

/// `(XIAOHU_SHADER_DIGEST_KEEP, XIAOHU_WARM_MAP_CARRY)` as the game and the
/// launcher both read them, each from its name and its `VICTORY_` alias. The
/// names of the last version's pipelines are of use only with its shaders, so
/// the second switch follows the first where it is not set: one switch turns
/// the whole on or off.
pub fn kept_over_an_update(
    keep: (Option<&str>, Option<&str>),
    carry: (Option<&str>, Option<&str>),
) -> (bool, bool) {
    let or = |(name, alias): (Option<&str>, Option<&str>), unset: bool| {
        [name, alias]
            .into_iter()
            .flatten()
            .find(|v| !v.trim().is_empty())
            .and_then(|v| xiaohu_core::switch::on_off(xiaohu_core::switch::unquoted(v)))
            .unwrap_or(unset)
    };
    let keep = or(keep, KEEP_BY_DEFAULT);
    (keep, or(carry, keep))
}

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
    /// Optional `shader_cache::sources_digest()` hashes of recent prior releases
    /// used to verify and promote existing `v2` on-disk entries into `v3` in O(1).
    pub prev_sources: Vec<[u8; 32]>,
    pub profiles: Vec<DigestProfile>,
}

impl DigestManifest {
    /// Deterministic 32-byte fingerprint of all profile output digests in this
    /// manifest, independent of translator `sources_digest` and `prev_sources`.
    /// Two releases whose translated outputs are byte-identical across every
    /// profile produce the exact same `corpus_digest()`.
    pub fn corpus_digest(&self) -> [u8; 32] {
        let mut order: Vec<usize> = (0..self.profiles.len()).collect();
        order.sort_unstable_by_key(|&i| self.profiles[i].settings_digest);
        let mut h = blake3::Hasher::new();
        h.update(CORPUS_DIGEST_DOMAIN);
        h.update(&(order.len() as u64).to_le_bytes());
        for idx in order {
            let p = &self.profiles[idx];
            h.update(&p.settings_digest);
            h.update(&(p.entries.len() as u64).to_le_bytes());
            for entry in &p.entries {
                h.update(&entry.container_hash);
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
                h.update(&flags.to_le_bytes());
                h.update(&base);
                h.update(&quad);
            }
        }
        *h.finalize().as_bytes()
    }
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

    /// The digest listed for the translation of a program that the cache keeps
    /// under `id`. The two every start asks for by the thousand have a column
    /// each; the few made in another way (a replaced program's interface, list
    /// words) are rows under a name of their own ([`other_form`]).
    pub(crate) fn expected(&self, container_hash: &[u8; 32], id: &str) -> Option<[u8; 16]> {
        match DigestVariant::from_cache_id(id) {
            Some(variant) => self.lookup(container_hash, variant),
            None => self.lookup(&other_form(container_hash, id), DigestVariant::Base),
        }
    }
}

/// The name of a list's row for the translation of a program kept under the
/// cache id `id`, where that is not the program's ordinary one: nothing listed
/// for one form can be taken for another.
fn other_form(container_hash: &[u8; 32], id: &str) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"xiaohu-shader-digest-form-v1\n");
    h.update(&(id.len() as u64).to_le_bytes());
    h.update(id.as_bytes());
    h.update(container_hash);
    *h.finalize().as_bytes()
}

/// The row that lists `digest` for the form of a program kept under `id`.
#[cfg(test)]
pub(crate) fn listed(container_hash: &[u8; 32], id: &str, digest: [u8; 16]) -> DigestEntry {
    let (container_hash, base_digest, quad_digest) = match DigestVariant::from_cache_id(id) {
        Some(DigestVariant::Base) => (*container_hash, Some(digest), None),
        Some(DigestVariant::Quad) => (*container_hash, None, Some(digest)),
        None => (other_form(container_hash, id), Some(digest), None),
    };
    DigestEntry { container_hash, base_digest, quad_digest }
}

/// The program's translations beside the ordinary one that a start asks for,
/// each made the way the game makes it (`pipeline.rs`, `Shader::translated`)
/// and named by the id the game keeps it under. A program with a replacement is
/// translated for its interface alone, without ray query lifting: among them
/// are the longest programs of the title. The heavy ones have a form with list
/// words, which a player may ask for.
fn other_translations(container_hash: &[u8; 32], container: &[u8]) -> Vec<DigestEntry> {
    use xiaohu_shader::emit;
    let mut head = [0u8; 8];
    head.copy_from_slice(&container_hash[..8]);
    let program = u64::from_be_bytes(head);
    let mut made = Vec::new();
    if crate::shader_replace::names_program(program) {
        made.push(emit::with_direct_bindings(emit::DirectBindings::Off, || {
            emit::with_hw_rt_lift(false, || (super::plain_id(), emit::translate(container)))
        }));
    }
    // (also of a program with a replacement: on another card or setting it may have none)
    if crate::pipeline::may_take_list_words(program) {
        made.push((super::list_words_id(), emit::with_list_words(|| emit::translate(container))));
    }
    made.into_iter()
        .filter(|(id, _)| DigestVariant::from_cache_id(id).is_none())
        .filter_map(|(id, shader)| {
            Some(DigestEntry {
                container_hash: other_form(container_hash, id),
                base_digest: Some(output_digest_of(&super::encode(&shader.ok()?))),
                quad_digest: None,
            })
        })
        .collect()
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
/// state, `xiaohu-shader`'s transitive `Cargo.lock` dependency closure,
/// `RUSTC_VERSION`, and `SCOPED_BUILD_CONFIG`.
pub fn current_translator_sources_digest() -> [u8; 32] {
    static DIGEST: OnceLock<[u8; 32]> = OnceLock::new();
    *DIGEST.get_or_init(|| {
        let lock = crate::pipeline::lock_closure::xiaohu_shader_lock_closure();
        let mut sources = xiaohu_shader::manifest_sources().to_vec();
        sources.push(SWITCH_READER);
        sources.push(ENTRY_CODE);
        compute_translator_sources_digest(
            &sources,
            &lock.digest,
            cfg!(feature = "diagnostics"),
            RUSTC_VERSION,
            SCOPED_BUILD_CONFIG,
        )
    })
}

/// Returns this build's 64-hex `shader_cache::sources_digest()` (used as
/// `--prev-sources` when generating a subsequent release's `XSD1` manifest for
/// O(1) `v2 -> v3` cache promotion).
pub fn current_shader_sources_digest_hex() -> String {
    blake3::Hash::from_bytes(super::sources_digest())
        .to_hex()
        .to_string()
}

/// Parses a 64-hex BLAKE3 digest string into 32 bytes.
pub fn parse_hex32(hex: &str) -> Result<[u8; 32], String> {
    blake3::Hash::from_hex(hex.trim())
        .map(|h| *h.as_bytes())
        .map_err(|_| format!("invalid 64-hex BLAKE3 digest `{}`", hex.trim()))
}

pub(crate) fn compute_translator_sources_digest(
    manifest_sources: &[&str],
    lock_closure_digest: &[u8; 32],
    diagnostics: bool,
    rustc_version: &str,
    scoped_build_config: &str,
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
    h.update(&(rustc_version.len() as u64).to_le_bytes());
    h.update(rustc_version.as_bytes());
    h.update(&(scoped_build_config.len() as u64).to_le_bytes());
    h.update(scoped_build_config.as_bytes());
    *h.finalize().as_bytes()
}

/// Complete profile settings digest for `XSD1` manifest selection: mixes
/// `shader_cache::profile_settings_digest()` together with every per-host and
/// per-program translation input that can affect emitted `VSH1` bytes
/// (`wave_lane_count_min`, `host_max_wave`, `XIAOHU_WIDE_JOINS_ANY_GROUP`,
/// `no_live_quads_except_key`, `host_nvidia`, `host_is_amd`, `host_is_amd_gfx12`,
/// `host_is_intel`, `host_on_wine`, and `sites::counted`), without altering
/// legacy `shaders/` v2 keys.
pub(crate) fn current_profile_settings_digest() -> [u8; 32] {
    let base = super::profile_settings_digest();
    let nlq_except = xiaohu_shader::emit::no_live_quads_except_key();
    compute_profile_settings_digest(
        &base,
        xiaohu_shader::emit::wave_lane_count_min(),
        crate::devloss::effective_wave(),
        xiaohu_core::switch::exact_on("XIAOHU_WIDE_JOINS_ANY_GROUP", "1"),
        nlq_except.as_deref(),
        xiaohu_shader::emit::host_nvidia(),
        xiaohu_shader::emit::host_is_amd(),
        xiaohu_shader::emit::host_is_amd_gfx12(),
        xiaohu_shader::emit::host_is_intel(),
        xiaohu_shader::emit::host_on_wine(),
        xiaohu_shader::emit::sites::counted(),
    )
}

/// The live profile in words, for the log: which list a release would have to
/// bring for this PC.
fn profile_facts() -> String {
    use xiaohu_shader::emit;
    format!(
        "nvidia={} amd={} gfx12={} intel={} wine={} wave={}..{} barycentrics_emulated={} keep_waterfall={} \
         views={} title={} hw_rt={}",
        u8::from(emit::host_nvidia()),
        u8::from(emit::host_is_amd()),
        u8::from(emit::host_is_amd_gfx12()),
        u8::from(emit::host_is_intel()),
        u8::from(emit::host_on_wine()),
        emit::wave_lane_count_min(),
        crate::devloss::effective_wave(),
        u8::from(emit::barycentrics_emulated()),
        u8::from(emit::ps_keep_waterfall_enabled()),
        emit::view_heap_limit(),
        emit::view_title_limit(),
        u8::from(emit::hw_rt()),
    )
}

/// Leading 16 hex digits of a digest, for the log.
fn short_hex(digest: &[u8; 32]) -> String {
    blake3::Hash::from_bytes(*digest).to_hex()[..16].to_owned()
}

/// Whether the manifest of this build was refused for this profile on an
/// earlier start ([`trip_canary`]).
fn refused_before(root: &Path, sources: &[u8; 32], settings: &[u8; 32]) -> bool {
    std::fs::read(root.join(REFUSED_FILE)).is_ok_and(|b| {
        b.chunks_exact(REFUSAL_BYTES)
            .any(|pair| pair[..32] == sources[..] && pair[32..] == settings[..])
    })
}

/// Adds the pair to those refused before: a player who changes a setting back
/// (ray tracing on, off, on), or goes back a version, must not get a list that
/// was refused there because another one was refused since.
fn note_refused(root: &Path, sources: &[u8; 32], settings: &[u8; 32]) {
    let own = [&sources[..], &settings[..]].concat();
    let before = std::fs::read(root.join(REFUSED_FILE)).unwrap_or_default();
    let mut bytes = own.clone();
    for pair in before
        .chunks_exact(REFUSAL_BYTES)
        .filter(|pair| *pair != own.as_slice())
        .take(MAX_REFUSALS - 1)
    {
        bytes.extend_from_slice(pair);
    }
    if let Err(error) = write_manifest_atomic(&root.join(REFUSED_FILE), &bytes) {
        tracing::warn!(%error, "shader cache (XIAOHU_SHADER_DIGEST_KEEP): the refusal could not be kept for the next start");
    }
}

/// A card a release makes a digest list for without having it: everything the
/// device start tells the translator about a card, so the profile digest is
/// the one a PC with that card computes. A fact told wrongly here gives a
/// profile no PC has (its list is never used), not a wrong shader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostCard {
    Nvidia,
    /// GTX 10 series: no `SV_Barycentrics`.
    NvidiaNoBarycentrics,
    Amd,
    /// RDNA 4.
    AmdGfx12,
    /// RDNA 1: no `SV_Barycentrics`.
    AmdNoBarycentrics,
}

impl HostCard {
    pub fn parse(name: &str) -> Result<Self, String> {
        Ok(match name.trim() {
            "nvidia" => Self::Nvidia,
            "nvidia-gtx10" => Self::NvidiaNoBarycentrics,
            "amd" => Self::Amd,
            "amd-rdna4" => Self::AmdGfx12,
            "amd-rdna1" => Self::AmdNoBarycentrics,
            other => {
                return Err(format!(
                    "unknown card `{other}` (nvidia, nvidia-gtx10, amd, amd-rdna4, amd-rdna1)"
                ));
            }
        })
    }

    /// `(amd, gfx12, no barycentrics)`.
    fn facts(self) -> (bool, bool, bool) {
        match self {
            Self::Nvidia => (false, false, false),
            Self::NvidiaNoBarycentrics => (false, false, true),
            Self::Amd => (true, false, false),
            Self::AmdGfx12 => (true, true, false),
            Self::AmdNoBarycentrics => (true, false, true),
        }
    }

    /// Tells the translator what `host.rs` tells it on a Windows PC with this
    /// card. Only for the list tool, before its first translation.
    fn pretend(self, wide_heap: bool) -> Result<(), String> {
        use xiaohu_shader::emit;
        let (amd, gfx12, no_barycentrics) = self.facts();
        if amd && wide_heap {
            return Err("AMD cards under Windows never take the wide view heap".to_owned());
        }
        let max_wave = if amd { 64 } else { 32 };
        emit::set_wave_lane_count_min(32);
        emit::set_host_max_wave(max_wave);
        crate::devloss::set_effective_wave(max_wave);
        emit::set_emulate_barycentrics(no_barycentrics);
        emit::set_host_on_wine(false);
        emit::set_host_is_amd(amd);
        emit::set_host_is_amd_gfx12(gfx12);
        emit::set_host_intel(false);
        emit::set_host_nvidia(!amd);
        emit::set_ps_keep_waterfall_default(amd && no_barycentrics);
        crate::descriptor::translate_as_host(crate::descriptor::host::views_for(wide_heap) - 1);
        Ok(())
    }
}

/// The `shader_cache::sources_digest()` of a release from its source folder
/// (every release ships the sources it was built from), for `--prev-sources`:
/// releases before this tool cannot print it themselves. Fails if that
/// release made its keys another way.
pub fn sources_digest_of_tree(root: &Path) -> Result<[u8; 32], String> {
    let read = |path: PathBuf| {
        std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))
    };
    let src = root.join("crates/xiaohu-shader/src");
    let lib = read(src.join("lib.rs"))?;
    let list = lib
        .split_once("pub fn sources() -> &'static [&'static str] {")
        .and_then(|(_, rest)| rest.split_once("&["))
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(list, _)| list)
        .ok_or("no `sources()` list in that release's lib.rs")?;
    let mut texts = Vec::new();
    for item in list.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let name = item
            .strip_prefix("include_str!(\"")
            .and_then(|i| i.strip_suffix("\")"))
            .ok_or_else(|| format!("`{item}` in `sources()` is not a file"))?;
        texts.push(read(src.join(name))?);
    }
    if texts.is_empty() {
        return Err("that release's `sources()` is empty".to_owned());
    }
    let cache = read(root.join("crates/xiaohu-gpu/src/shader_cache.rs"))?;
    let key_parts: [(&str, &[u8]); 3] = [
        ("SHADER_CACHE_FORMAT_TAG", SHADER_CACHE_FORMAT_TAG),
        ("BUILD_KEY_DOMAIN", super::BUILD_KEY_DOMAIN),
        ("SETTINGS_KEY_DOMAIN", super::SETTINGS_KEY_DOMAIN),
    ];
    for (name, value) in key_parts {
        let line = format!("const {name}: &[u8] = b\"{}\";", String::from_utf8_lossy(value));
        if !cache.contains(&line) {
            return Err(format!("that release has another {name}: its cache keys cannot be made here"));
        }
    }
    Ok(super::sources_digest_from(texts.iter().map(String::as_str)))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_profile_settings_digest(
    base_settings_digest: &[u8; 32],
    wave_lane_count_min: u32,
    host_max_wave: u32,
    wide_joins_any_group: bool,
    no_live_quads_except: Option<&str>,
    host_nvidia: bool,
    host_is_amd: bool,
    host_is_amd_gfx12: bool,
    host_is_intel: bool,
    host_on_wine: bool,
    sites_counted: bool,
) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(PROFILE_SETTINGS_DOMAIN);
    h.update(base_settings_digest);
    h.update(&wave_lane_count_min.to_le_bytes());
    h.update(&host_max_wave.to_le_bytes());
    h.update(&[
        u8::from(wide_joins_any_group),
        u8::from(host_nvidia),
        u8::from(host_is_amd),
        u8::from(host_is_amd_gfx12),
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

/// Encodes `manifest` into the canonical `XSD1` v2 binary format with a trailing
/// 16-byte BLAKE3 integrity checksum. Rejects unsorted or duplicate entries.
pub fn encode_manifest(manifest: &DigestManifest) -> Result<Vec<u8>, String> {
    if manifest.prev_sources.len() > MAX_PREV_SOURCES {
        return Err(format!(
            "too many prev_sources ({} > {MAX_PREV_SOURCES})",
            manifest.prev_sources.len()
        ));
    }
    let total_entries: usize = manifest.profiles.iter().map(|p| p.entries.len()).sum();
    let mut out = Vec::with_capacity(
        4 + 4
            + 32
            + 4
            + manifest.prev_sources.len() * 32
            + 4
            + manifest.profiles.len() * 36
            + total_entries * RECORD_BYTES
            + CHECKSUM_BYTES,
    );
    out.extend_from_slice(MANIFEST_MAGIC);
    out.extend_from_slice(&MANIFEST_VERSION.to_le_bytes());
    out.extend_from_slice(&manifest.sources_digest);
    let prev_count =
        u32::try_from(manifest.prev_sources.len()).map_err(|_| "too many prev_sources".to_owned())?;
    out.extend_from_slice(&prev_count.to_le_bytes());
    for prev in &manifest.prev_sources {
        out.extend_from_slice(prev);
    }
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

/// Decodes and integrity-verifies an `XSD1` binary manifest (v1 or v2).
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
    if version != MANIFEST_VERSION_V1 && version != MANIFEST_VERSION {
        return Err(format!("unsupported manifest version {version}"));
    }
    let sources_digest = take_32(&mut cur)?;
    let mut prev_sources = Vec::new();
    if version >= MANIFEST_VERSION {
        let prev_count = take_u32(&mut cur)? as usize;
        if prev_count > MAX_PREV_SOURCES {
            return Err(format!("excessive prev_sources count {prev_count}"));
        }
        prev_sources.reserve(prev_count);
        for _ in 0..prev_count {
            prev_sources.push(take_32(&mut cur)?);
        }
    }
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
        prev_sources,
        profiles,
    })
}

/// Runtime state of the active per-program digest profile.
pub(crate) struct ActiveDigestProfile {
    pub(crate) prev_sources: Vec<[u8; 32]>,
    pub(crate) profile: DigestProfile,
}

static ACTIVE_STATE: OnceLock<ActiveState> = OnceLock::new();
static MANIFEST_TRIPPED: AtomicBool = AtomicBool::new(false);
static DIGEST_HITS: AtomicU64 = AtomicU64::new(0);
static DIGEST_PROMOTED_V2: AtomicU64 = AtomicU64::new(0);
static DIGEST_MISSES: AtomicU64 = AtomicU64::new(0);
static DIGEST_FALLBACK: AtomicU64 = AtomicU64::new(0);
static DIGEST_CORRUPT_REJECTED: AtomicU64 = AtomicU64::new(0);
static DIGEST_CANARY_CLAIMED: AtomicU64 = AtomicU64::new(0);
static DIGEST_CANARY_VERIFIED: AtomicU64 = AtomicU64::new(0);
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

fn load_manifest_bytes_with(override_path: Option<&Path>) -> Option<(String, Vec<u8>)> {
    if let Some(path) = override_path {
        return match std::fs::read(path) {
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

fn load_manifest_bytes() -> Option<(String, Vec<u8>)> {
    load_manifest_bytes_with(None)
}

/// Pure-CPU helper for `victory shader-key`: loads the manifest (from
/// `override_path`, env override, `<exe_dir>/shader-digests.bin`, or embedded),
/// verifies its checksum and `sources_digest == current_translator_sources_digest()`,
/// and returns its deterministic `corpus_digest()` if non-empty. Never creates
/// a D3D12 device.
pub fn verified_manifest_corpus_digest(override_path: Option<&Path>) -> Option<[u8; 32]> {
    if cfg!(feature = "diagnostics") {
        return None;
    }
    let (_, bytes) = load_manifest_bytes_with(override_path)?;
    let manifest = decode_manifest(&bytes).ok()?;
    if manifest.sources_digest != current_translator_sources_digest() {
        return None;
    }
    if manifest.profiles.is_empty() || manifest.profiles.iter().any(|p| p.entries.is_empty()) {
        return None;
    }
    Some(manifest.corpus_digest())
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
    let prev_sources = manifest.prev_sources;
    let profile = manifest
        .profiles
        .into_iter()
        .find(|p| &p.settings_digest == live_settings)
        .ok_or("settings_mismatch")?;
    Ok(ActiveDigestProfile {
        prev_sources,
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
        let profile = short_hex(&live_settings);
        let facts = profile_facts();
        let picked = match super::CACHE.get() {
            Some(cache) if refused_before(cache.root(), &expected_sources, &live_settings) => {
                Err("refused_before")
            }
            _ => select_matching_profile(&bytes, &expected_sources, &live_settings),
        };
        match picked {
            Ok(active) => {
                let entries = active.profile.entries.len();
                let prev_sources = active.prev_sources.len();
                tracing::info!(
                    status = "active",
                    source = %source,
                    entries,
                    prev_sources,
                    profile = %profile,
                    facts = %facts,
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
                    profile = %profile,
                    facts = %facts,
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

/// Whether kept shaders are taken by a list on this PC now.
pub(crate) fn in_use() -> bool {
    active_profile().is_some()
}

/// Whether the program with this container hash is one of those a start with
/// `salt` may check.
fn spot_check_pick(container_hash: &[u8; 32], salt: u64) -> bool {
    let mut head = [0u8; 8];
    head.copy_from_slice(&container_hash[..8]);
    // An odd multiple, and bits that every lower one reaches: each salt picks another set.
    let mixed = u64::from_le_bytes(head).wrapping_mul(salt | 1);
    (mixed >> 32) % CANARY_SPOT_CHECK_ONE_IN == 0
}

/// Another number at every start.
fn spot_check_salt() -> u64 {
    static SALT: OnceLock<u64> = OnceLock::new();
    *SALT.get_or_init(|| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        now.rotate_left(17) ^ (u64::from(std::process::id()) << 40) ^ now
    })
}

/// The profile was read once, at the first shader. If what the translator is
/// told about the card or its switches has changed since, the list in use is
/// another PC's: it goes off, for this build and profile also on later starts.
fn check_profile_holds() {
    let Some(active) = ACTIVE_STATE.get().and_then(|s| s.active.as_ref()) else {
        return;
    };
    let then = active.profile.settings_digest;
    if current_profile_settings_digest() == then || MANIFEST_TRIPPED.swap(true, Ordering::AcqRel) {
        return;
    }
    DIGEST_CANARY_TRIPS.fetch_add(1, Ordering::Relaxed);
    tracing::warn!(
        profile = %short_hex(&then),
        facts = %profile_facts(),
        "shader cache (XIAOHU_SHADER_DIGEST_KEEP): the translator's settings changed after the list was chosen; list off for this run and the next ones"
    );
    if let Some(cache) = super::CACHE.get()
        && !super::PRELOAD_READ_ONLY.load(Ordering::Relaxed)
    {
        note_refused(cache.root(), &current_translator_sources_digest(), &then);
    }
}

/// Claims one of the per-process forced canary spot-check slots for a small
/// container so even a 100%-hit run verifies live translator parity against the
/// loaded manifest.
#[inline]
pub(crate) fn claim_canary_spot_check(container_hash: &[u8; 32], container_len: usize) -> bool {
    if container_len > CANARY_SPOT_CHECK_MAX_CONTAINER_BYTES
        || DIGEST_CANARY_CLAIMED.load(Ordering::Relaxed) >= CANARY_SPOT_CHECK_BUDGET
        || !spot_check_pick(container_hash, spot_check_salt())
    {
        return false;
    }
    let mut cur = DIGEST_CANARY_CLAIMED.load(Ordering::Relaxed);
    while cur < CANARY_SPOT_CHECK_BUDGET {
        match DIGEST_CANARY_CLAIMED.compare_exchange_weak(
            cur,
            cur + 1,
            Ordering::AcqRel,
            Ordering::Relaxed,
        ) {
            Ok(_) => {
                check_profile_holds();
                return true;
            }
            Err(next) => cur = next,
        }
    }
    false
}

#[inline]
pub(crate) fn note_canary_verified() {
    DIGEST_CANARY_VERIFIED.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_digest_hit() {
    DIGEST_HITS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_digest_promoted_v2() {
    DIGEST_PROMOTED_V2.fetch_add(1, Ordering::Relaxed);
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
            "shader cache (XIAOHU_SHADER_DIGEST_KEEP): canary digest mismatch; manifest off for this run and the next ones, falling back to source-keyed cache"
        );
        if let Some(cache) = super::CACHE.get()
            && !super::PRELOAD_READ_ONLY.load(Ordering::Relaxed)
        {
            // The profile the list was chosen for: the next start asks for that one. If a fact
            // changed since, the settings read now are another profile's.
            let chosen = ACTIVE_STATE
                .get()
                .and_then(|s| s.active.as_ref())
                .map_or_else(current_profile_settings_digest, |a| a.profile.settings_digest);
            note_refused(cache.root(), &current_translator_sources_digest(), &chosen);
        }
    }
}

/// Logs one summary INFO line per run (when `XIAOHU_SHADER_DIGEST_KEEP=1`)
/// reporting hit/promotion/miss/fallback/canary counts.
pub(crate) fn log_summary_once() {
    if !crate::perf_flags::shader_digest_keep() {
        return;
    }
    if SUMMARY_LOGGED.swap(true, Ordering::AcqRel) {
        return;
    }
    check_profile_holds();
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
        promoted_v2 = DIGEST_PROMOTED_V2.load(Ordering::Relaxed),
        digest_misses = DIGEST_MISSES.load(Ordering::Relaxed),
        fallback_source = DIGEST_FALLBACK.load(Ordering::Relaxed),
        corrupt_rejected = DIGEST_CORRUPT_REJECTED.load(Ordering::Relaxed),
        canary_verified = DIGEST_CANARY_VERIFIED.load(Ordering::Relaxed),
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

fn write_manifest_atomic(out_path: &Path, encoded: &[u8]) -> Result<(), String> {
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
    if let Err(e) = std::fs::write(&tmp, encoded) {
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
    Ok(())
}

/// Statistics returned by [`build_manifest_from_shaders_file`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestBuildStats {
    /// The profile's leading 16 hex digits, as the game logs them.
    pub profile: String,
    pub facts: String,
    pub total_containers: usize,
    pub base_ok: usize,
    pub base_err: usize,
    pub quad_ok: usize,
    pub quad_err: usize,
    pub output_bytes: usize,
}

/// Statistics returned by [`merge_manifest_files`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManifestMergeStats {
    pub input_files: usize,
    pub profiles: usize,
    pub total_entries: usize,
    pub prev_sources: usize,
    pub output_bytes: usize,
}

/// Merges multiple verified `XSD1` manifests from the exact same release build
/// (matching `sources_digest`) into a single multi-profile `XSD1` manifest.
/// Fails closed if `sources_digest` differs across inputs or if two inputs
/// disagree on the expected output digest for the same `(profile, container)`.
pub fn merge_manifests(inputs: &[DigestManifest]) -> Result<DigestManifest, String> {
    let Some(first) = inputs.first() else {
        return Err("at least one manifest is required to merge".to_owned());
    };
    let sources_digest = first.sources_digest;
    let mut prev_sources: Vec<[u8; 32]> = Vec::new();
    let mut by_settings: std::collections::BTreeMap<[u8; 32], std::collections::BTreeMap<[u8; 32], DigestEntry>> =
        std::collections::BTreeMap::new();

    for (idx, m) in inputs.iter().enumerate() {
        if m.sources_digest != sources_digest {
            return Err(format!(
                "manifest #{idx} has mismatched sources_digest; all merged profiles must come from the exact same build"
            ));
        }
        for &prev in &m.prev_sources {
            if !prev_sources.contains(&prev) {
                prev_sources.push(prev);
            }
        }
        for profile in &m.profiles {
            let entry_map = by_settings.entry(profile.settings_digest).or_default();
            for &entry in &profile.entries {
                match entry_map.get_mut(&entry.container_hash) {
                    Some(existing) => {
                        if let Some(base) = entry.base_digest {
                            if existing.base_digest.is_some_and(|e| e != base) {
                                return Err(format!(
                                    "conflicting base_digest for container {} in manifest #{idx}",
                                    blake3::Hash::from_bytes(entry.container_hash).to_hex()
                                ));
                            }
                            existing.base_digest = Some(base);
                        }
                        if let Some(quad) = entry.quad_digest {
                            if existing.quad_digest.is_some_and(|e| e != quad) {
                                return Err(format!(
                                    "conflicting quad_digest for container {} in manifest #{idx}",
                                    blake3::Hash::from_bytes(entry.container_hash).to_hex()
                                ));
                            }
                            existing.quad_digest = Some(quad);
                        }
                    }
                    None => {
                        entry_map.insert(entry.container_hash, entry);
                    }
                }
            }
        }
    }
    // In the order given, newest release first: a start asks only the first few.
    prev_sources.truncate(MAX_PREV_SOURCES);
    let profiles = by_settings
        .into_iter()
        .map(|(settings_digest, map)| DigestProfile {
            settings_digest,
            entries: map.into_values().collect(),
        })
        .collect();
    Ok(DigestManifest {
        sources_digest,
        prev_sources,
        profiles,
    })
}

/// Reads, verifies, merges, and atomically writes multiple `XSD1` manifest files.
pub fn merge_manifest_files(
    inputs: &[PathBuf],
    out_path: &Path,
) -> Result<ManifestMergeStats, String> {
    let mut decoded = Vec::with_capacity(inputs.len());
    for path in inputs {
        let bytes = std::fs::read(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let manifest = decode_manifest(&bytes)
            .map_err(|e| format!("invalid manifest {}: {e}", path.display()))?;
        decoded.push(manifest);
    }
    let merged = merge_manifests(&decoded)?;
    let total_entries: usize = merged.profiles.iter().map(|p| p.entries.len()).sum();
    let encoded = encode_manifest(&merged)?;
    write_manifest_atomic(out_path, &encoded)?;
    Ok(ManifestMergeStats {
        input_files: inputs.len(),
        profiles: merged.profiles.len(),
        total_entries,
        prev_sources: merged.prev_sources.len(),
        output_bytes: encoded.len(),
    })
}

/// Translates every unique shader container in `shaders_bin` (`created-shaders.bin`)
/// under the current process's live hardware settings, computes verified 128-bit
/// `VSH1` output digests, and writes an `XSD1` manifest to `out_path`.
pub fn build_manifest_from_shaders_file(
    shaders_bin: &Path,
    out_path: &Path,
    include_quad: bool,
    jobs: usize,
    mut prev_sources: Vec<[u8; 32]>,
    card: Option<HostCard>,
    wide_heap: bool,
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
    if let Some(card) = card {
        card.pretend(wide_heap)?;
    }
    let raw = std::fs::read(shaders_bin)
        .map_err(|e| format!("failed to read {}: {e}", shaders_bin.display()))?;
    let containers = crate::pipeline::created::unique_containers_from_bytes(&raw);
    let total_containers = containers.len();
    let live_settings = current_profile_settings_digest();
    let sources_digest = current_translator_sources_digest();
    let own_shader_sources = super::sources_digest();
    // In the order given, newest release first: a start asks only the first few.
    let mut seen = std::collections::HashSet::new();
    prev_sources.retain(|p| *p != own_shader_sources && seen.insert(*p));
    if prev_sources.len() > MAX_PREV_SOURCES {
        return Err(format!(
            "too many --prev-sources digests ({} > {MAX_PREV_SOURCES})",
            prev_sources.len()
        ));
    }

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
                        entries.extend(other_translations(full_hash.as_bytes(), bytes));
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
        prev_sources,
        profiles: vec![DigestProfile {
            settings_digest: live_settings,
            entries: all_entries,
        }],
    };
    let encoded = encode_manifest(&manifest)?;
    write_manifest_atomic(out_path, &encoded)?;

    Ok(ManifestBuildStats {
        profile: short_hex(&live_settings),
        facts: profile_facts(),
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
            prev_sources: vec![[0x33u8; 32]],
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
        assert_eq!(active.prev_sources, vec![[0x33u8; 32]]);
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
    fn manifest_corpus_digest_tracks_outputs_not_sources_and_merge_validates() {
        let src1 = [0x11u8; 32];
        let src2 = [0x99u8; 32];
        let cfg_nv = [0x22u8; 32];
        let cfg_amd = [0x44u8; 32];
        let m1 = sample_manifest(src1, cfg_nv);
        let mut m2 = sample_manifest(src2, cfg_nv);
        m2.prev_sources = vec![[0x77u8; 32]];
        // Byte-identical outputs across two different translator sources keep the
        // exact same corpus_digest.
        assert_eq!(m1.corpus_digest(), m2.corpus_digest());

        // Changing a single entry's digest changes corpus_digest.
        let mut m_diff = m1.clone();
        m_diff.profiles[0].entries[0].base_digest = Some(output_digest_of(b"VSH1-changed"));
        assert_ne!(m1.corpus_digest(), m_diff.corpus_digest());

        // Merging two profiles from the same build succeeds; mismatched builds or
        // conflicting digests fail closed.
        let m_amd = sample_manifest(src1, cfg_amd);
        let merged = merge_manifests(&[m1.clone(), m_amd]).unwrap();
        assert_eq!(merged.profiles.len(), 2);
        assert_eq!(merged.prev_sources, vec![[0x33u8; 32]]);
        assert!(merge_manifests(&[m1.clone(), m2]).is_err());
        assert!(merge_manifests(&[m1, m_diff]).is_err());
    }

    #[test]
    fn previous_releases_keep_the_order_they_are_given_in() {
        let mut a = sample_manifest([0x11; 32], [0x22; 32]);
        a.prev_sources = vec![[0x90; 32], [0x50; 32]];
        let mut b = sample_manifest([0x11; 32], [0x23; 32]);
        b.prev_sources = vec![[0x90; 32], [0x50; 32], [0x10; 32]];
        let merged = merge_manifests(&[a, b]).unwrap();
        assert_eq!(merged.prev_sources, vec![[0x90; 32], [0x50; 32], [0x10; 32]]);
        let read = decode_manifest(&encode_manifest(&merged).unwrap()).unwrap();
        assert_eq!(read.prev_sources, merged.prev_sources);
    }

    #[test]
    fn a_release_folder_gives_the_digest_its_own_program_uses() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert_eq!(sources_digest_of_tree(&root).unwrap(), super::super::sources_digest());
        assert!(sources_digest_of_tree(&root.join("crates")).is_err());
    }

    #[test]
    fn a_refused_manifest_stays_off_for_its_build_and_profile_only() {
        let dir = std::env::temp_dir().join(format!("xiaohu-digest-refused-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (build, profile) = ([1u8; 32], [2u8; 32]);
        assert!(!refused_before(&dir, &build, &profile));
        note_refused(&dir, &build, &profile);
        assert!(refused_before(&dir, &build, &profile));
        assert!(!refused_before(&dir, &[3; 32], &profile), "the next release is tried again");
        assert!(!refused_before(&dir, &build, &[3; 32]));

        // Another one refused since (the player changed a setting) leaves the first refused.
        note_refused(&dir, &build, &[4; 32]);
        note_refused(&dir, &build, &[4; 32]);
        assert!(refused_before(&dir, &build, &profile));
        assert!(refused_before(&dir, &build, &[4; 32]));
        assert_eq!(std::fs::read(dir.join(REFUSED_FILE)).unwrap().len(), 2 * REFUSAL_BYTES);
        for i in 0..2 * MAX_REFUSALS as u8 {
            note_refused(&dir, &[i; 32], &[5; 32]);
        }
        assert_eq!(std::fs::read(dir.join(REFUSED_FILE)).unwrap().len(), MAX_REFUSALS * REFUSAL_BYTES);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_list_belongs_to_the_code_that_writes_and_reads_the_entries() {
        assert!(ENTRY_CODE.contains("fn encode(") && ENTRY_CODE.contains("fn decode("));
        let lock = crate::pipeline::lock_closure::xiaohu_shader_lock_closure();
        let mut without = xiaohu_shader::manifest_sources().to_vec();
        without.push(SWITCH_READER);
        let without = compute_translator_sources_digest(
            &without,
            &lock.digest,
            cfg!(feature = "diagnostics"),
            RUSTC_VERSION,
            SCOPED_BUILD_CONFIG,
        );
        assert_ne!(without, current_translator_sources_digest());
    }

    #[test]
    fn every_start_checks_other_programs() {
        let hash = |i: u32| *blake3::hash(&i.to_le_bytes()).as_bytes();
        let picks = |salt: u64| (0..8_000).filter(|&i| spot_check_pick(&hash(i), salt)).collect::<Vec<_>>();
        let (a, b) = (picks(0x1234_5678_9ABC_DEF1), picks(0x0FED_CBA9_8765_4321));
        // Enough for the budget among the programs of one start, and few of them.
        for p in [&a, &b] {
            assert!((60..=200).contains(&p.len()), "{}", p.len());
        }
        assert_ne!(a[..4], b[..4]);
        assert_eq!(a, picks(0x1234_5678_9ABC_DEF1), "one start keeps its choice");
    }

    #[test]
    fn card_names_and_facts() {
        for (name, facts) in [
            ("nvidia", (false, false, false)),
            ("nvidia-gtx10", (false, false, true)),
            ("amd", (true, false, false)),
            ("amd-rdna4", (true, true, false)),
            ("amd-rdna1", (true, false, true)),
        ] {
            assert_eq!(HostCard::parse(name).unwrap().facts(), facts, "{name}");
        }
        assert!(HostCard::parse("intel").is_err());
    }

    #[test]
    fn translator_sources_digest_changes_on_source_lock_rustc_config_or_diagnostics_change() {
        let lock_a = [0x01u8; 32];
        let lock_b = [0x02u8; 32];
        let d0 = compute_translator_sources_digest(
            &["fn a() {}", "fn b() {}"],
            &lock_a,
            false,
            "rustc 1.90",
            "opt=3",
        );
        let d_src = compute_translator_sources_digest(
            &["fn a() {}", "fn b() { /* edit */ }"],
            &lock_a,
            false,
            "rustc 1.90",
            "opt=3",
        );
        let d_lock = compute_translator_sources_digest(
            &["fn a() {}", "fn b() {}"],
            &lock_b,
            false,
            "rustc 1.90",
            "opt=3",
        );
        let d_diag = compute_translator_sources_digest(
            &["fn a() {}", "fn b() {}"],
            &lock_a,
            true,
            "rustc 1.90",
            "opt=3",
        );
        let d_rustc = compute_translator_sources_digest(
            &["fn a() {}", "fn b() {}"],
            &lock_a,
            false,
            "rustc 1.91",
            "opt=3",
        );
        let d_cfg = compute_translator_sources_digest(
            &["fn a() {}", "fn b() {}"],
            &lock_a,
            false,
            "rustc 1.90",
            "opt=2",
        );
        assert_ne!(d0, d_src);
        assert_ne!(d0, d_lock);
        assert_ne!(d_src, d_lock);
        assert_ne!(d0, d_diag);
        assert_ne!(d0, d_rustc);
        assert_ne!(d0, d_cfg);
    }

    #[test]
    fn profile_settings_digest_tracks_all_host_and_per_program_inputs() {
        let base = [0x42u8; 32];
        let d0 = compute_profile_settings_digest(
            &base, 32, 32, false, None, false, false, false, false, false, false,
        );
        assert_ne!(
            d0,
            compute_profile_settings_digest(
                &base, 16, 32, false, None, false, false, false, false, false, false
            ),
            "wave_lane_count_min must partition digest manifest profiles"
        );
        assert_ne!(
            d0,
            compute_profile_settings_digest(
                &base, 32, 64, false, None, false, false, false, false, false, false
            ),
            "host_max_wave must partition digest manifest profiles"
        );
        assert_ne!(
            d0,
            compute_profile_settings_digest(
                &base, 32, 32, true, None, false, false, false, false, false, false
            ),
            "XIAOHU_WIDE_JOINS_ANY_GROUP must partition digest manifest profiles"
        );
        assert_ne!(
            d0,
            compute_profile_settings_digest(
                &base,
                32,
                32,
                false,
                Some("5630e9f88a7bf24d"),
                false,
                false,
                false,
                false,
                false,
                false,
            ),
            "XIAOHU_NO_LIVE_QUADS_EXCEPT must partition digest manifest profiles"
        );
        // Every vendor/platform flag must produce a distinct profile digest.
        for bit in 0..6 {
            let f = |i| i == bit;
            assert_ne!(
                d0,
                compute_profile_settings_digest(
                    &base,
                    32,
                    32,
                    false,
                    None,
                    f(0),
                    f(1),
                    f(2),
                    f(3),
                    f(4),
                    f(5),
                ),
                "profile flag {bit} must partition digest manifest profiles"
            );
        }
    }

    #[test]
    fn one_switch_turns_on_all_that_is_kept_over_an_update() {
        let of = |keep, carry| kept_over_an_update((keep, None), (carry, None));
        assert_eq!(of(None, None), (KEEP_BY_DEFAULT, KEEP_BY_DEFAULT));
        assert_eq!(of(Some("1"), None), (true, true));
        assert_eq!(of(Some("0"), None), (false, false));
        assert_eq!(of(Some("on"), Some("off")), (true, false));
        assert_eq!(of(Some("no"), Some("yes")), (false, true));
        // An empty name leaves the word to its alias, a word that is no answer changes nothing.
        assert_eq!(kept_over_an_update((Some(" "), Some("1")), (None, None)), (true, true));
        assert_eq!(kept_over_an_update((Some("0"), Some("1")), (None, None)), (false, false));
        assert_eq!(of(Some("maybe"), None), of(None, None));
        assert_eq!(of(Some("1"), Some("maybe")), (true, true));
        let table = include_str!("../../../../docs/environment-variables.md");
        let row = table.lines().find(|l| l.starts_with("| `XIAOHU_SHADER_DIGEST_KEEP` |")).unwrap();
        let says = if KEEP_BY_DEFAULT { "`1` (on)" } else { "`0` (off)" };
        assert_eq!(row.split(" | ").nth(2), Some(says));
    }

    #[test]
    fn each_form_of_a_program_has_a_row_of_its_own() {
        let program = *blake3::hash(b"program").as_bytes();
        let ids = [
            "shader.dxil",
            "shader-quad-mask.dxil",
            "shader-unlifted.dxil",
            "shader-list-words.dxil",
            "shader-list-words-hot.dxil",
        ];
        for listed_id in ids {
            let profile = DigestProfile {
                settings_digest: [1; 32],
                entries: vec![listed(&program, listed_id, [7; 16])],
            };
            for id in ids {
                let want = (id == listed_id).then_some([7; 16]);
                assert_eq!(profile.expected(&program, id), want, "{listed_id} for {id}");
                assert_eq!(profile.expected(&[9; 32], id), None);
            }
        }
        // What the list tool makes beside the ordinary form goes by the ids the game asks with.
        use xiaohu_shader::emit;
        let id = emit::with_direct_bindings(emit::DirectBindings::Off, || {
            emit::with_hw_rt_lift(false, super::super::plain_id)
        });
        assert!(DigestVariant::from_cache_id(id).is_none() && id.starts_with("shader-unlifted"), "{id}");
        assert!(super::super::list_words_id().starts_with("shader-list-words"));
        let game = include_str!("../pipeline.rs");
        let (_, made) = game
            .split_once("let unlifted = crate::shader_replace::has_active_replacement")
            .unwrap();
        let (made, _) = made.split_once("drop(zone);").unwrap();
        assert!(made.contains("emit::DirectBindings::Off") && made.contains("emit::with_hw_rt_lift(false, run)"));
    }
}
