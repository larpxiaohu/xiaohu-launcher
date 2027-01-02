//! Everything specific to the title: its container formats, build
//! identities, and the hooks we place in its code (located by per-build
//! offsets or byte-pattern signatures).

pub mod hooks;
pub mod mips;
pub mod prompts;
pub mod settings;
pub mod sgd5;
pub mod subrender;
pub mod subrender_async;

/// A single machine-code patch within a known build image.
#[derive(Debug, Clone, Copy)]
pub struct CodePatch {
    pub name: &'static str,
    pub rva: usize,
    pub expect: &'static [u8],
    pub write: &'static [u8],
}

/// A specific build of the title executable we know how to run.
#[derive(Debug, Clone, Copy)]
pub struct KnownBuild {
    /// Our own label, e.g. "1.0.0 retail".
    pub label: &'static str,
    /// BLAKE3 of the original executable, hex.
    pub blake3: &'static str,
    /// Checked offsets for the button prompt hook.
    pub key_prompts: prompts::HookOffsets,
    /// What switches the reflections' own filters, which DLSS Ray Reconstruction replaces (0: off).
    pub denoiser_filters: &'static [KeptValue],
    /// Temporal reflection and GI history, disabled only by XIAOHU_NATIVE_TITLE_DENOISERS=0.
    pub denoiser_histories: &'static [CodePatch],
    /// What else DLSS Ray Reconstruction wants of the reflections: none of screen space, nothing of earlier frames. Each is one instruction inside eight
    /// bytes on their own size, so it can be written while the title runs.
    pub raw_reflections: &'static [CodePatch],
    /// And a ray for each pixel: numbers of its presets, for the whole run.
    pub full_reflections: &'static [CodePatch],
    /// In the same presets: which part of their points opaque surfaces, glass and water may give a ray where they fill the picture. Three numbers each, all 1.
    pub reflection_shares: &'static [usize],
    /// Water with a ray for each pixel once the spatial filter is on again: its resolve for either grid, for good.
    pub water_resolve: CodePatch,
    /// Per-frame glass-ray decimation parameters read via RIP-relative loads; redirecting them keeps all 4 rays while RR is active.
    pub glass_rays: &'static [ReadValue],
    /// Per-frame non-wet RT reflection angle+roughness fadeout pairs (`cb5504_d(19)` in `f0c91b4d2578f5bf`, `[start, end]`); holding a floor of `[1.0, 2.0]` prevents flat glossy walls from dropping to 0% RT rays at high `N·V` under RR / `rr_raw`.
    pub reflection_angle_curve: &'static [ReadPair],
}

/// A float value read once per frame by RIP-relative instructions; redirecting those reads lets us switch live
/// between the title's own value and `raw` without patching code during play.
#[derive(Debug, Clone, Copy)]
pub struct ReadValue {
    pub name: &'static str,
    pub rva: usize,
    pub raw: f32,
    pub places: &'static [Place],
}

/// A pair of floats (`[f32; 2]`) read once per frame by RIP-relative `vmovsd` instructions; redirecting those reads
/// lets us enforce a live minimum floor while Ray Reconstruction is active without mutating the title's static tables.
#[derive(Debug, Clone, Copy)]
pub struct ReadPair {
    pub name: &'static str,
    pub rva: usize,
    pub min: [f32; 2],
    pub places: &'static [Place],
}

/// A value of the title's that we decide, with all its places that write it, and those that read it for that. Its frames only read it.
#[derive(Debug, Clone, Copy)]
pub struct KeptValue {
    pub name: &'static str,
    /// Where it lies, and how many bytes it has (1 or 4).
    pub rva: usize,
    pub bytes: usize,
    pub places: &'static [Place],
}

/// An instruction that names its memory by the way from its own end: four bytes from `address` on.
#[derive(Debug, Clone, Copy)]
pub struct Place {
    pub rva: usize,
    pub expect: &'static [u8],
    pub address: usize,
}

/// Three numbers of a reflections preset: one ray for four pixels, and one for each.
const HALF_GRID: &[u8] = &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0];
const FULL_GRID: &[u8] = &[0; 12];

/// Builds for which we have checked denoiser offsets.
pub const KNOWN_BUILDS: &[KnownBuild] = &[KnownBuild {
    label: "Series X b99f876b",
    blake3: "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
    key_prompts: prompts::HookOffsets {
        movie_address_builder: prompts::PointerOffset(0x62f_3388),
        string_assign: prompts::CodeOffset(0xeb_ba60),
        class_lookup: prompts::CodeOffset(0x58f_2b90),
        // push rsi; push rdi; push rbx; sub rsp, 0x60
        class_lookup_entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x60],
    },
    denoiser_filters: &[
        KeptValue {
            name: "reflections: spatial filter",
            rva: 0x6b4_df58,
            bytes: 1,
            places: &[
                // cmp byte [it], 0 (its value stands where the settings do not name one); seta byte [it]
                Place { rva: 0x15e_b647, expect: &[0x80, 0x3d, 0x0a, 0x29, 0x56, 0x05, 0x00], address: 2 },
                Place { rva: 0x15e_b674, expect: &[0x0f, 0x97, 0x05, 0xdd, 0x28, 0x56, 0x05], address: 3 },
            ],
        },
        KeptValue {
            name: "reflections: blur count",
            rva: 0x6b4_e030,
            bytes: 4,
            // mov [it], ecx
            places: &[Place { rva: 0x1ee_d73e, expect: &[0x89, 0x0d, 0xec, 0x08, 0xc6, 0x04], address: 2 }],
        },
    ],
    denoiser_histories: &[
        CodePatch {
            name: "reflections: history length 1",
            rva: 0x358_e470,
            expect: &[0x8b, 0x0d, 0xd6, 0xfa, 0x5b, 0x03],
            write: &[0xb9, 0x01, 0x00, 0x00, 0x00, 0x90],
        },
        CodePatch {
            name: "reflections: history length 1 (second)",
            rva: 0x358_e486,
            expect: &[0x8b, 0x35, 0xc4, 0xfa, 0x5b, 0x03],
            write: &[0xbe, 0x01, 0x00, 0x00, 0x00, 0x90],
        },
        CodePatch {
            name: "reflections: camera cut each frame",
            rva: 0x22_af09,
            expect: &[0x0f, 0x84, 0x03, 0x01, 0x00, 0x00],
            write: &[0x66, 0x0f, 0x1f, 0x44, 0x00, 0x00],
        },
        CodePatch {
            name: "GI: camera cut each frame",
            rva: 0x22_a3e9,
            expect: &[0x0f, 0x44, 0xd1],
            write: &[0x0f, 0x1f, 0x00],
        },
    ],
    raw_reflections: &[
        CodePatch {
            name: "reflections: nothing of earlier frames",
            rva: 0x22_af09,
            expect: &[0x0f, 0x84, 0x03, 0x01, 0x00, 0x00],
            write: &[0x66, 0x0f, 0x1f, 0x44, 0x00, 0x00],
        },
        CodePatch {
            name: "reflections: none of screen space",
            rva: 0x359_2879,
            expect: &[0x0f, 0x93, 0xc0],
            // xor rax, rax: one instruction, as what it replaces is (the engine sets its flags anew right behind).
            write: &[0x48, 0x31, 0xc0],
        },
    ],
    full_reflections: &[
        CodePatch { name: "reflections: a ray for each pixel", rva: 0x6b4_d780, expect: HALF_GRID, write: FULL_GRID },
        CodePatch { name: "reflections: a ray for each pixel (second)", rva: 0x6b4_d880, expect: HALF_GRID, write: FULL_GRID },
        CodePatch { name: "reflections: a ray for each pixel (third)", rva: 0x6b4_d980, expect: HALF_GRID, write: FULL_GRID },
    ],
    reflection_shares: &[0x6b4_d810, 0x6b4_d910, 0x6b4_da10],
    // cmp byte [spatial filter], 0; mov eax, 16h; je (the resolves that take either grid). With the filter on the title goes on to one for the coarse
    // grid alone (place 11h, `9a33a94e28209a2f`), and starts it by the count of that grid's tiles (+0x4d79fa), which is 0 on the fine one: what
    // water mirrors is then never written again. Here it always goes the way it goes with the filter off: place 16h, `441c0b3940ddfa2d`.
    water_resolve: CodePatch {
        name: "reflections: the water's resolve for either grid",
        rva: 0x4d_75d3,
        expect: &[0x80, 0x3d, 0x7e, 0x69, 0x67, 0x06, 0x00, 0xb8, 0x16, 0x00, 0x00, 0x00, 0x0f, 0x84, 0x6d, 0x01, 0x00, 0x00],
        // nop; jmp, to the same place
        write: &[0x80, 0x3d, 0x7e, 0x69, 0x67, 0x06, 0x00, 0xb8, 0x16, 0x00, 0x00, 0x00, 0x90, 0xe9, 0x6d, 0x01, 0x00, 0x00],
    },
    // Keeps between 1 and 4 glass rays by incidence angle (`saturate((angle - none) / (all - none))`)
    // and caps total rays on slower GPUs. Redirected values keep all 4 rays while Ray Reconstruction is active.
    glass_rays: &[
        ReadValue {
            name: "rays of glass: angle with the fewest",
            rva: 0x876_e170,
            raw: -2.0,
            // vmovss xmm2, [it]
            places: &[Place { rva: 0x358_ebfa, expect: &[0xc5, 0xfa, 0x10, 0x15, 0x6e, 0xf5, 0x1d, 0x05], address: 4 }],
        },
        ReadValue {
            name: "rays of glass: angle with all",
            rva: 0x876_e174,
            raw: -1.0,
            // vmovss xmm3, [it]
            places: &[Place { rva: 0x358_ec06, expect: &[0xc5, 0xfa, 0x10, 0x1d, 0x66, 0xf5, 0x1d, 0x05], address: 4 }],
        },
        ReadValue {
            name: "rays of glass: share",
            rva: 0x6b4_dffc,
            raw: 1024.0,
            // vmovss xmm0, [it]
            places: &[Place { rva: 0x358_ee32, expect: &[0xc5, 0xfa, 0x10, 0x05, 0xc2, 0xf1, 0x5b, 0x03], address: 4 }],
        },
        ReadValue {
            name: "rays of glass: share on a slow card",
            rva: 0xab4_a584,
            raw: 1024.0,
            // vminss xmm0, xmm0, [it]
            places: &[Place { rva: 0x358_ee59, expect: &[0xc5, 0xfa, 0x5d, 0x05, 0x23, 0xb7, 0x5b, 0x07], address: 4 }],
        },
    ],
    // Non-wet `eval_rt_stochastic` curve `cb5504_d(19)` (`0x358_dfb0` -> `f0c91b4d2578f5bf`):
    // `vminps([0x6b4_df70], [0xab4_a5ac / 0xab4_a5b4])`. Below `[1.0, 2.0]`, glossy walls (`rough ~0.2`) cross
    // `ndv + rough >= end` at straight-on views (`N·V -> 1`) and drop to 0% RT rays (cube/probe only).
    reflection_angle_curve: &[
        ReadPair {
            name: "reflections: angle+roughness curve",
            rva: 0x6b4_df70,
            min: [1.0, 2.0],
            // vmovsd xmm8, qword ptr [it]
            places: &[Place { rva: 0x358_e8c4, expect: &[0xc5, 0x7b, 0x10, 0x05, 0xa4, 0xf6, 0x5b, 0x03], address: 4 }],
        },
        ReadPair {
            name: "reflections: angle+roughness timecycle clamp (bit3)",
            rva: 0xab4_a5ac,
            min: [1.0, 2.0],
            // vmovsd xmm4, qword ptr [it]
            places: &[Place { rva: 0x358_e8cc, expect: &[0xc5, 0xfb, 0x10, 0x25, 0xd8, 0xbc, 0x5b, 0x07], address: 4 }],
        },
        ReadPair {
            name: "reflections: angle+roughness timecycle clamp",
            rva: 0xab4_a5b4,
            min: [1.0, 2.0],
            // vmovsd xmm10, qword ptr [it]
            places: &[Place { rva: 0x358_e877, expect: &[0xc5, 0x7b, 0x10, 0x15, 0x35, 0xbd, 0x5b, 0x07], address: 4 }],
        },
    ],
}];

/// Looks up a build by the BLAKE3 hash of its executable.
pub fn identify(blake3_hex: &str) -> Option<&'static KnownBuild> {
    KNOWN_BUILDS
        .iter()
        .find(|b| b.blake3.eq_ignore_ascii_case(blake3_hex))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denoiser_patches_match_lengths() {
        for build in KNOWN_BUILDS {
            for patch in build.denoiser_histories.iter().chain(build.raw_reflections).chain(build.full_reflections) {
                assert!(!patch.write.is_empty(), "{}", patch.name);
                assert_eq!(patch.expect.len(), patch.write.len(), "{}", patch.name);
            }
        }
    }

    /// The water's jump asks for the filter's own value, and goes to the same place without asking.
    #[test]
    fn water_goes_where_it_goes_with_the_filter_off() {
        for build in KNOWN_BUILDS {
            let (p, filter) = (&build.water_resolve, &build.denoiser_filters[0]);
            let way = |bytes: &[u8]| i32::from_le_bytes(bytes.try_into().unwrap()) as isize;
            assert_eq!(filter.name, "reflections: spatial filter");
            assert_eq!((p.rva + 7).wrapping_add_signed(way(&p.expect[2..6])), filter.rva);
            assert_eq!(p.expect.len(), p.write.len());
            assert_eq!(p.expect[..12], p.write[..12]);
            assert_eq!((&p.expect[12..14], &p.write[12..14]), (&[0x0f, 0x84][..], &[0x90, 0xe9][..]));
            // (Both jumps end at the same byte, so the way is the same.)
            assert_eq!(p.expect[14..], p.write[14..]);
            assert_eq!((p.rva + p.write.len()).wrapping_add_signed(way(&p.write[14..])), 0x4d_7752);
        }
    }

    #[test]
    fn what_changes_during_play_can() {
        for build in KNOWN_BUILDS {
            for patch in build.raw_reflections {
                assert!(patch.rva % 8 + patch.expect.len() <= 8, "{}", patch.name);
            }
            // Each place names the value it is listed for.
            for (value, p) in build.denoiser_filters.iter().flat_map(|v| v.places.iter().map(move |p| (v, p))) {
                let way = i32::from_le_bytes(p.expect[p.address..p.address + 4].try_into().unwrap());
                assert_eq!((p.rva + p.expect.len()).wrapping_add_signed(way as isize), value.rva, "{} at {:#x}", value.name, p.rva);
                assert!(value.rva.is_multiple_of(value.bytes), "{}", value.name);
            }
            for (value, p) in build.glass_rays.iter().flat_map(|v| v.places.iter().map(move |p| (v, p))) {
                let way = i32::from_le_bytes(p.expect[p.address..p.address + 4].try_into().unwrap());
                assert_eq!((p.rva + p.expect.len()).wrapping_add_signed(way as isize), value.rva, "{} at {:#x}", value.name, p.rva);
                assert!(value.rva.is_multiple_of(4), "{}", value.name);
            }
            let [none, all, share, slow] = [0, 1, 2, 3].map(|i| build.glass_rays[i].raw);
            let (scale, bias) = (1.0 / (all - none), -none / (all - none));
            for angle in [0.0f32, 0.25, 0.5, 1.0] {
                assert_eq!((3.0 * (scale * angle + bias).clamp(0.0, 1.0)) as u32, 3);
            }
            assert!(share.min(slow) >= 1.0);
            for (pair, p) in build.reflection_angle_curve.iter().flat_map(|v| v.places.iter().map(move |p| (v, p))) {
                let way = i32::from_le_bytes(p.expect[p.address..p.address + 4].try_into().unwrap());
                assert_eq!((p.rva + p.expect.len()).wrapping_add_signed(way as isize), pair.rva, "{} at {:#x}", pair.name, p.rva);
                assert!(pair.rva.is_multiple_of(4), "{}", pair.name);
                let [lo, hi] = pair.min;
                assert!(hi > lo && lo >= 1.0 && hi >= 2.0);
                // Glossy surface (`rough <= 0.30`) must never hit `t1 >= 1.0` even head-on (`ndv = 1.0`).
                for ndv in [0.0f32, 0.5, 0.9, 1.0] {
                    let t1 = ((ndv + 0.30 - lo) / (hi - lo)).clamp(0.0, 1.0);
                    assert!(t1 < 1.0, "ndv={ndv} t1={t1}");
                }
            }
        }
    }
}
