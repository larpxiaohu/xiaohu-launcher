//! Static samplers given to NVIDIA's Windows driver in one order in every run.
//!
//! The driver gives each distinct static sampler a place in a table of the
//! device's when a root signature with it is made, first come first served,
//! and a compiled pipeline holds its samplers' places. So does its cached
//! blob (`super::blobs`), and the driver takes the blob in a later run
//! whatever the places are then: the pipeline samples through other samplers,
//! with no error. The pipeline workers' order differs from run to run, so a
//! first start was right and the next ones could show blocky shadows, dark
//! skin, or other sampling corruption.
//!
//! Measured on an RTX 5080, driver 617.42: a compute pipeline loaded from its
//! blob read 0.800 for 0.500 with one to thirty other samplers made before
//! its own, and 0.500 with its samplers made first in a fixed order.
//!
//! So the title's samplers ([`TITLE`]) are made right after the device, in
//! the table's order, and kept ([`prime`]). The places are part of a blob's
//! name ([`places`]): blobs written before this are not read.

use std::sync::{Mutex, OnceLock};

use xiaohu_shader::emit::StaticSampler;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};

/// Filter, the three address modes, LOD bias (bits), anisotropy, comparison,
/// border, least and greatest LOD (bits).
type Words = [u32; 10];

/// Every static sampler of the title's shaders and of `shaders/replace`.
/// Append only: an entry's index is its place, which blobs are named by.
const TITLE: [Words; 27] = [
    [0x15, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x95, 0x4, 0x4, 0x3, 0x0, 0x1, 0x4, 0x2, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x3, 0x0, 0x1, 0x1, 0x2, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x95, 0x3, 0x3, 0x3, 0x0, 0x1, 0x4, 0x0, 0x0, 0x41400000],
    [0x14, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x1, 0x1, 0x1, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x3, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x1, 0x1, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x4, 0x4, 0x4, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x3, 0x3, 0x3, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x3, 0x3, 0x3, 0x0, 0x8, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x1, 0x1, 0x1, 0xbfc00000, 0x2, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x2, 0x0, 0x41400000],
    [0x15, 0x1, 0x1, 0x1, 0xbf000000, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x3, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x4, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x3, 0x3, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x2, 0x2, 0x2, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x3, 0x3, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
];

fn title_words_for(extended: bool, aniso_16: bool) -> Vec<Words> {
    let count = if extended { TITLE.len() } else { 25 };
    if !aniso_16 {
        return TITLE[..count].to_vec();
    }
    let mut out = Vec::with_capacity(count);
    for &orig in &TITLE[..count] {
        let mut w = orig;
        if crate::sampler::is_aniso_upgrade_filter(w[0]) {
            w[5] = 16;
        }
        // Upgrading distinct anisotropy levels (e.g. 4x and 8x clamp) can yield
        // identical static samplers; keep only distinct entries in first-seen
        // order so prime() matches the NVIDIA driver's deduplicated table.
        if !out.contains(&w) {
            out.push(w);
        }
    }
    out
}

fn title() -> &'static [Words] {
    static COUNT: OnceLock<usize> = OnceLock::new();
    let count = *COUNT.get_or_init(|| {
        let extended = crate::perf_flags::opt_in_with_alias("XIAOHU_STATIC_SAMPLERS_27", "VICTORY_STATIC_SAMPLERS_27");
        tracing::info!(extended, "static sampler table selection");
        if extended { TITLE.len() } else { 25 }
    });
    if !crate::sampler::aniso_16() {
        return &TITLE[..count];
    }
    static ANISO_16_TITLE: OnceLock<Vec<Words>> = OnceLock::new();
    ANISO_16_TITLE
        .get_or_init(|| title_words_for(count == TITLE.len(), true))
        .as_slice()
}

/// The samplers made, by place, and their root signatures: kept, so that the
/// driver keeps the places.
struct Made {
    samplers: Vec<Words>,
    placed: usize,
    _roots: Vec<ID3D12RootSignature>,
}

// SAFETY: D3D12 objects are free-threaded; these are only held.
unsafe impl Send for Made {}

/// Set by [`prime`] where the order matters (NVIDIA, native Windows).
static MADE: OnceLock<Mutex<Made>> = OnceLock::new();
/// True once [`prime`] succeeded for every entry in [`TITLE`], enabling the
/// lock-free fast path in [`places`].
static PRIMED_ALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes the title's samplers in their order. Called right after the device
/// is made, before anything else has a static sampler.
pub(crate) fn prime(device: &ID3D12Device) {
    let maker = maker(device);
    if !order_matters(crate::host::on_wine(), maker) {
        return;
    }
    if maker.is_none() {
        tracing::warn!(
            "static samplers: the card's maker is not known; made first and in a fixed order as for NVIDIA, whose \
             cached pipelines sample through wrong samplers without it"
        );
    }
    let mut roots = Vec::with_capacity(title().len());
    for w in title() {
        match root_with(device, w) {
            Ok(root) => roots.push(root),
            Err(e) => {
                // Only the prefix placed before the refusal is stable across runs.
                tracing::warn!(error = %e, sampler = ?w, "static samplers: one was refused, later sampler places are per-run");
                let _ = MADE.set(Mutex::new(Made { placed: roots.len(), samplers: title()[..roots.len()].to_vec(), _roots: roots }));
                return;
            }
        }
    }
    tracing::info!(samplers = roots.len(), "static samplers: made first, in a fixed order (NVIDIA)");
    let _ = MADE.set(Mutex::new(Made { placed: roots.len(), samplers: title().to_vec(), _roots: roots }));
    PRIMED_ALL.store(true, std::sync::atomic::Ordering::Release);
}

/// Lock-free lookup against the fixed [`TITLE`] table; returns `None` if any
/// sampler is unlisted (falling back to the mutex-protected dynamic table).
fn places_title_fast(samplers: &[StaticSampler]) -> Option<Vec<u8>> {
    if samplers.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::with_capacity(14 + samplers.len() * 4);
    out.extend_from_slice(b"sampler places");
    for s in samplers {
        let w = words(s);
        let place = title().iter().position(|m| *m == w)?;
        out.extend_from_slice(&(place as u32).to_le_bytes());
    }
    Some(out)
}

/// What the name of a blob takes besides its root signature: the places of
/// its samplers. Empty without samplers and where the order does not matter.
/// For a sampler not in [`TITLE`] the place is this run's own, and so is the
/// name: a later run never reads the blob. Call before the root signature is
/// made.
pub(crate) fn places(device: &ID3D12Device, samplers: &[StaticSampler]) -> Vec<u8> {
    let Some(made) = MADE.get().filter(|_| !samplers.is_empty()) else {
        return Vec::new();
    };
    if PRIMED_ALL.load(std::sync::atomic::Ordering::Acquire)
        && let Some(fast) = places_title_fast(samplers)
    {
        return fast;
    }
    let mut made = made.lock().unwrap_or_else(|e| e.into_inner());
    let Made { samplers: list, placed, _roots: roots } = &mut *made;
    places_in(
        list,
        *placed,
        samplers,
        || {
            RUN_OWN.set(true);
            run()
        },
        |w| match root_with(device, w) {
            Ok(root) => roots.push(root),
            Err(e) => tracing::warn!(error = %e, "static samplers: refused"),
        },
    )
}

/// [`places`] without the device: looks each sampler up in `made` (the
/// samplers made, by place), appends one not there and calls `unlisted` with
/// it to make it, and gives the bytes of [`encode`]. `run` is asked only for
/// a sampler whose place is not its index in [`TITLE`].
fn places_in(
    made: &mut Vec<Words>,
    placed: usize,
    samplers: &[StaticSampler],
    run: impl Fn() -> u128,
    mut unlisted: impl FnMut(&Words),
) -> Vec<u8> {
    let mut places = Vec::with_capacity(samplers.len());
    for s in samplers {
        let w = words(s);
        let place = made.iter().position(|m| *m == w).unwrap_or_else(|| {
            tracing::warn!(sampler = ?w, "static samplers: one not in the list, its pipelines are compiled at every start");
            unlisted(&w);
            made.push(w);
            made.len() - 1
        });
        places.push((place as u32, (place >= placed).then(&run)));
    }
    encode(&places)
}

/// The bytes [`places`] gives: the `"sampler places"` tag, then each place,
/// followed by this run's number for one not in [`TITLE`]. Nothing for no
/// places.
fn encode(places: &[(u32, Option<u128>)]) -> Vec<u8> {
    if places.is_empty() {
        return Vec::new();
    }
    let mut name = b"sampler places".to_vec();
    for &(place, run) in places {
        name.extend(place.to_le_bytes());
        if let Some(run) = run {
            name.extend(run.to_le_bytes());
        }
    }
    name
}

thread_local! {
    /// A name [`places`] made on this thread since [`take_run_own`] holds
    /// this run's own number.
    static RUN_OWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a name [`places`] made on this thread since the last call holds
/// this run's own number: its blob is never read in a later run, which must
/// not pass the pipeline over for it (`super::blobs`).
pub(crate) fn take_run_own() -> bool {
    RUN_OWN.replace(false)
}

/// What [`places`] puts in this run's names, for the warm-skip identity:
/// nothing where the order does not matter, the places of [`TITLE`] when
/// [`prime`] made it whole, or this run's own places when it refused one.
#[allow(dead_code)]
pub(crate) fn identity() -> &'static [u8] {
    let Some(made) = MADE.get() else {
        return b"unordered";
    };
    let made = made.lock().unwrap_or_else(|e| e.into_inner());
    if made.placed == title().len() {
        b"title places"
    } else {
        b"this run's places"
    }
}

/// Mixes the fixed static-sampler table identity into the warm-skip manifest
/// fingerprint on native Windows NVIDIA so stale `warm-map.bin` entries from
/// before static-sampler ordering (or after a priming failure) are discarded.
pub(crate) fn mix_fingerprint(h: &mut blake3::Hasher) {
    let Some(made) = MADE.get() else {
        return;
    };
    h.update(b"sampler places v1");
    let placed = made.lock().unwrap_or_else(|e| e.into_inner()).placed;
    if placed < title().len() {
        h.update(b"partial");
        h.update(&(placed as u32).to_le_bytes());
    }
    for w in title() {
        for word in w {
            h.update(&word.to_le_bytes());
        }
    }
}

/// A number of this run's own.
fn run() -> u128 {
    static RUN: OnceLock<u128> = OnceLock::new();
    *RUN.get_or_init(|| std::time::UNIX_EPOCH.elapsed().map_or(0, |t| t.as_nanos()) ^ u128::from(std::process::id()) << 96)
}

/// Whether the order the samplers are made in matters: NVIDIA's driver on native Windows. A
/// maker nobody could name counts as NVIDIA: the fixed order costs another card some 25 small
/// objects, its absence gives an NVIDIA card wrong pictures from the second start on, kept in
/// the cache under names that do not tell.
fn order_matters(on_wine: bool, maker: Option<u32>) -> bool {
    !on_wine && maker.is_none_or(|vendor| vendor == 0x10de)
}

/// The PCI vendor of the device's card; what was noted when the device was made if DXGI does
/// not answer here.
fn maker(device: &ID3D12Device) -> Option<u32> {
    // SAFETY: plain calls on live objects.
    let told = unsafe {
        CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid()))
            .and_then(|a| crate::adapter_ids::desc(&a))
    };
    told.map_or_else(|_| Some(crate::device::adapter_vendor_id()), |d| Some(d.VendorId)).filter(|&vendor| vendor != 0)
}

fn words(s: &StaticSampler) -> Words {
    let [u, v, w] = s.address;
    [
        s.filter,
        u,
        v,
        w,
        s.mip_lod_bias.to_bits(),
        s.max_anisotropy,
        s.comparison,
        s.border,
        s.min_lod.to_bits(),
        s.max_lod.to_bits(),
    ]
}

/// A root signature with the one static sampler `w`.
fn root_with(device: &ID3D12Device, w: &Words) -> windows::core::Result<ID3D12RootSignature> {
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER(w[0] as i32),
        AddressU: D3D12_TEXTURE_ADDRESS_MODE(w[1] as i32),
        AddressV: D3D12_TEXTURE_ADDRESS_MODE(w[2] as i32),
        AddressW: D3D12_TEXTURE_ADDRESS_MODE(w[3] as i32),
        MipLODBias: f32::from_bits(w[4]),
        MaxAnisotropy: w[5],
        ComparisonFunc: D3D12_COMPARISON_FUNC(w[6] as i32),
        BorderColor: D3D12_STATIC_BORDER_COLOR(w[7] as i32),
        MinLOD: f32::from_bits(w[8]),
        MaxLOD: f32::from_bits(w[9]),
        ShaderRegister: 0,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let desc = D3D12_ROOT_SIGNATURE_DESC { NumStaticSamplers: 1, pStaticSamplers: &sampler, ..Default::default() };
    // SAFETY: the description points at `sampler`, which lives through the
    // call; the blob is read before it is released.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sampler(w: &Words) -> StaticSampler {
        StaticSampler {
            filter: w[0],
            address: [w[1], w[2], w[3]],
            mip_lod_bias: f32::from_bits(w[4]),
            max_anisotropy: w[5],
            comparison: w[6],
            border: w[7],
            min_lod: f32::from_bits(w[8]),
            max_lod: f32::from_bits(w[9]),
        }
    }

    #[test]
    fn a_card_of_unknown_maker_gets_the_fixed_order() {
        assert!(order_matters(false, Some(0x10de)));
        assert!(order_matters(false, None));
        assert!(!order_matters(false, Some(0x1002)));
        assert!(!order_matters(false, Some(0x8086)));
        assert!(!order_matters(true, Some(0x10de)));
        assert!(!order_matters(true, None));
    }

    #[test]
    fn the_titles_samplers_are_distinct() {
        let distinct: std::collections::HashSet<_> = TITLE.iter().collect();
        assert_eq!(distinct.len(), TITLE.len());
    }

    #[test]
    fn refused_sampler_at_expected_index_is_still_per_run() {
        for placed in 0..TITLE.len() {
            let mut list = TITLE[..placed].to_vec();
            let key = places_in(&mut list, placed, &[sampler(&TITLE[placed])], || 9, |_| {});
            assert_eq!(key, encode(&[(placed as u32, Some(9))]));
        }
    }

    /// A blob written before static-sampler ordering had only the serialized
    /// root signature with no `"sampler places"` tag. With [`encode`], every
    /// pipeline with static samplers names another blob, while a pipeline
    /// with no static samplers keeps its name, and an unlisted sampler gets a
    /// per-run number that differs across runs.
    #[test]
    fn places_tag_passes_over_pre_order_blobs() {
        let root = b"a serialized root signature".as_slice();
        let named = |places: &[u8]| super::super::blobs::name("compute", &[root, places].concat(), &[b"code"], "");
        let pre_order = super::super::blobs::name("compute", root, &[b"code"], "");
        for place in [0u32, 1, 7, 24] {
            let now = encode(&[(place, None)]);
            assert_eq!(now, [b"sampler places".as_slice(), &place.to_le_bytes()].concat());
            assert_ne!(named(&now), pre_order);
        }
        let two = encode(&[(3, None), (5, None)]);
        assert_eq!(two, [b"sampler places".as_slice(), &3u32.to_le_bytes(), &5u32.to_le_bytes()].concat());
        assert_ne!(named(&two), pre_order);
        let run_a = encode(&[(3, Some(9))]);
        let run_b = encode(&[(3, Some(10))]);
        assert_eq!(run_a.len(), 14 + 4 + 16);
        assert_ne!(named(&run_a), named(&encode(&[(3, None)])));
        assert_ne!(named(&run_a), named(&run_b));
        assert!(encode(&[]).is_empty());
        assert_eq!(named(&encode(&[])), pre_order);
    }

    /// [`places`] without a device, on the list [`prime`] makes: every
    /// listed sampler gets its index after `"sampler places"` (named apart
    /// from pre-order blobs); one not listed is made once, appended, and
    /// named with this run's number on both first and repeated lookup; no
    /// samplers gives no bytes.
    #[test]
    fn places_lookup_encodes_title_and_unlisted() {
        use std::cell::Cell;
        let root = b"a serialized root signature".as_slice();
        let named = |places: &[u8]| super::super::blobs::name("compute", &[root, places].concat(), &[b"code"], "");
        let pre_order = super::super::blobs::name("compute", root, &[b"code"], "");
        let tag = |places: &[u32]| {
            let mut bytes = b"sampler places".to_vec();
            places.iter().for_each(|p| bytes.extend(p.to_le_bytes()));
            bytes
        };
        let run_id = 0x0123_4567_89ab_cdef_0011_2233_4455_6677u128;
        let runs = Cell::new(0);
        let run = || {
            runs.set(runs.get() + 1);
            run_id
        };
        let made_now = Cell::new(0);
        let mut made = title().to_vec();

        for (i, w) in title().iter().enumerate() {
            let now = places_in(&mut made, title().len(), &[sampler(w)], run, |_| made_now.set(made_now.get() + 1));
            assert_eq!(now, tag(&[i as u32]));
            assert_ne!(named(&now), pre_order);
        }
        let two = places_in(&mut made, title().len(), &[sampler(&title()[3]), sampler(&title()[5])], run, |_| unreachable!());
        assert_eq!(two, tag(&[3, 5]));
        assert_ne!(named(&two), pre_order);
        assert_eq!((runs.get(), made_now.get(), made.len()), (0, 0, title().len()));

        let mut other = title()[0];
        other[4] = 0.25f32.to_bits();
        let first = places_in(&mut made, title().len(), &[sampler(&title()[2]), sampler(&other)], run, |w| {
            assert_eq!(*w, other);
            made_now.set(made_now.get() + 1);
        });
        let mut own = tag(&[2, title().len() as u32]);
        own.extend(run_id.to_le_bytes());
        assert_eq!(first, own);
        assert_eq!((runs.get(), made_now.get(), made.len(), made[title().len()]), (1, 1, title().len() + 1, other));
        let again = places_in(&mut made, title().len(), &[sampler(&title()[2]), sampler(&other)], run, |_| unreachable!());
        assert_eq!(again, first);
        assert_eq!((runs.get(), made.len()), (2, title().len() + 1));
        let next_run = places_in(&mut made, title().len(), &[sampler(&title()[2]), sampler(&other)], || run_id ^ 1, |_| unreachable!());
        assert_ne!(next_run, first);
        assert_ne!(named(&next_run), named(&first));

        let none = places_in(&mut made, title().len(), &[], run, |_| unreachable!());
        assert!(none.is_empty());
        assert_eq!(runs.get(), 2);
        assert_eq!(named(&none), pre_order);
    }

    /// Needs an NVIDIA card on native Windows, where [`prime`] makes the
    /// list: every listed sampler is accepted and has its index as its place;
    /// one not listed gets a name of this run's own. Skipped elsewhere.
    #[test]
    #[ignore = "needs an NVIDIA card on native Windows"]
    fn places_are_the_lists() {
        let device = &crate::host::host().expect("a device").device;
        if !order_matters(crate::host::on_wine(), maker(device)) {
            assert_eq!(identity(), b"unordered");
            eprintln!("not NVIDIA on native Windows, static samplers are not primed; skipped");
            return;
        }
        assert_eq!(identity(), b"title places");
        let _ = take_run_own();
        for (i, w) in title().iter().enumerate() {
            let name = places(device, &[sampler(w)]);
            assert_eq!(name, [b"sampler places".as_slice(), &(i as u32).to_le_bytes()].concat());
            assert!(!take_run_own(), "a listed sampler's place is every run's");
        }
        let mut other = title()[0];
        other[4] = 0.25f32.to_bits();
        let name = places(device, &[sampler(&other)]);
        assert_eq!(name.len(), 14 + 4 + 16);
        assert!(take_run_own(), "one not listed has this run's own");
        assert!(!take_run_own(), "taken");
        assert_eq!(name, places(device, &[sampler(&other)]));
        assert!(take_run_own());
        assert!(places(device, &[]).is_empty());
        assert!(!take_run_own());
        // Samplers made past the list leave the identity as it was.
        assert_eq!(identity(), b"title places");
    }

    #[test]
    fn title_fast_path_matches_places_in_byte_for_byte() {
        let mut made = title().to_vec();
        let listed = [sampler(&title()[0]), sampler(&title()[7]), sampler(&title()[title().len() - 1])];
        let expected = places_in(&mut made, title().len(), &listed, || 42, |_| panic!("listed sampler"));
        assert_eq!(places_title_fast(&listed).as_deref(), Some(expected.as_slice()));
        assert_eq!(places_title_fast(&[]).as_deref(), Some(&[][..]));

        let mut unlisted = title()[0];
        unlisted[4] = 0.25f32.to_bits();
        assert!(places_title_fast(&[sampler(&title()[0]), sampler(&unlisted)]).is_none());
    }

    #[test]
    fn title_words_for_aniso_16_upgrades_only_aniso_entries_and_preserves_default_table() {
        let default_words = title_words_for(false, false);
        assert_eq!(default_words.as_slice(), &TITLE[..25]);

        let aniso_words = title_words_for(false, true);
        // Distinctness: upgrading 4x and 8x clamp static samplers merges their duplicate.
        for (i, w) in aniso_words.iter().enumerate() {
            assert!(!aniso_words[..i].contains(w), "duplicate primed static sampler at {i}");
        }
        assert!(aniso_words.len() < default_words.len());
        let mut upgraded = 0usize;
        for &orig in &default_words {
            let mut expected = orig;
            if crate::sampler::is_aniso_upgrade_filter(orig[0]) {
                expected[5] = 16;
                upgraded += 1;
            }
            assert!(
                aniso_words.contains(&expected),
                "missing expected sampler {expected:?} for {orig:?}"
            );
        }
        assert!(upgraded >= 5, "TITLE holds at least 5 anisotropic static samplers");
        assert_ne!(default_words, aniso_words);
    }
}
