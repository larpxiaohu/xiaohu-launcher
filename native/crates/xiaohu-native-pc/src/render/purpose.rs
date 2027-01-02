//! What the card's time goes to, by the names the engine's programs have.
//!
//! A frame has some 900 kinds of work, most of them too short for a line of their own in the log, and together they are half of it ([`super::clock`]). But the
//! engine's compiler left each program's name in it, near its beginning (`CS_FinalGather_0_1_1_0_a1d0fa7d_Wrapped`), and the names say what they are for. So
//! the log adds all of them up by [`WORDS`]. That goes by the words alone and is right for most; what has none of them is "other", and the longest
//! programs of each are named beside it.
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

/// The name stands in the first so many bytes of a program. (Of 14,744 with a name the last one begins at byte 3,107.)
const HEAD: usize = 65536;
/// What the compiler puts behind each.
const TAIL: &str = "_Wrapped";
/// How names begin, by stage.
const STAGES: [&str; 8] = ["CS_", "PS_", "MS_", "VS_", "AS_", "DS_", "HS_", "GS_"];

const OTHER: &str = "other";
const BEFORE: &str = "before drawing";
const THINGS: &str = "things";
const THROUGH: &str = "seen through";
const AFTER: &str = "after the picture";
const LIGHT: &str = "light";
const AROUND: &str = "light around";
const REFLECTIONS: &str = "reflections";
const SHADOWS: &str = "shadows";
const AIR: &str = "air and sky";
const WATER: &str = "water";
const INTERFACE: &str = "interface";
const UPSCALER: &str = "upscaler";
const OWN: &str = "our own";
const BUILDS: &str = "structures for rays";
const COPIES: &str = "copies";

/// The first line that has a word of a program's name says what it is for. (So their order counts: a glass that breaks is no matter of patches of water.)
const WORDS: [(&str, &[&str]); 14] = [
    (THINGS, &["Weathering", "Windshield", "Octa", "EntityMask", "entitymask", "PropFoliage"]),
    (THROUGH, &["Glass", "Vfx", "AlphaTransmission", "AlphTransmission", "AlphaPrepass", "ShadeAlpha", "lightAtlas", "Particle", "Sprite", "PreRender", "Refraction", "corona", "Oit", "Trail_"]),
    (INTERFACE, &["Bink", "GPSDraw", "Minimap", "MapBG", "MapFires", "FOW", "QrCode", "Reticule", "Rounded", "AreaDraw", "AreaPoly", "PhotoMode", "STUDIOSHOT"]),
    (AROUND, &["ScreenProbe", "Irradiance", "Primary_", "FinalGather", "BentCone", "AmbientMap", "AmbientCube", "SkyRadianceCache", "LightMixer", "ScreenSpaceRadiance", "PrefilterEnvMap", "SkyProbe", "Voxel"]),
    // (Only of dispatches: what is drawn with bones is a thing.)
    (BEFORE, &[
        "BatchCull", "Meshlet", "Skin", "InterpolateStrand", "Operation", "Technique", "Pose", "Collision", "Emit", "Decal", "TrailMap", "DefragHeap", "HitDetection", "Imposter", "DepthPyramid", "Blendshape", "Morphable", "Stretch",
        "Constraint", "Timestep", "Advect", "Projection", "GpuSorting", "Sparse", "Guides",
    ]),
    (AIR, &[
        "Raymarch", "Gather_Classified", "RayCoords", "Fog", "Cloud", "Sky", "Volumetric", "InscatteringVolume", "Atmosphere", "Scattering", "Transmittance", "AerialPerspective", "Density", "WindField", "GlobalWind", "Lightning", "Weather",
        "Rain", "FireVolume", "Diffusion", "PrecisionVolume", "BoundaryIndirection",
    ]),
    (SHADOWS, &["Shadow", "shadow", "Cascade", "ESMGaussian", "JumpFlood", "NormalCones", "DenoiseSpatial"]),
    (THROUGH, &["alphathreshold", "Transmission"]),
    (REFLECTIONS, &[
        "Reflect", "Mirror", "MIRROR_", "Raytrac", "RayPrePass", "RayBudget", "RayMiss", "RayBin", "RayTile", "RayCount", "VBuffer", "DeferredGather", "DeferredFallback", "TemporalResolve_", "TemporalResolve1", "TemporalResolve2",
        "TemporalResolveOpaque", "TemporalResolveAlpha", "TemporalResolveWater", "SpatialFilter", "ResolveGBuffer", "GatherAlpha", "ShaderBin", "Tiling_", "GlossChain", "SVGF", "PPR_", "ResolveScreenSpace", "DenoiseInfo", "VirtualTable", "ReconstructSurfaces",
    ]),
    (WATER, &["Water", "Ocean", "Foam", "Ripple", "SurfaceWave", "FFT", "Disturb", "BoatHull", "NearPlane", "FacingCount", "Patch", "Subdivision", "TileClassificationNeighborhood", "ClassifyTiles", "FillTile", "ClearTile"]),
    (AFTER, &[
        "Bloom", "SceneColor", "TAA", "TemporalAA", "LUT", "DOF", "CoC", "MotionBlur", "Lens", "Flare", "Ghost", "Glare", "Composite", "Luminance", "Exposure", "Histogram", "Gaussian", "PostFX", "PostFx", "Sharpen", "Upscale", "Disocclusion",
        "Vignette", "Distortion", "HDR", "Aberrative", "Autofocus", "Tonemap", "Mosaic", "FreezeFrame", "Dithering", "BilateralBlur", "HeatHaze", "TurbulentDisplace", "Overlay", "PassthroughCopy", "BlitColour", "SingleDrawBlur",
    ]),
    (LIGHT, &["Lighting", "PBR_MATERIAL", "Material", "SSS", "Light", "Hair", "Emissive"]),
    (THINGS, &["Deferred", "Textured", "GBuf", "Depth", "Transform", "Terrain", "Ped", "Stencil", "Cable", "Rope", "Mask", "Decoration", "Decal", "Imposter", "Trail", "Velocity", "Position", "Skin", "MinMax"]),
    (WATER, &["waterfoam", "watertopdownfoam", "Puddle", "puddle"]),
];

/// The names of the programs the engine made pipelines of so far (some have none: ""). They stay for good, as the programs do: about half a megabyte.
static NAMES: Mutex<Option<HashMap<u64, &'static str>>> = Mutex::new(None);

/// The engine makes a pipeline of this program.
pub(super) fn met(hash: u64, code: &[u8]) {
    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    names.get_or_insert_default().entry(hash).or_insert_with(|| name(code).map_or("", |name| &*Box::leak(Box::<str>::from(name))));
}

/// The name in a program's code, without what its compiler added.
fn name(code: &[u8]) -> Option<&str> {
    let head = &code[..code.len().min(HEAD)];
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let begins = |i: usize| STAGES.iter().any(|s| head[i..].starts_with(s.as_bytes())) && (i == 0 || !is_word(head[i - 1]) || head[i - 1] == b'_');
    (0..head.len()).filter(|&i| begins(i)).find_map(|i| {
        let word = head[i..].split(|&b| !is_word(b)).next()?;
        let name = std::str::from_utf8(word).ok()?.strip_suffix(TAIL)?;
        // (Eight digits of a sum of its source.)
        Some(match name.rsplit_once('_') {
            Some((name, sum)) if sum.len() == 8 && sum.bytes().all(|b| b.is_ascii_hexdigit()) => name,
            _ => name,
        })
    })
}

/// What a pipeline of these programs is called: by the first whose name says what it is for, else by the first that has one. ("": none has.)
pub(super) fn title(programs: impl IntoIterator<Item = Option<u64>>) -> &'static str {
    let names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(names) = names.as_ref() else { return "" };
    let all: Vec<&'static str> = programs.into_iter().flatten().filter_map(|hash| names.get(&hash).copied()).filter(|name| !name.is_empty()).collect();
    all.iter().find(|name| of_program(name) != OTHER).or(all.first()).copied().unwrap_or("")
}

/// Those of the programs [`met`] so far whose name is `one`, in the order of their hashes. (Whatever `one` does, it does it with the names' lock held.)
pub(super) fn known(one: impl Fn(&str) -> bool) -> Vec<u64> {
    let names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    let mut all: Vec<u64> = names.iter().flatten().filter(|(_, name)| one(name)).map(|(&hash, _)| hash).collect();
    all.sort_unstable();
    all
}

/// What a program of this name is for.
pub(super) fn of_program(name: &str) -> &'static str {
    let dispatched = name.starts_with(STAGES[0]);
    WORDS.iter().find(|(what, words)| (dispatched || *what != BEFORE) && words.iter().any(|word| name.contains(word))).map_or(OTHER, |(what, _)| *what)
}

/// What work is for that the clock has under this name; and what of it that is, in short.
pub(super) fn of_work(name: &str) -> (&'static str, &str) {
    if let Some(rest) = name.strip_prefix("pass [").and_then(|s| s.strip_suffix(']')) {
        let sub = rest.rsplit(" | ").next().unwrap_or(rest);
        return (of_subpass(sub), rest);
    }
    if let Some(part) = name.strip_prefix("our own: ") {
        let upscales = ["DLSS", "Ray Reconstruction", "FSR or XeSS", "sharpening"].contains(&part);
        return (if upscales { UPSCALER } else { OWN }, part);
    }
    if let Some(program) = name.split(' ').find(|word| STAGES.iter().any(|s| word.starts_with(s))) {
        return (of_program(program), program);
    }
    // (In parts: `clock::in_parts`.)
    if name.starts_with("structures for rays: ") {
        return (BUILDS, name);
    }
    if name.starts_with("copies: ") || name.starts_with("clears: ") {
        return (COPIES, name);
    }
    let what = match name {
        "lists of our own" => OWN,
        "structures for rays" => BUILDS,
        "copies" | "clears" | "back to the layouts between lists" | "rows for the title's processor" => COPIES,
        _ => OTHER,
    };
    (what, name)
}

/// Semantic sub-pass of a draw for pass-grouped timing (`XIAOHU_NATIVE_PC_RENDER_TIMES=3`).
pub(super) fn draw_pass(title: &str, phase: Option<u32>, depth_only: bool) -> &'static str {
    if depth_only {
        if matches!(phase, Some(21..=26 | 46..=48)) {
            return "shadows";
        }
        if phase == Some(65) {
            return "depth";
        }
    }
    match of_program(title) {
        SHADOWS => "shadows",
        WATER => "water",
        THROUGH => "glass/transparent",
        AIR => "sky/air",
        REFLECTIONS => "reflections",
        LIGHT => "lighting",
        AROUND => "gi/probes",
        AFTER => "post/bloom/dof",
        INTERFACE => "interface",
        THINGS => {
            if has_any(title, &["Foliage", "Tree", "Grass", "Leaf", "Leaves", "Bark", "Plant", "Octa", "Imposter"]) {
                "foliage"
            } else if has_any(title, &["Vehicle", "Car", "Livery", "Wheel", "Tyre", "Windshield"]) {
                "vehicles"
            } else if has_any(title, &["Ped", "Hair", "Skin", "Cloth", "Face", "Eye"]) {
                "peds"
            } else if has_any(title, &["Terrain", "Road", "Landscape", "Ground"]) {
                "terrain"
            } else if has_any(title, &["Decal", "Weathering", "Trail"]) {
                "decals"
            } else if has_any(title, &["Prop", "Cable", "Rope", "Decoration"]) {
                "props"
            } else if depth_only || has_any(title, &["Depth", "Prepass"]) {
                "depth"
            } else {
                "world/opaque"
            }
        }
        _ => pass_of_phase(phase, depth_only, false),
    }
}

/// Semantic sub-pass of a compute dispatch for pass-grouped timing (`XIAOHU_NATIVE_PC_RENDER_TIMES=3`).
pub(super) fn compute_pass(title: &str, phase: Option<u32>) -> &'static str {
    match of_program(title) {
        BEFORE => {
            if has_any(title, &["BatchCull", "Meshlet", "Imposter"]) {
                "cull/meshlets"
            } else if has_any(title, &["DepthPyramid", "MinMax"]) {
                "depth pyramid"
            } else if has_any(title, &["Skin", "Strand", "Hair", "Operation", "Technique", "Pose", "Blendshape", "Morphable", "Collision", "Projection"]) {
                "skin/hair/face"
            } else {
                "before/other"
            }
        }
        AROUND => "gi/probes",
        REFLECTIONS => "rt reflections",
        SHADOWS => "rt/tiled shadows",
        LIGHT => "direct lighting",
        AIR => "volumetrics/sky",
        WATER => "water sim",
        THROUGH => "particles/alpha",
        AFTER => {
            if has_any(title, &["Bloom", "Glare", "Flare", "Gaussian", "BilateralBlur", "SingleDrawBlur"]) {
                "bloom"
            } else if has_any(title, &["DOF", "CoC", "MotionBlur", "Autofocus"]) {
                "dof/motion"
            } else {
                "post/tonemap"
            }
        }
        INTERFACE => "interface",
        THINGS => "world/compute",
        _ => pass_of_phase(phase, false, true),
    }
}

/// Whether a draw is of something with holes in its texture (leaves, fences, nets) into one of the two far maps of the sun's four.
/// (The engine's phases 23 to 26 are the maps, the nearest first. Without the hook that says the phase there is none, and nothing is left out.)
pub(super) fn is_far_cutout(title: &str, phase: Option<u32>) -> bool {
    matches!(phase, Some(25 | 26)) && title.contains("CascadeShadows_") && title.ends_with("exture")
}

/// Warm-up frames before alternating half-rate passes may rest, so every target and ping-pong slot is populated first.
const REST_WARMUP: u64 = 120;

/// Alternating two-frame rest window (2 frames run, 2 frames rest = 50% skipped after [`REST_WARMUP`]).
/// A 2-on / 2-off cadence updates both even and odd frames so 2-slot and 3-slot ping-pong targets stay fresh.
#[inline]
pub(super) fn rest_window(frame: u64) -> bool {
    frame >= REST_WARMUP && ((frame / 2) & 1) == 1
}

/// Whether a compute dispatch in phase 15 (`scene, post effects`) is part of the bloom chain or bilateral luminance pyramid (`POST_REST`).
/// Never matches `PS_Composite`, LUT baking, or exposure histograms.
pub(super) fn post_compute_rests(title: &str, phase: Option<u32>) -> bool {
    phase == Some(15) && (compute_pass(title, phase) == "bloom" || title.contains("LuminanceBilateral"))
}

/// Whether a draw in phase 15 (`scene, post effects`) is part of the Gaussian luminance pyramid (`POST_REST`).
pub(super) fn post_draw_rests(title: &str, phase: Option<u32>) -> bool {
    phase == Some(15) && title.contains("GaussianPyramid")
}

/// Whether a compute dispatch in phase 36 (`sky and environment prepass`) or phase 18 (`reflection map`) is an explicitly named sky/cloud/atmosphere
/// prepass shader: which of them may rest says `engine/sky_rest.rs`. Excludes skinning, culling, GI probes, unnamed shaders, phase 11
/// (`scene, water`, handled by `FOG_REST`), and the 3D wind-field shaders that run in phase 36 when the second queue is off.
pub(super) fn is_of_the_sky(title: &str, phase: Option<u32>) -> bool {
    matches!(phase, Some(18 | 36))
        && of_program(title) == AIR
        && !has_any(title, &["WindField", "GlobalWind", "BoundaryIndirection"])
}

fn has_any(name: &str, words: &[&str]) -> bool {
    words.iter().any(|w| name.contains(w))
}

/// Fallback sub-pass from the engine's render phase when a program has no name or matched nothing.
fn pass_of_phase(phase: Option<u32>, depth_only: bool, compute: bool) -> &'static str {
    match phase {
        Some(21..=26 | 46..=48) => if compute { "rt/tiled shadows" } else { "shadows" },
        Some(65) => if compute { "depth pyramid" } else { "depth" },
        Some(74) => "decals",
        Some(9 | 76 | 77) => "foliage",
        Some(38 | 79) => "peds",
        Some(33 | 34) => "terrain",
        Some(35 | 66 | 67 | 69 | 70 | 73 | 78 | 82) => {
            if compute { "cull/meshlets" } else if depth_only { "depth" } else { "world/opaque" }
        }
        Some(45) => "cull/meshlets",
        Some(11 | 17) => if compute { "water sim" } else { "water" },
        Some(15 | 59) => if compute { "post/tonemap" } else { "post/bloom/dof" },
        Some(18 | 43) => if compute { "rt reflections" } else { "reflections" },
        Some(19) => "gi/probes",
        Some(1) => if compute { "direct lighting" } else { "lighting" },
        Some(36 | 40 | 41) => if compute { "volumetrics/sky" } else { "sky/air" },
        Some(2 | 6 | 29..=31) => "interface",
        _ => if depth_only { "depth" } else { "other" },
    }
}

fn of_subpass(sub: &str) -> &'static str {
    match sub {
        "foliage" | "vehicles" | "peds" | "terrain" | "decals" | "props" | "depth" | "world/opaque" | "world/compute" => THINGS,
        "shadows" | "rt/tiled shadows" => SHADOWS,
        "gi/probes" => AROUND,
        "reflections" | "rt reflections" => REFLECTIONS,
        "lighting" | "direct lighting" => LIGHT,
        "sky/air" | "volumetrics/sky" => AIR,
        "water" | "water sim" => WATER,
        "glass/transparent" | "particles/alpha" => THROUGH,
        "bloom" | "dof/motion" | "post/tonemap" | "post/bloom/dof" => AFTER,
        "cull/meshlets" | "depth pyramid" | "skin/hair/face" | "before/other" => BEFORE,
        "interface" => INTERFACE,
        _ => OTHER,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn far_cutouts_are_those_with_a_texture_in_the_two_far_maps() {
        for title in ["MSNC_VS_CascadeShadows_drawskinnedTexture", "MS_VS_CascadeShadows_drawTexture", "MST_DS_CascadeShadows_PNTriTexture", "PS_CascadeShadows_texture"] {
            assert_eq!((21..=27).filter(|&phase| is_far_cutout(title, Some(phase))).collect::<Vec<_>>(), [25, 26], "{title}");
            assert!(!is_far_cutout(title, None), "{title}");
        }
        for title in ["MS_VS_CascadeShadows_draw", "MSNC_VS_CascadeShadows_drawskinned", "PS_DeferredTexture", ""] {
            assert!(!is_far_cutout(title, Some(26)), "{title}");
        }
    }

    #[test]
    fn programs_are_found_again_by_name() {
        // (Hashes and a name of no program there is: the names are the whole process's.)
        for (hash, text) in [(0x7e57_0002, "CS_NoSuchThing_B_Wrapped"), (0x7e57_0001, "CS_NoSuchThing_A_Wrapped"), (0x7e57_0003, "CS_OtherNoSuchThing_Wrapped")] {
            met(hash, text.as_bytes());
        }
        assert_eq!(known(|name| name.starts_with("CS_NoSuchThing")), [0x7e57_0001, 0x7e57_0002]);
        assert!(known(|name| name.starts_with("CS_NobodyMetThis")).is_empty());
    }

    #[test]
    fn a_programs_name_is_found_in_its_code() {
        let code = |text: &str| [&b"DXBC\x01\x02 PSV0 xCS_no CS_THREADS\0"[..], text.as_bytes(), b"\0\x07rest"].concat();
        assert_eq!(name(&code("CS_FinalGather_0_1_1_0_a1d0fa7d_Wrapped")), Some("CS_FinalGather_0_1_1_0"));
        assert_eq!(name(&code("MS_VS_Transform_eb34a03f_Wrapped")), Some("MS_VS_Transform"));
        // Without a sum, and with what is none.
        assert_eq!([name(&code("PS_Blit_Wrapped")), name(&code("PS_Blit_Position_Wrapped"))], [Some("PS_Blit"), Some("PS_Blit_Position")]);
        assert_eq!([name(&code("nothing")), name(b""), name(b"CS"), name(b"CS_")], [None; 4]);
        // Too far in, and at the very end of what is looked at.
        let far = [vec![0; HEAD], code("CS_Copy_00000000_Wrapped")].concat();
        assert_eq!(name(&far), None);
        let cut = [vec![0; HEAD - 9], b"CS_Copy_00000000_Wrapped".to_vec()].concat();
        assert_eq!(name(&cut), None);
    }

    #[test]
    fn names_say_what_programs_are_for() {
        for (name, what) in [
            ("CS_FinalGather_0_1_1_0", AROUND),
            ("CS_ScreenProbes_TemporalResolve_ReflectiveCaustics", AROUND),
            ("CS_IrradianceCache_GenerateShadowTraceArgs", AROUND),
            ("CS_ShadowRenderTiledCascades", SHADOWS),
            ("CS_GenerateShadowMasks_Checkerboard_NoHair", SHADOWS),
            ("MS_VS_CascadeShadows_draw", SHADOWS),
            ("CS_RaytraceVBuffer_RayBinning_ShaderBinning_Mixed_WithFar", REFLECTIONS),
            ("CS_RaytracingResolve", REFLECTIONS),
            ("CS_TemporalResolve2_Opaque_FrameStatistics", REFLECTIONS),
            ("PS_MirrorReflectionTextured_Eight", REFLECTIONS),
            ("CS_Gather_Classified_3", AIR),
            ("CS_GatherRaymarchedLocalLightsClassified16", AIR),
            ("CS_ApplyDiffusionInScattering_HeatHaze", AIR),
            ("CS_InverseFFT_X", WATER),
            ("CS_CalcPatchErrorHints5x5", WATER),
            ("PS_BreakableGlass_CrackEdge", THROUGH),
            ("CS_UpdateParticles", THROUGH),
            ("CS_PedStandardSkinning_8", BEFORE),
            ("CS_BatchCullMeshlets", BEFORE),
            ("CS_SiluOperation", BEFORE),
            ("MS_VS_TransformSkinD", THINGS),
            ("PS_DeferredTextured", THINGS),
            ("PS_TiledWeathering_WEATHERING_TILETYPE_ID_WET", THINGS),
            ("PS_PBR_MATERIAL_STANDARD_WETNESS", LIGHT),
            ("CS_GenerateMaterialMasks", LIGHT),
            ("CS_BloomDownsampleKaris", AFTER),
            ("CS_SceneColorTemporalResolveDualOutput", AFTER),
            ("PS_MinimapDraw", INTERFACE),
            ("PS_draw", OTHER),
        ] {
            assert_eq!(of_program(name), what, "{name}");
        }
    }

    #[test]
    fn work_is_told_apart_by_what_the_clock_calls_it() {
        for (name, what) in [
            ("cs=34fb51b8a0312e82 CS_ScreenProbes_TemporalResolve", (AROUND, "CS_ScreenProbes_TemporalResolve")),
            ("draws PS_DeferredTextured to [tex4:Target tex7:Depth]", (THINGS, "PS_DeferredTextured")),
            ("draws vs=0123456789abcdef PS_draw to []", (OTHER, "PS_draw")),
            ("draws to [tex4:Target]", (OTHER, "draws to [tex4:Target]")),
            ("our own: Ray Reconstruction", (UPSCALER, "Ray Reconstruction")),
            ("our own: guides", (OWN, "guides")),
            ("structures for rays", (BUILDS, "structures for rays")),
            ("copies", (COPIES, "copies")),
            ("structures for rays: of instances", (BUILDS, "structures for rays: of instances")),
            ("copies: 1704x960 f41 <- 1704x960 f41", (COPIES, "copies: 1704x960 f41 <- 1704x960 f41")),
            // (With the census of clears: `clear_census.rs`.)
            ("clears", (COPIES, "clears")),
            ("clears: 2560x1440 f10 to 0,0,0,0, fast", (COPIES, "clears: 2560x1440 f10 to 0,0,0,0, fast")),
            ("cs=0123456789abcdef", (OTHER, "cs=0123456789abcdef")),
        ] {
            assert_eq!(of_work(name), what);
        }
    }

    #[test]
    fn a_pipeline_is_called_by_the_program_that_says_most() {
        let code = |name: &str| format!("DXBC\0{name}_00000000_Wrapped\0").into_bytes();
        let all = [(0xb15_0001, "PS_draw"), (0xb15_0002, "MS_VS_CascadeShadows_draw"), (0xb15_0003, "PS_shadow")];
        all.iter().for_each(|(hash, name)| met(*hash, &code(name)));
        met(0xb15_0004, b"no name");
        assert_eq!(title([None, Some(0xb15_0001), Some(0xb15_0002)]), "MS_VS_CascadeShadows_draw");
        assert_eq!(title([Some(0xb15_0004), Some(0xb15_0003), Some(0xb15_0001)]), "PS_shadow");
        assert_eq!([title([Some(0xb15_0004)]), title([Some(0xb15_0005)]), title([None])], [""; 3]);
        // The first name stays.
        met(0xb15_0001, &code("PS_another"));
        assert_eq!(title([Some(0xb15_0001)]), "PS_draw");
    }

    #[test]
    fn pass_names_and_missed_programs_are_classified() {
        let code = |text: &str| [&b"DXBC\0"[..], text.as_bytes(), b"\0"].concat();
        assert_eq!(name(&code("DS_CascadeShadows_PNTriTexture_12345678_Wrapped")), Some("DS_CascadeShadows_PNTriTexture"));
        assert_eq!(name(&code("ptfx_CS_lightAtlas_Sprite_7939318e_Wrapped")), Some("CS_lightAtlas_Sprite"));
        assert_eq!(of_program("PS_shadow_alphathreshold"), SHADOWS);
        assert_eq!(of_program("PS_Transmission_alphathreshold_mv_uvdistort"), THROUGH);
        assert_eq!(of_program("CS_TransmissionVolumetrics_Tiled"), AIR);
        assert_eq!(of_program("CS_VirtualTable_SortJobs"), REFLECTIONS);
        assert_eq!(of_program("CS_ShadeAlpha"), THROUGH);
        assert_eq!(of_program("PS_PassthroughCopy"), AFTER);
        assert_eq!(draw_pass("PS_PropFoliageDeferredTo_GBuffer", Some(76), false), "foliage");
        assert_eq!(draw_pass("", Some(25), true), "shadows");
        assert_eq!(draw_pass("PS_DeferredTextured", Some(65), true), "depth");
        assert_eq!(compute_pass("CS_BatchCullMeshlets", Some(67)), "cull/meshlets");
        assert_eq!(compute_pass("CS_BloomDownsampleKaris", Some(15)), "bloom");
        assert_eq!(
            of_work("pass [g-buffer, opaque | 6RT+D 1704x960 | vehicles]"),
            (THINGS, "g-buffer, opaque | 6RT+D 1704x960 | vehicles"),
        );
    }

    #[test]
    fn rest_window_warms_up_halves_rate_and_hits_all_ping_pong_slots() {
        assert!((0..REST_WARMUP).all(|f| !rest_window(f)));
        let run: Vec<u64> = (REST_WARMUP..REST_WARMUP + 24).filter(|&f| !rest_window(f)).collect();
        assert_eq!(run.len(), 12, "exact 50% run rate");
        assert!((0..2).all(|m| run.iter().any(|&f| f % 2 == m)), "hits both mod-2 slots");
        assert!((0..3).all(|m| run.iter().any(|&f| f % 3 == m)), "hits all three mod-3 slots");
    }

    #[test]
    fn post_and_sky_rest_filters_match_only_intended_passes() {
        // Post compute: bloom + bilateral luminance in phase 15 only.
        assert!(post_compute_rests("CS_BloomDownsampleKaris", Some(15)));
        assert!(post_compute_rests("CS_ComputeLuminanceBilateralGrid", Some(15)));
        assert!(!post_compute_rests("CS_BloomDownsampleKaris", Some(1)));
        assert!(!post_compute_rests("CS_LUT3DBakeColorGradingAdjustments", Some(15)));
        assert!(!post_compute_rests("CS_ExposureHistogram", Some(15)));
        assert!(!post_compute_rests("", Some(15)));
        // Post draw: Gaussian pyramid only, never composite or blit.
        assert!(post_draw_rests("PS_GaussianPyramidAnalysis", Some(15)));
        assert!(!post_draw_rests("PS_Composite", Some(15)));
        assert!(!post_draw_rests("PS_BlitColour", Some(15)));
        // Sky prepass compute: named AIR shaders in phases 36 and 18 only.
        assert!(is_of_the_sky("CS_CloudDensityField", Some(36)));
        assert!(is_of_the_sky("CS_SkyTransmittanceLut", Some(18)));
        assert!(!is_of_the_sky("CS_Gather_Classified_2", Some(11)));
        assert!(!is_of_the_sky("CS_InterpolateStrands", Some(36)));
        assert!(!is_of_the_sky("CS_BatchCullMeshlets", Some(36)));
        assert!(!is_of_the_sky("CS_ScreenProbes_TemporalResolve", Some(18)));
        assert!(!is_of_the_sky("CS_ApplyAeroWakesToWindField", Some(36)));
        assert!(!is_of_the_sky("CS_GenerateBoundaryIndirectionPerCell", Some(36)));
        assert!(!is_of_the_sky("CS_CopyLatestWindFieldForRenderingWithSmooth", Some(36)));
        assert!(!is_of_the_sky("CS_UpdateGlobalWind", Some(36)));
        assert!(!is_of_the_sky("", Some(36)));
    }
}
