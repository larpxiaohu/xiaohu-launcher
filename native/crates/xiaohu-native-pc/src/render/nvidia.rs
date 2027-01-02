//! The forms an NVIDIA card's pack has beside the usual ones, and when a pipeline takes them (`docs/PC_RENDER.md`, "For NVIDIA's cards"). The pack maker
//! says what they are (`xiaohu_native_pack`, `nvidia.rs`).
//!
//! | switch | what | in the translating engine, RTX 4070 |
//! |---|---|---|
//! | `XIAOHU_NATIVE_GROUND_PLANTS` | the ground's grass and small plants: [`GROUND`]. Off by itself here, where the translation is faster ([`Asked::by_itself`]) | with the next -0.18 ms in the city, about -1.2 in a meadow |
//! | `XIAOHU_NATIVE_BONED_THINGS` | things that hang on bones, vehicles among them: [`BONED`] | see above |
//! | `XIAOHU_NATIVE_LEAVES` | trees and bushes: [`LEAVES`] | -0.21 ms in the city |
//! | `XIAOHU_NATIVE_WIDE_LOADS` | the wide builds: `1` where the engine runs one of ours anyway, `all` also where it runs a translation | -0.35 to -0.5 ms for sixty |
//! | `XIAOHU_NATIVE_LIGHT_FORMS` | off by itself: compute programs of the light written anew, the same bits on made-up data: [`LIGHT`] | not measured |
//! | `XIAOHU_NATIVE_FOG_MARCH` | by itself on an RTX 20, 30 and 40 ([`fog_by_itself`]), else off: the march through fog, air and clouds with a step's reads asked for together: [`FOG`] | 28 to 41 % less time for the two of a clear day against the older texts, outside the game; in Native 0.342 ms and not 0.538 (1 Jan 2027, parked); the others: not measured |
//! | `XIAOHU_NATIVE_RAY_JOBS` | off by itself: the lists of rays and of places to light made by a whole group, not by a thread or two: [`RAY_JOBS`] | not measured |
//! | `XIAOHU_NATIVE_SKIP_HIDDEN`, `XIAOHU_NATIVE_SKIP_HIDDEN_PLANTS` | off by itself: groups of triangles that this frame's own depth hides are left out by a closer test: [`HIDDEN`] | -0.1 to -0.2 ms, both -0.3 to -0.4 while turning |
//! | `XIAOHU_NATIVE_MESH_TRIM` | off by itself: mesh programs without what their pixel program does not read ([`super::meshtrim`]) | not measured |
//! | `XIAOHU_NATIVE_WIDE_PAIRS` | off by itself: the wide builds of ours for a pair too (leaves; with the next the ground and things on bones) | never compared |
//! | `XIAOHU_NATIVE_PAIR_PACK` | off by itself: 16-bit values two in a number between a mesh and a pixel program | -0.15 ms in the city |
//! | `XIAOHU_NATIVE_GRASS_NEAR` | off by itself, and seen: the ground's plants thin out and end at a distance ([`plants_near`]) | not measured |
//! | `XIAOHU_NATIVE_GROUP_VOTE` | off by itself: groups of plants on bones that lie past one side of the picture, however the wind blows, are not drawn ([`votes`]) | too little to be seen in the city; two of five groups go |
//! | `XIAOHU_NATIVE_FAR_LEAVES` | off by itself, and seen: from 20 to 60 m on trees and bushes lose a share of their leaves, and the others grow ([`far_leaves`]) | not measured |
//! | `XIAOHU_NATIVE_SHORT_LEAVES` | off by itself: 32-thread short-chain mesh program for skinned leaves (`89a622617919c92a`), same bits (`super::renewed`) | not measured |
//! | `XIAOHU_NATIVE_AS_TRANSLATED` | off by itself: the programs it names run as the translation makes them, although there are ones of ours: [`Kept`] | not measured |
//!
//! All others but the ground's plants are on by themselves with an NVIDIA card (`0` turns one off) and nothing with another: neither has such a card's pack
//! the forms, nor is one looked for.
//! Which form a pipeline has is part of the name it is kept under, so a switch costs its own pipelines alone.
//!
//! `XIAOHU_NATIVE_WIDE_LOADS=<hash>,<hash>` is `1` and these programs of `all` besides: for those that were found to be faster.
//!
//! `all` is not the default: the translation has its views in the root signature already, and nobody has measured the two against each other.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

use super::desc::Stage;
use super::pack::{Code, Pack, Program};
use super::values;

const NVIDIA: u32 = 0x10de;

/// The mesh programs of the ground cover.
const GROUND: [u64; 2] = [0xa6a6_702e_5c2a_8ba9, 0xdf4b_2c77_98c1_4c90];
/// Their switch. Where nobody says it they are the translation's ([`Asked::by_itself`]).
const GROUND_SWITCH: &str = "XIAOHU_NATIVE_GROUND_PLANTS";
/// Those of things on one bone a corner, and on up to four.
const BONED: [u64; 2] = [0x0a2e_a81c_a59d_6510, 0x29f7_805f_fefc_2e63];
/// Those of trees and bushes, each with the pixel programs it stands before.
const LEAVES: [(u64, &[u64]); 4] = [
    (0xadc5_c689_b055_2cc2, &[0x64ea_0f34_28db_6a24, WITH_ITS_PAIR]),
    (0x89a6_2261_7919_c92a, &[0x6539_386a_badf_88c7]),
    (0x9037_76ba_469c_8bac, &[0x47ec_4323_5084_505f]),
    (0xfe66_0f2d_6d57_de76, &[0xb0e2_93b1_b8fa_5a77]),
];
/// The one of those pixel programs that does what the translation does, and is there for its pair alone.
const WITH_ITS_PAIR: u64 = 0xd3bf_7d8d_c468_a3d7;
/// The skinned-leaf mesh program whose 32-thread short-chain forms live in [`super::renewed`].
const SHORT_LEAVES_MESH: u64 = LEAVES[1].0;
/// Rigid and skinned leaf pixel programs whose bit-exact early-out forms live in [`super::renewed`].
const LEAF_PIXELS_EARLY: [u64; 2] = [0x64ea_0f34_28db_6a24, 0x6539_386a_badf_88c7];
/// Rigid and skinned trunk pixel programs whose bit-exact dry-day forms live in [`super::renewed`].
const TRUNK_PIXELS_DRY: [u64; 2] = [0x47ec_4323_5084_505f, 0xb0e2_93b1_b8fa_5a77];
/// Rigid and skinned trunk mesh programs whose far-wind & wave-uniform forms live in [`super::renewed`].
const TRUNK_MESHES_WIND: [u64; 2] = [0x9037_76ba_469c_8bac, 0xfe66_0f2d_6d57_de76];
/// The mesh programs of cars that stood in the g-buffer's times on an RTX 4070, near ones first: what is dearest there, and what grows most where the
/// g-buffer does. By [`super::meshtrim`]'s rule the first two leave room for one group of 128 corners (53 numbers a corner), and for two with their halves
/// two in a number (about 40). The two behind them come to three only if what nobody reads goes too (31 numbers): hence both for whoever is named.
const CARS: [u64; 10] = [
    0xfd08_d25a_8c75_5b78, 0x18bb_b989_c875_c8fb, BONED[0], BONED[1], 0xba98_65c7_1b8d_1947, 0xb683_7618_1e9c_8b2f, 0x867e_5203_05f7_03b2,
    0xe59d_263e_a2af_2987, 0x5114_3b3b_48a0_06c2, 0x674e_860f_9713_b8ce,
];
/// Those of people, by the same times.
const PEOPLE: [u64; 8] = [
    0xef54_0905_3e14_aa82, 0xf841_ad74_ec6e_7367, 0x4ee6_e34d_8e00_8c63, 0x5bd9_5fde_c765_c0d6, 0x41b1_fbed_3ee9_b8ff, 0x093c_6454_6c55_554e,
    0xa657_e35d_dede_6595, 0xf1b5_cf2c_a893_5bc7,
];
/// The compute programs of ours the pack's usual form is, that have a wide build.
const BASE: [u64; 12] = [
    0x0273_7aba_304c_298a, 0x3adb_6fc8_6da1_1a5b, 0x3d12_1c93_c7f9_a057, 0x47c4_6db3_87f3_0d7e, 0x559d_9f01_84e1_5fe3, 0x5f13_c955_0dc4_ab39,
    0x645f_9200_02a6_a43f, 0xbe1e_7049_f0bd_75d0, 0xbe59_cd59_3738_e557, 0xc446_97c4_f620_d86e, 0xcaf9_6a32_2914_5fa6, 0xe4a9_f58e_3acf_cf7b,
];
/// Compute programs written anew that bind what the translation does. They were run beside it on made-up data and left the same bits: the tiles the sun
/// lights, a step of the greatest value by tiles, and the air that shimmers laid over the picture. All three on an RTX 4070.
const LIGHT: [u64; 3] = [0x2f03_a2df_1050_3cef, 0x5c62_24a6_bc3a_4066, 0x731a_3917_1b56_8298];

/// What puts rays into lists of 32 (the probes' and the reflections'), and what sorts the places to light by their kind. The translation has one to four
/// threads at the lists, and one group at the sorting, while the card stands empty behind them. The same bytes as the translation's in the translating
/// engine, on made-up data; of the sorted list the same places in the same ranges, whose order within a range the card makes with either.
const RAY_JOBS: [u64; 3] = [0x2809_db6c_31de_483d, 0x9d1d_228b_02e5_6a96, 0xb131_7a69_b110_72be];

/// The march through fog, air and clouds. The title reads a texture, waits, and reads the next; ours asks for all of a step together. Each value is that of
/// the title's program but for its last digits (sums are fused elsewhere).
///
/// The title has 32 programs of it (`CS_Gather_Classified_<n>`), and which run is up to the weather: 1 in the number is the scene's fog volumes, 2 the
/// clouds, 4 the closed sheet of a dull or rainy sky, 8 haze by height, 16 nothing but another list of tiles. These are the sixteen with clouds, by their
/// number: 2, 3 (a clear day), 6, 7, 10, 11, 14, 15, 18, 19, 22, 23 (rain), 26, 27, 30, 31.
const FOG: [u64; 16] = [
    0x8bbc_bda6_008e_aa37, 0x915e_d81e_a580_a276, 0xdf3a_ef23_e6df_0b24, 0x90f6_6a7c_e8cd_6085, 0xce30_cb33_0ef3_4306, 0x919b_afe0_17d5_9512,
    0xb307_7d23_eaff_71b8, 0x037b_a4fa_5aec_bf89, 0x776d_835d_a5ff_a646, 0x87df_9971_1607_dd60, 0x481d_8caa_494c_661c, 0xa764_02b7_1586_13cf,
    0xe500_8781_a83e_9e6d, 0x5d31_643f_fcd8_4085, 0xede5_9e0c_382b_d4d9, 0x0a4e_ca09_cad1_51c0,
];

/// The title's programs that choose the mesh groups to draw, with a closer test behind the title's own: those of single objects (props, houses, cars), and
/// those of what is drawn in batches (trees, plants, the distant city). Neither keeps a group the title leaves out, and both ask the depth this very frame
/// has drawn first. A leaf the wind takes out of its group's sphere is what the cube of the title's test forgives and this one does not: so the second has a
/// switch of its own.
///
/// Of plants the second reaches the rigid ones alone (`adc5c689b0552cc2`, `903776ba469c8bac`): only their mesh programs go by the list it writes. Those on
/// bones ([`VOTING`]) and the ground's ([`GROUND`]) run every group of every plant that is left, and no program asks whether the depth hides one
/// of these groups. (Of a plant as a whole the title's programs before them can ask it: [`super::grass_depth`].)
const HIDDEN: [u64; 2] = [0x3b47_1c12_2be7_9b3e, 0x4fb4_1636_9fc5_0b6e];

/// The mesh programs whose builds that ask have their groups vote ([`votes`]).
const VOTING: [u64; 2] = [0x89a6_2261_7919_c92a, 0xfe66_0f2d_6d57_de76];

/// The mesh programs whose builds that ask leave out a share of a far plant's leaves ([`far_leaves`]), and the pixel programs they are pairs with. Those have
/// such builds as well: a pair hands the plant's fade on as a byte, which cannot say that the other leaves grow, so these two send it as a number of its own.
const FEWER: [u64; 5] = [0xadc5_c689_b055_2cc2, 0x64ea_0f34_28db_6a24, WITH_ITS_PAIR, 0x89a6_2261_7919_c92a, 0x6539_386a_badf_88c7];

/// Which wide builds are taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wide {
    No,
    Ours,
    /// Those, and of the others these.
    Also(&'static [u64]),
    All,
}

impl Wide {
    /// Whether the wide build of a program of no group is taken.
    fn takes(self, hash: u64) -> bool {
        match self {
            Wide::No => false,
            Wide::Ours => BASE.contains(&hash),
            Wide::Also(others) => BASE.contains(&hash) || others.contains(&hash),
            Wide::All => true,
        }
    }

    /// The programs a word names: hashes of 16 digits with commas between. None: it is another word.
    fn named(word: &str) -> Option<Wide> {
        let hash = |one: &str| (one.len() == 16).then(|| u64::from_str_radix(one, 16).ok()).flatten();
        let all: Vec<u64> = word.split(',').map(|one| hash(one.trim())).collect::<Option<_>>()?;
        // (Asked once in a run.)
        Some(Wide::Also(all.leak()))
    }
}

/// Which mesh programs hand their halves on two in a number, each with the pixel program behind it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pairs {
    No,
    /// These, by hash. They go without what their pixel program does not read as well ([`super::meshtrim`]), and with a wide build of the pair where they
    /// would have one alone: the three together are what fits one group more, and only so few pipelines are compiled anew.
    Of(&'static [u64]),
    /// Every one that has such a form, and nothing else of that.
    All,
}

/// (Part of [`key`]: none and all are the words they were before some could be named, or every player's pipelines would be looked through again.)
impl std::fmt::Debug for Pairs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Pairs::No => f.write_str("false"),
            Pairs::All => f.write_str("true"),
            Pairs::Of(some) => write!(f, "{some:x?}"),
        }
    }
}

impl Pairs {
    fn takes(self, mesh: u64) -> bool {
        self == Pairs::All || self.names(mesh)
    }

    /// Whether `mesh` was asked for by itself or with its kind.
    fn names(self, mesh: u64) -> bool {
        matches!(self, Pairs::Of(some) if some.contains(&mesh))
    }

    /// `cars`, `people` and hashes of 16 digits, with commas between. Anything else is nothing: no half of a list.
    fn named(word: &str) -> Pairs {
        let mut all = Vec::new();
        for one in word.split(',').map(str::trim) {
            match one {
                "cars" => all.extend(CARS),
                "people" => all.extend(PEOPLE),
                hash if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => all.extend(u64::from_str_radix(hash, 16)),
                _ => return Pairs::No,
            }
        }
        // (In one order, whatever they were said in: what is asked for is part of a name, [`key`].)
        all.sort_unstable();
        all.dedup();
        Pairs::Of(all.leak())
    }
}

/// The programs that run as the translation makes them although there are ones of ours. Ours were written for the translating engine and measured there: their
/// views are looked up in lists for each corner and each pixel. The translation has them in the root signature here.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Kept(&'static [u64]);

/// (Part of [`key`].)
impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:x?}", self.0)
    }
}

impl Kept {
    /// `leaf-pixels` (the pixel programs of [`LEAVES`]), `leaves` (their mesh programs too), `ground`, `boned` and hashes of 16 digits, with commas between.
    /// Anything else is nothing: no half of a list.
    fn named(word: &str) -> Kept {
        let pixels = || LEAVES.iter().flat_map(|(_, pixels)| pixels.iter().copied());
        let mut all = Vec::new();
        for one in word.split(',').map(str::trim) {
            match one {
                "leaf-pixels" => all.extend(pixels()),
                "leaves" => all.extend(pixels().chain(LEAVES.map(|(mesh, _)| mesh))),
                "ground" => all.extend(GROUND),
                "boned" => all.extend(BONED),
                hash if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => all.extend(u64::from_str_radix(hash, 16)),
                _ => return Kept(&[]),
            }
        }
        // (In one order, whatever they were said in: what is asked for is part of a name, [`key`].)
        all.sort_unstable();
        all.dedup();
        Kept(all.leak())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Asked {
    ground: bool,
    boned: bool,
    leaves: bool,
    light: bool,
    rays: bool,
    /// Ours in the place of [`HIDDEN`]. Whether they ask once more says [`closer`].
    hidden: [bool; 2],
    /// The builds of [`GROUND`] that ask how far to draw ([`plants_near`]), and those of [`VOTING`] that ask whether to vote ([`votes`]). Without these
    /// two the builds that ask nothing run, so a player who wants neither pays for neither.
    near: bool,
    votes: bool,
    /// The same of [`FEWER`].
    fewer: bool,
    fog: bool,
    wide: Wide,
    wide_pairs: bool,
    pairs: Pairs,
    trim: bool,
    /// 32-thread short-chain mesh forms for [`SHORT_LEAVES_MESH`] from [`super::renewed`].
    short_leaves: bool,
    /// Bit-exact early-out pixel forms for [`LEAF_PIXELS_EARLY`] from [`super::renewed`].
    leaf_pixels_fast: bool,
    /// Bit-exact dry-day pixel forms for [`TRUNK_PIXELS_DRY`] from [`super::renewed`].
    trunk_dry_fast: bool,
    /// Bit-exact far-wind & wave-uniform mesh forms for [`TRUNK_MESHES_WIND`] from [`super::renewed`].
    trunk_far_wind_fast: bool,
    /// Bit-exact far-wind & wave-uniform 128-thread mesh forms for [`SHORT_LEAVES_MESH`] (`89a62261`) from [`super::renewed`].
    leaf_far_wind_fast: bool,
    /// These are the translation's, whatever the switch of their group says.
    as_translated: Kept,
}

/// Nothing of it.
const NONE: Asked = Asked { ground: false, boned: false, leaves: false, light: false, rays: false, hidden: [false; 2], near: false, votes: false, fewer: false, fog: false, wide: Wide::No, wide_pairs: false, pairs: Pairs::No, trim: false, short_leaves: false, leaf_pixels_fast: false, trunk_dry_fast: false, trunk_far_wind_fast: false, leaf_far_wind_fast: false, as_translated: Kept(&[]) };

impl Asked {
    /// By what the environment `says`. `wine`: the wide builds were not measured there, and are taken if they are asked for alone.
    fn of(maker: u32, wine: bool, says: impl Fn(&str) -> Option<String>) -> Asked {
        if maker != NVIDIA {
            return NONE;
        }
        let word = |name: &str| says(name).map(|v| v.trim().to_ascii_lowercase()).unwrap_or_default();
        let on = |name: &str| !matches!(&*word(name), "0" | "off" | "false" | "no");
        // (Only if it is asked for, until a run has shown the same pictures with it.)
        let asked = |name: &str| matches!(&*word(name), "1" | "on" | "true" | "yes");
        // (Those that take turns in this run have to be there as well: `engine/parts.rs`.)
        let turns = word("XIAOHU_NATIVE_PC_PARTS");
        let part = |name: &str, part: &str| asked(name) || says(name).is_none() && turns.split([',', ':']).any(|p| p.trim() == part);
        // (The renewed culling programs take `OWN`'s place, so asking for them brings `OWN` in even where neither closer test is on.)
        let tiny_meshlets = says("XIAOHU_NATIVE_SMALL_MESHLETS").is_none()
            && crate::settings::optimised::parse_tiny(says(crate::settings::optimised::TINY_SOONER).as_deref(), None, None).is_some();
        let renewed = part("XIAOHU_NATIVE_CULL_READS", "cull_reads") || part("XIAOHU_NATIVE_SMALL_MESHLETS", "small_meshlets") || tiny_meshlets;
        let small_speed = part("XIAOHU_NATIVE_SMALL_PARTS_AT_SPEED", "small_parts_at_speed");
        Asked {
            ground: on("XIAOHU_NATIVE_GROUND_PLANTS"),
            boned: on("XIAOHU_NATIVE_BONED_THINGS"),
            leaves: on("XIAOHU_NATIVE_LEAVES"),
            light: asked("XIAOHU_NATIVE_LIGHT_FORMS"),
            fog: asked(FOG_SWITCH),
            rays: asked("XIAOHU_NATIVE_RAY_JOBS"),
            hidden: [
                part("XIAOHU_NATIVE_SKIP_HIDDEN", "closer_things") || renewed || small_speed,
                part("XIAOHU_NATIVE_SKIP_HIDDEN_PLANTS", "closer_plants") || renewed,
            ],
            near: part("XIAOHU_NATIVE_GRASS_NEAR", "grass_near"),
            votes: part("XIAOHU_NATIVE_GROUP_VOTE", "group_vote"),
            fewer: part("XIAOHU_NATIVE_FAR_LEAVES", "far_leaves"),
            wide: match &*word("XIAOHU_NATIVE_WIDE_LOADS") {
                "0" | "off" | "false" | "no" => Wide::No,
                "all" => Wide::All,
                "1" | "on" | "true" | "yes" => Wide::Ours,
                word => Wide::named(word).unwrap_or(if wine { Wide::No } else { Wide::Ours }),
            },
            wide_pairs: asked("XIAOHU_NATIVE_WIDE_PAIRS"),
            pairs: match &*word("XIAOHU_NATIVE_PAIR_PACK") {
                "" | "0" | "off" | "false" | "no" => Pairs::No,
                "1" | "on" | "true" | "yes" => Pairs::All,
                word => Pairs::named(word),
            },
            trim: asked("XIAOHU_NATIVE_MESH_TRIM"),
            short_leaves: asked(super::renewed::SHORT_LEAVES_SWITCH),
            leaf_pixels_fast: part("XIAOHU_NATIVE_PC_LEAF_PIXELS_FAST", "leaf_pixels_fast"),
            trunk_dry_fast: part("XIAOHU_NATIVE_PC_TRUNK_DRY_FAST", "trunk_dry_fast"),
            trunk_far_wind_fast: part("XIAOHU_NATIVE_PC_TRUNK_FAR_WIND_FAST", "trunk_far_wind_fast"),
            leaf_far_wind_fast: part("XIAOHU_NATIVE_PC_LEAF_FAR_WIND_FAST", "leaf_far_wind_fast"),
            as_translated: Kept::named(&word("XIAOHU_NATIVE_AS_TRANSLATED")),
        }
    }

    /// [`Self::of`], and the ground's plants as they are where nobody says a word for them: the translation's.
    ///
    /// Ours were written for the translating engine and were faster there. Here the translation is: in seven runs at one place full of plants (31 Dec 2026,
    /// RTX 4070, 1704x960, the card's clock pass by pass, two blocks of runs) the g-buffer's pass of the ground's plants took 1.21 to 1.33 ms with ours
    /// (four runs, 5.06 to 5.11 us a draw) and 1.09 to 1.16 with the translation (three, 4.35 to 4.37), 0.12 to 0.17 ms less in either block, while no
    /// other pass differed by more than 0.05. Three more runs with ours that day had 4.7 to 4.9 us a draw. The picture is the title's own.
    /// `XIAOHU_NATIVE_GROUND_PLANTS=1` has ours again, and so has whoever asks for a form that ours alone have ([`Self::needs_ground`]).
    fn by_itself(maker: u32, wine: bool, says: impl Fn(&str) -> Option<String>) -> Asked {
        let asked = Asked::of(maker, wine, &says);
        if says(GROUND_SWITCH).is_some() || asked.needs_ground() { asked } else { Asked { ground: false, ..asked } }
    }

    /// Whether something is asked for that only our programs of the ground's plants have: the builds that ask how far to draw ([`plants_near`]), halves two
    /// in a number, or the wide build of such a pair.
    fn needs_ground(&self) -> bool {
        self.near || self.wide_pairs || GROUND.iter().any(|&mesh| self.pairs.takes(mesh))
    }

    /// Whether program `hash` stands in the place of the translation; none: it is of no group.
    fn stands(&self, hash: u64) -> Option<bool> {
        // (Not where far plants go without a share of their leaves: that takes both halves of a pair, [`FEWER`].)
        if self.as_translated.0.contains(&hash) && !(self.fewer && FEWER.contains(&hash)) {
            return Some(false);
        }
        let leaves = LEAVES.iter().any(|(mesh, pixels)| *mesh == hash || pixels.contains(&hash));
        if GROUND.contains(&hash) {
            Some(self.ground)
        } else if BONED.contains(&hash) {
            Some(self.boned)
        } else if LIGHT.contains(&hash) {
            Some(self.light)
        } else if RAY_JOBS.contains(&hash) {
            Some(self.rays)
        } else if let Some(i) = HIDDEN.iter().position(|h| *h == hash) {
            Some(self.hidden[i])
        } else {
            leaves.then_some(self.leaves)
        }
    }

    /// Whether the builds of program `hash` that ask are wanted.
    fn asks(&self, hash: u64) -> bool {
        self.near && GROUND.contains(&hash) || self.votes && VOTING.contains(&hash) || self.fewer && FEWER.contains(&hash)
    }

    /// The forms to look for in the place of the usual one, the best first. `behind`: the mesh program in front of a pixel program.
    fn forms(&self, hash: u64, stage: Stage, behind: Option<u64>) -> &'static [u8] {
        if stage == Stage::Quad {
            return &[];
        }
        match self.stands(hash) {
            // (The wide build beside it is of the older text, which has no switch but that of the wide builds.)
            None if self.fog && FOG.contains(&hash) => &[super::pack::OWN],
            Some(false) => &[],
            // (Without the mesh program it was made for there is no pair.)
            Some(true) if hash == WITH_ITS_PAIR && behind.is_none_or(|mesh| !is_pair(mesh, hash)) => &[],
            // (A pack that has none that asks has the others.)
            Some(true) if self.asks(hash) && self.wide == Wide::No => &[super::pack::OWN + super::pack::ASKS, super::pack::OWN],
            Some(true) if self.asks(hash) => &[super::pack::WIDE + super::pack::ASKS, super::pack::OWN + super::pack::ASKS, super::pack::WIDE, super::pack::OWN],
            // (The 32-thread short-chain form in `renewed` replaces `OWN`, whose bindings differ from `WIDE`.)
            Some(true) if self.short_leaves && hash == SHORT_LEAVES_MESH => &[super::pack::OWN],
            // (The early-out leaf, dry-day trunk pixel, and far-wind trunk/leaf mesh forms in `renewed` replace `OWN`, whose bindings differ from `WIDE`.)
            Some(true) if self.leaf_pixels_fast && stage == Stage::Pixel && LEAF_PIXELS_EARLY.contains(&hash) => &[super::pack::OWN],
            Some(true) if self.trunk_dry_fast && stage == Stage::Pixel && TRUNK_PIXELS_DRY.contains(&hash) => &[super::pack::OWN],
            Some(true) if self.trunk_far_wind_fast && stage == Stage::Mesh && TRUNK_MESHES_WIND.contains(&hash) => &[super::pack::OWN],
            Some(true) if self.leaf_far_wind_fast && stage == Stage::Mesh && hash == SHORT_LEAVES_MESH => &[super::pack::OWN],
            // (`4fb416369fc50b6e.reads.dxil` replaces `OWN` with wind-margin inflation; never let a `WIDE` form bypass it.)
            Some(true) if hash == HIDDEN[1] => &[super::pack::OWN],
            Some(true) if self.wide == Wide::No => &[super::pack::OWN],
            Some(true) => &[super::pack::WIDE, super::pack::OWN],
            None if self.wide.takes(hash) => &[super::pack::WIDE],
            None => &[],
        }
    }
}

/// Whether both are leaves and belong together.
fn is_pair(mesh: u64, pixel: u64) -> bool {
    LEAVES.iter().any(|(m, pixels)| *m == mesh && pixels.contains(&pixel))
}

static ASKED: OnceLock<Asked> = OnceLock::new();
/// Pipelines with one of ours or a wide build, and with a pair, for the log; and those of them the driver did not take.
static TAKEN: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

const FOG_SWITCH: &str = "XIAOHU_NATIVE_FOG_MARCH";
/// Whether the quicker march through fog is there by itself on the cards of [`fog_by_itself`]. `false` takes it back: then it is for those alone who ask for it.
const FOG_BY_ITSELF: bool = true;

/// Whether it is there where nobody says a word for it: on an RTX 20, 30 and 40, by the card's name. Measured on an RTX 4070 alone (1 Jan 2027: 0.342 ms and
/// not 0.538). Not on an RTX 50: dark blocks in the sky were told of there, and nobody has seen whether the mend of [`FOG`]'s text ends them. Not under Wine,
/// nor on a card nobody knows.
fn fog_by_itself(card: &str, wine: bool) -> bool {
    use super::arch::{DlssTier, classify_dlss_tier};
    // (A GTX 16 is of the same make as an RTX 20, and nobody has tried it.)
    let known = matches!(classify_dlss_tier(0, 0, card), DlssTier::Turing | DlssTier::AmpereDesktop | DlssTier::AmpereLight | DlssTier::Ada);
    FOG_BY_ITSELF && !wine && known && !card.to_ascii_uppercase().contains("GTX")
}

/// `XIAOHU_NATIVE_PAIR_PACK_ACTORS=1`: defaults `XIAOHU_NATIVE_PAIR_PACK` to `"cars,people"` when neither
/// `XIAOHU_NATIVE_PAIR_PACK` nor `XIAOHU_NATIVE_LEANER_OBJECTS` is set explicitly, packing 16-bit outputs,
/// trimming unread outputs, and keeping wide loads on [`CARS`] and [`PEOPLE`] without enabling [`GROUND`].
pub(crate) const PAIR_PACK_ACTORS: &str = "XIAOHU_NATIVE_PAIR_PACK_ACTORS";
/// `XIAOHU_NATIVE_MESH_TRIM=1`: strips mesh-shader outputs never read by the paired pixel shader (`super::meshtrim`).
pub(crate) const MESH_TRIM_SWITCH: &str = "XIAOHU_NATIVE_MESH_TRIM";

fn pair_pack_actors_wanted(said: Option<&str>, by_itself: impl FnOnce() -> bool) -> bool {
    match said.map(str::trim).filter(|s| !s.is_empty()) {
        Some(word) => matches!(word.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"),
        None => by_itself(),
    }
}

/// The maker and the name of the renderer's card are known.
pub(super) fn drawn_with(maker: u32, card: &str, wine: bool) {
    // (What nobody says one word may ask for: [`super::faster_rays`], [`super::leaner_objects`], `engine/parts.rs`'s `SAVINGS`.)
    let says = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                if super::faster_rays::asks(name)
                    || super::leaner_objects::asks(name)
                    || (!(wine && name == MESH_TRIM_SWITCH) && crate::engine::parts::saving_asked(name))
                    || name == "XIAOHU_NATIVE_SKIP_HIDDEN_PLANTS" && crate::engine::parts::CLOSER_PLANTS.wanted()
                    || name == FOG_SWITCH && fog_by_itself(card, wine)
                {
                    Some("1".to_owned())
                } else if name == "XIAOHU_NATIVE_PAIR_PACK"
                    && pair_pack_actors_wanted(std::env::var(PAIR_PACK_ACTORS).ok().as_deref(), || !wine && crate::engine::parts::saving_asked(PAIR_PACK_ACTORS))
                {
                    Some("cars,people".to_owned())
                } else {
                    None
                }
            })
    };
    let asked = *ASKED.get_or_init(|| Asked::by_itself(maker, wine, &says));
    if asked != NONE {
        tracing::info!("PC renderer: for NVIDIA's cards: {asked:?}");
        if !asked.ground && says(GROUND_SWITCH).is_none() {
            tracing::info!("PC renderer: the ground's plants are drawn by the translation, which is faster here ({GROUND_SWITCH}=1: by our programs)");
        }
    }
    if let Pairs::Of(some) = asked.pairs {
        let names: Vec<String> = some.iter().map(|hash| format!("{hash:016x}")).collect();
        tracing::info!("PC renderer: halves two in a number, and nothing that nobody reads, behind {} mesh programs (XIAOHU_NATIVE_PAIR_PACK): {}", names.len(), names.join(" "));
    }
}

/// What the pipelines depend on here, for who notes that all of them are there ([`super::prepare`]). Empty: nothing, as with every other card.
pub(super) fn key() -> Vec<u8> {
    key_of(asked())
}

fn key_of(asked: Asked) -> Vec<u8> {
    // (Who names no program has the key of the versions before there was a word for it, or every pipeline would be looked through again.)
    if asked == NONE {
        Vec::new()
    } else {
        format!("{asked:?}")
            .replace(", short_leaves: false", "")
            .replace(", leaf_pixels_fast: false", "")
            .replace(", trunk_dry_fast: false", "")
            .replace(", trunk_far_wind_fast: false", "")
            .replace(", leaf_far_wind_fast: false", "")
            .replace(", as_translated: []", "")
            .into_bytes()
    }
}

fn asked() -> Asked {
    #[cfg(test)]
    if let Some(asked) = tests::ASKS.get() {
        return asked;
    }
    ASKED.get().copied().unwrap_or(NONE)
}

/// The metres at which the ground's plants end without a word of the player's, and the least and the most that can be said.
const NEAR: (f32, f32, f32) = (60.0, 10.0, 1000.0);

/// The word the ground's mesh programs ask for (`shaders/nvidia/plants_near.hlsli`): quarters of a metre, 0: as the title has it. It is asked with each
/// draw's data and the pipelines are the same in every turn of a run ([`crate::engine::parts::GRASS_NEAR`]). The programs that ask are builds of their
/// own, taken only if the switch is on or takes turns ([`Asked::asks`]); where none runs, the line below never comes.
pub(super) fn plants_near() -> u32 {
    static QUARTERS: OnceLock<u32> = OnceLock::new();
    if !crate::engine::parts::GRASS_NEAR.on() {
        return 0;
    }
    *QUARTERS.get_or_init(|| {
        let quarters = quarters(std::env::var("XIAOHU_NATIVE_GRASS_NEAR_METRES").ok().as_deref());
        let metres = quarters as f32 / 4.0;
        tracing::info!("PC renderer: grass thins out from {} m on and ends at {metres} m (XIAOHU_NATIVE_GRASS_NEAR, XIAOHU_NATIVE_GRASS_NEAR_METRES)", metres / 2.0);
        quarters
    })
}

/// What is `said` as the programs want it. Never more than half a word: the other half is what they add to a row.
fn quarters(said: Option<&str>) -> u32 {
    let metres = said.and_then(|s| s.trim().parse::<f32>().ok()).filter(|m| m.is_finite()).unwrap_or(NEAR.0);
    (metres.clamp(NEAR.1, NEAR.2) * 4.0) as u32
}

/// The word two of the leaves' mesh programs ask for (`shaders/nvidia/group_vote.hlsli`): 1 if their groups shall vote whether they can come into the
/// picture, 0 if all of them are drawn as before. The vote knows the picture's sides and how far the wind can move a plant, and nothing of the depth or of
/// a frame before. The pipelines are the same in every turn of a run ([`crate::engine::parts::GROUP_VOTE`]). They are builds of their own as those of
/// [`plants_near`] are: one that votes reads all it needs ahead of its barrier, also while the word is 0, and nobody has measured what that costs.
/// Bits 1 to 7 are the share of [`far_leaves`].
pub(super) fn votes() -> u32 {
    u32::from(crate::engine::parts::GROUP_VOTE.on()) | far_leaves() << 1
}

/// The hundredths of its leaves a plant 60 m away goes without if the player says no number, and the least and the most that can be said.
const SHARE: (u32, u32, u32) = (50, 5, 75);

/// The share of a far plant's leaves that is left out, in hundredths; 0: none (`shaders/nvidia/foliage_leaves.hlsli`). The others grow by the plant's fade.
/// Not in a cutscene, whose pictures are cut and look far with a long lens. It takes turns in a run as the vote does.
fn far_leaves() -> u32 {
    static HUNDREDTHS: OnceLock<u32> = OnceLock::new();
    if !crate::engine::parts::FAR_LEAVES.on() || crate::script_watch::cutscene_plays() {
        return 0;
    }
    *HUNDREDTHS.get_or_init(|| {
        let share = share(std::env::var("XIAOHU_NATIVE_FAR_LEAVES_SHARE").ok().as_deref());
        tracing::info!("PC renderer: trees and bushes lose leaves from 20 m on, and {share} of 100 from 60 m on (XIAOHU_NATIVE_FAR_LEAVES, XIAOHU_NATIVE_FAR_LEAVES_SHARE)");
        share
    })
}

/// What is `said` as the programs want it. Never more than its seven bits: what is above them is what they add to a row.
fn share(said: Option<&str>) -> u32 {
    said.and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(SHARE.0).clamp(SHARE.1, SHARE.2)
}

/// Whether mesh program `hash` goes without what nothing reads.
pub(super) fn trims(hash: u64) -> bool {
    trims_of(asked(), hash)
}

fn trims_of(asked: Asked, hash: u64) -> bool {
    asked.trim || asked.pairs.names(hash)
}

/// Minimum projected bounding-sphere diameter in tenths of a render pixel for `SMALL_MESHLETS`: 0.5 px by itself (0.86 display px at 1440p Balanced), 0.2 to 4.0 px.
const SMALL_TENTHS: (u32, u32, u32) = (5, 2, 40);

fn small_tenths_with(said: Option<&str>, fallback: f32) -> u32 {
    let px = said.and_then(|s| s.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(fallback);
    (px.clamp(SMALL_TENTHS.1 as f32 * 0.1, SMALL_TENTHS.2 as f32 * 0.1) * 10.0).round() as u32
}

#[cfg(test)]
fn small_tenths_of(said: Option<&str>) -> u32 {
    small_tenths_with(said, SMALL_TENTHS.0 as f32 * 0.1)
}

fn small_tenths_configured() -> u32 {
    static TENTHS: OnceLock<u32> = OnceLock::new();
    *TENTHS.get_or_init(|| {
        let fallback = crate::settings::optimised::tiny_plan().map_or(SMALL_TENTHS.0 as f32 * 0.1, |p| p.meshlet_px);
        let tenths = small_tenths_with(std::env::var("XIAOHU_NATIVE_SMALL_MESHLETS_PX").ok().as_deref(), fallback);
        tracing::info!(
            "PC renderer: mesh groups smaller than {:.1} px on both axes of the main picture are culled (XIAOHU_NATIVE_SMALL_MESHLETS, XIAOHU_NATIVE_SMALL_MESHLETS_PX)",
            tenths as f32 * 0.1
        );
        tenths
    })
}

/// Whether `phase` is a main G-buffer colour/batch-culling phase (never shadow maps, reflection maps, water/puddles, depth prepass, RT structures, or unknown).
fn is_main_gbuffer_phase(phase: Option<u32>) -> bool {
    matches!(phase, Some(66 | 67 | 69..=71 | 73..=77 | 79 | 82..=85))
}

fn small_meshlets_tenths_in(on: bool, phase: Option<u32>, cutscene: impl FnOnce() -> bool, tenths: impl FnOnce() -> u32) -> u32 {
    if !on || !is_main_gbuffer_phase(phase) || cutscene() {
        return 0;
    }
    tenths()
}

/// Minimum projected bounding-sphere diameter in tenths of a render pixel for `SMALL_PARTS_AT_SPEED` on single objects (`HIDDEN[0]`: cars, props, houses):
/// 2.0 px by itself (~3.4 display px at 1440p Balanced), clamped to 0.5..=6.0 px (`XIAOHU_NATIVE_SMALL_PARTS_SPEED_PX`).
const SMALL_SPEED_TENTHS: (u32, u32, u32) = (20, 5, 60);

fn small_speed_tenths_of(said: Option<&str>) -> u32 {
    let px = said.and_then(|s| s.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(SMALL_SPEED_TENTHS.0 as f32 * 0.1);
    (px.clamp(SMALL_SPEED_TENTHS.1 as f32 * 0.1, SMALL_SPEED_TENTHS.2 as f32 * 0.1) * 10.0).round() as u32
}

fn small_speed_tenths_configured() -> u32 {
    static TENTHS: OnceLock<u32> = OnceLock::new();
    *TENTHS.get_or_init(|| {
        let tenths = small_speed_tenths_of(std::env::var("XIAOHU_NATIVE_SMALL_PARTS_SPEED_PX").ok().as_deref());
        tracing::info!(
            "PC renderer: single-object mesh groups (cars, props) smaller than {:.1} px on both axes of the main picture are culled at driving speed (XIAOHU_NATIVE_SMALL_PARTS_AT_SPEED, XIAOHU_NATIVE_SMALL_PARTS_SPEED_PX)",
            tenths as f32 * 0.1
        );
        tenths
    })
}

/// Speed-gated small-group culling tenths for single objects (`HIDDEN[0]`: cars, props, houses) alone.
/// Leaves `HIDDEN[1]` (trees/foliage), shadow/reflection/depth/RT passes, standing/walking, cutscenes, and Photo Mode untouched.
fn small_parts_at_speed_tenths_in(
    on: bool,
    hash: Option<u64>,
    fast: bool,
    phase: Option<u32>,
    cutscene: impl FnOnce() -> bool,
    tenths: impl FnOnce() -> u32,
) -> u32 {
    if !on || hash != Some(HIDDEN[0]) || !fast || !is_main_gbuffer_phase(phase) || cutscene() {
        return 0;
    }
    tenths()
}

/// The word the programs in the place of [`HIDDEN`] ask for (`shaders/nvidia/hidden_groups.hlsli`): bit 0 for single objects, bit 1 for what is drawn in
/// batches. Without its bit a program makes the title's tests alone, so each can take turns in a run. Bit 2: the reads are asked for together, which the programs
/// of [`super::renewed`] in their place can do (`READS`); the pack's do not look at it. Bits 3 to 9: minimum projected extent in tenths of a render pixel for
/// `SMALL_MESHLETS` or `SMALL_PARTS_AT_SPEED` on the main picture alone (0: off; `READS` alone).
fn closer_in(things: bool, plants: bool, reads: bool, together: bool, small_tenths: u32) -> u32 {
    // Bit 1 requires the renewed wind-inflated shader (`together`) so older packs never run un-inflated sphere culling on swaying leaves.
    u32::from(things) | u32::from(together && plants) << 1 | u32::from(together && reads) << 2 | if together { (small_tenths & 0x7f) << 3 } else { 0 }
}

fn closer_for_hash(hash: Option<u64>) -> (u32, bool, bool) {
    use crate::engine::parts::{CLOSER_PLANTS, CLOSER_THINGS, CULL_READS, SMALL_MESHLETS, SMALL_PARTS_AT_SPEED};
    let together = super::renewed::reads_together();
    let (small, base_active, speed_active) = if together {
        let phase = crate::engine::order::phase();
        let base = small_meshlets_tenths_in(
            SMALL_MESHLETS.on(),
            phase,
            crate::script_watch::cutscene_plays,
            small_tenths_configured,
        );
        let speed = small_parts_at_speed_tenths_in(
            SMALL_PARTS_AT_SPEED.on(),
            hash,
            super::samplers::is_fast(),
            phase,
            crate::script_watch::cutscene_plays,
            small_speed_tenths_configured,
        );
        (base.max(speed), base > 0, speed > 0)
    } else {
        (0, false, false)
    };
    (closer_in(CLOSER_THINGS.on(), CLOSER_PLANTS.on(), CULL_READS.on(), together, small), base_active, speed_active)
}

#[cfg(test)]
pub(super) fn closer() -> u32 {
    closer_for_hash(None).0
}

/// How often the two words were asked for since the log's last line, each with its test on and off: for a draw of plants ([`votes`]), and for a dispatch of
/// the first and of the second of [`HIDDEN`] ([`closer_for`]).
static TESTED: [[AtomicU64; 2]; 3] = [const { [const { AtomicU64::new(0) }; 2] }; 3];

/// [`votes`], counted.
pub(super) fn votes_for_a_draw() -> u32 {
    let word = votes();
    TESTED[0][usize::from((word & 1) == 0)].fetch_add(1, Relaxed);
    word
}

/// [`closer_for_hash`], counted for the program of this sum.
pub(super) fn closer_for(hash: Option<u64>) -> u32 {
    let (word, base_active, speed_active) = closer_for_hash(hash);
    if let Some(i) = hash.and_then(|hash| HIDDEN.iter().position(|h| *h == hash)) {
        TESTED[1 + i][usize::from(((word >> i) & 1) == 0)].fetch_add(1, Relaxed);
        if super::renewed::reads_together() {
            READ[usize::from(word & 4 == 0)].fetch_add(1, Relaxed);
            SMALL[usize::from(!base_active)].fetch_add(1, Relaxed);
            if i == 0 && crate::engine::parts::SMALL_PARTS_AT_SPEED.is_in_place() {
                SMALL_SPEED[usize::from(!speed_active)].fetch_add(1, Relaxed);
            }
        }
    }
    word
}

/// Dispatches of the programs that can ask for their reads together since the log's last line: that did, and that did not.
static READ: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Dispatches of the same programs with static sub-pixel group culling on and off since the log's last line.
static SMALL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Dispatches of `HIDDEN[0]` (single objects) with speed-gated small-part culling active vs baseline since the log's last line.
static SMALL_SPEED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the log: since the last time. Nothing where those programs are not in place.
pub(super) fn reads_line() -> Option<String> {
    reads_said_with_speed(
        READ.each_ref().map(|n| n.swap(0, Relaxed)),
        SMALL.each_ref().map(|n| n.swap(0, Relaxed)),
        SMALL_SPEED.each_ref().map(|n| n.swap(0, Relaxed)),
        small_tenths_configured,
        small_speed_tenths_configured,
        super::samplers::camera_speed_mps,
    )
}

#[cfg(test)]
fn reads_said([together, one_by_one]: [u64; 2], [small_on, small_off]: [u64; 2], tenths: impl FnOnce() -> u32) -> Option<String> {
    reads_said_with_speed([together, one_by_one], [small_on, small_off], [0, 0], tenths, || unreachable!(), || 0.0)
}

fn reads_said_with_speed(
    [together, one_by_one]: [u64; 2],
    [small_on, small_off]: [u64; 2],
    [speed_on, speed_off]: [u64; 2],
    tenths: impl FnOnce() -> u32,
    speed_tenths: impl FnOnce() -> u32,
    speed_mps: impl FnOnce() -> f32,
) -> Option<String> {
    (together + one_by_one > 0).then(|| {
        let small = if small_on > 0 {
            format!("; {small_on} dispatches culled groups under {:.1} px and {small_off} kept all (XIAOHU_NATIVE_SMALL_MESHLETS, small_meshlets)", tenths() as f32 * 0.1)
        } else {
            String::new()
        };
        let speed = if speed_on + speed_off > 0 {
            format!(
                "; at speed ({:.1} m/s): {speed_on} single-object dispatches culled groups under {:.1} px and {speed_off} kept baseline (XIAOHU_NATIVE_SMALL_PARTS_AT_SPEED, small_parts_at_speed)",
                speed_mps(),
                speed_tenths() as f32 * 0.1
            )
        } else {
            String::new()
        };
        format!("the culling of mesh groups: {together} dispatches read the depth pyramid in sixteens and {one_by_one} place by place (XIAOHU_NATIVE_CULL_READS, cull_reads){small}{speed}")
    })
}

/// For the log: since the last time. Without it nobody sees that a part is on and has no work.
pub(super) fn tests_line() -> Option<String> {
    tested(TESTED.each_ref().map(|of| of.each_ref().map(|n| n.swap(0, Relaxed))))
}

/// (It says where a test was made, not how many groups went: only the card knows that.)
fn tested(counts: [[u64; 2]; 3]) -> Option<String> {
    let [votes, things, plants] = counts;
    (counts != [[0; 2]; 3]).then(|| {
        format!(
            "groups of triangles: {} draws of plants on bones with the vote and {} without (group_vote); the closer test in {} dispatches for single things and not in {} \
             (closer_things), in {} for rigid plants and the far city and not in {} (closer_plants)",
            votes[0], votes[1], things[0], things[1], plants[0], plants[1]
        )
    })
}

/// How many pipelines had something of it so far; none: nothing is asked for.
pub(super) fn line() -> Option<String> {
    let [own, pairs, refused] = [0, 1, 2].map(|i| TAKEN[i].load(Relaxed));
    (asked() != NONE).then(|| {
        format!("pipelines with a form for this card: {own} with programs of ours, {pairs} with halves two in a number, {refused} the driver did not take; {}", super::meshtrim::line())
    })
}

/// Stands behind the programs on the list of what the driver does not take ([`super::broken`]). (`scripts/launcher-native.ps1` looks for it, too.)
pub(super) const IN_THIS_FORM: &str = ", in the form for NVIDIA's cards";

/// The driver did not take a pipeline in a form for this card, and `instead` of it something else is done. (Somebody has to hear of it:
/// `scripts/launcher-native.ps1` looks for these words.)
pub(super) fn not_taken(programs: &dyn std::fmt::Display, instead: &str, why: &str) {
    TAKEN[2].fetch_add(1, Relaxed);
    tracing::warn!("PC renderer: FORM NOT TAKEN: the driver does not take {programs} in the form for NVIDIA's cards, so {instead}: {why}");
}

/// Says which switches are on while the pack has nothing for them: it was made by a version without those programs, or somebody else made it.
pub(super) fn look_for(pack: &Pack) {
    let lacks = lacking(asked(), pack);
    if !lacks.is_empty() {
        tracing::warn!("PC renderer: THE PACK LACKS PROGRAMS for {}: those switches do nothing until it is made anew (delete render.pack)", lacks.join(", "));
    }
}

fn lacking(asked: Asked, pack: &Pack) -> Vec<String> {
    use super::pack::{ASKS, OWN, OWN_PAIR, OWN_PAIR_WIDE, PACKED, WIDE};
    let named = if let Pairs::Of(some) = asked.pairs { Some(some) } else { None };
    let there = |hash: u64, stage, form| pack.layout(hash, stage, form).is_some();
    let any = |of: &[u64], stage, form| of.iter().any(|&hash| there(hash, stage, form));
    let leaves = LEAVES.map(|(mesh, _)| mesh);
    let groups = [
        (asked.ground, "XIAOHU_NATIVE_GROUND_PLANTS", any(&GROUND, Stage::Mesh, OWN)),
        (asked.boned, "XIAOHU_NATIVE_BONED_THINGS", any(&BONED, Stage::Mesh, OWN)),
        (asked.leaves, "XIAOHU_NATIVE_LEAVES", any(&leaves, Stage::Mesh, OWN)),
        (asked.light, "XIAOHU_NATIVE_LIGHT_FORMS", any(&LIGHT, Stage::Compute, OWN)),
        // (All of them: a pack of a version with the two of a clear day alone would leave the rain as it is, and nobody would know.)
        (asked.fog, FOG_SWITCH, FOG.iter().all(|&hash| there(hash, Stage::Compute, OWN))),
        (asked.rays, "XIAOHU_NATIVE_RAY_JOBS", any(&RAY_JOBS, Stage::Compute, OWN)),
        (asked.hidden[0], "XIAOHU_NATIVE_SKIP_HIDDEN", there(HIDDEN[0], Stage::Compute, OWN)),
        (asked.hidden[1], "XIAOHU_NATIVE_SKIP_HIDDEN_PLANTS", there(HIDDEN[1], Stage::Compute, OWN)),
        (asked.near && asked.ground, "XIAOHU_NATIVE_GRASS_NEAR", any(&GROUND, Stage::Mesh, OWN + ASKS)),
        (asked.votes && asked.leaves, "XIAOHU_NATIVE_GROUP_VOTE", any(&VOTING, Stage::Mesh, OWN + ASKS)),
        (asked.fewer && asked.leaves, "XIAOHU_NATIVE_FAR_LEAVES", any(&FEWER, Stage::Mesh, OWN + ASKS) && any(&FEWER, Stage::Pixel, OWN_PAIR + ASKS)),
        (asked.short_leaves && asked.leaves, super::renewed::SHORT_LEAVES_SWITCH, there(SHORT_LEAVES_MESH, Stage::Mesh, OWN) && there(SHORT_LEAVES_MESH, Stage::Mesh, OWN_PAIR)),
        (asked.wide != Wide::No, "XIAOHU_NATIVE_WIDE_LOADS", any(&BASE, Stage::Compute, WIDE)),
        (asked.wide_pairs, "XIAOHU_NATIVE_WIDE_PAIRS", any(&leaves, Stage::Mesh, OWN_PAIR_WIDE)),
        (asked.pairs == Pairs::All, "XIAOHU_NATIVE_PAIR_PACK", any(&GROUND, Stage::Mesh, OWN_PAIR)),
        (named.is_some(), "XIAOHU_NATIVE_PAIR_PACK", named.is_some_and(|some| any(some, Stage::Mesh, PACKED) || any(some, Stage::Mesh, OWN_PAIR))),
    ];
    let mut lacks: Vec<String> = groups.into_iter().filter(|(on, _, there)| *on && !there).map(|(_, name, _)| name.to_owned()).collect();
    if let Wide::Also(others) = asked.wide {
        let none = |hash: &&u64| ![Stage::Compute, Stage::Mesh, Stage::Pixel].into_iter().any(|stage| there(**hash, stage, WIDE));
        lacks.extend(others.iter().filter(none).map(|hash| format!("XIAOHU_NATIVE_WIDE_LOADS={hash:016x}")));
    }
    lacks
}

/// The program in the place of the usual form of `hash`, if one is asked for and the pack has it.
pub(super) fn program(pack: &Pack, hash: u64, stage: Stage, behind: Option<u64>) -> Option<Program> {
    program_of(asked(), pack, hash, stage, behind)
}

/// A pipeline is made with the first and the pixel program, or both, in such a form, or in the forms of a pair.
pub(super) fn takes(own: bool, pair: bool) {
    for (count, one) in TAKEN.iter().zip([own, pair]) {
        count.fetch_add(u32::from(one), Relaxed);
    }
}

fn program_of(asked: Asked, pack: &Pack, hash: u64, stage: Stage, behind: Option<u64>) -> Option<Program> {
    asked.forms(hash, stage, behind).iter().find_map(|&form| match pack.beside(hash, stage, form)? {
        Ok(program) => Some(program),
        Err(why) => {
            tracing::warn!("PC renderer: a form for this card: {why}");
            None
        }
    })
}

/// Two programs in forms that hand less on between them.
pub(super) struct Pair {
    pub(super) codes: [Code; 2],
    /// The whole forms that bind what the codes do, and stand in for them if the driver refuses the pair; none: the usual one does.
    pub(super) stands: [Option<Program>; 2],
}

/// The forms of a mesh and a pixel program for a pair of them, if there are such that belong together.
pub(super) fn pair(pack: &Pack, mesh: u64, pixel: u64) -> Option<Pair> {
    pair_of(asked(), pack, mesh, pixel)
}

fn pair_of(asked: Asked, pack: &Pack, mesh: u64, pixel: u64) -> Option<Pair> {
    use super::pack::{ASKS, OWN, OWN_PAIR, OWN_PAIR_WIDE, PACKED, WIDE};
    // The builds that ask, if they are wanted and the pack has them: that half of the pair is then one of those, and so is what stands for it.
    let further = [(mesh, Stage::Mesh), (pixel, Stage::Pixel)].map(|(hash, stage)| {
        let there = asked.asks(hash) && [OWN, OWN_PAIR].iter().all(|form| pack.layout(hash, stage, form + ASKS).is_some());
        if there { ASKS } else { 0 }
    });
    // (A program of a group that is off is the translation.)
    let own = |hash: u64, stage, form| pack.beside(hash, stage, form).filter(|_| asked.stands(hash) == Some(true)).and_then(Result::ok);
    let stands = [own(mesh, Stage::Mesh, OWN + further[0]), own(pixel, Stage::Pixel, OWN + further[1])];
    let (forms, words) = match (stands[0].is_some(), stands[1].is_some()) {
        // Two of the leaves' go by their own switch.
        (true, true) if is_pair(mesh, pixel) => ([OWN_PAIR + further[0], OWN_PAIR + further[1]], false),
        _ if !asked.pairs.takes(mesh) => return None,
        // (The leaves' pair builds are of another form than the words of a translation.)
        (true, false) if GROUND.contains(&mesh) || BONED.contains(&mesh) => ([OWN_PAIR + further[0], PACKED], true),
        (false, false) => ([PACKED, PACKED], true),
        _ => return None,
    };
    // Words lie by the values the title has between the two. Names and columns alone do not tell: of two other lists the words may look the same.
    if words {
        let [a, b] = [pack.layout(mesh, Stage::Mesh, forms[0])?, pack.layout(pixel, Stage::Pixel, forms[1])?];
        if a.is_empty() || a != b {
            return None;
        }
    }
    let mut codes = [pack.code_beside(mesh, Stage::Mesh, forms[0])?, pack.code_beside(pixel, Stage::Pixel, forms[1])?];
    let mut stands = stands;
    // (A program that is named had its wide build before, and shall not lose it for the pair.)
    if (asked.wide_pairs || words && asked.pairs.names(mesh)) && asked.wide != Wide::No {
        for (i, (hash, stage, further)) in [(mesh, Stage::Mesh, further[0]), (pixel, Stage::Pixel, further[1])].into_iter().enumerate().filter(|(i, half)| forms[*i] == OWN_PAIR + half.2) {
            if (asked.short_leaves || asked.leaf_far_wind_fast) && hash == SHORT_LEAVES_MESH && stage == Stage::Mesh && further == 0 {
                continue;
            }
            if asked.trunk_far_wind_fast && stage == Stage::Mesh && further == 0 && TRUNK_MESHES_WIND.contains(&hash) {
                continue;
            }
            if stage == Stage::Pixel
                && further == 0
                && (asked.leaf_pixels_fast && LEAF_PIXELS_EARLY.contains(&hash)
                    || asked.trunk_dry_fast && TRUNK_PIXELS_DRY.contains(&hash))
            {
                continue;
            }
            // (It binds what the wide build that stands alone does. The other half stays as it is if it has none.)
            if let (Some(code), Some(Ok(alone))) = (pack.code_beside(hash, stage, OWN_PAIR_WIDE + further), pack.beside(hash, stage, WIDE + further)) {
                (codes[i], stands[i]) = (code, Some(alone));
            }
        }
    }
    let fits = values::misfit(&values::handed_on(&codes[0]).ok()?, &values::taken(&codes[1]).ok()?, true).is_none();
    fits.then_some(Pair { codes, stands })
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::bindings::tests::{Data, MESH, PIXEL};
    use super::super::pack::tests::pack;
    use super::super::pack::{ASKS as FURTHER, OWN, OWN_PAIR, OWN_PAIR_WIDE, PACKED, WIDE};
    use super::super::values::tests::{container, value};
    use super::*;

    /// One of [`GROUND`].
    pub(in crate::render) const GRASS: u64 = GROUND[0];

    thread_local! {
        /// For this thread, in the place of [`ASKED`].
        pub(super) static ASKS: std::cell::Cell<Option<Asked>> = const { std::cell::Cell::new(None) };
    }

    /// As long as it is there, this thread has an NVIDIA card.
    pub(in crate::render) struct AsIf;

    impl Drop for AsIf {
        fn drop(&mut self) {
            ASKS.set(None);
        }
    }

    /// ... with these switches.
    pub(in crate::render) fn as_if(said: &'static [(&str, &str)]) -> AsIf {
        ASKS.set(Some(says(said)));
        AsIf
    }

    fn says(all: &'static [(&str, &str)]) -> Asked {
        Asked::of(NVIDIA, false, |name| all.iter().find(|a| a.0 == name).map(|a| a.1.to_owned()))
    }

    /// Whatever is said, no form is looked for with another maker's card: its pipelines are those of the usual forms, byte for byte.
    #[test]
    fn another_makers_card_has_nothing_of_it() {
        for maker in [0x1002, 0x8086, 0x1414, 0] {
            assert_eq!(Asked::of(maker, false, |_| Some("1".to_owned())), NONE);
            assert_eq!(Asked::of(maker, true, |_| Some("all".to_owned())), NONE);
        }
        assert!(key_of(NONE).is_empty() && key_of(says(&[])) != key_of(says(&[("XIAOHU_NATIVE_LEAVES", "0")])) && key_of(says(&[])) == key_of(says(&[("XIAOHU_NATIVE_LEAVES", "1")])));
        let every = GROUND.into_iter().chain(FOG).chain(LIGHT).chain(RAY_JOBS).chain(BONED).chain(BASE).chain(LEAVES.iter().flat_map(|(m, p)| p.iter().copied().chain([*m])));
        for hash in every {
            for stage in [Stage::Mesh, Stage::Pixel, Stage::Compute, Stage::Quad] {
                assert!(NONE.forms(hash, stage, Some(LEAVES[0].0)).is_empty());
            }
        }
    }

    /// Where nobody says a word for them the ground's plants are the translation's; ours are there for whoever asks for them, or for a form that only
    /// they have. Nothing else changes with it, and another maker's card has nothing of it as before.
    #[test]
    fn the_grounds_plants_are_the_translations_by_themselves() {
        fn by_itself(all: &'static [(&str, &str)]) -> Asked {
            Asked::by_itself(NVIDIA, false, |name| all.iter().find(|a| a.0 == name).map(|a| a.1.to_owned()))
        }
        assert_eq!(by_itself(&[]), Asked { ground: false, ..says(&[]) });
        assert!(by_itself(&[]).forms(GROUND[0], Stage::Mesh, None).is_empty() && by_itself(&[]).forms(GROUND[1], Stage::Mesh, None).is_empty());
        assert_eq!(by_itself(&[]).forms(BONED[0], Stage::Mesh, None), [WIDE, OWN]);
        // What is said counts, either way.
        for (word, ours) in [("1", true), ("on", true), ("0", false), (" off ", false)] {
            let said: &'static [(&str, &str)] = vec![(GROUND_SWITCH, word)].leak();
            assert_eq!((by_itself(said), by_itself(said).ground), (says(said), ours), "{word}");
        }
        // The forms that ours alone have bring ours with them, also when they only take turns.
        let needing: [&'static [(&str, &str)]; 5] = [
            &[("XIAOHU_NATIVE_GRASS_NEAR", "1")],
            &[("XIAOHU_NATIVE_PC_PARTS", "grass_near,nothing:40")],
            &[("XIAOHU_NATIVE_PAIR_PACK", "1")],
            &[("XIAOHU_NATIVE_PAIR_PACK", "a6a6702e5c2a8ba9")],
            &[("XIAOHU_NATIVE_WIDE_PAIRS", "1")],
        ];
        for needs in needing {
            assert_eq!(by_itself(needs), says(needs), "{needs:?}");
            assert!(by_itself(needs).ground, "{needs:?}");
        }
        // What names other programs does not: cars' halves, the vote of plants on bones, the closer test.
        let others: [&'static [(&str, &str)]; 5] = [
            &[("XIAOHU_NATIVE_PAIR_PACK", "cars,people")],
            &[("XIAOHU_NATIVE_GROUP_VOTE", "1")],
            &[("XIAOHU_NATIVE_SKIP_HIDDEN", "1")],
            &[("XIAOHU_NATIVE_MESH_TRIM", "1")],
            &[("XIAOHU_NATIVE_GRASS_NEAR", "0"), ("XIAOHU_NATIVE_PC_PARTS", "grass_near")],
        ];
        for other in others {
            assert_eq!(by_itself(other), Asked { ground: false, ..says(other) }, "{other:?}");
        }
        // A word against them goes before a form of theirs, as it did.
        assert!(!by_itself(&[(GROUND_SWITCH, "0"), ("XIAOHU_NATIVE_GRASS_NEAR", "1")]).ground);
        assert_ne!(key_of(by_itself(&[])), key_of(says(&[])), "other pipelines: they are looked through once");
        for maker in [0x1002, 0x8086, 0] {
            assert_eq!(Asked::by_itself(maker, false, |_| None), NONE);
            assert_eq!(Asked::by_itself(maker, false, |_| Some("1".to_owned())), NONE);
        }
    }

    #[test]
    fn a_switch_is_for_its_group_alone() {
        let (grass, thing, tree, light) = (GROUND[0], BONED[0], LEAVES[0].0, BASE[0]);
        let forms = |a: Asked| [(grass, Stage::Mesh), (thing, Stage::Mesh), (tree, Stage::Mesh), (light, Stage::Compute), (7, Stage::Compute)].map(|(h, s)| a.forms(h, s, None).to_vec());
        let (own, wide): (Vec<u8>, Vec<u8>) = (vec![WIDE, OWN], vec![WIDE]);
        assert_eq!(forms(says(&[])), [own.clone(), own.clone(), own.clone(), wide.clone(), vec![]]);
        assert_eq!(forms(says(&[("XIAOHU_NATIVE_GROUND_PLANTS", "0")])), [vec![], own.clone(), own.clone(), wide.clone(), vec![]]);
        assert_eq!(forms(says(&[("XIAOHU_NATIVE_LEAVES", " off ")])), [own.clone(), own.clone(), vec![], wide.clone(), vec![]]);
        assert_eq!(forms(says(&[("XIAOHU_NATIVE_WIDE_LOADS", "0")])), [vec![OWN], vec![OWN], vec![OWN], vec![], vec![]]);
        assert_eq!(forms(says(&[("XIAOHU_NATIVE_WIDE_LOADS", "all"), ("XIAOHU_NATIVE_BONED_THINGS", "no")])), [own.clone(), vec![], own.clone(), wide.clone(), wide.clone()]);
        let some = says(&[("XIAOHU_NATIVE_WIDE_LOADS", "915ED81EA580A276, 0000000000000007")]);
        assert_eq!(forms(some), [own.clone(), own.clone(), own.clone(), wide.clone(), wide]);
        assert!(some.forms(8, Stage::Compute, None).is_empty() && key_of(some) != key_of(says(&[])));
        // With the quad mask it is always the translation's; and the one that is there for its pair stands behind its mesh program alone.
        assert!(says(&[]).forms(LEAVES[1].1[0], Stage::Quad, Some(LEAVES[1].0)).is_empty());
        assert!(says(&[]).forms(WITH_ITS_PAIR, Stage::Pixel, Some(7)).is_empty() && says(&[]).forms(WITH_ITS_PAIR, Stage::Pixel, None).is_empty());
        assert_eq!(says(&[]).forms(WITH_ITS_PAIR, Stage::Pixel, Some(tree)), [WIDE, OWN]);
    }

    /// Programs that are named are the translation's, the others of their group stay ours, and nobody else has another key for it.
    #[test]
    fn some_run_as_the_translation_makes_them() {
        let word = |of: &'static str| Asked::of(NVIDIA, false, |name| (name == "XIAOHU_NATIVE_AS_TRANSLATED").then(|| of.to_owned()));
        let of = |a: Asked| {
            let leaves = LEAVES.map(|(mesh, pixels)| (a.forms(mesh, Stage::Mesh, None).len(), pixels.iter().map(|p| a.forms(*p, Stage::Pixel, Some(mesh)).len()).sum::<usize>()));
            (leaves, GROUND.map(|h| a.forms(h, Stage::Mesh, None).len()), BONED.map(|h| a.forms(h, Stage::Mesh, None).len()))
        };
        let (ours, none) = (says(&[]), [0, 0]);
        let usual = of(ours);
        assert_eq!(usual, (LEAVES.map(|(_, pixels)| (2, 2 * pixels.len())), [2, 2], [2, 2]));
        assert_eq!(of(word("Leaf-Pixels")), (LEAVES.map(|_| (2, 0)), usual.1, usual.2));
        assert_eq!(of(word("leaves")), (LEAVES.map(|_| (0, 0)), usual.1, usual.2));
        assert_eq!(of(word("ground, boned")), (usual.0, none, none));
        assert_eq!(of(word("a6a6702e5c2a8ba9")), (usual.0, [0, 2], usual.2));
        // A word nobody knows takes none of the list; and neither the pipelines nor the key of who says nothing are others than before.
        for nothing in ["", "0", "leaves,7", "grass"] {
            assert_eq!((word(nothing), key_of(word(nothing))), (ours, key_of(ours)), "{nothing}");
        }
        assert!(!String::from_utf8(key_of(ours)).unwrap().contains("as_translated"));
        assert_ne!(key_of(word("ground")), key_of(ours));
        assert_eq!(key_of(word("boned,ground")), key_of(word("ground, boned")));
        // A named one is not taken for a build that asks or is packed either, and another maker's card has nothing of it.
        let votes = |name: &str| match name {
            "XIAOHU_NATIVE_AS_TRANSLATED" => Some("89a622617919c92a".to_owned()),
            "XIAOHU_NATIVE_GROUP_VOTE" => Some("1".to_owned()),
            _ => None,
        };
        assert!(Asked::of(NVIDIA, false, votes).forms(VOTING[0], Stage::Mesh, None).is_empty());
        assert_eq!(Asked::of(0x1002, false, |_| Some("ground".to_owned())), NONE);
        // Fewer leaves far away take both halves.
        let fewer = |name: &str| match name {
            "XIAOHU_NATIVE_AS_TRANSLATED" => Some("leaf-pixels".to_owned()),
            "XIAOHU_NATIVE_FAR_LEAVES" => Some("1".to_owned()),
            _ => None,
        };
        assert_eq!(Asked::of(NVIDIA, false, fewer).stands(LEAVES[0].1[0]), Some(true));
    }

    /// What is left of the word is the host's nought, by which the programs find their tables.
    #[test]
    fn the_distance_of_the_grass_stays_in_its_half_of_the_word() {
        assert_eq!([None, Some("40"), Some(" 12.5 "), Some("0"), Some("-3"), Some("1e9"), Some("NaN"), Some("far")].map(quarters), [240, 160, 50, 40, 40, 4000, 240, 240]);
        assert_eq!(plants_near() >> 16, 0);
        // Of the vote's word the first eight bits are its own and the leaves', whatever is said.
        assert_eq!([None, Some("30"), Some(" 70 "), Some("0"), Some("100"), Some("4000000000"), Some("-5"), Some("half")].map(share), [50, 30, 70, 5, 75, 75, 50, 50]);
        assert_eq!((votes() >> 8, SHARE.2 >> 7), (0, 0));
    }

    /// Three pairs of counts, each at its place, and nothing where no program asked.
    #[test]
    fn the_log_says_where_the_tests_of_groups_are_made() {
        assert_eq!(tested([[0; 2]; 3]), None);
        let line = tested([[11, 12], [21, 22], [31, 32]]).unwrap();
        let parts = ["11 draws of plants on bones with the vote and 12 without", "in 21 dispatches for single things and not in 22 (closer_things)", "in 31 for rigid plants"];
        assert!(parts.iter().all(|part| line.contains(part)) && line.ends_with("and not in 32 (closer_plants)") && !line.contains("  "), "{line}");
        // The words are the same as uncounted, and a program of neither kind counts for none.
        assert_eq!((closer_for(None), closer_for(Some(GROUND[0])), votes_for_a_draw()), (closer(), closer(), votes()));
        assert!(HIDDEN.into_iter().all(|hash| closer_for(Some(hash)) == closer()));
        assert!(!VOTING.iter().any(|hash| GROUND.contains(hash) || HIDDEN.contains(hash)));
    }

    /// The programs written anew are taken if they are asked for, and none of them is of another group.
    #[test]
    fn the_programs_written_anew_have_to_be_asked_for() {
        let forms = |a: Asked| LIGHT.map(|h| a.forms(h, Stage::Compute, None).to_vec());
        assert_eq!(forms(says(&[])), LIGHT.map(|_| vec![]));
        assert_eq!(forms(says(&[("XIAOHU_NATIVE_LIGHT_FORMS", "1")])), LIGHT.map(|_| vec![WIDE, OWN]));
        let others = GROUND.into_iter().chain(BONED).chain(BASE).chain(LEAVES.iter().flat_map(|(m, p)| p.iter().copied().chain([*m])));
        assert!(others.into_iter().all(|h| !LIGHT.contains(&h)));
    }

    /// So are those that put the rays into lists; other switches leave them alone.
    #[test]
    fn the_jobs_of_the_rays_have_to_be_asked_for() {
        let forms = |a: Asked| RAY_JOBS.map(|h| a.forms(h, Stage::Compute, None).to_vec());
        assert_eq!(forms(says(&[])), RAY_JOBS.map(|_| vec![]));
        assert_eq!(forms(says(&[("XIAOHU_NATIVE_WIDE_LOADS", "all"), ("XIAOHU_NATIVE_LIGHT_FORMS", "1")])), RAY_JOBS.map(|_| vec![]));
        assert_eq!(forms(says(&[("XIAOHU_NATIVE_RAY_JOBS", "1")])), RAY_JOBS.map(|_| vec![WIDE, OWN]));
        assert_eq!(forms(says(&[("XIAOHU_NATIVE_RAY_JOBS", "1"), ("XIAOHU_NATIVE_WIDE_LOADS", "0")])), RAY_JOBS.map(|_| vec![OWN]));
        assert_ne!(key_of(says(&[])), key_of(says(&[("XIAOHU_NATIVE_RAY_JOBS", "1")])));
        let others = GROUND.into_iter().chain(BONED).chain(BASE).chain(LIGHT).chain(LEAVES.iter().flat_map(|(m, p)| p.iter().copied().chain([*m])));
        assert!(others.into_iter().all(|h| !RAY_JOBS.contains(&h)));
    }

    /// The other march has to be asked for as well. The wide build of the older text goes by its own switch, and gives way to it.
    #[test]
    fn the_other_march_through_fog_has_to_be_asked_for() {
        let forms = |a: Asked| FOG.map(|h| a.forms(h, Stage::Compute, None).to_vec());
        assert_eq!(forms(says(&[])), FOG.map(|_| vec![]));
        assert_eq!(forms(says(&[("XIAOHU_NATIVE_WIDE_LOADS", "all"), ("XIAOHU_NATIVE_LIGHT_FORMS", "1")])), FOG.map(|_| vec![WIDE]));
        for wide in ["0", "1", "all", "8bbcbda6008eaa37,915ed81ea580a276"] {
            let both = Asked::of(NVIDIA, false, |name| match name {
                "XIAOHU_NATIVE_FOG_MARCH" => Some("1".to_owned()),
                "XIAOHU_NATIVE_WIDE_LOADS" => Some(wide.to_owned()),
                _ => None,
            });
            assert_eq!(forms(both), FOG.map(|_| vec![OWN]), "{wide}");
        }
        assert_ne!(key_of(says(&[])), key_of(says(&[("XIAOHU_NATIVE_FOG_MARCH", "1")])));
        assert!(!Asked::of(0x1002, false, |_| Some("1".to_owned())).fog);
        // It is of no other group: those are asked first, or a switch would have two meanings.
        assert!(FOG.into_iter().all(|h| says(&[("XIAOHU_NATIVE_FOG_MARCH", "1")]).stands(h).is_none()));
        assert_eq!(lacking(says(&[("XIAOHU_NATIVE_FOG_MARCH", "1")]), &pack("nvidia", &[])).iter().filter(|l| *l == "XIAOHU_NATIVE_FOG_MARCH").count(), 1);
        // One program, one place on the list.
        assert_eq!(FOG.into_iter().collect::<std::collections::HashSet<_>>().len(), FOG.len());
    }

    /// By itself it is there on the cards it was made for, and there only; the player's own word goes before that on every card.
    #[test]
    fn the_other_march_is_there_by_itself_on_an_rtx_20_30_and_40() {
        let families: [(&[&str], bool); 6] = [
            (&["NVIDIA GeForce RTX 2060", "NVIDIA GeForce RTX 2080 Ti", "NVIDIA GeForce RTX 2070 with Max-Q Design"], true),
            (&["NVIDIA GeForce RTX 3080", "NVIDIA GeForce RTX 3060", "NVIDIA GeForce RTX 3070 Laptop GPU", "NVIDIA GeForce RTX 2050"], true),
            (&["NVIDIA GeForce RTX 4070", "NVIDIA GeForce RTX 4090 Laptop GPU", "NVIDIA RTX 4000 SFF Ada Generation"], true),
            (&["NVIDIA GeForce RTX 5070", "NVIDIA GeForce RTX 5090 Laptop GPU", "NVIDIA RTX PRO 6000 Blackwell Workstation Edition"], false),
            (&["NVIDIA GeForce GTX 1660 Ti", "NVIDIA GeForce GTX 1080", "NVIDIA GeForce RTX 6090", ""], false),
            (&["AMD Radeon RX 7900 XT", "Intel(R) Arc(TM) B580 Graphics"], false),
        ];
        for (cards, there) in families {
            for card in cards {
                assert_eq!(fog_by_itself(card, false), there && FOG_BY_ITSELF, "{card}");
                assert!(!fog_by_itself(card, true), "{card} under Wine");
            }
        }
    }

    #[test]
    fn mesh_programs_are_trimmed_if_that_is_asked_for() {
        let trims = |said: &'static [(&str, &str)]| trims_of(says(said), 7);
        assert!(!trims(&[]) && !trims(&[("XIAOHU_NATIVE_MESH_TRIM", "0")]) && trims(&[("XIAOHU_NATIVE_MESH_TRIM", "1")]) && !NONE.trim);
        assert!(!Asked::of(0x1002, false, |_| Some("1".to_owned())).trim);
        assert_ne!(key_of(says(&[])), key_of(says(&[("XIAOHU_NATIVE_MESH_TRIM", "1")])));
    }

    /// By name only those that are named are made in the other form, and all of it for them.
    #[test]
    fn a_pair_can_be_asked_for_by_its_name() {
        let pairs = |word: &'static str| Asked::of(NVIDIA, false, |name| (name == "XIAOHU_NATIVE_PAIR_PACK").then(|| word.to_owned()));
        assert_eq!(["", "0", "off", "nonsense", "cars,nonsense", "fd08d25a"].map(|w| pairs(w).pairs), [Pairs::No; 6]);
        assert_eq!(["1", " On "].map(|w| pairs(w).pairs), [Pairs::All; 2]);
        let cars = pairs(" Cars ");
        assert!(CARS.into_iter().all(|h| cars.pairs.takes(h) && trims_of(cars, h)) && PEOPLE.into_iter().all(|h| !cars.pairs.takes(h) && !trims_of(cars, h)));
        assert!(!cars.trim && !cars.wide_pairs && !cars.pairs.takes(GROUND[0]));
        let both = pairs("people,cars");
        assert!(CARS.into_iter().chain(PEOPLE).all(|h| both.pairs.takes(h)) && both == pairs("cars, people,cars") && key_of(both) != key_of(cars));
        assert_eq!(pairs("0000000000000007").pairs, Pairs::Of(&[7]));
        // All of them is what it was: nothing is left out, and the wide builds of pairs have a switch of their own.
        assert!(pairs("1").pairs.takes(7) && !trims_of(pairs("1"), 7) && !trims_of(NONE, CARS[0]));
        assert_eq!(Asked::of(0x1002, false, |_| Some("cars".to_owned())), NONE);
        // Who asks for none by name has the key of the versions before.
        assert!(format!("{:?}", pairs("0")).contains(" pairs: false,") && format!("{:?}", pairs("1")).contains(" pairs: true,"));
        // No program is of both kinds, or one word would mean another's.
        assert!(CARS.into_iter().all(|h| !PEOPLE.contains(&h)));
        assert_eq!(lacking(cars, &pack("nvidia-named", &[])).iter().filter(|l| *l == "XIAOHU_NATIVE_PAIR_PACK").count(), 1);
    }

    /// The closer test is there if it is asked for or takes turns, that of trees and plants by a word of its own.
    #[test]
    fn hidden_groups_are_left_out_if_that_is_asked_for() {
        let there = |said: &'static [(&str, &str)]| HIDDEN.map(|h| says(said).forms(h, Stage::Compute, None).contains(&OWN));
        assert_eq!(there(&[]), [false; 2]);
        assert_eq!(there(&[("XIAOHU_NATIVE_SKIP_HIDDEN", "1")]), [true, false]);
        assert_eq!(there(&[("XIAOHU_NATIVE_SKIP_HIDDEN_PLANTS", "on")]), [false, true]);
        assert_eq!(there(&[("XIAOHU_NATIVE_PC_PARTS", "exact_waits, closer_things,nothing:30")]), [true, false]);
        assert_eq!(there(&[("XIAOHU_NATIVE_PC_PARTS", "closer_things,closer_plants")]), [true; 2]);
        // (Who says no means it, as with every part.)
        assert_eq!(there(&[("XIAOHU_NATIVE_PC_PARTS", "closer_things"), ("XIAOHU_NATIVE_SKIP_HIDDEN", "0")]), [false; 2]);
        assert_eq!(Asked::of(0x1002, false, |_| Some("1".to_owned())).hidden, [false; 2]);
        assert_ne!(key_of(says(&[])), key_of(says(&[("XIAOHU_NATIVE_SKIP_HIDDEN", "1")])));
        // Asking for `cull_reads` or `small_meshlets` brings `OWN` in even where neither closer test is on (e.g. without rays).
        assert_eq!(there(&[("XIAOHU_NATIVE_CULL_READS", "1")]), [true; 2]);
        assert_eq!(there(&[("XIAOHU_NATIVE_PC_PARTS", "cull_reads,nothing:40")]), [true; 2]);
        assert_eq!(there(&[("XIAOHU_NATIVE_PC_PARTS", "cull_reads"), ("XIAOHU_NATIVE_CULL_READS", "0")]), [false; 2]);
        assert_eq!(there(&[("XIAOHU_NATIVE_SMALL_MESHLETS", "1")]), [true; 2]);
        assert_eq!(there(&[("XIAOHU_NATIVE_PC_PARTS", "small_meshlets,nothing:40")]), [true; 2]);
        assert_eq!(there(&[("XIAOHU_NATIVE_PC_PARTS", "small_meshlets"), ("XIAOHU_NATIVE_SMALL_MESHLETS", "0")]), [false; 2]);
        assert_eq!(there(&[("XIAOHU_NATIVE_TINY_SOONER", "2")]), [true; 2]);
        assert_eq!(there(&[("XIAOHU_NATIVE_TINY_SOONER", "2"), ("XIAOHU_NATIVE_SMALL_MESHLETS", "0")]), [false; 2]);
        assert_eq!(small_tenths_with(None, 1.0), 10);
        assert_eq!(small_tenths_with(Some("1.5"), 1.0), 15);
        assert_eq!([None, Some(""), Some("0.5"), Some("0.8"), Some("1.0"), Some("0.01"), Some("99"), Some("1e38"), Some("-1"), Some("nan"), Some("inf")].map(small_tenths_of), [5, 5, 5, 8, 10, 2, 40, 40, 2, 5, 5]);
        // Only main G-buffer phases allow sub-pixel culling; shadows, reflections, water, depth prepass, RT structures and unknown phases never do.
        for phase in [66, 67, 69, 70, 71, 73, 74, 75, 76, 77, 79, 82, 83, 84, 85] {
            assert!(is_main_gbuffer_phase(Some(phase)), "main g-buffer phase {phase}");
        }
        for phase in [None, Some(1), Some(11), Some(15), Some(17), Some(18), Some(21), Some(22), Some(23), Some(24), Some(25), Some(26), Some(42), Some(43), Some(46), Some(47), Some(48), Some(65), Some(78)] {
            assert!(!is_main_gbuffer_phase(phase), "non-main-gbuffer phase {phase:?}");
        }
        assert_eq!(small_meshlets_tenths_in(false, Some(67), || unreachable!(), || unreachable!()), 0);
        assert_eq!(small_meshlets_tenths_in(true, Some(21), || unreachable!(), || unreachable!()), 0);
        assert_eq!(small_meshlets_tenths_in(true, None, || unreachable!(), || unreachable!()), 0);
        assert_eq!(small_meshlets_tenths_in(true, Some(67), || true, || unreachable!()), 0);
        assert_eq!(small_meshlets_tenths_in(true, Some(67), || false, || 5), 5);
        assert_eq!(closer_in(true, false, true, false, 5), 1);
        assert_eq!(closer_in(true, true, true, true, 5), 1 | 2 | 4 | (5 << 3));
        assert_eq!(closer_in(false, false, false, true, 40) >> 10, 0);
        assert_eq!(reads_said([0, 0], [0, 0], || unreachable!()), None);
        assert!(!reads_said([10, 2], [0, 12], || unreachable!()).unwrap().contains("small_meshlets"));
        let line = reads_said([10, 2], [7, 5], || 5).unwrap();
        assert!(line.contains("7 dispatches culled groups under 0.5 px and 5 kept all (XIAOHU_NATIVE_SMALL_MESHLETS, small_meshlets)"), "{line}");
        // The word has no other bits, and bits 2..9 only where a program that knows of them is in place.
        assert_eq!((closer() >> 10, closer() >> 2 != 0 && !crate::render::renewed::reads_together()), (0, false));
    }

    /// "Faster ray tracing on NVIDIA" asks for the programs of the light and the closer test of single things, and for nothing else here.
    #[test]
    fn one_word_asks_for_the_light_and_the_closer_test() {
        let by_the_word = |maker| Asked::of(maker, false, |name| super::super::faster_rays::asks_for(name, None).then(|| "1".to_owned()));
        assert_eq!(by_the_word(NVIDIA), Asked { light: true, hidden: [true, false], ..says(&[]) });
        assert_eq!(by_the_word(0x1002), NONE);
        assert_ne!(key_of(by_the_word(NVIDIA)), key_of(says(&[])));
    }

    /// "Leaner drawing of objects on NVIDIA" asks for packed pairs, trimmed mesh outputs and wide builds of our pairs, and for nothing else here.
    #[test]
    fn one_word_asks_for_leaner_objects() {
        let by_the_word = |maker| Asked::of(maker, false, |name| super::super::leaner_objects::asks_for(name, None).then(|| "1".to_owned()));
        assert_eq!(by_the_word(NVIDIA), Asked { wide_pairs: true, pairs: Pairs::All, trim: true, ..says(&[]) });
        assert_eq!(by_the_word(0x1002), NONE);
        assert_ne!(key_of(by_the_word(NVIDIA)), key_of(says(&[])));
        // Its own switch goes first (for `cars,people`, or `0`).
        let narrower = Asked::of(NVIDIA, false, |name| {
            let own = match name {
                "XIAOHU_NATIVE_PAIR_PACK" => Some("cars,people".to_owned()),
                "XIAOHU_NATIVE_MESH_TRIM" => Some("0".to_owned()),
                _ => None,
            };
            own.or_else(|| super::super::leaner_objects::asks_for(name, None).then(|| "1".to_owned()))
        });
        assert_eq!(narrower.pairs, says(&[("XIAOHU_NATIVE_PAIR_PACK", "cars,people")]).pairs);
        assert!(!narrower.trim && narrower.wide_pairs);
        assert_ne!(key_of(narrower), key_of(by_the_word(NVIDIA)));
    }

    /// Who asks for nothing gets the builds without a question, as before there were others: those that ask are for their switch, or for taking turns.
    #[test]
    fn only_who_wants_it_runs_a_program_that_asks() {
        let programs = [GROUND[0], GROUND[1], VOTING[0], VOTING[1], LEAVES[0].0, BONED[0]];
        let asks = |said: &'static [(&str, &str)]| programs.map(|h| says(said).forms(h, Stage::Mesh, None).iter().any(|form| *form > OWN_PAIR_WIDE));
        let (none, grass, votes) = ([false; 6], [true, true, false, false, false, false], [false, false, true, true, false, false]);
        assert_eq!(asks(&[]), none);
        assert_eq!(asks(&[("XIAOHU_NATIVE_GRASS_NEAR", "0"), ("XIAOHU_NATIVE_GROUP_VOTE", "0")]), none);
        assert_eq!(asks(&[("XIAOHU_NATIVE_GRASS_NEAR", "1")]), grass);
        assert_eq!(asks(&[("XIAOHU_NATIVE_GROUP_VOTE", "1")]), votes);
        assert_eq!(asks(&[("XIAOHU_NATIVE_PC_PARTS", "grass_near,nothing:40")]), grass);
        assert_eq!(asks(&[("XIAOHU_NATIVE_PC_PARTS", "group_vote,nothing:40"), ("XIAOHU_NATIVE_LEAVES", "0")]), none);
        assert_eq!(says(&[("XIAOHU_NATIVE_GRASS_NEAR", "1"), ("XIAOHU_NATIVE_WIDE_LOADS", "0")]).forms(GROUND[0], Stage::Mesh, None), [OWN + FURTHER, OWN]);
        assert!(VOTING.iter().all(|hash| LEAVES.iter().any(|(mesh, _)| mesh == hash)));
        // Their pipelines are others, and with another maker's card there are none.
        assert_ne!(key_of(says(&[])), key_of(says(&[("XIAOHU_NATIVE_GROUP_VOTE", "1")])));
        assert!(!NONE.asks(GROUND[0]) && !NONE.asks(VOTING[0]) && !NONE.asks(FEWER[0]));
        // Trees and bushes with fewer leaves: both halves of each pair, or the leaves that stay would not grow.
        let fewer = says(&[("XIAOHU_NATIVE_FAR_LEAVES", "1")]);
        for (mesh, pixels) in LEAVES {
            assert!(pixels.iter().all(|pixel| fewer.asks(*pixel) == fewer.asks(mesh)) && !says(&[]).asks(mesh), "{mesh:016x}");
        }
        assert_eq!(LEAVES.iter().filter(|(mesh, _)| fewer.asks(*mesh)).count(), 2);

        // Of a pair the code that asks and what stands for it go together. An older pack has neither, and that is said.
        let (mesh, pixel) = (Data::of(MESH).written(), Data::of(PIXEL).written());
        let (bush, leaf) = (LEAVES[1].0, LEAVES[1].1[0]);
        let words = |part, end: &[u8]| [container(part, &[value("halves", 0, 1, 0xf)]), end.to_vec()].concat();
        let mut programs = vec![
            (bush, 4, 0, mesh.clone(), b"title's".to_vec()),
            (bush, 4, OWN, mesh.clone(), b"ours".to_vec()),
            (bush, 4, OWN_PAIR, vec![], words(b"OSG1", b"plain")),
            (leaf, 2, 0, pixel.clone(), b"title's".to_vec()),
            (leaf, 2, OWN, pixel, b"ours".to_vec()),
            (leaf, 2, OWN_PAIR, vec![], words(b"ISG1", b"")),
        ];
        let older = pack("nvidia", &programs);
        programs.push((bush, 4, OWN + FURTHER, mesh, b"ours, asks".to_vec()));
        programs.push((bush, 4, OWN_PAIR + FURTHER, vec![], words(b"OSG1", b"asks")));
        let newer = pack("nvidia", &programs);
        let wants = says(&[("XIAOHU_NATIVE_GROUP_VOTE", "1")]);
        let of = |asked: Asked, pack: &Pack| {
            let pair = pair_of(asked, pack, bush, leaf).unwrap();
            let alone = program_of(asked, pack, bush, Stage::Mesh, None).unwrap();
            (pair.codes[0].ends_with(b"asks"), pair.stands[0].as_ref().unwrap().code.to_vec(), alone.code.to_vec())
        };
        assert_eq!(of(says(&[]), &newer), (false, b"ours".to_vec(), b"ours".to_vec()));
        assert_eq!(of(wants, &newer), (true, b"ours, asks".to_vec(), b"ours, asks".to_vec()));
        assert_eq!(of(wants, &older), (false, b"ours".to_vec(), b"ours".to_vec()));
        let named = |pack: &Pack| lacking(wants, pack).iter().any(|l| l == "XIAOHU_NATIVE_GROUP_VOTE");
        assert!(named(&older) && !named(&newer));
        // With fewer leaves the pixel program's half is another one as well.
        programs.push((leaf, 2, OWN + FURTHER, Data::of(PIXEL).written(), b"ours, asks".to_vec()));
        programs.push((leaf, 2, OWN_PAIR + FURTHER, vec![], words(b"ISG1", b"asks")));
        let both = pair_of(says(&[("XIAOHU_NATIVE_FAR_LEAVES", "1")]), &pack("nvidia", &programs), bush, leaf).unwrap();
        assert!(both.codes.iter().all(|c| c.ends_with(b"asks")) && both.stands.iter().all(|p| p.as_ref().unwrap().code.ends_with(b"asks")));
    }

    #[test]
    fn under_wine_the_wide_builds_have_to_be_asked_for() {
        let wide = |said: Option<&str>| Asked::of(NVIDIA, true, |name| said.filter(|_| name == "XIAOHU_NATIVE_WIDE_LOADS").map(str::to_owned)).wide;
        assert_eq!([None, Some(""), Some("1"), Some("all"), Some("0")].map(wide), [Wide::No, Wide::No, Wide::Ours, Wide::All, Wide::No]);
        assert_eq!([Some("915ed81ea580a276"), Some("915ed81e"), Some("915ed81ea580a276,x")].map(wide), [Wide::Also(&[0x915e_d81e_a580_a276]), Wide::No, Wide::No]);
    }

    /// Both programs of a pair or neither, and only two that fit.
    #[test]
    fn a_pair_is_taken_whole() {
        let words = |part, n| container(part, &[value("halves", 0, 1, n)]);
        let (mesh, pixel) = (Data::of(MESH).written(), Data::of(PIXEL).written());
        let (grass, tree, leaf) = (GROUND[0], LEAVES[0].0, LEAVES[0].1[0]);
        let mut programs = vec![
            (1, 4, 0, mesh.clone(), b"m".to_vec()),
            (1, 4, PACKED, vec![1; 8], words(b"OSG1", 0xf)),
            (2, 2, 0, pixel.clone(), b"p".to_vec()),
            (2, 2, PACKED, vec![1; 8], words(b"ISG1", 0xf)),
            // Of another width, and one without the form.
            (3, 2, 0, pixel.clone(), b"q".to_vec()),
            (3, 2, PACKED, vec![1; 8], words(b"ISG1", 0b1)),
            // One whose words look the same and lie by other values, and one that does not say by which.
            (5, 2, 0, pixel.clone(), b"s".to_vec()),
            (5, 2, PACKED, vec![2; 8], words(b"ISG1", 0xf)),
            (6, 2, 0, pixel.clone(), b"t".to_vec()),
            (6, 2, PACKED, vec![], words(b"ISG1", 0xf)),
            (4, 2, 0, pixel.clone(), b"r".to_vec()),
        ];
        for (hash, stage, bindings, part) in [(grass, 4, &mesh, b"OSG1"), (tree, 4, &mesh, b"OSG1"), (leaf, 2, &pixel, b"ISG1")] {
            programs.push((hash, stage, 0, bindings.clone(), b"title's".to_vec()));
            programs.push((hash, stage, OWN, bindings.clone(), b"ours".to_vec()));
            programs.push((hash, stage, WIDE, bindings.clone(), b"ours, wide".to_vec()));
            programs.push((hash, stage, OWN_PAIR, if hash == grass { vec![1; 8] } else { vec![] }, words(part, 0xf)));
            // (The leaf's pixel program has no such build.)
            if hash != leaf {
                programs.push((hash, stage, OWN_PAIR_WIDE, vec![], [words(part, 0xf), b"wide".to_vec()].concat()));
            }
        }
        let pack = pack("nvidia", &programs);
        let all = says(&[("XIAOHU_NATIVE_PAIR_PACK", "1")]);
        let there = |asked, mesh, pixel| pair_of(asked, &pack, mesh, pixel).is_some();
        assert!(there(all, 1, 2) && !there(all, 1, 3) && !there(all, 1, 4) && !there(all, 9, 2));
        assert!(!there(all, 1, 5) && !there(all, 1, 6) && !there(all, grass, 5));
        // What stands for a pair binds what its codes do: ours as it is and never its wide build, the usual form where the code is a translation's.
        let stands = |mesh, pixel| pair_of(all, &pack, mesh, pixel).unwrap().stands.map(|p| p.map(|p| p.code.to_vec()));
        assert_eq!((stands(1, 2), stands(grass, 2)), ([None, None], [Some(b"ours".to_vec()), None]));
        assert_eq!(stands(tree, leaf), [Some(b"ours".to_vec()), Some(b"ours".to_vec())]);
        assert!(there(all, grass, 2) && there(all, tree, leaf));
        // The wide builds of pairs, where there is one, with what the wide build that stands alone binds; not without the wide builds.
        let wide = says(&[("XIAOHU_NATIVE_PAIR_PACK", "1"), ("XIAOHU_NATIVE_WIDE_PAIRS", "1")]);
        let of = |asked| pair_of(asked, &pack, tree, leaf).unwrap();
        assert_eq!(of(wide).stands.map(|p| p.unwrap().code.to_vec()), [b"ours, wide".to_vec(), b"ours".to_vec()]);
        assert_eq!([of(wide), of(all)].map(|p| p.codes.map(|c| c.ends_with(b"wide"))), [[true, false], [false, false]]);
        assert!(!of(Asked { wide: Wide::No, ..wide }).codes[0].ends_with(b"wide"));
        // By name it is that one alone, with its wide build; the leaves keep to their own switch.
        let named = Asked { pairs: Pairs::Of(&[GROUND[0]]), ..says(&[]) };
        assert!(there(named, grass, 2) && !there(named, 1, 2) && there(named, tree, leaf));
        let wides = |asked, mesh, pixel| pair_of(asked, &pack, mesh, pixel).unwrap().codes.map(|c| c.ends_with(b"wide"));
        assert_eq!([wides(named, grass, 2), wides(named, tree, leaf), wides(Asked { wide: Wide::No, ..named }, grass, 2)], [[true, false], [false; 2], [false; 2]]);
        // A switch that is on while the pack has nothing for it is named.
        let lacks = |said| lacking(says(said), &pack);
        assert_eq!(lacks(&[]), ["XIAOHU_NATIVE_BONED_THINGS", "XIAOHU_NATIVE_WIDE_LOADS"]);
        let named = [("XIAOHU_NATIVE_BONED_THINGS", "0"), ("XIAOHU_NATIVE_WIDE_LOADS", "0000000000000063"), ("XIAOHU_NATIVE_LIGHT_FORMS", "1"), ("XIAOHU_NATIVE_WIDE_PAIRS", "1"), ("XIAOHU_NATIVE_RAY_JOBS", "1")];
        assert_eq!(lacks(Box::leak(Box::new(named))), ["XIAOHU_NATIVE_LIGHT_FORMS", "XIAOHU_NATIVE_RAY_JOBS", "XIAOHU_NATIVE_WIDE_LOADS", "XIAOHU_NATIVE_WIDE_LOADS=0000000000000063"]);
        assert!(lacking(NONE, &pack).is_empty());
        // Should the driver not take ours, the usual one runs in its place where it binds the same.
        let instead = |hash, code: &[u8]| pack.usual_instead(hash, Stage::Mesh, code).map(|c| c.to_vec());
        assert_eq!((instead(grass, b"ours"), instead(grass, b"title's"), instead(1, b"m")), (Some(b"title's".to_vec()), None, None));
        // A leaf's pair build beside anything else is another form.
        assert!(!there(all, tree, 2) && !there(all, 1, leaf));
        let without = says(&[]);
        assert_eq!(without, says(&[("XIAOHU_NATIVE_PAIR_PACK", "0")]));
        assert!(!there(without, 1, 2) && !there(without, grass, 2) && there(without, tree, leaf));
        // The ground's group is off: its mesh program is the translation, which has no such form in this pack.
        assert!(!there(says(&[("XIAOHU_NATIVE_PAIR_PACK", "1"), ("XIAOHU_NATIVE_GROUND_PLANTS", "0")]), grass, 2));
        assert!(!there(NONE, 1, 2) && program_of(NONE, &pack, grass, Stage::Mesh, None).is_none());
        assert_eq!(&program_of(all, &pack, grass, Stage::Mesh, None).unwrap().code[..], b"ours, wide");
        assert_eq!(&program_of(says(&[("XIAOHU_NATIVE_WIDE_LOADS", "0")]), &pack, grass, Stage::Mesh, None).unwrap().code[..], b"ours");
        assert!(program_of(all, &pack, 1, Stage::Mesh, None).is_none());
    }

    #[test]
    fn short_leaves_defaults_off_and_uses_own_forms_for_89a62261_alone() {
        let (mesh_b, pixel_b) = (Data::of(MESH).written(), Data::of(PIXEL).written());
        let (skinned, pixel, rigid) = (SHORT_LEAVES_MESH, LEAVES[1].1[0], LEAVES[0].0);
        let base = says(&[]);
        let short = says(&[("XIAOHU_NATIVE_SHORT_LEAVES", "1")]);
        assert!(!base.short_leaves && short.short_leaves && !NONE.short_leaves);
        assert_eq!(Asked::of(0x1002, false, |_| Some("1".to_owned())), NONE);
        // Default key omits `short_leaves: false`; enabling changes the pipeline key.
        assert!(!String::from_utf8(key_of(base)).unwrap().contains("short_leaves"));
        assert_ne!(key_of(base), key_of(short));
        // Only 89a62261 drops WIDE -> OWN; rigid leaves and other groups keep WIDE, OWN.
        assert_eq!(base.forms(skinned, Stage::Mesh, None), [WIDE, OWN]);
        assert_eq!(short.forms(skinned, Stage::Mesh, None), [OWN]);
        assert_eq!(short.forms(rigid, Stage::Mesh, None), [WIDE, OWN]);
        assert_eq!(short.forms(pixel, Stage::Pixel, Some(skinned)), [WIDE, OWN]);
        // LEAVES=0 and AS_TRANSLATED still take precedence over SHORT_LEAVES.
        assert!(says(&[("XIAOHU_NATIVE_SHORT_LEAVES", "1"), ("XIAOHU_NATIVE_LEAVES", "0")]).forms(skinned, Stage::Mesh, None).is_empty());
        assert!(says(&[("XIAOHU_NATIVE_SHORT_LEAVES", "1"), ("XIAOHU_NATIVE_AS_TRANSLATED", "89a622617919c92a")]).forms(skinned, Stage::Mesh, None).is_empty());
        // GROUP_VOTE / FAR_LEAVES keep using their ASKS builds instead of SHORT_LEAVES.
        assert_eq!(
            says(&[("XIAOHU_NATIVE_SHORT_LEAVES", "1"), ("XIAOHU_NATIVE_GROUP_VOTE", "1")]).forms(skinned, Stage::Mesh, None),
            [WIDE + FURTHER, OWN + FURTHER, WIDE, OWN]
        );
        // With WIDE_PAIRS=1, 89a62261 pair keeps OWN_PAIR / OWN when SHORT_LEAVES=1 so `renewed` stays in place.
        let words = |part, end: &[u8]| [container(part, &[value("halves", 0, 1, 0xf)]), end.to_vec()].concat();
        let pack = pack(
            "nvidia-short-leaves",
            &[
                (skinned, 4, 0, mesh_b.clone(), b"title's".to_vec()),
                (skinned, 4, OWN, mesh_b.clone(), b"ours".to_vec()),
                (skinned, 4, WIDE, mesh_b.clone(), b"ours, wide".to_vec()),
                (skinned, 4, OWN_PAIR, vec![], words(b"OSG1", b"pair")),
                (skinned, 4, OWN_PAIR_WIDE, vec![], words(b"OSG1", b"wide")),
                (pixel, 2, 0, pixel_b.clone(), b"title's".to_vec()),
                (pixel, 2, OWN, pixel_b, b"ours".to_vec()),
                (pixel, 2, OWN_PAIR, vec![], words(b"ISG1", b"")),
            ],
        );
        let wide_only = says(&[("XIAOHU_NATIVE_WIDE_PAIRS", "1")]);
        let wide_short = says(&[("XIAOHU_NATIVE_WIDE_PAIRS", "1"), ("XIAOHU_NATIVE_SHORT_LEAVES", "1")]);
        let p_wide = pair_of(wide_only, &pack, skinned, pixel).unwrap();
        let p_short = pair_of(wide_short, &pack, skinned, pixel).unwrap();
        assert!(p_wide.codes[0].ends_with(b"wide") && p_wide.stands[0].as_ref().unwrap().code.ends_with(b"wide"));
        assert!(p_short.codes[0].ends_with(b"pair") && &p_short.stands[0].as_ref().unwrap().code[..] == b"ours");
    }

    /// `SAVINGS` brings `closer_plants` and `SHORT_LEAVES` through `says` on NVIDIA alone; a switch of their own goes first.
    #[test]
    fn savings_switches_enable_closer_plants_and_short_leaves_and_own_switch_wins() {
        let from_savings = |maker, own: &'static [(&str, &str)]| {
            Asked::of(maker, false, |name| {
                own.iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| (*v).to_owned())
                    .or_else(|| {
                        ["XIAOHU_NATIVE_SKIP_HIDDEN_PLANTS", super::super::renewed::SHORT_LEAVES_SWITCH]
                            .contains(&name)
                            .then(|| "1".to_owned())
                    })
            })
        };
        let on = from_savings(NVIDIA, &[]);
        assert_eq!((on.hidden, on.short_leaves), ([false, true], true));
        assert_ne!(key_of(on), key_of(says(&[])));
        assert_eq!(from_savings(0x1002, &[]), NONE);
        let back = from_savings(NVIDIA, &[("XIAOHU_NATIVE_SKIP_HIDDEN_PLANTS", "0"), ("XIAOHU_NATIVE_SHORT_LEAVES", "0")]);
        assert_eq!((back.hidden, back.short_leaves), ([false, false], false));
    }

    #[test]
    fn small_parts_at_speed_targets_single_objects_at_speed_alone() {
        let there = |said: &'static [(&str, &str)]| HIDDEN.map(|h| says(said).forms(h, Stage::Compute, None).contains(&OWN));
        // Brings OWN for HIDDEN[0] (single objects: cars, props) alone, never HIDDEN[1] (batched trees/foliage).
        assert_eq!(there(&[("XIAOHU_NATIVE_SMALL_PARTS_AT_SPEED", "1")]), [true, false]);
        assert_eq!(there(&[("XIAOHU_NATIVE_PC_PARTS", "small_parts_at_speed,nothing:60")]), [true, false]);
        assert_eq!(there(&[("XIAOHU_NATIVE_PC_PARTS", "small_parts_at_speed"), ("XIAOHU_NATIVE_SMALL_PARTS_AT_SPEED", "0")]), [false, false]);
        assert_eq!(Asked::of(0x1002, false, |_| Some("1".to_owned())).hidden, [false, false]);
        assert_eq!(
            [None, Some(""), Some("2.0"), Some("1.5"), Some("0.1"), Some("99"), Some("-1"), Some("nan"), Some("inf")].map(small_speed_tenths_of),
            [20, 20, 20, 15, 5, 60, 5, 20, 20]
        );
        // Only active for HIDDEN[0] while fast, in main G-buffer phases, outside cutscenes.
        assert_eq!(small_parts_at_speed_tenths_in(false, Some(HIDDEN[0]), true, Some(67), || unreachable!(), || unreachable!()), 0);
        assert_eq!(small_parts_at_speed_tenths_in(true, Some(HIDDEN[1]), true, Some(67), || unreachable!(), || unreachable!()), 0);
        assert_eq!(small_parts_at_speed_tenths_in(true, None, true, Some(67), || unreachable!(), || unreachable!()), 0);
        assert_eq!(small_parts_at_speed_tenths_in(true, Some(HIDDEN[0]), false, Some(67), || unreachable!(), || unreachable!()), 0);
        assert_eq!(small_parts_at_speed_tenths_in(true, Some(HIDDEN[0]), true, Some(25), || unreachable!(), || unreachable!()), 0);
        assert_eq!(small_parts_at_speed_tenths_in(true, Some(HIDDEN[0]), true, Some(43), || unreachable!(), || unreachable!()), 0);
        assert_eq!(small_parts_at_speed_tenths_in(true, Some(HIDDEN[0]), true, Some(67), || true, || unreachable!()), 0);
        assert_eq!(small_parts_at_speed_tenths_in(true, Some(HIDDEN[0]), true, Some(67), || false, || 20), 20);
        // Monotonic composition with static SMALL_MESHLETS: never weakens baseline, raises at speed.
        assert_eq!(5u32.max(small_parts_at_speed_tenths_in(true, Some(HIDDEN[0]), false, Some(67), || false, || 20)), 5);
        assert_eq!(5u32.max(small_parts_at_speed_tenths_in(true, Some(HIDDEN[0]), true, Some(67), || false, || 20)), 20);
        assert_eq!(closer_in(false, false, true, true, 20), 4 | (20 << 3));
        let line = reads_said_with_speed([10, 0], [0, 10], [6, 4], || unreachable!(), || 20, || 24.5).unwrap();
        assert!(!line.contains("small_meshlets"), "must not report static small_meshlets when off: {line}");
        assert!(line.contains("at speed (24.5 m/s): 6 single-object dispatches culled groups under 2.0 px and 4 kept baseline"), "{line}");
    }

    #[test]
    fn leaf_pixels_fast_and_trunk_dry_fast_use_own_forms_for_their_pixel_hashes_alone() {
        let (mesh_b, pixel_b) = (Data::of(MESH).written(), Data::of(PIXEL).written());
        let (rigid_mesh, rigid_leaf) = (LEAVES[0].0, LEAF_PIXELS_EARLY[0]);
        let (skinned_mesh, skinned_leaf) = (LEAVES[1].0, LEAF_PIXELS_EARLY[1]);
        let (rigid_trunk_mesh, rigid_trunk) = (LEAVES[2].0, TRUNK_PIXELS_DRY[0]);
        let (skinned_trunk_mesh, skinned_trunk) = (LEAVES[3].0, TRUNK_PIXELS_DRY[1]);
        let base = says(&[]);
        let leaf_on = says(&[("XIAOHU_NATIVE_PC_LEAF_PIXELS_FAST", "1")]);
        let leaf_turns = says(&[("XIAOHU_NATIVE_PC_PARTS", "leaf_pixels_fast,nothing:60")]);
        let trunk_on = says(&[("XIAOHU_NATIVE_PC_TRUNK_DRY_FAST", "1")]);
        let trunk_turns = says(&[("XIAOHU_NATIVE_PC_PARTS", "trunk_dry_fast,nothing:60")]);
        assert!(!base.leaf_pixels_fast && !base.trunk_dry_fast && !NONE.leaf_pixels_fast && !NONE.trunk_dry_fast);
        assert!(leaf_on.leaf_pixels_fast && leaf_turns.leaf_pixels_fast && !leaf_on.trunk_dry_fast);
        assert!(trunk_on.trunk_dry_fast && trunk_turns.trunk_dry_fast && !trunk_on.leaf_pixels_fast);
        // Default key omits both `false` fields; enabling either separates the pipeline cache key.
        let base_key = String::from_utf8(key_of(base)).unwrap();
        assert!(!base_key.contains("leaf_pixels_fast") && !base_key.contains("trunk_dry_fast"));
        assert_ne!(key_of(base), key_of(leaf_on));
        assert_ne!(key_of(base), key_of(trunk_on));
        // Only the targeted pixel hashes drop WIDE -> OWN; mesh hashes and untargeted pixels keep [WIDE, OWN].
        assert_eq!(base.forms(rigid_leaf, Stage::Pixel, Some(rigid_mesh)), [WIDE, OWN]);
        assert_eq!(leaf_on.forms(rigid_leaf, Stage::Pixel, Some(rigid_mesh)), [OWN]);
        assert_eq!(leaf_on.forms(skinned_leaf, Stage::Pixel, Some(skinned_mesh)), [OWN]);
        assert_eq!(leaf_on.forms(rigid_mesh, Stage::Mesh, None), [WIDE, OWN]);
        assert_eq!(leaf_on.forms(rigid_trunk, Stage::Pixel, Some(rigid_trunk_mesh)), [WIDE, OWN]);
        assert_eq!(trunk_on.forms(rigid_trunk, Stage::Pixel, Some(rigid_trunk_mesh)), [OWN]);
        assert_eq!(trunk_on.forms(skinned_trunk, Stage::Pixel, Some(skinned_trunk_mesh)), [OWN]);
        assert_eq!(trunk_on.forms(rigid_leaf, Stage::Pixel, Some(rigid_mesh)), [WIDE, OWN]);
        // Explicit `=0` overrides `PC_PARTS`, and LEAVES=0 / AS_TRANSLATED / FAR_LEAVES take precedence.
        assert!(!says(&[("XIAOHU_NATIVE_PC_PARTS", "leaf_pixels_fast"), ("XIAOHU_NATIVE_PC_LEAF_PIXELS_FAST", "0")]).leaf_pixels_fast);
        assert!(says(&[("XIAOHU_NATIVE_PC_LEAF_PIXELS_FAST", "1"), ("XIAOHU_NATIVE_LEAVES", "0")]).forms(rigid_leaf, Stage::Pixel, Some(rigid_mesh)).is_empty());
        assert!(says(&[("XIAOHU_NATIVE_PC_TRUNK_DRY_FAST", "1"), ("XIAOHU_NATIVE_AS_TRANSLATED", "47ec43235084505f")]).forms(rigid_trunk, Stage::Pixel, Some(rigid_trunk_mesh)).is_empty());
        assert_eq!(
            says(&[("XIAOHU_NATIVE_PC_LEAF_PIXELS_FAST", "1"), ("XIAOHU_NATIVE_FAR_LEAVES", "1")]).forms(rigid_leaf, Stage::Pixel, Some(rigid_mesh)),
            [WIDE + FURTHER, OWN + FURTHER, WIDE, OWN]
        );
        // With WIDE_PAIRS=1, renewed pixel hashes keep OWN_PAIR / OWN rather than OWN_PAIR_WIDE.
        let words = |part, end: &[u8]| [container(part, &[value("halves", 0, 1, 0xf)]), end.to_vec()].concat();
        let pack = pack(
            "nvidia-leaf-pixels-fast",
            &[
                (rigid_mesh, 4, 0, mesh_b.clone(), b"title's".to_vec()),
                (rigid_mesh, 4, OWN, mesh_b.clone(), b"ours".to_vec()),
                (rigid_mesh, 4, OWN_PAIR, vec![], words(b"OSG1", b"pair")),
                (rigid_leaf, 2, 0, pixel_b.clone(), b"title's".to_vec()),
                (rigid_leaf, 2, OWN, pixel_b.clone(), b"ours".to_vec()),
                (rigid_leaf, 2, WIDE, pixel_b.clone(), b"ours, wide".to_vec()),
                (rigid_leaf, 2, OWN_PAIR, vec![], words(b"ISG1", b"pair")),
                (rigid_leaf, 2, OWN_PAIR_WIDE, vec![], words(b"ISG1", b"wide")),
                (rigid_trunk_mesh, 4, 0, mesh_b.clone(), b"title's".to_vec()),
                (rigid_trunk_mesh, 4, OWN, mesh_b, b"ours".to_vec()),
                (rigid_trunk_mesh, 4, OWN_PAIR, vec![], words(b"OSG1", b"pair")),
                (rigid_trunk, 2, 0, pixel_b.clone(), b"title's".to_vec()),
                (rigid_trunk, 2, OWN, pixel_b.clone(), b"ours".to_vec()),
                (rigid_trunk, 2, WIDE, pixel_b, b"ours, wide".to_vec()),
                (rigid_trunk, 2, OWN_PAIR, vec![], words(b"ISG1", b"pair")),
                (rigid_trunk, 2, OWN_PAIR_WIDE, vec![], words(b"ISG1", b"wide")),
            ],
        );
        let wp = says(&[("XIAOHU_NATIVE_WIDE_PAIRS", "1")]);
        let wp_leaf = says(&[("XIAOHU_NATIVE_WIDE_PAIRS", "1"), ("XIAOHU_NATIVE_PC_LEAF_PIXELS_FAST", "1")]);
        let wp_trunk = says(&[("XIAOHU_NATIVE_WIDE_PAIRS", "1"), ("XIAOHU_NATIVE_PC_TRUNK_DRY_FAST", "1")]);
        assert!(pair_of(wp, &pack, rigid_mesh, rigid_leaf).unwrap().codes[1].ends_with(b"wide"));
        assert!(pair_of(wp_leaf, &pack, rigid_mesh, rigid_leaf).unwrap().codes[1].ends_with(b"pair"));
        assert!(pair_of(wp, &pack, rigid_trunk_mesh, rigid_trunk).unwrap().codes[1].ends_with(b"wide"));
        assert!(pair_of(wp_trunk, &pack, rigid_trunk_mesh, rigid_trunk).unwrap().codes[1].ends_with(b"pair"));
    }

    #[test]
    fn pair_pack_actors_and_mesh_trim_savings_keep_translated_ground_and_respect_own_switches() {
        assert_eq!([true, false].map(|by| pair_pack_actors_wanted(None, || by)), [true, false]);
        assert_eq!([true, false].map(|by| pair_pack_actors_wanted(Some(" "), || by)), [true, false]);
        for off in ["0", "off", "false", "no"] {
            assert!(!pair_pack_actors_wanted(Some(off), || unreachable!()), "{off}");
        }
        for on in ["1", " On ", "true", "yes"] {
            assert!(pair_pack_actors_wanted(Some(on), || unreachable!()), "{on}");
        }
        let from_savings = |maker, own: &'static [(&str, &str)]| {
            Asked::by_itself(maker, false, |name| {
                own.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned()).or_else(|| {
                    if name == MESH_TRIM_SWITCH {
                        Some("1".to_owned())
                    } else if name == "XIAOHU_NATIVE_PAIR_PACK"
                        && pair_pack_actors_wanted(own.iter().find(|(k, _)| *k == PAIR_PACK_ACTORS).map(|(_, v)| *v), || true)
                    {
                        Some("cars,people".to_owned())
                    } else {
                        None
                    }
                })
            })
        };
        let on = from_savings(NVIDIA, &[]);
        assert_eq!(on.pairs, Pairs::named("cars,people"));
        assert!(on.trim && !on.ground && !on.needs_ground());
        assert!(trims_of(on, CARS[0]) && trims_of(on, PEOPLE[0]) && trims_of(on, 0x1234));
        assert_ne!(key_of(on), key_of(Asked::by_itself(NVIDIA, false, |_| None)));
        assert_eq!(from_savings(0x1002, &[]), NONE);
        assert_eq!(from_savings(NVIDIA, &[("XIAOHU_NATIVE_PAIR_PACK", "0")]).pairs, Pairs::No);
        assert_eq!(from_savings(NVIDIA, &[(PAIR_PACK_ACTORS, "0")]).pairs, Pairs::No);
        assert!(!from_savings(NVIDIA, &[(MESH_TRIM_SWITCH, "0")]).trim);
        assert_eq!(from_savings(NVIDIA, &[("XIAOHU_NATIVE_PAIR_PACK", "1")]).pairs, Pairs::All);
    }

    #[test]
    fn trunk_far_wind_fast_uses_own_forms_for_trunk_mesh_hashes_alone() {
        let (mesh_b, pixel_b) = (Data::of(MESH).written(), Data::of(PIXEL).written());
        let (rigid_mesh, rigid_trunk) = (TRUNK_MESHES_WIND[0], TRUNK_PIXELS_DRY[0]);
        let (skinned_mesh, skinned_trunk) = (TRUNK_MESHES_WIND[1], TRUNK_PIXELS_DRY[1]);
        let leaf_mesh = LEAVES[0].0;
        let base = says(&[]);
        let wind_on = says(&[("XIAOHU_NATIVE_PC_TRUNK_FAR_WIND_FAST", "1")]);
        let wind_turns = says(&[("XIAOHU_NATIVE_PC_PARTS", "trunk_far_wind_fast,nothing:60")]);
        assert!(!base.trunk_far_wind_fast && !NONE.trunk_far_wind_fast);
        assert!(wind_on.trunk_far_wind_fast && wind_turns.trunk_far_wind_fast);
        let base_key = String::from_utf8(key_of(base)).unwrap();
        assert!(!base_key.contains("trunk_far_wind_fast"));
        assert_ne!(key_of(base), key_of(wind_on));
        assert_eq!(base.forms(rigid_mesh, Stage::Mesh, None), [WIDE, OWN]);
        assert_eq!(wind_on.forms(rigid_mesh, Stage::Mesh, None), [OWN]);
        assert_eq!(wind_on.forms(skinned_mesh, Stage::Mesh, None), [OWN]);
        assert_eq!(wind_on.forms(leaf_mesh, Stage::Mesh, None), [WIDE, OWN]);
        assert_eq!(wind_on.forms(rigid_trunk, Stage::Pixel, Some(rigid_mesh)), [WIDE, OWN]);
        assert!(!says(&[("XIAOHU_NATIVE_PC_PARTS", "trunk_far_wind_fast"), ("XIAOHU_NATIVE_PC_TRUNK_FAR_WIND_FAST", "0")]).trunk_far_wind_fast);
        assert!(says(&[("XIAOHU_NATIVE_PC_TRUNK_FAR_WIND_FAST", "1"), ("XIAOHU_NATIVE_LEAVES", "0")]).forms(rigid_mesh, Stage::Mesh, None).is_empty());
        assert!(says(&[("XIAOHU_NATIVE_PC_TRUNK_FAR_WIND_FAST", "1"), ("XIAOHU_NATIVE_AS_TRANSLATED", "903776ba469c8bac")]).forms(rigid_mesh, Stage::Mesh, None).is_empty());
        // GROUP_VOTE (`asks`) keeps priority on skinned trunk mesh `fe660f2d`.
        assert_eq!(
            says(&[("XIAOHU_NATIVE_PC_TRUNK_FAR_WIND_FAST", "1"), ("XIAOHU_NATIVE_GROUP_VOTE", "1")]).forms(skinned_mesh, Stage::Mesh, None),
            [WIDE + FURTHER, OWN + FURTHER, WIDE, OWN]
        );
        // With WIDE_PAIRS=1, renewed trunk mesh hashes keep OWN_PAIR / OWN rather than OWN_PAIR_WIDE.
        let words = |part, end: &[u8]| [container(part, &[value("halves", 0, 1, 0xf)]), end.to_vec()].concat();
        let pack = pack(
            "nvidia-trunk-far-wind",
            &[
                (rigid_mesh, 4, 0, mesh_b.clone(), b"title's".to_vec()),
                (rigid_mesh, 4, OWN, mesh_b.clone(), b"ours".to_vec()),
                (rigid_mesh, 4, WIDE, mesh_b.clone(), b"ours, wide".to_vec()),
                (rigid_mesh, 4, OWN_PAIR, vec![], words(b"OSG1", b"pair")),
                (rigid_mesh, 4, OWN_PAIR_WIDE, vec![], words(b"OSG1", b"wide")),
                (rigid_trunk, 2, 0, pixel_b.clone(), b"title's".to_vec()),
                (rigid_trunk, 2, OWN, pixel_b.clone(), b"ours".to_vec()),
                (rigid_trunk, 2, OWN_PAIR, vec![], words(b"ISG1", b"pair")),
                (skinned_mesh, 4, 0, mesh_b.clone(), b"title's".to_vec()),
                (skinned_mesh, 4, OWN, mesh_b.clone(), b"ours".to_vec()),
                (skinned_mesh, 4, WIDE, mesh_b, b"ours, wide".to_vec()),
                (skinned_mesh, 4, OWN_PAIR, vec![], words(b"OSG1", b"pair")),
                (skinned_mesh, 4, OWN_PAIR_WIDE, vec![], words(b"OSG1", b"wide")),
                (skinned_trunk, 2, 0, pixel_b.clone(), b"title's".to_vec()),
                (skinned_trunk, 2, OWN, pixel_b, b"ours".to_vec()),
                (skinned_trunk, 2, OWN_PAIR, vec![], words(b"ISG1", b"pair")),
            ],
        );
        let wp = says(&[("XIAOHU_NATIVE_WIDE_PAIRS", "1")]);
        let wp_wind = says(&[("XIAOHU_NATIVE_WIDE_PAIRS", "1"), ("XIAOHU_NATIVE_PC_TRUNK_FAR_WIND_FAST", "1")]);
        assert!(pair_of(wp, &pack, rigid_mesh, rigid_trunk).unwrap().codes[0].ends_with(b"wide"));
        assert!(pair_of(wp_wind, &pack, rigid_mesh, rigid_trunk).unwrap().codes[0].ends_with(b"pair"));
        assert!(pair_of(wp, &pack, skinned_mesh, skinned_trunk).unwrap().codes[0].ends_with(b"wide"));
        assert!(pair_of(wp_wind, &pack, skinned_mesh, skinned_trunk).unwrap().codes[0].ends_with(b"pair"));
    }

    #[test]
    fn leaf_far_wind_fast_uses_own_forms_for_skinned_leaf_mesh_alone() {
        let (mesh_b, pixel_b) = (Data::of(MESH).written(), Data::of(PIXEL).written());
        let (skinned_leaf_mesh, skinned_leaf_pixel) = (SHORT_LEAVES_MESH, LEAF_PIXELS_EARLY[1]);
        let rigid_leaf_mesh = LEAVES[0].0;
        let base = says(&[]);
        let wind_on = says(&[("XIAOHU_NATIVE_PC_LEAF_FAR_WIND_FAST", "1")]);
        let wind_turns = says(&[("XIAOHU_NATIVE_PC_PARTS", "leaf_far_wind_fast,nothing:60")]);
        assert!(!base.leaf_far_wind_fast && !NONE.leaf_far_wind_fast);
        assert!(wind_on.leaf_far_wind_fast && wind_turns.leaf_far_wind_fast);
        let base_key = String::from_utf8(key_of(base)).unwrap();
        assert!(!base_key.contains("leaf_far_wind_fast"));
        assert_ne!(key_of(base), key_of(wind_on));
        assert_eq!(base.forms(skinned_leaf_mesh, Stage::Mesh, None), [WIDE, OWN]);
        assert_eq!(wind_on.forms(skinned_leaf_mesh, Stage::Mesh, None), [OWN]);
        assert_eq!(wind_on.forms(rigid_leaf_mesh, Stage::Mesh, None), [WIDE, OWN]);
        assert_eq!(wind_on.forms(skinned_leaf_pixel, Stage::Pixel, Some(skinned_leaf_mesh)), [WIDE, OWN]);
        assert!(!says(&[("XIAOHU_NATIVE_PC_PARTS", "leaf_far_wind_fast"), ("XIAOHU_NATIVE_PC_LEAF_FAR_WIND_FAST", "0")]).leaf_far_wind_fast);
        assert!(says(&[("XIAOHU_NATIVE_PC_LEAF_FAR_WIND_FAST", "1"), ("XIAOHU_NATIVE_LEAVES", "0")]).forms(skinned_leaf_mesh, Stage::Mesh, None).is_empty());
        assert!(says(&[("XIAOHU_NATIVE_PC_LEAF_FAR_WIND_FAST", "1"), ("XIAOHU_NATIVE_AS_TRANSLATED", "89a622617919c92a")]).forms(skinned_leaf_mesh, Stage::Mesh, None).is_empty());
        // GROUP_VOTE and FAR_LEAVES (`asks`) keep priority over `leaf_far_wind_fast`.
        assert_eq!(
            says(&[("XIAOHU_NATIVE_PC_LEAF_FAR_WIND_FAST", "1"), ("XIAOHU_NATIVE_GROUP_VOTE", "1")]).forms(skinned_leaf_mesh, Stage::Mesh, None),
            [WIDE + FURTHER, OWN + FURTHER, WIDE, OWN]
        );
        assert_eq!(
            says(&[("XIAOHU_NATIVE_PC_LEAF_FAR_WIND_FAST", "1"), ("XIAOHU_NATIVE_FAR_LEAVES", "1")]).forms(skinned_leaf_mesh, Stage::Mesh, None),
            [WIDE + FURTHER, OWN + FURTHER, WIDE, OWN]
        );
        // With WIDE_PAIRS=1, renewed `89a62261` keeps OWN_PAIR / OWN rather than OWN_PAIR_WIDE.
        let words = |part, end: &[u8]| [container(part, &[value("halves", 0, 1, 0xf)]), end.to_vec()].concat();
        let pack = pack(
            "nvidia-leaf-far-wind",
            &[
                (skinned_leaf_mesh, 4, 0, mesh_b.clone(), b"title's".to_vec()),
                (skinned_leaf_mesh, 4, OWN, mesh_b.clone(), b"ours".to_vec()),
                (skinned_leaf_mesh, 4, WIDE, mesh_b, b"ours, wide".to_vec()),
                (skinned_leaf_mesh, 4, OWN_PAIR, vec![], words(b"OSG1", b"pair")),
                (skinned_leaf_mesh, 4, OWN_PAIR_WIDE, vec![], words(b"OSG1", b"wide")),
                (skinned_leaf_pixel, 2, 0, pixel_b.clone(), b"title's".to_vec()),
                (skinned_leaf_pixel, 2, OWN, pixel_b, b"ours".to_vec()),
                (skinned_leaf_pixel, 2, OWN_PAIR, vec![], words(b"ISG1", b"pair")),
            ],
        );
        let wp = says(&[("XIAOHU_NATIVE_WIDE_PAIRS", "1")]);
        let wp_wind = says(&[("XIAOHU_NATIVE_WIDE_PAIRS", "1"), ("XIAOHU_NATIVE_PC_LEAF_FAR_WIND_FAST", "1")]);
        assert!(pair_of(wp, &pack, skinned_leaf_mesh, skinned_leaf_pixel).unwrap().codes[0].ends_with(b"wide"));
        assert!(pair_of(wp_wind, &pack, skinned_leaf_mesh, skinned_leaf_pixel).unwrap().codes[0].ends_with(b"pair"));
    }
}
