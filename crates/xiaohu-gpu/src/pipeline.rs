//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex plus pixel pipelines from streams and compute
//! pipelines get host pipelines; mesh, tessellation and geometry stages,
//! and the plain graphics description, keep their containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

/// The title's entry-point name from a shader container, including `_Wrapped`.
pub(crate) fn entry_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let end = container.windows(END.len()).position(|w| w == END)? + END.len();
    let start = container[..end]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |i| i + 1);
    std::str::from_utf8(&container[start..end]).ok()
}

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// Compute programs that keep the console layout even under dense packing.
/// The launcher and the warm map key on the same set as the translator.
pub fn visibility_program_hashes() -> impl Iterator<Item = u64> {
    crate::tight_cull::PROGRAMS.iter().map(|p| p.hash)
}

/// The translated programs whose list words go in the root constants with `XIAOHU_LIST_WORDS`: the 64
/// that take most of the card's time in a frame, sorted. Only they are translated and their pipelines
/// compiled anew, not the thousands `XIAOHU_USER_DATA_DENSE` moves.
const HEAVY: [(u64, &str); 64] = [
    (0x0908_c3a8_5098_c08c, "compute"),
    (0x090e_fc0c_ef5e_b988, "mesh"),
    (0x0a2e_a81c_a59d_6510, "mesh"),
    (0x25eb_c920_75b6_2822, "vertex"),
    (0x271a_87c5_4ac6_48a5, "pixel"),
    (0x2c21_eabe_9e9c_0bd4, "compute"),
    (0x321d_411b_20a3_5ef9, "mesh"),
    (0x38ad_582f_523f_d7cf, "mesh"),
    (0x3b40_8d7e_675f_ddc5, "mesh"),
    (0x41a3_abc0_10f0_e04d, "pixel"),
    (0x4a39_9c41_7a23_9bc8, "pixel"),
    (0x4adf_a13b_ea1c_556a, "mesh"),
    (0x4b3d_2c8f_7a15_e7a1, "pixel"),
    (0x4e1c_a500_1ecc_bd27, "pixel"),
    (0x4e35_b816_f2f9_1d68, "vertex"),
    (0x5515_7e53_6826_fe12, "mesh"),
    (0x5772_4872_8544_d74b, "compute"),
    (0x5b6e_ed17_c131_f881, "compute"),
    (0x5bd9_5fde_c765_c0d6, "mesh"),
    (0x5d62_7391_703f_cb4c, "vertex"),
    (0x60aa_3af5_24b8_e3d4, "pixel"),
    (0x659f_e9ca_e59d_bd88, "pixel"),
    (0x6608_1415_3af4_3185, "compute"),
    (0x674e_860f_9713_b8ce, "mesh"),
    (0x6bb4_93a3_9685_ddcc, "compute"),
    (0x7115_e46a_79c7_8f98, "pixel"),
    (0x74d0_1663_4e50_b80e, "pixel"),
    (0x7aff_bd5b_baa8_30f3, "vertex"),
    (0x7e34_468f_0fdf_57bf, "pixel"),
    (0x811d_22a5_c9d7_94db, "compute"),
    (0x823f_ea58_47ec_6d4d, "pixel"),
    (0x84ca_b312_955c_0693, "compute"),
    (0x8cb2_7ccf_2d50_c606, "compute"),
    (0x8f69_0b0f_5dbb_ce02, "mesh"),
    (0x910b_4be0_59bf_b28f, "mesh"),
    (0x9146_291b_38ea_9ce1, "compute"),
    (0x93b7_1eca_ee34_1239, "mesh"),
    (0x9938_c251_a313_fe28, "compute"),
    (0xa25e_d0e3_d4d5_21ba, "compute"),
    (0xa3d1_a26a_d0c8_c2cd, "compute"),
    (0xa5dc_db5a_b74b_eaeb, "compute"),
    (0xa64f_464c_720e_baed, "compute"),
    (0xa825_f7c6_be0d_e95c, "pixel"),
    (0xb3ba_0ef9_ee35_2720, "vertex"),
    (0xb7a8_1f5b_96f4_ca93, "mesh"),
    (0xb80c_d30e_37e3_fa05, "compute"),
    (0xba8d_52f4_ea1a_1bac, "mesh"),
    (0xba8d_7e91_86d1_3c60, "compute"),
    (0xbff8_660b_f8e2_9c26, "pixel"),
    (0xc9da_71da_40af_2e28, "compute"),
    (0xcf43_bdbf_c75c_9296, "mesh"),
    (0xcf7a_9d32_8289_d2a8, "compute"),
    (0xd3bf_7d8d_c468_a3d7, "pixel"),
    (0xd42a_2d8a_9d2c_954a, "pixel"),
    (0xd6c4_91e1_d17d_60cb, "mesh"),
    (0xd9fc_b8a4_425f_c59b, "pixel"),
    (0xdb87_5f50_a166_bd91, "mesh"),
    (0xdcae_ffba_207f_ac33, "mesh"),
    (0xddff_4833_d895_caf0, "compute"),
    (0xdf4b_2c77_98c1_4c90, "mesh"),
    (0xe309_70f1_7270_63fd, "compute"),
    (0xef54_0905_3e14_aa82, "mesh"),
    (0xf8f5_0ab8_5e7b_10bb, "compute"),
    (0xfd46_5200_3220_8bed, "compute"),
];

/// Whether the [`HEAVY`] programs take list words in this process: asked for
/// (`XIAOHU_LIST_WORDS`), an NVIDIA card, and the host's zero on every row (`USER_ZERO`: without it
/// the driver can give a word of an older draw, which names another view).
pub(crate) fn heavy_list_words() -> bool {
    // (asked each time: the card is known only once the device is made)
    crate::shader_replace::list_words_asked().translated
        && xiaohu_shader::emit::host_nvidia()
        && xiaohu_shader::emit::nvidia_user_zero()
        && !xiaohu_shader::emit::user_data_layout().0
}

/// Whether this program takes list words on this card once `XIAOHU_LIST_WORDS` asks for them.
pub(crate) fn may_take_list_words(hash: u64) -> bool {
    xiaohu_shader::emit::host_nvidia()
        && xiaohu_shader::emit::nvidia_user_zero()
        && !xiaohu_shader::emit::user_data_layout().0
        && HEAVY.binary_search_by(|h| h.0.cmp(&hash)).is_ok()
}

/// What the [`HEAVY`] programs add to a key of prepared pipelines: nothing while they keep the
/// console layout.
pub fn heavy_key() -> Vec<u8> {
    let mut part = b"list-words=".to_vec();
    for (hash, stage) in HEAVY {
        part.extend(hash.to_le_bytes());
        part.extend(stage.as_bytes());
    }
    part
}

/// Where a translation puts its user data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UserLayout {
    /// As the process's switches say.
    Process,
    /// At the console's places (`xiaohu_shader::emit::with_console_layout`).
    Console,
    /// Dense, with list words (`xiaohu_shader::emit::with_list_words`).
    ListWords,
}

impl UserLayout {
    /// Runs a translation with this layout.
    fn with<R>(self, f: impl FnOnce() -> R) -> R {
        match self {
            Self::Process => f(),
            Self::Console => xiaohu_shader::emit::with_console_layout(f),
            Self::ListWords => xiaohu_shader::emit::with_list_words(f),
        }
    }
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    /// Numeric big-endian form of `hash` (16 hex digits) for lock-free in-flight tracking.
    pub(crate) hash_u64: u64,
    /// A program in the title's dependent depth/culling chain.
    pub(crate) cull: bool,
    /// Shades what a ray hit; known only with the switch of [`crate::rayless_hits`].
    pub(crate) hit_shading: bool,
    /// [`Shader::index_user`].
    index_user: OnceLock<crate::cullfirst::IndexUser>,
    container: catalog::ContainerBytes,
    builder: OnceLock<bool>,
    translated: OnceLock<Option<Translated>>,
    /// A pixel program's quad mask variant ([`Shader::quad_translated`]).
    quad: OnceLock<Option<Translated>>,
    /// Lazily decoded console metadata (`used`, `stores*`, `threads`), shared
    /// between normal and quad-masked variants and skipped completely during
    /// offline preload or warm blob skips.
    native_meta: OnceLock<NativeMeta>,
    /// Cached synthesized quad-mask pixel stage for depth-only pipelines using
    /// this vertex/mesh shader as their first stage.
    quad_mask_ps: OnceLock<Option<Arc<Shader>>>,
    /// Cached check for tessellation-domain mesh shaders whose indirect
    /// `DispatchMesh` arguments may carry 1D console `(x, 0, 0)` counts.
    tess_domain_mesh: OnceLock<bool>,
    /// The original translation retained once if a replacement's PSO is refused.
    unreplaced: OnceLock<Option<Translated>>,
    /// The original quad-mask translation, when that variant needs the same fallback.
    unreplaced_quad: OnceLock<Option<Translated>>,
    /// Unpromoted ("lean") translation cached per quad variant (`[normal, quad]`)
    /// when a combined multi-stage pipeline would exceed D3D12's 64-DWORD root
    /// signature limit with promoted bindings enabled.
    lean: [OnceLock<Option<Translated>>; 2],
    /// Like `quad_mask_ps`, made from the original translation for a pipeline
    /// whose first stage runs it after its replacement was refused.
    quad_mask_ps_fallback: OnceLock<Option<Arc<Shader>>>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

/// For the memory lines: containers kept and their bytes (those in private
/// memory, [`catalog::ContainerBytes`]), translations
/// kept and the bytes of their host code in memory. Containers and
/// translations are never let go; the host code is by [`evict_dxil`], and
/// counted in again when [`Shader::dxil`] makes it again.
static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the shader table keeps in memory: containers and their bytes,
/// translations and their bytes.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
    ]
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    if known_containers_on() {
        shader_known(&KNOWN, stage, bytes)
    } else {
        shader_hashed(stage, bytes, blake3::hash(bytes))
    }
}

/// Containers the title has passed, by their length and first 32 bytes (the
/// container's own tag and digest): where to look before a hash.
type Known = std::sync::RwLock<Option<HashMap<(usize, [u8; 32]), Arc<Shader>>>>;

static KNOWN: Known = std::sync::RwLock::new(None);

/// `XIAOHU_KNOWN_CONTAINERS=1`: a container the title passes again is found
/// by comparing its bytes with the ones kept, not by hashing them. A start and a
/// world's load pass 195,000 of them, of 19,000 different ones.
fn known_containers_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off(
        &ON,
        "XIAOHU_KNOWN_CONTAINERS",
        "find a shader container the title passes again by comparing it, not by hashing it",
    )
}

/// The one [`shader_hashed`] gives for `bytes`. What `known` holds only says
/// which kept container to compare with: every byte is compared, and one that
/// differs is hashed as ever.
fn shader_known(known: &Known, stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    let mut head = [0; 32];
    let n = bytes.len().min(head.len());
    head[..n].copy_from_slice(&bytes[..n]);
    let at = (bytes.len(), head);
    let kept = {
        let known = known.read().unwrap_or_else(|e| e.into_inner());
        known.as_ref().and_then(|known| known.get(&at)).cloned()
    };
    if let Some(kept) = &kept
        && kept.container[..] == *bytes
    {
        return kept.clone();
    }
    let shader = shader_hashed(stage, bytes, blake3::hash(bytes));
    if kept.is_none() {
        let mut known = known.write().unwrap_or_else(|e| e.into_inner());
        known.get_or_insert_with(HashMap::new).entry(at).or_insert_with(|| shader.clone());
    }
    shader
}

/// Returns an already-loaded shared shader container by full content hash
/// without copying or inserting new bytes.
fn find_shader(full: blake3::Hash) -> Option<Arc<Shader>> {
    let shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders.as_ref()?.get(full.as_bytes()).cloned()
}

/// `full` was computed from these bytes, not from a pipeline's short recorded name.
fn shader_hashed(stage: &'static str, bytes: &[u8], full: blake3::Hash) -> Arc<Shader> {
    let shader = {
        let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
        shaders
            .get_or_insert_with(HashMap::new)
            .entry(*full.as_bytes())
            .or_insert_with(|| {
                KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let container = catalog::ContainerBytes::of(bytes);
                KEPT[1].fetch_add(container.private() as u64, std::sync::atomic::Ordering::Relaxed);
                Arc::new(Shader {
                    stage,
                    hash: full.to_hex()[..16].to_owned(),
                    hash_u64: u64::from_be_bytes(full.as_bytes()[..8].try_into().unwrap_or([0; 8])),
                    cull: crate::cullfirst::on() && crate::cullfirst::of_container(stage, bytes),
                    hit_shading: crate::rayless_hits::of_container(stage, bytes),
                    index_user: OnceLock::new(),
                    container,
                    builder: OnceLock::new(),
                    translated: OnceLock::new(),
                    quad: OnceLock::new(),
                    native_meta: OnceLock::new(),
                    quad_mask_ps: OnceLock::new(),
                    tess_domain_mesh: OnceLock::new(),
                    unreplaced: OnceLock::new(),
                    unreplaced_quad: OnceLock::new(),
                    lean: [OnceLock::new(), OnceLock::new()],
                    quad_mask_ps_fallback: OnceLock::new(),
                })
            })
            .clone()
    };
    warn_ignored_culling_skip_hash(&shader);
    shader
}

/// Like [`shader_hashed`], reusing any shader already present in `SHADERS`
/// without inserting new entries into permanent `SHADERS` memory. Used by
/// overflow warm-map carry verification so Tier-2 shader containers are
/// released as soon as their content-keyed blob lookup finishes.
pub(super) fn shader_ephemeral(stage: &'static str, bytes: &[u8], full: blake3::Hash) -> Arc<Shader> {
    if let Some(existing) = find_shader(full) {
        return existing;
    }
    Arc::new(Shader {
        stage,
        hash: full.to_hex()[..16].to_owned(),
        hash_u64: u64::from_be_bytes(full.as_bytes()[..8].try_into().unwrap_or([0; 8])),
        cull: crate::cullfirst::on() && crate::cullfirst::of_container(stage, bytes),
        hit_shading: crate::rayless_hits::of_container(stage, bytes),
        index_user: OnceLock::new(),
        container: catalog::ContainerBytes::of(bytes),
        builder: OnceLock::new(),
        translated: OnceLock::new(),
        quad: OnceLock::new(),
        native_meta: OnceLock::new(),
        quad_mask_ps: OnceLock::new(),
        tess_domain_mesh: OnceLock::new(),
        unreplaced: OnceLock::new(),
        unreplaced_quad: OnceLock::new(),
        lean: [OnceLock::new(), OnceLock::new()],
        quad_mask_ps_fallback: OnceLock::new(),
    })
}

/// Lazily computed console metadata decoded from the container's native GFX10
/// program once per unique shader (single-pass decode instead of 3x).
pub(crate) struct NativeMeta {
    pub(crate) used: Vec<xiaohu_shader::UsedResource>,
    /// Whether the shader's code can store to buffer memory; true when unknown.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses; true when unknown.
    pub(crate) stores_by_address: bool,
    /// Whether it can store to textures through unordered access; true when unknown.
    pub(crate) stores_images: bool,
    /// Whether its code may take views from the heap itself, by an index it computes: it
    /// has the heap's address (`RootType::ResourceHeap`). True when unknown.
    pub(crate) picks_views: bool,
    /// A compute program's thread-group size on the console (`numthreads`).
    pub(crate) threads: Option<[u32; 3]>,
}

/// A translated shader and its cached host-binding metadata.
pub(crate) struct Translated {
    /// What draws read of the translation. Its `dxil` is always empty: the
    /// code is in [`Translated::code`], read through [`Shader::dxil`].
    pub(crate) host: xiaohu_shader::emit::HostShader,
    /// The host code (DXIL), which [`evict_dxil`] may let go.
    pub(crate) code: Code,
    /// Its code is a replacement's (`crate::shader_replace`), not the translation's.
    pub(crate) replaced: bool,
    /// Cached `Plan` built lazily on first live `HostPipeline` construction
    /// (zero allocations during preload or warm blob skips).
    plan: OnceLock<Arc<host::Plan>>,
}

/// A translation's host code (DXIL), kept apart from the rest of its
/// [`Translated`] so that it can be let go: draws read only the rest, and
/// the code is read only to make a host pipeline (`host.rs`) or a quad mask
/// stage ([`quad_mask_stage`]). [`evict_dxil`] drops the bytes; the next
/// reader translates again (a shader cache hit) and takes the bytes only if
/// their BLAKE3 is the one taken here, so a pipeline's code and the name of
/// its blob on disk are the same after an eviction as before.
pub(crate) struct Code {
    /// This translation's number, given once in a run and never 0. What is kept by translation
    /// (`host::root_for_stages`) goes by it: an address is given again after a shader is let go
    /// ([`shader_ephemeral`]).
    id: u64,
    /// BLAKE3 of the code, computed lazily right before eviction so new
    /// translations (and replaced shaders, which are never evicted) pay no
    /// upfront hashing cost.
    digest: OnceLock<[u8; 32]>,
    len: usize,
    /// A leaf lock: no other lock is taken, nothing is translated and
    /// nothing is freed while it is held.
    bytes: Mutex<Option<Arc<[u8]>>>,
    /// [`Code::evict`] leaves it in memory ([`Code::pin`]).
    pinned: bool,
    // A weak reference lets the last reader release a failed attempt and
    // never keeps evicted bytes alive on behalf of the shader table.
    reload: Mutex<std::sync::Weak<OnceLock<Result<Arc<[u8]>, String>>>>,
}

impl Code {
    /// Moves `host`'s code out, leaving its `dxil` empty.
    pub(crate) fn take(host: &mut xiaohu_shader::emit::HostShader) -> Self {
        Self::from_bytes(std::mem::take(&mut host.dxil))
    }

    fn from_bytes(bytes: Vec<u8>) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let bytes: Arc<[u8]> = Arc::from(bytes);
        Self {
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            digest: OnceLock::new(),
            len: bytes.len(),
            bytes: Mutex::new(Some(bytes)),
            pinned: false,
            reload: Mutex::default(),
        }
    }

    /// Keeps the code in memory for the run: [`Shader::dxil`] could not make
    /// the same bytes again.
    fn pin(&mut self) {
        self.pinned = true;
    }

    /// The number of the translation this is the code of, the same after [`Code::evict`].
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// The code's length in bytes, kept in memory or not.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// The code if it is in memory.
    pub(crate) fn resident(&self) -> Option<Arc<[u8]>> {
        self.bytes.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Takes the code out of memory; the caller frees it with no lock held.
    /// Records the BLAKE3 digest outside the leaf lock before dropping the
    /// bytes so [`Code::get_or_reload`] can verify any future reload.
    fn evict(&self) -> Option<Arc<[u8]>> {
        if self.pinned {
            return None;
        }
        if self.digest.get().is_none() {
            let bytes = self.resident()?;
            let _ = self.digest.get_or_init(|| *blake3::hash(&bytes).as_bytes());
        }
        self.bytes.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// The code, from memory, or else from `again` (a new translation of the
    /// same program) if its digest is this one's; kept in memory again
    /// then. Concurrent readers share the same attempt, including errors.
    fn get_or_reload(&self, again: impl FnOnce() -> Result<Code, String>) -> Result<Arc<[u8]>, String> {
        if let Some(bytes) = self.resident() {
            return Ok(bytes);
        }
        let flight = {
            let mut reload = self.reload.lock().unwrap_or_else(|e| e.into_inner());
            reload.upgrade().unwrap_or_else(|| {
                let flight = Arc::new(OnceLock::new());
                *reload = Arc::downgrade(&flight);
                flight
            })
        };
        // Console-layout translate_again can reach probe_view_limit's Once-guarded CreateDescriptorHeap.
        flight.get_or_init(|| self.reload_once(again)).clone()
    }

    fn reload_once(&self, again: impl FnOnce() -> Result<Code, String>) -> Result<Arc<[u8]>, String> {
        // A previous flight may have finished between the miss and registration.
        if let Some(bytes) = self.resident() {
            return Ok(bytes);
        }
        let again = again()?;
        let bytes = again.resident().expect("a new translation's code is in memory");
        let expected = self.digest.get().expect("digest recorded before eviction");
        if blake3::hash(&bytes).as_bytes() != expected {
            return Err(format!(
                "translated again it differs from the first translation ({} bytes then, {} bytes now)",
                self.len, again.len
            ));
        }
        let mut kept = self.bytes.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert!(kept.is_none(), "only one reload flight runs per Code");
        *kept = Some(Arc::clone(&bytes));
        drop(kept);
        KEPT[3].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(bytes)
    }
}

/// Translations whose code [`Shader::dxil`] made again after
/// [`evict_dxil`], and those it could not: for the eviction line.
static RELOADS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Opt-in default-off parser: releasing shader DXIL can cause disk reloads on
/// late pipelines, so keep translated DXIL resident unless opted in.
fn parse_release_shader_code(asked: Option<bool>) -> bool {
    asked.unwrap_or(false)
}

/// Whether translated host shader code (DXIL) is released from memory after
/// startup warmup and on commit-guard pauses (`XIAOHU_RELEASE_SHADER_CODE=1`,
/// default off).
pub(crate) fn release_shader_code() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_release_shader_code(xiaohu_core::switch::asked_either(
            "XIAOHU_RELEASE_SHADER_CODE",
            "VICTORY_RELEASE_SHADER_CODE",
        ));
        if on {
            tracing::info!("shaders: host code of translations released after warmup/under commit pressure (XIAOHU_RELEASE_SHADER_CODE=1)");
        }
        on
    })
}

/// Lets go of the host code (DXIL) of every translation in the shader table
/// when [`release_shader_code`] is enabled. Replaced shaders stay resident.
pub(crate) fn evict_dxil() -> (usize, usize) {
    if !release_shader_code() {
        return (0, 0);
    }
    let shaders: Vec<Arc<Shader>> = SHADERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map_or_else(Vec::new, |shaders| shaders.values().cloned().collect());
    let (slots, bytes) = evict_from(&shaders);
    if slots > 0 {
        use std::sync::atomic::Ordering::Relaxed;
        tracing::info!(
            translations = slots,
            freed_mib = format_args!("{:.1}", bytes as f64 / f64::from(1u32 << 20)),
            translated_again_since_start = RELOADS[0].load(Relaxed),
            failed_since_start = RELOADS[1].load(Relaxed),
            "shaders: host code of translations let go from memory; a pipeline that needs one translates it again \
             from the shader cache"
        );
    }
    (slots, bytes)
}

/// [`evict_dxil`] for `shaders`: every translation, quad mask variant,
/// unreplaced fallback, and lean fallback they keep, replacements aside.
fn evict_from(shaders: &[Arc<Shader>]) -> (usize, usize) {
    let (mut slots, mut bytes) = (0, 0);
    for shader in shaders {
        for cell in [
            &shader.translated,
            &shader.quad,
            &shader.unreplaced,
            &shader.unreplaced_quad,
            &shader.lean[0],
            &shader.lean[1],
        ] {
            let Some(Some(t)) = cell.get() else { continue };
            if t.replaced {
                continue;
            }
            if let Some(code) = t.code.evict() {
                slots += 1;
                bytes += code.len();
                drop(code);
            }
        }
    }
    let _ = KEPT[3].fetch_update(std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed, |kept| {
        Some(kept.saturating_sub(bytes as u64))
    });
    (slots, bytes)
}

impl Translated {
    pub(crate) fn plan(&self, shader: &Shader) -> Arc<host::Plan> {
        self.plan
            .get_or_init(|| {
                // (A replacement's tables are its own.)
                let ended = (!self.replaced && crate::perf_flags::ended_views())
                    .then(|| host::ended_views(shader.hash_u64))
                    .flatten();
                Arc::new(host::Plan::with_ended(self, shader.native_meta(), ended))
            })
            .clone()
    }
}

fn shader_save_dir() -> Option<&'static std::path::Path> {
    static DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("XIAOHU_SHADER_SAVE").map(std::path::PathBuf::from))
        .as_deref()
}

impl Shader {
    pub(crate) fn container_len(&self) -> usize {
        self.container.len()
    }

    pub(crate) fn container(&self) -> &[u8] {
        &self.container
    }

    /// Where the program names the first views it picks by index, if that is
    /// known. Reads the name anew: the caller keeps the answer.
    pub(crate) fn own_views(&self) -> Option<(crate::cullfirst::IndexUser, crate::cullfirst::OwnViews)> {
        let name = crate::cullfirst::program_name(&self.container)?;
        Some((crate::cullfirst::index_user(name), crate::cullfirst::own_views(name)?))
    }

    /// What the program is to a heap it picks buffer views from by index,
    /// found at its first such bind and said in the log for the first ones
    /// that pose bodies or cull: a kind that never appears there picks none.
    pub(crate) fn index_user(&self) -> crate::cullfirst::IndexUser {
        use crate::cullfirst::IndexUser;
        *self.index_user.get_or_init(|| {
            let name = crate::cullfirst::program_name(&self.container);
            let user = name.map_or(IndexUser::Other, crate::cullfirst::index_user);
            static SAID: [std::sync::atomic::AtomicU32; 2] = [const { std::sync::atomic::AtomicU32::new(0) }; 2];
            let said = match user {
                IndexUser::Other => return user,
                IndexUser::Body => &SAID[0],
                IndexUser::Cull => &SAID[1],
            };
            let programs = said.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if programs <= 16 || programs.is_power_of_two() {
                tracing::info!(
                    ?user,
                    programs,
                    stage = self.stage,
                    hash = self.hash,
                    name = name.unwrap_or("?"),
                    "view heap: a program that poses bodies or culls picks buffer views by index"
                );
            }
            user
        })
    }

    /// The title's container, as the title gave it.
    pub(crate) fn container_bytes(&self) -> Vec<u8> {
        self.container.to_vec()
    }

    /// Lazily decodes the console container's native program metadata in a
    /// single `gfx10::decode` pass (instead of 3 separate passes on every
    /// shader cache hit).
    pub(crate) fn native_meta(&self) -> &NativeMeta {
        self.native_meta.get_or_init(|| native_meta_of(&self.container))
    }

    /// Replacements need the console layout for the main translation. Both
    /// visibility programs need it even on fallback and reload. The row can
    /// turn on after a pipeline was prepared, so never key this on its state.
    fn console_layout(&self, quad: bool, own: bool) -> bool {
        !quad
            && xiaohu_shader::emit::moves_user_data()
            && ((self.stage == "compute" && visibility_program_hashes().any(|hash| hash == self.hash_u64))
                || (own && crate::shader_replace::has(&self.hash, self.stage)))
    }

    /// The layout of this shader's translation (`quad`: its quad mask variant, `own`: the one
    /// [`Shader::translated`] makes). The same for each time it is made, or a pipeline is refused.
    fn user_layout(&self, quad: bool, own: bool) -> UserLayout {
        if self.console_layout(quad, own) {
            UserLayout::Console
        } else if !quad
            && heavy_list_words()
            && HEAVY.binary_search_by(|h| h.0.cmp(&self.hash_u64)).is_ok_and(|i| HEAVY[i].1 == self.stage)
            && !crate::shader_replace::has(&self.hash, self.stage)
        {
            UserLayout::ListWords
        } else {
            UserLayout::Process
        }
    }

    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    /// The program with the root constants of each group in a row of a buffer
    /// (`crate::fuse_groups`), translated under the process's own layout and kept by no cache.
    pub(crate) fn fused_groups(&self) -> Result<xiaohu_shader::emit::HostShader, String> {
        if self.user_layout(false, true) != UserLayout::Process {
            return Err("its root constants have a layout of their own".to_owned());
        }
        crate::descriptor::host::probe_view_limit();
        catch_translation(self.stage, &self.hash, false, || {
            xiaohu_shader::emit::with_fused_groups(|| xiaohu_shader::emit::translate(&self.container))
                .map_err(|e| e.to_string())
        })
    }

    pub(crate) fn translated(&self) -> Option<&Translated> {
        timed(
            &self.translated,
            || {
                let zone = xiaohu_tracy::zone!("shader translation", "{} {}", self.stage, self.hash);
                let unlifted = crate::shader_replace::has_active_replacement(&self.hash, self.stage);
                // A program with a replacement is translated with its user data where the
                // console layout puts them: the replacement's code reads them there and keeps
                // only the translation's interface (`shader_replace::apply`). Without a switch
                // that moves them, that is the program's own translation (as before them).
                let layout = self.user_layout(false, true);
                let mut done = catch_translation(self.stage, &self.hash, false, || {
                    let run = || translate(&self.container, false, layout);
                    if unlifted {
                        xiaohu_shader::emit::with_direct_bindings(
                            xiaohu_shader::emit::DirectBindings::Off,
                            || xiaohu_shader::emit::with_hw_rt_lift(false, run),
                        )
                    } else {
                        run()
                    }
                });
                drop(zone);
                // A program that does not translate, with a replacement whose interface is made
                // from the console layout (`shader_replace::without_translation`).
                let mut without = false;
                if let Err(e) = &done
                    && let Some(t) = untranslated(&self.container, &self.hash, self.stage)
                {
                    tracing::debug!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: does not translate, its replacement is used without a translation"
                    );
                    done = Ok(t);
                    without = true;
                }
                // `XIAOHU_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = shader_save_dir() {
                    let _ = std::fs::create_dir_all(dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container[..]);
                    if let Ok(t) = &done
                        && let Some(code) = t.code.resident()
                    {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &code[..]);
                    }
                }
                // Our own code for the program in place of the translation's, its bindings the
                // translation's (`shader_replace`); after the save, which keeps the translator's
                // output.
                match &mut done {
                    Ok(t) => {
                        let applied = crate::shader_replace::apply(&self.hash, self.stage, &mut t.host, layout == UserLayout::Console || without);
                        t.replaced = applied.is_some();
                        if t.replaced {
                            t.code = Code::take(&mut t.host);
                        } else if unlifted {
                            // Its replacement was refused: this translation was made for one
                            // (`unlifted` above). Made again, without that, it can be other
                            // code, and the pipeline would be refused for good.
                            t.code.pin();
                        }
                        if without && applied.is_none() {
                            done = Err("it does not translate, and its replacement was refused".to_owned());
                        }
                    }
                    Err(_) => crate::shader_replace::untranslated(&self.hash, self.stage),
                }
                if let Ok(t) = &done {
                    crate::halves::translated(&self.hash, self.stage, &t.host);
                    #[cfg(feature = "diagnostics")]
                    if let [made, left] = t.host.lds_meetings
                        && made + left > 0
                    {
                        use std::sync::atomic::Ordering::Relaxed;
                        LDS_MEETINGS[0].fetch_add(1, Relaxed);
                        LDS_MEETINGS[1].fetch_add(u64::from(made), Relaxed);
                        LDS_MEETINGS[2].fetch_add(u64::from(left), Relaxed);
                        tracing::debug!(
                            hash = %self.hash,
                            made,
                            left,
                            "console waves in two host waves: LDS meetings made, and left out where no LDS write lies \
                             since they met"
                        );
                    }
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.code.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                match &done {
                    Ok(t) => tracing::trace!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader: translated"
                    ),
                    // One of the title's known ones (#81): counted, and said in one line for all.
                    Err(e) if known::harmless(self.stage, &self.hash, e) => {
                        tracing::debug!(
                            stage = self.stage,
                            hash = %self.hash,
                            error = %e,
                            "shader: does not translate, its pipelines' draws are dropped (known, harmless, see #81)"
                        );
                        known::met();
                    }
                    Err(e) => tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        error = %e,
                        "shader: does not translate, its pipelines' draws are dropped"
                    ),
                }
                if let Some(e) = xiaohu_shader::emit::live_quads_fell_back() {
                    tracing::debug!(
                        hash = %self.hash,
                        error = %e,
                        "killed lanes: leave at the kill in this program, which does not translate with them going on \
                         with their quad"
                    );
                }
                #[cfg(feature = "diagnostics")]
                if done.is_ok() && self.stage == "pixel" {
                    let kills = xiaohu_shader::emit::live_quad_kills(&self.container);
                    if kills > 0 {
                        use std::sync::atomic::Ordering::Relaxed;
                        LIVE_QUADS[0].fetch_add(1, Relaxed);
                        LIVE_QUADS[1].fetch_add(kills as u64, Relaxed);
                        tracing::trace!(hash = %self.hash, kills, "killed lanes go on with their quad");
                    }
                }
                #[cfg(feature = "diagnostics")]
                if done.is_ok() {
                    use std::sync::atomic::Ordering::Relaxed;
                    for (k, n) in xiaohu_shader::emit::lane_reads(&self.container).into_iter().enumerate() {
                        if n > 0 {
                            LANE_READS[2 * k].fetch_add(1, Relaxed);
                            LANE_READS[2 * k + 1].fetch_add(n as u64, Relaxed);
                        }
                    }
                }
                done.ok()
            },
        )
    }

    /// Whether this shader is a tessellation-domain mesh stage whose indirect
    /// 1D console `DispatchMesh` arguments can have `y = z = 0` (`MST_DS_*`).
    pub(crate) fn is_tess_domain_mesh(&self) -> bool {
        *self
            .tess_domain_mesh
            .get_or_init(|| is_tess_domain_mesh_bytes(self.stage, &self.container))
    }

    /// The original translation without applying a shader replacement. Made once
    /// per shader (and variant), shared by every pipeline that needs the fallback.
    pub(crate) fn translate_unreplaced(&self, quad: bool) -> Option<&Translated> {
        let cell = if quad { &self.unreplaced_quad } else { &self.unreplaced };
        timed(cell, || {
            let zone = xiaohu_tracy::zone!("shader translation (PSO fallback)", "{} {}", self.stage, self.hash);
            let done = catch_translation(self.stage, &self.hash, quad, || {
                translate(&self.container, quad, self.user_layout(quad, false))
            });
            drop(zone);
            match done {
                Ok(t) => {
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.code.len() as u64, std::sync::atomic::Ordering::Relaxed);
                    Some(t)
                }
                Err(error) => {
                    tracing::warn!(stage = self.stage, hash = %self.hash, %error, "shader fallback translation: does not translate");
                    None
                }
            }
        })
    }

    /// The unpromoted ("lean") translation for `quad` (`false` = normal,
    /// `true` = quad-masked), cached separately per quad bit in `self.lean[quad]`
    /// so masked and unmasked fallbacks never collide. Used when a multi-stage
    /// pipeline would exceed D3D12's 64-DWORD root-signature budget.
    pub(crate) fn lean_translated(&self, quad: bool) -> Option<&Translated> {
        let cell = &self.lean[usize::from(quad)];
        if self.container.is_empty() && cell.get().is_none() {
            return if quad { self.quad_translated() } else { self.translated() };
        }
        timed(cell, || {
            let zone = xiaohu_tracy::zone!(
                "shader translation (lean root-budget fallback)",
                "{} {}",
                self.stage,
                self.hash
            );
            let done = catch_translation(self.stage, &self.hash, quad, || {
                xiaohu_shader::emit::with_direct_bindings(
                    xiaohu_shader::emit::DirectBindings::Off,
                    || translate(&self.container, quad, self.user_layout(quad, false)),
                )
            });
            drop(zone);
            match done {
                Ok(t) => {
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.code.len() as u64, std::sync::atomic::Ordering::Relaxed);
                    Some(t)
                }
                Err(error) => {
                    tracing::warn!(
                        stage = self.stage,
                        hash = %self.hash,
                        quad,
                        %error,
                        "shader lean fallback translation: does not translate"
                    );
                    None
                }
            }
        })
    }

    /// The host code (DXIL) of `t`, one of this shader's translations (`quad`:
    /// quad mask variant; `lean`: unpromoted direct-bindings-off variant).
    /// Made again from the shader cache if [`evict_dxil`] let it go.
    pub(crate) fn dxil(&self, t: &Translated, quad: bool, lean: bool) -> Result<Arc<[u8]>, String> {
        use std::sync::atomic::Ordering::Relaxed;
        let mut again = false;
        let done = t.code.get_or_reload(|| {
            again = true;
            let own = self.translated.get().and_then(Option::as_ref).is_some_and(|own| std::ptr::eq(own, t));
            let layout = self.user_layout(quad, own);
            self.translate_again(quad, lean, layout)
        });
        match &done {
            Ok(_) if again => {
                RELOADS[0].fetch_add(1, Relaxed);
            }
            Err(error) if again => {
                let failed = RELOADS[1].fetch_add(1, Relaxed) + 1;
                tracing::warn!(
                    stage = self.stage,
                    hash = %self.hash,
                    quad,
                    lean,
                    failed_since_start = failed,
                    %error,
                    "shaders: the host code let go from memory could not be made again, the pipeline is refused"
                );
            }
            _ => {}
        }
        done
    }

    /// The code of this shader's translation (`quad`: its quad mask variant)
    /// made again for [`Shader::dxil`]; the shader cache has it.
    fn translate_again(&self, quad: bool, lean: bool, layout: UserLayout) -> Result<Code, String> {
        if self.container.is_empty() {
            return Err("a made stage has no console program to translate again".to_owned());
        }
        let zone = xiaohu_tracy::zone!("shader translation (code let go)", "{} {}", self.stage, self.hash);
        let done = catch_translation(self.stage, &self.hash, quad, || {
            let run = || translate(&self.container, quad, layout);
            if lean {
                xiaohu_shader::emit::with_direct_bindings(
                    xiaohu_shader::emit::DirectBindings::Off,
                    run,
                )
            } else {
                run()
            }
        });
        drop(zone);
        let _ = xiaohu_shader::emit::live_quads_fell_back();
        done.map(|t| t.code)
    }

    #[cfg(test)]
    pub(crate) fn for_test_with_lean(
        stage: &'static str,
        hash: &str,
        translated: Translated,
        quad: Option<Translated>,
        lean_normal: Option<Translated>,
        lean_quad: Option<Translated>,
    ) -> Arc<Self> {
        let cell = OnceLock::new();
        let _ = cell.set(Some(translated));
        let quad_cell = OnceLock::new();
        if let Some(q) = quad {
            let _ = quad_cell.set(Some(q));
        }
        let lean = [OnceLock::new(), OnceLock::new()];
        if let Some(l0) = lean_normal {
            let _ = lean[0].set(Some(l0));
        }
        if let Some(l1) = lean_quad {
            let _ = lean[1].set(Some(l1));
        }
        let native_meta = OnceLock::new();
        let _ = native_meta.set(NativeMeta {
            used: Vec::new(),
            stores: false,
            stores_by_address: false,
            stores_images: false,
            picks_views: false,
            threads: None,
        });
        Arc::new(Shader {
            stage,
            hash: hash.to_owned(),
            hash_u64: u64::from_str_radix(hash, 16).unwrap_or(0),
            cull: false,
            hit_shading: false,
            index_user: OnceLock::new(),
            container: catalog::ContainerBytes::Own(Vec::new()),
            builder: OnceLock::new(),
            translated: cell,
            quad: quad_cell,
            native_meta,
            quad_mask_ps: OnceLock::new(),
            tess_domain_mesh: OnceLock::new(),
            unreplaced: OnceLock::new(),
            unreplaced_quad: OnceLock::new(),
            lean,
            quad_mask_ps_fallback: OnceLock::new(),
        })
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        stage: &'static str,
        hash: &str,
        translated: Translated,
        unreplaced: Option<Translated>,
    ) -> Arc<Self> {
        let cell = OnceLock::new();
        let _ = cell.set(Some(translated));
        let fallback = OnceLock::new();
        if let Some(unreplaced) = unreplaced {
            let _ = fallback.set(Some(unreplaced));
        }
        let native_meta = OnceLock::new();
        let _ = native_meta.set(NativeMeta {
            used: Vec::new(),
            stores: false,
            stores_by_address: false,
            stores_images: false,
            picks_views: false,
            threads: None,
        });
        Arc::new(Shader {
            stage,
            hash: hash.to_owned(),
            hash_u64: u64::from_str_radix(hash, 16).unwrap_or(0),
            cull: false,
            hit_shading: false,
            index_user: OnceLock::new(),
            container: catalog::ContainerBytes::Own(Vec::new()),
            builder: OnceLock::new(),
            translated: cell,
            quad: OnceLock::new(),
            native_meta,
            quad_mask_ps: OnceLock::new(),
            tess_domain_mesh: OnceLock::new(),
            unreplaced: fallback,
            unreplaced_quad: OnceLock::new(),
            lean: [OnceLock::new(), OnceLock::new()],
            quad_mask_ps_fallback: OnceLock::new(),
        })
    }

    /// A pixel program's quad mask variant, made on first use: its translation
    /// that begins by killing the pixels the draw's quad sample mask leaves out
    /// and is depth-tested after it runs
    /// (`xiaohu_shader::emit::translate_quad_masked`). None for other stages, for
    /// a program that does not translate, and for one whose code is a
    /// replacement's (a replacement has no variant): its draws with a quad
    /// sample mask are drawn whole. Each is said once.
    pub(crate) fn quad_translated(&self) -> Option<&Translated> {
        timed(
            &self.quad,
            || {
                if self.stage != "pixel" || self.translated()?.replaced {
                    if self.stage == "pixel" {
                        tracing::info!(
                            hash = %self.hash,
                            "quad mask variant: none for a replaced pixel program, its draws with a quad sample \
                             mask are drawn whole"
                        );
                    }
                    return None;
                }
                let zone = xiaohu_tracy::zone!("shader translation (quad mask variant)", "{}", self.hash);
                let done = catch_translation(self.stage, &self.hash, true, || {
                    translate(&self.container, true, UserLayout::Process)
                });
                drop(zone);
                match done {
                    Ok(t) => {
                        if cfg!(feature = "diagnostics") || tracing::enabled!(tracing::Level::TRACE) {
                            let first = depth_first(&self.container);
                            let meta = self.native_meta();
                            let stores = meta.stores || meta.stores_images;
                            tracing::trace!(
                                hash = %self.hash,
                                depth_tested_first_on_the_console = first,
                                stores,
                                "quad mask variant: translated"
                            );
                            #[cfg(feature = "diagnostics")]
                            crate::draw::quad_variant_translated(first, stores);
                        }
                        KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        KEPT[3].fetch_add(t.code.len() as u64, std::sync::atomic::Ordering::Relaxed);
                        Some(t)
                    }
                    Err(e) => {
                        tracing::warn!(
                            hash = %self.hash,
                            error = %e,
                            "quad mask variant: does not translate, draws with a quad sample mask are drawn whole"
                        );
                        None
                    }
                }
            },
        )
    }
}

/// The time taken to have a shader's translation (or its quad mask
/// variant's), in ns since the start: by the thread that made it (with the
/// cache's read and the console program's parse; a variant's includes its
/// program's translation where that was made for it), and by threads that
/// waited for another's to be made. Read by the "host pipelines: all made" line.
pub(crate) static TRANSLATION_NS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// `cell`'s translation, made by `init` on first use, its time counted in
/// [`TRANSLATION_NS`] unless it was there already.
fn timed<T>(cell: &OnceLock<Option<T>>, init: impl FnOnce() -> Option<T>) -> Option<&T> {
    if let Some(t) = cell.get() {
        return t.as_ref();
    }
    let _hitch_translate = hitch_detail::enter_translate();
    let began = std::time::Instant::now();
    let mut made_here = false;
    let t = cell.get_or_init(|| {
        made_here = true;
        init()
    });
    let ns = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
    TRANSLATION_NS[usize::from(!made_here)].fetch_add(ns, std::sync::atomic::Ordering::Relaxed);
    t.as_ref()
}

/// Whether the console depth-tests the pixel program of `container` before it
/// runs (its depth control's test-before-the-program bit, 12, with no depth,
/// stencil or coverage export, bits 0 to 2 and 8). For the diagnostics'
/// counts: the translation declares such a program early depth and stencil
/// to the host unless its outputs' kinds forbid it (`xiaohu_shader`
/// `lower::early_depth`), and its quad mask variant does not.
fn depth_first(container: &[u8]) -> bool {
    use xiaohu_shader::{Container, FourCC, HwStage, native::StageIo};
    let Some(programs) = Container::parse(container)
        .ok()
        .and_then(|c| xiaohu_shader::native_programs(c.part(FourCC::DXIL)?.data).ok())
    else {
        return false;
    };
    programs.iter().any(|p| {
        matches!((p.stage, &p.io), (HwStage::Ps, StageIo::Ps { db_shader_control, .. })
            if db_shader_control & 1 << 12 != 0 && db_shader_control & (0b111 | 1 << 8) == 0)
    })
}

/// Pure check for whether `(stage, container)` is a tessellation-domain mesh
/// shader (`MST_DS_*` entry point inside its container metadata).
pub(crate) fn is_tess_domain_mesh_bytes(stage: &str, container: &[u8]) -> bool {
    stage == "mesh" && container.windows(7).any(|w| w == b"MST_DS_")
}

fn quad_mask_source(first: &Shader, fallback: bool) -> Option<&Translated> {
    if fallback {
        first.translate_unreplaced(false)
    } else {
        first.translated()
    }
}

/// The pixel stage of the quad mask variant of a pipeline that has none, for
/// its first stage `first` (`xiaohu_shader::emit::quad_mask_ps`): it reads
/// nothing of the title's and stores nothing. Cached once per `first` shader.
/// On a replacement fallback, `fallback` makes its input signature from the
/// same original translation that the first stage will use (cached apart).
pub(crate) fn quad_mask_stage(first: &Shader, fallback: bool) -> Option<Arc<Shader>> {
    let cell = if fallback { &first.quad_mask_ps_fallback } else { &first.quad_mask_ps };
    cell.get_or_init(|| {
        let source = quad_mask_source(first, fallback)?;
        let first_code = match first.dxil(source, false, false) {
            Ok(code) => code,
            Err(e) => {
                tracing::warn!(first = %first.hash, error = %e, "quad mask variant: no pixel stage made");
                return None;
            }
        };
        let mut host = match xiaohu_shader::emit::quad_mask_ps(&first_code) {
            Ok(host) => host,
            Err(e) => {
                tracing::warn!(first = %first.hash, error = %e, "quad mask variant: no pixel stage made");
                return None;
            }
        };
        if xiaohu_shader::emit::quad_mask_zero() {
            let count = xiaohu_shader::emit::quad_mask_zero_count();
            if count > 0 {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::info!(
                        count,
                        "XIAOHU_QUAD_MASK_ZERO=1: built generated quad-mask pixel shader with dynamic USER_ZERO row"
                    );
                });
            }
        }
        let translated = OnceLock::new();
        let _ = translated.set(Some(Translated {
            code: Code::take(&mut host),
            host,
            replaced: false,
            plan: OnceLock::new(),
        }));
        let native_meta = OnceLock::new();
        let _ = native_meta.set(NativeMeta {
            used: Vec::new(),
            stores: false,
            stores_by_address: false,
            stores_images: false,
            picks_views: false,
            threads: None,
        });
        Some(Arc::new(Shader {
            stage: "pixel",
            // (not a program's hash: nothing is found by it)
            hash: format!("{}-quad-mask{}", first.hash, if fallback { "-fallback" } else { "" }),
            hash_u64: first.hash_u64,
            cull: false,
            hit_shading: false,
            index_user: OnceLock::new(),
            container: catalog::ContainerBytes::Own(Vec::new()),
            builder: OnceLock::new(),
            translated,
            quad: OnceLock::new(),
            native_meta,
            quad_mask_ps: OnceLock::new(),
            tess_domain_mesh: OnceLock::new(),
            unreplaced: OnceLock::new(),
            unreplaced_quad: OnceLock::new(),
            lean: [OnceLock::new(), OnceLock::new()],
            quad_mask_ps_fallback: OnceLock::new(),
        }))
    })
    .clone()
}

/// For a program that does not translate, what its replacement binds when
/// the folder has one with an interface (`shader_replace::without_translation`),
/// and the console resources its code reads, as [`translate`] gives them.
fn untranslated(container: &[u8], hash: &str, stage: &str) -> Option<Translated> {
    use xiaohu_shader::{Container, FourCC};
    let c = Container::parse(container).ok()?;
    let programs = xiaohu_shader::native_programs(c.part(FourCC::DXIL)?.data).ok()?;
    use xiaohu_shader::HwStage;
    let native = programs.iter().find(|p| matches!(p.stage, HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs))?;
    let mut host = crate::shader_replace::without_translation(hash, stage, native)?;
    Some(Translated {
        code: Code::take(&mut host),
        host,
        replaced: false,
        plan: OnceLock::new(),
    })
}

fn catch_translation<T>(
    stage: &str,
    hash: &str,
    quad_masked: bool,
    translate: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(translate)) {
        Ok(result) => result,
        Err(_) => {
            tracing::error!(stage, hash, quad_masked, "shader: translation panicked");
            Err("shader translation panicked".to_owned())
        }
    }
}

/// The translation of `container`, or with `quad_masked` its quad mask variant
/// (`xiaohu_shader::emit::translate_quad_masked`).
///
/// Note: console native metadata (`used`, `stores*`, `threads`) is decoded
/// lazily by [`Shader::native_meta`] on first live pipeline construction, so
/// warm shader cache hits, offline `preload`, and warm-skipped PSOs perform
/// zero zlib decompressions and zero GFX10 disassemblies.
fn translate(container: &[u8], quad_masked: bool, layout: UserLayout) -> Result<Translated, String> {
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let mut host = if quad_masked {
        crate::shader_cache::host_shader_quad_masked(container)?
    } else {
        match layout {
            UserLayout::Console => crate::shader_cache::host_shader_console_layout(container)?,
            UserLayout::ListWords => crate::shader_cache::host_shader_list_words(container)?,
            UserLayout::Process => crate::shader_cache::host_shader(container)?,
        }
    };
    Ok(Translated {
        code: Code::take(&mut host),
        host,
        replaced: false,
        plan: OnceLock::new(),
    })
}

/// Decodes console native metadata (`used`, `stores*`, `threads`) from
/// `container` in a single `gfx10::decode` pass per program.
fn native_meta_of(container: &[u8]) -> NativeMeta {
    use xiaohu_shader::{Container, FourCC, HwStage};
    let programs = Container::parse(container)
        .ok()
        .and_then(|c| {
            match c.part(FourCC::DXIL) {
                Some(part) => xiaohu_shader::native_programs(part.data).ok(),
                None => Some(Vec::new()),
            }
        })
        .unwrap_or_default();
    if programs.is_empty() {
        return NativeMeta {
            used: Vec::new(),
            stores: true,
            stores_by_address: true,
            stores_images: true,
            picks_views: true,
            threads: None,
        };
    }
    let mut stores = false;
    let mut stores_by_address = false;
    let mut stores_images = false;
    for p in &programs {
        let (s, sba, si) = analyze_stores(p);
        stores |= s;
        stores_by_address |= sba;
        stores_images |= si;
        if stores && stores_by_address && stores_images {
            break;
        }
    }
    let picks_views = programs.iter().any(|p| p.layout.iter().any(|r| r.root == xiaohu_shader::RootType::ResourceHeap));
    let threads = programs.iter().find_map(|p| match p.io {
        xiaohu_shader::native::StageIo::Cs(cs) => Some(cs.threads),
        _ => None,
    });
    let used = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
            )
        })
        .map(|p| p.used)
        .unwrap_or_default();
    NativeMeta {
        used,
        stores,
        stores_by_address,
        stores_images,
        picks_views,
        threads,
    }
}

/// The console's ray-tracing structure builder (`XboxBvhBuilder.dll`; its programs are the
/// ones with a spilled user-data table) never runs: its calls are answered by host structures
/// (`crate::bvh`), so its stages are dispatched only when those calls are not hooked. Its
/// pipelines are created by the DLL as any other; none gets a host pipeline, and a dispatch of
/// one is dropped (`draw.rs`).
/// Whether `shaders` are a pipeline of the structure builder.
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    use xiaohu_shader::{Container, FourCC};
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    *shader.builder.get_or_init(|| {
        let Ok(c) = Container::parse(&shader.container) else {
            return false;
        };
        c.part(FourCC::DXIL)
            .and_then(|part| xiaohu_shader::native_programs(part.data).ok())
            .is_some_and(|programs| programs.iter().any(xiaohu_shader::spill::is_spilled))
    })
}

/// Whether the title's pipeline `this` is one of the structure builder's.
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

/// Single-pass GFX10 instruction scan computing `(stores, stores_by_address,
/// stores_images)` identically to the previous three separate `decode()` passes.
fn analyze_stores(program: &xiaohu_shader::NativeProgram) -> (bool, bool, bool) {
    use xiaohu_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return (true, true, true);
    };
    let mut stores = false;
    let mut stores_by_address = false;
    let mut stores_images = false;
    for i in &code {
        match i.encoding {
            Encoding::Mubuf | Encoding::Mtbuf => {
                if !stores
                    && i.name().is_none_or(|n| {
                        (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
                    })
                {
                    stores = true;
                }
            }
            Encoding::Smem | Encoding::Flat | Encoding::Global => {
                if (!stores || !stores_by_address)
                    && i.name().is_none_or(|n| {
                        (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
                    })
                {
                    stores = true;
                    stores_by_address = true;
                }
            }
            Encoding::Sop1 => {
                if (!stores || !stores_by_address)
                    && i.name()
                        .is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64"))
                {
                    stores = true;
                    stores_by_address = true;
                }
            }
            Encoding::Mimg => {
                if !stores_images
                    && i.name()
                        .is_none_or(|n| n.contains("store") || n.contains("atomic"))
                {
                    stores_images = true;
                }
            }
            _ => {}
        }
        if stores && stores_by_address && stores_images {
            break;
        }
    }
    (stores, stores_by_address, stores_images)
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    host: Arc<make::Pending>,
    /// Its quad mask variant's ([`quad_pipeline`]): the one queued at the
    /// start if the list had it (`make::listed`), else queued when a draw
    /// first asks for it.
    quad: OnceLock<Arc<make::Pending>>,
    /// One of the ray-tracing structure builder's ([`of_builder`]): never made nor run.
    builder: bool,
    /// Precomputed `skipped_shader(&shaders).is_some()` (static for the process).
    skipped: bool,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    if p.bound.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if crate::perf_flags::pipeline_ahead() && !p.skipped && !p.builder {
        make::prefetch(&p.host);
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::trace!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "pipeline: first bind");
    }
}

/// The title's names of `this`'s shaders (stage, hash, and entry name).
pub(crate) fn named(this: This) -> String {
    if this.is_null() {
        return "null".to_owned();
    }
    pipeline(this).host.named()
}

/// Verbose per-pipeline drop and mid-frame heap-buffer skip logging (`XIAOHU_LOG_DROPS=1`).
pub(crate) fn log_drops() -> bool {
    make::log_drops()
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
pub(crate) fn host_pipeline<'a>(this: This) -> Option<host::HostPipelineRef<'a>> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// Non-blocking peek of a title pipeline's host pipeline: returns `Some` only
/// if it is already made, without queuing, waiting, or advancing drop tracking.
/// Used by read-only draw probes so a single draw call never invokes
/// [`make::ready`] twice before `prepare`.
pub(crate) fn peek_host_pipeline<'a>(this: This) -> Option<host::HostPipelineRef<'a>> {
    if this.is_null() {
        return None;
    }
    make::peek(&pipeline(this).host)
}

/// The quad mask variant of a title pipeline's host pipeline: its pixel
/// program's variant in place of the program (`Shader::quad_translated`), or a
/// pixel stage that kills by the mask where it has none, and the sample mask
/// all enabled (the quad mask takes the pipeline's place). Queued on first use;
/// `None` while it is being made, or if it cannot be made.
pub(crate) fn quad_pipeline<'a>(this: This) -> Option<host::HostPipelineRef<'a>> {
    if this.is_null() {
        return None;
    }
    let p = pipeline(this);
    make::ready(p.quad.get_or_init(|| make::shared(make::Pending::quad_of(&p.host))))
}

/// Non-blocking urgent prefetch of `this`'s quad mask variant when
/// `XIAOHU_PIPELINE_AHEAD` is enabled and a non-whole quad mask is set.
pub(crate) fn prefetch_quad(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    if p.skipped || p.builder {
        return;
    }
    make::prefetch_quad(&p.host, &p.quad);
}

/// Host pipelines queued and not made yet.
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// Host pipelines, for the performance panel: made (compiled by the
/// driver) and loaded from the library since the start; being made now (our
/// translation and the driver's compile), and queued and not made yet.
pub(crate) fn host_counts() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    [blobs::MADE.load(Relaxed), blobs::LOADED.load(Relaxed), make::making_now(), make::waiting()]
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(feature = "diagnostics")]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "XIAOHU_SKIP_PIPELINES: expects 16-digit shader hashes, this one is ignored"
                );
                None
            }
        })
        .collect()
}

/// Whether a pipeline contains any shader in the dependent culling chain.
pub(crate) fn requires_cull_wait(shaders: &[Arc<Shader>]) -> bool {
    shaders.iter().any(|shader| shader.cull)
}

fn ignored_culling_skip_hash<'a>(shader: &'a Shader, hashes: &[String]) -> Option<&'a str> {
    (shader.cull && hashes.contains(&shader.hash)).then_some(shader.hash.as_str())
}

fn skip_hashes() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let value = std::env::var("XIAOHU_SKIP_PIPELINES")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("VICTORY_SKIP_PIPELINES").ok())
            .unwrap_or_default();
        parse_skip_hashes(&value)
    })
}

fn warn_ignored_culling_skip_hash(shader: &Shader) {
    static WARNED_CULL_SKIP: OnceLock<()> = OnceLock::new();
    if let Some(hash) = ignored_culling_skip_hash(shader, skip_hashes()) {
        WARNED_CULL_SKIP.get_or_init(|| {
            tracing::warn!(
                hash,
                "pipelines: XIAOHU_SKIP_PIPELINES entry is ignored for a dependent culling pipeline while XIAOHU_CULL_FIRST is enabled; set XIAOHU_CULL_FIRST=0 to allow diagnostic skipping (said once)"
            );
        });
    }
}

fn skipped_shader_from<'a>(shaders: &'a [Arc<Shader>], hashes: &[String]) -> Option<&'a str> {
    if hashes.is_empty() || requires_cull_wait(shaders) {
        return None;
    }
    shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

/// The program of these that shades what a ray hit, while none can
/// (`left_out`, [`crate::rayless_hits::leaves_out`]).
fn hit_shading_from(shaders: &[Arc<Shader>], left_out: impl FnOnce() -> bool) -> Option<&str> {
    shaders
        .iter()
        .find(|shader| shader.hit_shading)
        .filter(|_| left_out())
        .map(|shader| shader.hash.as_str())
}

fn skipped_shader(shaders: &[Arc<Shader>]) -> Option<&str> {
    skipped_shader_from(shaders, skip_hashes())
        .or_else(|| hit_shading_from(shaders, crate::rayless_hits::leaves_out))
}

#[cfg(test)]
mod cullfirst_tests {
    use super::*;

    fn shader(hash: &str, cull: bool) -> Arc<Shader> {
        Arc::new(Shader {
            stage: "compute",
            hash: hash.to_owned(),
            hash_u64: u64::from_str_radix(hash, 16).unwrap_or(0),
            cull,
            hit_shading: false,
            index_user: OnceLock::new(),
            container: catalog::ContainerBytes::Own(Vec::new()),
            builder: OnceLock::new(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
            native_meta: OnceLock::new(),
            quad_mask_ps: OnceLock::new(),
            tess_domain_mesh: OnceLock::new(),
            unreplaced: OnceLock::new(),
            unreplaced_quad: OnceLock::new(),
            lean: [OnceLock::new(), OnceLock::new()],
            quad_mask_ps_fallback: OnceLock::new(),
        })
    }

    #[test]
    fn culling_chain_pipelines_cannot_be_skipped_by_hash() {
        let shader = shader("0123456789abcdef", true);
        let hashes = vec![shader.hash.clone()];
        assert!(requires_cull_wait(std::slice::from_ref(&shader)));
        assert_eq!(skipped_shader_from(&[shader], &hashes), None);
    }

    #[test]
    fn unrelated_pipelines_keep_the_existing_hash_skip_behavior() {
        let shader = shader("0123456789abcdef", false);
        let hashes = vec![shader.hash.clone()];
        assert!(!requires_cull_wait(std::slice::from_ref(&shader)));
        assert_eq!(
            skipped_shader_from(&[shader], &hashes),
            Some("0123456789abcdef")
        );
    }

    #[test]
    fn what_shades_a_hit_is_skipped_only_while_no_ray_hits() {
        let other = shader("0123456789abcdef", false);
        let mut hit = shader("fedcba9876543210", false);
        Arc::get_mut(&mut hit).expect("not shared yet").hit_shading = true;
        let hit = [hit];
        assert_eq!(hit_shading_from(&hit, || true), Some("fedcba9876543210"));
        assert_eq!(hit_shading_from(&hit, || false), None);
        assert_eq!(hit_shading_from(&[other], || unreachable!("not asked for the others")), None);
    }

    #[test]
    fn culling_guard_identifies_only_matching_hashes_it_ignores() {
        let culling = shader("0123456789abcdef", true);
        let matching = vec![culling.hash.clone()];
        assert_eq!(
            ignored_culling_skip_hash(&culling, &matching),
            Some("0123456789abcdef")
        );

        let unrelated = shader("0123456789abcdef", false);
        assert_eq!(ignored_culling_skip_hash(&unrelated, &matching), None);

        let other_hash = vec!["fedcba9876543210".to_owned()];
        assert_eq!(ignored_culling_skip_hash(&culling, &other_hash), None);
    }
}

/// Single-deref resolution of a title pipeline for hot draw/dispatch/indirect
/// paths (`XIAOHU_PIPELINE_RESOLVE_CACHE`).
pub(crate) enum ResolvedPipeline<'a> {
    Ready(host::HostPipelineRef<'a>),
    Skipped,
    Builder,
    NotReady,
}

#[inline]
pub(crate) fn resolve<'a>(this: This) -> ResolvedPipeline<'a> {
    if this.is_null() {
        return ResolvedPipeline::NotReady;
    }
    let p = pipeline(this);
    if p.skipped {
        return ResolvedPipeline::Skipped;
    }
    if p.builder {
        return ResolvedPipeline::Builder;
    }
    match make::ready(&p.host) {
        Some(hp) => ResolvedPipeline::Ready(hp),
        None => ResolvedPipeline::NotReady,
    }
}

pub(crate) fn is_skipped(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    if crate::perf_flags::pipeline_resolve_cache() {
        pipeline(this).skipped
    } else {
        skipped_shader(&pipeline(this).shaders).is_some()
    }
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(&p.shaders)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| {
                let why = make::missing(&p.host);
                if why.as_deref() == Some("being made") {
                    make::note_dropped(&p.host);
                }
                why
            })
    };
    if let Some(why) = why {
        note_why_of(this, why);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_why(why: String) {
    note_why_of(std::ptr::null_mut(), why);
}

/// [`note_why`] for a draw or dispatch of `this`: its listing line names
/// the pipeline's programs (and whether they are the structure builder's).
#[cfg(feature = "diagnostics")]
pub(crate) fn note_why_of(this: This, why: String) {
    crate::capture::op(0, || {
        let mut line = format!("DROPPED {why}");
        if !this.is_null() {
            let p = pipeline(this);
            for shader in &p.shaders {
                line.push_str(" | ");
                line.push_str(&shader.hash);
                if p.builder {
                    line.push_str(" (the structure builder's)");
                }
            }
        }
        line
    });
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    graphics: Option<Arc<host::GraphicsState>>,
    mut record: created::Record,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline: created");
    let host = make::Pending::new(shaders.clone(), graphics);
    let builder = of_builder(&shaders);
    // The structure builder's are never made; every other is queued for
    // the workers now, and listed for the next start.
    let host = if builder || shaders.is_empty() {
        Arc::new(host)
    } else {
        for s in &shaders {
            record.shader(s);
        }
        created::note(host.key(), &record, &shaders);
        make::created(host)
    };
    let quad = OnceLock::new();
    let skipped = skipped_shader(&shaders).is_some();
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        host,
        quad,
        builder,
        skipped,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
    });
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(shaders, None, created::Record::new(false), iid, out)
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        None,
        created::Record::new(false),
        iid,
        out,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes before the next subobject.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types from 25 on are not sized yet.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

/// Bytes of a subobject the reader uses, excluding its trailing alignment.
/// Blend and sample-description subobjects are padded to 8 bytes for the next
/// subobject, but the final subobject need not include that padding.
fn subobject_data_size(kind: u32, padded_size: usize) -> usize {
    let data_size = match kind {
        8 => std::mem::size_of::<windows::Win32::Graphics::Direct3D12::D3D12_BLEND_DESC>(),
        17 => std::mem::size_of::<windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC>(),
        _ => return padded_size,
    };
    4 + data_size
}

/// The exclusive end of a subobject. A missing alignment tail is allowed
/// only when the subobject's data ends exactly at the end of the stream.
fn subobject_end(at: usize, padded_size: usize, data_size: usize, total: usize) -> Option<usize> {
    let data_end = at.checked_add(data_size)?;
    let padded_end = at.checked_add(padded_size)?;
    if padded_end <= total {
        Some(padded_end)
    } else {
        (data_end == total).then_some(data_end)
    }
}
/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    let mut graphics = host::GraphicsState::default();
    let mut record = created::Record::new(true);
    let mut at = 0;
    while desc
        .size
        .checked_sub(at)
        .is_some_and(|remaining| remaining >= 8)
    {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject: of unknown size, the rest of the description is ignored"
            );
            break;
        };
        let data_size = subobject_data_size(kind, size);
        let Some(end) = subobject_end(at, size, data_size, desc.size) else {
            tracing::warn!(
                kind,
                at,
                size,
                data_size,
                total = desc.size,
                "pipeline subobject: truncated, the description is rejected"
            );
            return E_INVALIDARG;
        };
        if let Some(stage) = stage {
            // SAFETY: `subobject_end` checked that the 24-byte shader
            // subobject fits in `desc.stream`, with its `Bytecode` at +8.
            let code = unsafe { desc.stream.add(at + 8).cast::<Bytecode>().read_unaligned() };
            shaders.extend(copy(stage, &code));
        }
        // SAFETY: the subobject's data bytes, `data_size`, were checked above.
        unsafe {
            if graphics.read(kind, desc.stream.add(at)) {
                record.subobject(kind, desc.stream.add(at), data_size);
            }
        }
        at = end;
    }
    hand_out(shaders, Some(Arc::new(graphics)), record, iid, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

mod archive;
mod blobs;
pub(crate) mod pso_first;
pub(crate) use blobs::{WindowsIdentity, set_windows_identity};
mod catalog;
pub(crate) mod created;
mod drive;
mod first_use;
pub(crate) mod hitch_detail;
pub(crate) mod host;
mod known;
pub(crate) mod lock_closure;
mod make;
mod permits;
pub(crate) use blobs::PIPELINE_SOURCES;
pub(crate) mod samplers;
pub(crate) mod spec;

pub(crate) use make::{
    CardWaitFeed, InPlaySplit, amd_leave_out_summary, card_wait_feed, host_memory_status,
    in_play_since_report, mesh_warm_summary_line, note_first_bind,
    note_first_mesh_draw, pipelines_serialized, wake_workers, warm_siblings_summary_line,
};

/// Has the blobs' writer append to the lists of the title's creations
/// (`blobs::save_soon`); called by the host's sweep.
pub(crate) fn save_lists_soon() {
    blobs::save_soon();
}

/// The pipelines' part of the report when the host device is removed
/// (`blobs::removal_note`).
pub(crate) fn removal_note() -> String {
    blobs::removal_note()
}

/// `dump` prints every thread's stack (`xiaohu_loader::dump_stacks`); the
/// stall observer calls it once a run, at its first report of a stall past
/// boot or else at its second
/// (`crate::stall`).
pub fn stacks_at_stall(dump: fn()) {
    crate::stall::stacks_with(dump);
}

pub use make::{configure_graphics_pipeline_residency, prewarm_pipeline_keys};
pub use make::configure_preload_threads;

/// Returns `(effective_cap, human_reason)` for `XIAOHU_PIPELINE_LRU_CAP`
/// (including the SSD seek-penalty check and `XIAOHU_PIPELINE_LRU_CAP_ANY_DRIVE`
/// override) for the startup `in effect: memory:` line and reports.
pub fn lru_cap_status_with_source(source: &str) -> (usize, String) {
    make::lru_cap_status_with_source(source)
}

/// Keeps compiled host pipelines, and the list of the pipelines the title
/// creates, in `dir` (a folder of the cache) across runs.
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    blobs::use_pipeline_cache(dir);
}

/// Whether a start with the variable `name` changed keeps the warm manifest
/// of the starts before it: true for a variable that reaches no title
/// pipeline's description.
pub fn keeps_warm_manifest(name: &str) -> bool {
    !blobs::affects_warm_manifest(name)
}

/// The title's watchdog heartbeat is at `at` (`xiaohu_loader::watchdog_heartbeat`):
/// while the title's threads wait for pipelines it is fed ([`make`]).
pub fn feed_watchdog_at(at: usize) {
    make::feed_watchdog_at(at);
}

/// The title's thread enters (or leaves) an answer to a window message that
/// lasts as long as the player likes; its watchdog is fed meanwhile.
pub fn window_holds_title(holds: bool) {
    make::window_holds_title(holds);
}

/// Whether the player holds the window or its menu now ([`window_holds_title`]).
pub(crate) fn window_held() -> bool {
    make::window_held()
}

/// Whether the title is kept at its menu while its pipelines are made
/// (`make::holding_input`).
pub fn holding_input() -> bool {
    make::holding_input()
}

/// Whether startup pipeline warmup is still running (`make::warming_up`).
pub fn warming_up() -> bool {
    make::warming_up()
}

/// Pipelines made since the start (`make::finished_so_far`).
pub(crate) fn finished_so_far() -> u64 {
    make::finished_so_far()
}

/// Pipelines queued and not made yet (`make::waiting`).
pub(crate) fn waiting_now() -> u64 {
    make::waiting()
}

/// In-play pipeline creations waited for by title threads and total blocked
/// wait microseconds since the start (`make::waited_so_far`).
pub(crate) fn waited_so_far() -> (u64, u64) {
    make::waited_so_far()
}

/// When the title got its input, the hold above over
/// (`make::input_given_at`); `None` before.
pub fn input_given_at() -> Option<std::time::Instant> {
    make::input_given_at()
}

/// Holds the calling title thread until every queued pipeline is made
/// (`make::wait_until_all_made`).
pub fn wait_until_all_made() {
    make::wait_until_all_made();
}

/// Starts saved-manifest pipeline warmup before the title launches when
/// `XIAOHU_PIPELINE_AHEAD` is enabled and a saved catalog exists on disk.
pub fn start_listed_early() {
    make::start_listed_early();
}

/// The detour that calls [`wait_until_all_made`] is placed
/// (`make::render_phases_hooked`).
pub fn render_phases_hooked() {
    make::render_phases_hooked();
}

/// Called at entry to `frame_render_phases_create` (`make::render_phases_begin`).
pub fn render_phases_begin() {
    make::render_phases_begin();
}

/// Whether any pipeline worker, queue, or in-flight D3D12 PSO creation is busy.
pub(crate) fn is_busy() -> bool {
    if make::busy() {
        return true;
    }
    let mut in_flight = false;
    xiaohu_core::pipeline_in_flight::IN_FLIGHT.for_each_active(|_| in_flight = true);
    in_flight
}

/// Whether the title has entered the world (`make::world_entered`).
pub(crate) fn world_entered(presented_frames: u64) -> bool {
    make::world_entered(presented_frames)
}

/// Whether the player is in the world and the shader preparation before it is
/// over. For parts outside this crate that must keep off while things load.
pub fn world_reached() -> bool {
    make::world_entered(crate::queue::presented()) && !make::warming_up()
}

/// Cumulative count of host pipelines created or loaded from cached blobs.
pub(crate) fn activity_count() -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    blobs::MADE
        .load(Relaxed)
        .saturating_add(blobs::LOADED.load(Relaxed))
}

/// Before the host device is made (`blobs::prepare_host`).
pub(crate) fn prepare_host() {
    blobs::prepare_host();
}

/// The run ends by itself, also on the ways that never reach
/// [`save_pipeline_cache`] (the console window closed, the title's own
/// `exit`): what the driver compiles now did not end it.
pub fn note_orderly_end() {
    make::crash_journal::close();
}

/// At the end of a run: the pipelines' blobs still queued are written
/// (`blobs::end`), and the title's creations the lists on disk lack
/// (`created::save`).
pub fn save_pipeline_cache() {
    note_orderly_end();
    make::stop_entry_binds();
    host::log_oom_refused_summary();
    make::mesh_warm_summary_line(true);
    make::warm_siblings_summary_line(true);
    make::cold_smooth_summary_line("exit");
    make::log_residency_summary("exit");
    permits::summary_line("exit");
    first_use::summary_line("exit");
    make::first_start::summary_line("exit");
    crate::mips::tex_ahead_summary_line(true);
    crate::alloc_bg::tex_obj_ahead_status_line(true);
    crate::texevents::refill_dedup_summary_line(true);
    crate::texevents::defer_blocked_summary_line(true);
    crate::descriptor::stage::epoch_narrow_summary_line();
    make::stop_carry_verify();
    blobs::end();
    blobs::save_created();
}

/// For the test of the defaults (`perf_flag_words_test.rs`).
#[cfg(test)]
pub(crate) fn frees_hung() -> bool {
    make::frees_hung()
}

pub fn intel_preload_enabled() -> bool {
    make::intel_preload_processes().is_some()
}

pub use archive::{ArchiveExportStats, export_archive_recipes, set_game_dir};
/// Whether `XIAOHU_ARCHIVE_PRECOMPILE` (alias `VICTORY_ARCHIVE_PRECOMPILE`) is enabled.
pub fn archive_precompile() -> bool {
    crate::perf_flags::archive_precompile()
}
/// Whether opt-in `XIAOHU_D16_S8_DEPTH_BIAS` (alias `VICTORY_D16_S8_DEPTH_BIAS`) is enabled.
pub fn d16_s8_depth_bias() -> bool {
    host::GraphicsState::d16_s8_depth_bias_enabled()
}
pub use blobs::{CacheProbe, count_blobs_in_cache, probe_cache};
pub use first_use::{FirstUseExportStats, export_first_use_manifest};
pub use make::{
    PreloadOptions, PreloadReport, common_key_count, export_common_pipelines, is_two_tier_enabled,
    preload, run_preload_child,
};

/// The diagnostics report's line of the pipeline blobs (`blobs::report`).
#[cfg(feature = "diagnostics")]
pub(crate) fn blobs_report() {
    blobs::report();
}

/// Pixel programs translated (or taken from the cache) whose killed lanes go on with their
/// quad, and their kills (`xiaohu_shader::emit::live_quad_kills`).
#[cfg(feature = "diagnostics")]
static LIVE_QUADS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Compute programs translated (or taken from the cache), not replaced, whose console waves run
/// as two host waves that meet around their LDS accesses, with their meetings made and left out
/// (`xiaohu_shader::emit::HostShader::lds_meetings`).
#[cfg(feature = "diagnostics")]
static LDS_MEETINGS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The diagnostics report's line of [`LDS_MEETINGS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn lds_meetings_report() {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "compute programs whose console waves are two host waves meeting around their LDS accesses: {} \
         translated since the start, {} meetings made in them and {} left out where no LDS write lies since \
         they met (each named in a line \"console waves in two host waves\")",
        LDS_MEETINGS[0].load(Relaxed),
        LDS_MEETINGS[1].load(Relaxed),
        LDS_MEETINGS[2].load(Relaxed)
    );
}

/// Programs translated (or taken from the cache) that read other lanes as the console's lanes, and
/// those instructions, by kind (`xiaohu_shader::emit::lane_reads`): pixel reads within a quad,
/// compute samples with implicit derivatives, `ds_bpermute_b32` in a compute wave of 64.
#[cfg(feature = "diagnostics")]
static LANE_READS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// The diagnostics report's line of [`LANE_READS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn lane_reads_report() {
    use std::sync::atomic::Ordering::Relaxed;
    let n = |k: usize| LANE_READS[k].load(Relaxed);
    tracing::debug!(
        "cross-lane reads as the console's, translated since the start: pixel programs reading within their \
         quads through quad operations (helper lanes included) {} ({} reads); compute programs sampling by \
         gradients from their quads {} ({} samples); compute programs permuting within each half of a wave of \
         64 {} ({} permutes)",
        n(0),
        n(1),
        n(2),
        n(3),
        n(4),
        n(5)
    );
}

/// The diagnostics report's line of [`LIVE_QUADS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn live_quads_report() {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "pixel programs whose killed lanes go on with their quad (structure::live_quad_sources): {} \
         translated since the start, {} kills in them (each named in a line \"killed lanes go on \
         with their quad\")",
        LIVE_QUADS[0].load(Relaxed),
        LIVE_QUADS[1].load(Relaxed)
    );
}

#[cfg(test)]
mod stream_tests {
    use super::{PIPELINE_IIDS, StreamDesc, create_stream, release, subobject_data_size, subobject_end};

    #[test]
    fn create_stream_reads_unaligned_shader_bytecode_without_ub() {
        // Place a 24-byte vertex shader subobject (kind = 1, empty Bytecode at +8)
        // at unaligned offsets (+1 and +4) inside an aligned backing buffer.
        #[repr(align(8))]
        struct Backing([u8; 32]);

        for offset in [1usize, 4usize] {
            let mut backing = Backing([0u8; 32]);
            let subobject = &mut backing.0[offset..offset + 24];
            subobject[0..4].copy_from_slice(&1u32.to_le_bytes()); // vertex shader

            let desc = StreamDesc { size: 24, stream: subobject.as_ptr() };
            let mut out = std::ptr::null();
            let hr = create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut out);
            assert_eq!(hr, 0, "offset {offset}: expected S_OK");
            assert!(!out.is_null());
            assert_eq!(release(out), 0);
        }
    }

    #[test]
    fn stream_subobject_bounds_allow_only_missing_final_padding() {
        // Blend (336 padded, 332 read) and sample description (16 padded,
        // 12 read) may omit their final 4-byte alignment tail.
        assert_eq!(subobject_data_size(8, 336), 332);
        assert_eq!(subobject_data_size(17, 16), 12);
        assert_eq!(subobject_end(0, 336, 332, 336), Some(336));
        assert_eq!(subobject_end(0, 336, 332, 332), Some(332));
        assert_eq!(subobject_end(0, 16, 12, 12), Some(12));

        // Rasterizer's 48 bytes are its 4-byte type plus 44-byte data, not
        // trailing padding; other subobjects have no optional tail either.
        assert_eq!(subobject_data_size(10, 48), 48);
        assert_eq!(subobject_data_size(9, 8), 8);
        assert_eq!(subobject_end(0, 48, 48, 48), Some(48));
        assert_eq!(subobject_end(0, 8, 8, 8), Some(8));
        assert_eq!(subobject_end(8, 8, 8, 16), Some(16));

        // Partial padding is not enough to start another subobject.
        assert_eq!(subobject_end(0, 336, 332, 333), None);
        assert_eq!(subobject_end(0, 336, 332, 335), None);
        assert_eq!(subobject_end(0, 336, 332, 331), None);
        assert_eq!(subobject_end(0, 16, 12, 13), None);
        assert_eq!(subobject_end(0, 16, 12, 15), None);

        // Checked arithmetic still rejects wrapped offsets and ends.
        assert_eq!(subobject_end(usize::MAX, 8, 4, usize::MAX), None);
        assert_eq!(subobject_end(usize::MAX - 3, 8, 4, usize::MAX), None);
    }

    #[test]
    fn plan_maps_user_zero_to_zero_op() {
        use std::sync::OnceLock;
        use super::{NativeMeta, Translated, host};
        use xiaohu_shader::emit::{HostShader, USER_ZERO, UserData};
        use xiaohu_shader::{HwStage, RootType};

        let mut host = HostShader {
                stage: HwStage::Ps,
                dxil: Vec::new(),
                user_data: vec![
                    UserData { index: 0, slot: 2, root: RootType::Constants, dword: 0 },
                    UserData { index: 1, slot: 0, root: RootType::Other(USER_ZERO), dword: 0 },
                ],
                samplers: Vec::new(),
                static_samplers: Vec::new(),
                root_cbvs: Vec::new(),
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
                root_indexed_views: Vec::new(),
                half_views: Vec::new(),
                half_accesses: 0,
                lds_meetings: [0; 2],
                constant_reads: Vec::new(),
                slot_views: Vec::new(),
                packed_shifts: false,
                promoted_cbvs: Vec::new(),
                promoted_srvs: Vec::new(),
            };
        let translated = Translated {
            code: super::Code::take(&mut host),
            host,
            replaced: false,
            plan: OnceLock::new(),
        };
        let meta = NativeMeta {
            used: Vec::new(),
            stores: false,
            stores_by_address: false,
            stores_images: false,
            picks_views: false,
            threads: None,
        };
        let plan = host::Plan::of(&translated, &meta);
        assert!(matches!(
            plan.user_data_ops.as_slice(),
            [
                host::UserDataOp::Constant { index: 0, slot: 2, dword: 0 },
                host::UserDataOp::Zero { index: 1 },
            ]
        ));
    }
}


#[cfg(test)]
#[test]
fn a_translation_panic_is_cached_as_a_failed_shader_once() {
    let cell = OnceLock::new();
    let attempts = std::sync::atomic::AtomicUsize::new(0);

    let first = timed(&cell, || {
        Some(
            catch_translation("pixel", "panic-test", false, || {
                attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                panic!("simulated shader translation panic");
            })
            .ok()?,
        )
    });
    assert!(first.is_none());

    let second = timed(&cell, || {
        attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(())
    });
    assert!(second.is_none());
    assert_eq!(attempts.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[cfg(test)]
#[test]
fn a_container_found_by_comparing_is_the_one_its_hash_names() {
    let known = Known::new(None);
    let entries = || known.read().unwrap().as_ref().map_or(0, HashMap::len);
    let by_hash = |bytes: &[u8]| shader_hashed("pixel", bytes, blake3::hash(bytes));
    let one: Vec<u8> = (0..200u8).collect();
    let first = shader_known(&known, "pixel", &one);
    assert!(Arc::ptr_eq(&first, &by_hash(&one)));
    // The same bytes from elsewhere.
    assert!(Arc::ptr_eq(&first, &shader_known(&known, "pixel", &one.clone())));
    assert_eq!(entries(), 1);
    // The same length and head and another last byte: another container, each time.
    let mut other = one.clone();
    other[199] ^= 1;
    for _ in 0..2 {
        let found = shader_known(&known, "pixel", &other);
        assert_eq!(found.container[..], other[..]);
        assert!(Arc::ptr_eq(&found, &by_hash(&other)) && !Arc::ptr_eq(&found, &first));
    }
    assert!(Arc::ptr_eq(&first, &shader_known(&known, "pixel", &one)), "the first keeps its place");
    // Shorter than a head: a zero more is not the same container.
    let (short, longer) = (shader_known(&known, "pixel", &[7, 7]), shader_known(&known, "pixel", &[7, 7, 0]));
    assert_eq!((&short.container[..], &longer.container[..]), (&[7u8, 7][..], &[7u8, 7, 0][..]));
}

// Process-wide counters and cached switches need a fresh test process.
#[cfg(test)]
fn isolated_pipeline_test(env: &[(&str, &str)], check: impl FnOnce()) {
    const CHILD: &str = "TEST_XIAOHU_PIPELINE";
    let thread = std::thread::current();
    let name = thread.name().expect("named libtest thread");
    if std::env::var(CHILD).as_deref() == Ok(name) {
        check();
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name])
        .env(CHILD, name)
        .envs(env.iter().copied())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("test result: ok. 1 passed;"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(test)]
mod dxil_eviction_tests {
    use super::*;

    fn translated(dxil: Vec<u8>, replaced: bool) -> Translated {
        let mut host = xiaohu_shader::emit::HostShader {
            stage: xiaohu_shader::HwStage::Ps,
            dxil,
            user_data: (0..3)
                .map(|i| xiaohu_shader::emit::UserData {
                    index: i,
                    root: xiaohu_shader::RootType::Table,
                    slot: 0,
                    dword: i,
                })
                .collect(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: vec![7],
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            packed_shifts: false,
            promoted_cbvs: Vec::new(),
            promoted_srvs: Vec::new(),
        };
        Translated {
            code: Code::take(&mut host),
            host,
            replaced,
            plan: OnceLock::new(),
        }
    }

    #[test]
    fn list_words_go_to_the_heavy_translated_programs_alone() {
        assert!(super::HEAVY.windows(2).all(|h| h[0].0 < h[1].0), "sorted, for the search");
        assert!(super::visibility_program_hashes().all(|hash| super::HEAVY.iter().all(|h| h.0 != hash)));
        isolated_pipeline_test(&[("XIAOHU_LIST_WORDS", "translated")], || {
            use xiaohu_shader::emit;
            let shader = |stage, hash: u64| {
                Shader::for_test(stage, &format!("{hash:016x}"), translated(vec![1], false), None)
            };
            let (hash, stage) = super::HEAVY[0];
            let other = if stage == "pixel" { "mesh" } else { "pixel" };
            emit::set_host_nvidia(false);
            assert_eq!(shader(stage, hash).user_layout(false, true), super::UserLayout::Process);
            emit::set_host_nvidia(true);
            assert_eq!(shader(stage, hash).user_layout(false, true), super::UserLayout::ListWords);
            assert_eq!(shader(stage, hash).user_layout(false, false), super::UserLayout::ListWords);
            assert_eq!(shader(stage, hash).user_layout(true, false), super::UserLayout::Process);
            assert_eq!(shader(other, hash).user_layout(false, true), super::UserLayout::Process);
            assert_eq!(shader(stage, 1).user_layout(false, true), super::UserLayout::Process);
            // The process keeps the console layout, so the replacements do too.
            assert!(!emit::moves_user_data());
            super::UserLayout::ListWords.with(|| {
                assert!(emit::user_data_dense() && emit::user_table_words());
                emit::with_console_layout(|| assert!(!emit::moves_user_data()));
            });
            assert!(!emit::moves_user_data());
        });
    }

    #[test]
    fn dense_keeps_both_visibility_programs_ready_even_before_the_row_is_on() {
        isolated_pipeline_test(
            &[
                ("XIAOHU_USER_DATA_DENSE", "1"),
                ("XIAOHU_USER_TABLE_WORDS", "1"),
                ("XIAOHU_NVIDIA_USER_ZERO", "0"),
                ("XIAOHU_SKIP_HIDDEN", "0"),
            ],
            || {
                // Read the settings before a device exists, then select the card.
                use xiaohu_shader::emit;
                emit::set_host_nvidia(false);
                assert!(!emit::nvidia_user_zero());
                emit::set_host_nvidia(true);
                assert!(emit::nvidia_user_zero());
                emit::with_console_layout(|| {
                    assert!(!emit::moves_user_data());
                    assert!(emit::nvidia_user_zero());
                });
                let shader = |stage, hash| {
                    Shader::for_test(stage, &format!("{hash:016x}"), translated(vec![1], false), None)
                };
                for program in &crate::tight_cull::PROGRAMS {
                    let cull = shader("compute", program.hash);
                    assert!(cull.console_layout(false, true));
                    assert!(cull.console_layout(false, false));
                    assert!(!shader("pixel", program.hash).console_layout(false, false));
                }
                assert!(!shader("compute", 1).console_layout(false, false));
            },
        );
    }

    /// With shift words alone (`XIAOHU_SHIFT_WORDS`) a program with a replacement and both
    /// visibility programs are translated with plain list words, and no other program is.
    #[test]
    fn shift_words_leave_the_visibility_programs_plain_list_words() {
        isolated_pipeline_test(&[("XIAOHU_SHIFT_WORDS", "1"), ("XIAOHU_USER_DATA_DENSE", "0")], || {
            use xiaohu_shader::emit;
            assert!(emit::shift_words() && emit::moves_user_data());
            emit::with_console_layout(|| {
                assert!(!emit::shift_words() && !emit::moves_user_data());
                assert!(emit::shift_words_asked(), "the host's tables are the process's");
            });
            let shader =
                |stage, hash| Shader::for_test(stage, &format!("{hash:016x}"), translated(vec![1], false), None);
            for program in &crate::tight_cull::PROGRAMS {
                assert!(shader("compute", program.hash).console_layout(false, false));
            }
            assert!(!shader("compute", 1).console_layout(false, false));
        });
    }

    #[test]
    fn release_shader_code_switch_defaults_off_and_honors_explicit_words() {
        assert!(!parse_release_shader_code(None));
        assert!(parse_release_shader_code(Some(true)));
        assert!(!parse_release_shader_code(Some(false)));
    }

    #[test]
    fn eviction_lets_go_of_kept_code_and_keeps_what_draws_read() {
        let a = Shader::for_test(
            "pixel",
            "0000000000000001",
            translated(vec![1; 100], false),
            Some(translated(vec![2; 40], false)),
        );
        let b = Shader::for_test(
            "pixel",
            "0000000000000002",
            translated(vec![3; 30], true),
            None,
        );
        assert_eq!(evict_from(&[a.clone(), b.clone()]), (2, 140));

        let t = a.translated().expect("translation set by for_test");
        assert!(t.code.resident().is_none());
        assert!(a.translate_unreplaced(false).expect("set by for_test").code.resident().is_none());
        assert_eq!(t.code.len(), 100);
        assert_eq!(t.host.user_data.len(), 3);
        assert_eq!(t.host.root_srvs, [7]);
        assert!(t.host.dxil.is_empty());
        assert_eq!(&b.translated().expect("set by for_test").code.resident().expect("kept")[..], &[3; 30][..]);
        assert_eq!(evict_from(&[a, b]), (0, 0));
    }

    /// The translation of a program whose replacement was refused.
    #[test]
    fn eviction_leaves_code_that_cannot_be_made_again() {
        let mut kept = translated(vec![4; 50], false);
        kept.code.pin();
        let s = Shader::for_test("pixel", "0000000000000004", kept, None);
        assert_eq!(evict_from(&[s.clone()]), (0, 0));
        let t = s.translated().expect("translation set by for_test");
        assert_eq!(&s.dxil(t, false, false).expect("in memory")[..], &[4; 50][..]);
    }

    #[test]
    fn concurrent_readers_share_the_reload_after_eviction() {
        let code = Code::from_bytes(vec![7; 64]);
        drop(code.evict());
        let readers = std::sync::Barrier::new(8);
        let calls = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    readers.wait();
                    let bytes = code
                        .get_or_reload(|| {
                            calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            Ok(Code::from_bytes(vec![7; 64]))
                        })
                        .unwrap();
                    assert_eq!(&*bytes, &[7; 64]);
                });
            }
        });
        assert_eq!(calls.into_inner(), 1);
    }

    #[test]
    fn failed_reload_is_counted_once_and_retried_after_the_last_reader() {
        use std::sync::atomic::Ordering::Relaxed;

        isolated_pipeline_test(&[], || {
            let shader = Shader::for_test(
                "pixel",
                "0000000000000001",
                translated(vec![7; 64], false),
                None,
            );
            let t = shader.translated().unwrap();
            drop(t.code.evict());
            // Hold one reader's reference so even late joiners see the same failed flight.
            let flight = Arc::new(OnceLock::new());
            *t.code.reload.lock().unwrap() = Arc::downgrade(&flight);
            let readers = std::sync::Barrier::new(8);
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        readers.wait();
                        assert!(
                            shader
                                .dxil(t, true, false)
                                .unwrap_err()
                                .contains("no console program")
                        );
                    });
                }
            });
            assert!(matches!(flight.get(), Some(Err(_))));
            assert_eq!(RELOADS[1].load(Relaxed), 1);
            drop(flight);
            assert!(
                shader
                    .dxil(t, true, false)
                    .unwrap_err()
                    .contains("no console program")
            );
            assert_eq!(RELOADS[1].load(Relaxed), 2);
            let bytes = t.code.get_or_reload(|| Ok(Code::from_bytes(vec![7; 64]))).unwrap();
            assert_eq!(&*bytes, &[7; 64]);
        });
    }

    #[test]
    fn code_let_go_is_made_again_once_when_its_digest_matches() {
        let code = Code::from_bytes(vec![7; 64]);
        assert!(code.digest.get().is_none());
        assert!(code.evict().is_some());
        assert!(code.digest.get().is_some());
        let mut calls = 0;
        let first = code
            .get_or_reload(|| {
                calls += 1;
                Ok(Code::from_bytes(vec![7; 64]))
            })
            .expect("same digest");
        assert_eq!(calls, 1);
        assert_eq!(&first[..], &[7; 64][..]);
        let second = code
            .get_or_reload(|| unreachable!("the code is in memory again"))
            .expect("kept");
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn code_made_again_with_another_digest_is_refused_and_not_kept() {
        let code = Code::from_bytes(vec![7; 64]);
        assert!(code.evict().is_some());
        assert!(code.get_or_reload(|| Ok(Code::from_bytes(vec![8; 64]))).is_err());
        assert!(code.resident().is_none(), "other bytes must never be kept");
        assert!(code.get_or_reload(|| Err("does not translate".to_owned())).is_err());
        assert!(code.resident().is_none());
        assert_eq!(
            &code.get_or_reload(|| Ok(Code::from_bytes(vec![7; 64]))).expect("same digest")[..],
            &[7; 64][..]
        );
    }

    #[test]
    fn shader_dxil_reads_memory_and_refuses_a_made_stage_let_go() {
        let s = Shader::for_test("pixel", "0000000000000003", translated(vec![5; 16], false), None);
        let t = s.translated().expect("set by for_test");
        assert_eq!(&s.dxil(t, false, false).expect("in memory")[..], &[5; 16][..]);
        assert_eq!(evict_from(&[s.clone()]), (1, 16));
        assert!(s.dxil(t, false, false).is_err());
        assert!(t.code.resident().is_none());
    }
}
