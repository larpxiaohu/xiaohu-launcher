//! Everything specific to the title: its container formats, build
//! identities, and the hooks we place in its code (located by per-build
//! offsets or byte-pattern signatures).

pub mod face_net;
pub mod bvh_batch;
pub mod hooks;
pub mod manifest;
pub mod mips;
pub mod prompts;
pub mod puddle_map;
pub mod road_ahead;
pub mod rt_local_shadows;
pub mod settings;
pub mod sgd5;
pub mod subrender;
pub mod sun_shadow;
pub mod water_rest;
pub mod weather;
pub mod wind_grid;

/// Checked byte patch applied to the mapped title image before execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    /// Xbox Title ID (`MicrosoftGame.config` `Game/TitleId`) used as fallback
    /// when the manifest is missing or lacks a valid `TitleId`.
    pub title_id: u32,
    /// Checked offsets for the button prompt hook.
    pub key_prompts: prompts::HookOffsets,
    /// Checked shadow-mask denoiser bypass patches applied only when
    /// `XIAOHU_DLSS_RR_SHADOWS=1` is active (leaves all reflection, glass,
    /// mirror, water, and SSR paths untouched).
    pub rr_shadow_patches: &'static [CodePatch],
}

/// Shadow-only denoiser-bypass sites (NOP the two RT shadow-mask denoiser calls
/// so lighting reads the raw traced shadow mask for DLSS Ray Reconstruction).
const RR_SHADOW_PATCHES: &[CodePatch] = &[
    CodePatch {
        name: "shadows: denoise stage bypassed (primary mask)",
        rva: 0x142_8187,
        expect: &[0xe8, 0xa4, 0x22, 0x00, 0x00],
        write: &[0x0f, 0x1f, 0x44, 0x00, 0x00],
    },
    CodePatch {
        name: "shadows: denoise stage bypassed (secondary mask)",
        rva: 0x142_81d4,
        expect: &[0xe8, 0x57, 0x22, 0x00, 0x00],
        write: &[0x0f, 0x1f, 0x44, 0x00, 0x00],
    },
];

/// The title's reflection-grid table (Xbox Series master): one row per
/// global illumination quality (low, medium, high) of three little-endian
/// `u32` grid shifts: the opaque surfaces', the glass's and the water's
/// (`1` = the half-resolution grid the title traces its reflections on,
/// `0` = the full render-resolution grid). The fourth row (ultra) is `0`
/// throughout as the title ships it.
pub const REFLECTION_GRID_ROWS: [usize; 3] = [0x6b4_d780, 0x6b4_d880, 0x6b4_d980];

/// The water's bit of [`parse_reflection_full_grid`]'s mask.
pub const FULL_GRID_WATER: u8 = 0b100;
/// The opaque surfaces and the glass: not possible. The programs the title
/// resolves them with (`71883e40620a567a`, `34992f2b65a789a5`) keep the 8 x 8
/// rays around a tile of 8 x 8 pixels, which is all of them on the half grid;
/// on the full one it takes 12 x 12, and they read past what they kept: blue
/// bars every 8 pixels. The filter behind the opaque surfaces' rays
/// (`63381c3250b287fa`, `ff6fdf23ce0b9048`) is besides dispatched by the half
/// grid's tiles whatever the table says (0x3597c05): on the full grid it fills
/// a quarter of them, at half their place, and paint and mirrors go black
/// (December 2026). The water runs neither.
pub const FULL_GRID_REFUSED: u8 = 0b011;

const HALF_GRID_ENTRY: &[u8] = &[1, 0, 0, 0];
const FULL_GRID_ENTRY: &[u8] = &[0, 0, 0, 0];

const fn water_grid_entry(name: &'static str, row: usize) -> CodePatch {
    CodePatch {
        name,
        rva: REFLECTION_GRID_ROWS[row] + 8,
        expect: HALF_GRID_ENTRY,
        write: FULL_GRID_ENTRY,
    }
}

/// The water's reflections on the full grid. The table alone is not enough:
/// the title resolves them with `CS_TemporalResolve2_Water`
/// (`9a33a94e28209a2f`), which is made for the half grid only (each thread
/// writes the 2 x 2 pixels of its ray), and dispatches it by the count of
/// tiles on the half grid, which is zero when there is none: the water would
/// keep what its image held. Its older program, `CS_TemporalResolveWater`,
/// takes either grid. So where the title sets the program for the water, its
/// place in the technique goes from 0x11 to 0x16 (24 bytes each), and the
/// dispatch right behind it takes the count of the full grid's tiles, at byte
/// 0 of the arguments and not 0x40. Both lie on the one path the water takes.
const REFLECTION_FULL_GRID_WATER: [CodePatch; 5] = [
    water_grid_entry("reflections: water on the full grid, quality low", 0),
    water_grid_entry("reflections: water on the full grid, quality medium", 1),
    water_grid_entry("reflections: water on the full grid, quality high", 2),
    CodePatch {
        name: "reflections: the water's resolve for either grid",
        rva: 0x4d_7671,
        expect: &[0x49, 0x8d, 0x8c, 0xc9, 0x98, 0x01, 0x00, 0x00],
        write: &[0x49, 0x8d, 0x8c, 0xc9, 0x10, 0x02, 0x00, 0x00],
    },
    CodePatch {
        name: "reflections: the water's resolve by the full grid's tiles",
        rva: 0x4d_79fa,
        expect: &[0x41, 0xb8, 0x40, 0x00, 0x00, 0x00],
        write: &[0x41, 0xb8, 0x00, 0x00, 0x00, 0x00],
    },
];

/// Parses `XIAOHU_REFL_FULL_GRID` (alias `VICTORY_REFL_FULL_GRID`): `water`,
/// or a bit mask (1 the opaque surfaces, 2 the glass, 4 the water), `all` for
/// the three; only the water's is carried out ([`FULL_GRID_REFUSED`]). Unset,
/// empty, `0` or `off` is the title's half grid (`Ok(0)`). Anything else is
/// `Err(value)` and leaves the title untouched.
pub fn parse_reflection_full_grid(value: Option<&str>) -> Result<u8, String> {
    let Some(raw) = value else { return Ok(0) };
    let v = raw.trim().trim_matches('"').trim().to_ascii_lowercase();
    match v.as_str() {
        "" | "0" | "off" | "false" | "no" => Ok(0),
        "water" => Ok(FULL_GRID_WATER),
        "all" | "on" => Ok(FULL_GRID_WATER | FULL_GRID_REFUSED),
        _ => match v.parse::<u8>() {
            Ok(mask @ 1..=7) => Ok(mask),
            _ => Err(raw.to_owned()),
        },
    }
}

/// The checked patches for `mask`: the water's, or none.
pub fn reflection_full_grid_patches(mask: u8) -> &'static [CodePatch] {
    if mask & FULL_GRID_WATER != 0 { &REFLECTION_FULL_GRID_WATER } else { &[] }
}

/// Builds we support.
pub const KNOWN_BUILDS: &[KnownBuild] = &[KnownBuild {
    label: "Xbox Series master",
    blake3: "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
    title_id: 0x7952_987A,
    key_prompts: prompts::HookOffsets {
        movie_address_builder: prompts::PointerOffset(0x62f_3388),
        string_assign: prompts::CodeOffset(0xeb_ba60),
        class_lookup: prompts::CodeOffset(0x58f_2b90),
        // push rsi; push rdi; push rbx; sub rsp, 0x60
        class_lookup_entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x60],
    },
    rr_shadow_patches: RR_SHADOW_PATCHES,
}];

/// Looks up a build by the BLAKE3 hash of its executable.
pub fn identify(blake3_hex: &str) -> Option<&'static KnownBuild> {
    KNOWN_BUILDS
        .iter()
        .find(|b| b.blake3.eq_ignore_ascii_case(blake3_hex))
}

/// Outcome of applying a verified all-or-nothing [`CodePatch`] set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RrPatchOutcome {
    /// Every site matched its expected stock bytes and was written cleanly.
    Applied(usize),
    /// One or more sites lay outside the image or held unexpected bytes; nothing was written.
    Differs { name: &'static str, rva: usize },
    /// A write failed mid-way; all earlier sites were rolled back to their stock bytes.
    Failed { name: &'static str, rva: usize, error: String },
}

/// Returns `Ok(())` if every site in `sites` lies within `image` and holds its exact
/// expected `expect` bytes, or `Err((name, rva))` for the first mismatch.
pub fn verify_rr_patches(image: &[u8], sites: &[CodePatch]) -> Result<(), (&'static str, usize)> {
    for s in sites {
        let matched = s.expect.len() == s.write.len()
            && !s.expect.is_empty()
            && s.rva
                .checked_add(s.expect.len())
                .and_then(|end| image.get(s.rva..end))
                == Some(s.expect);
        if !matched {
            return Err((s.name, s.rva));
        }
    }
    Ok(())
}

/// Pure core of the all-or-nothing RR patcher: verifies every site in `sites`
/// against `image` before writing a single byte, then writes in order via `write_site`,
/// rolling back earlier sites in reverse order if any write fails.
pub fn apply_rr_patches_with<F>(
    image: &[u8],
    sites: &[CodePatch],
    mut write_site: F,
) -> RrPatchOutcome
where
    F: FnMut(usize, &[u8], &[u8]) -> Result<(), String>,
{
    if let Err((name, rva)) = verify_rr_patches(image, sites) {
        return RrPatchOutcome::Differs { name, rva };
    }
    for (i, site) in sites.iter().enumerate() {
        if let Err(error) = write_site(site.rva, site.expect, site.write) {
            for done in sites[..i].iter().rev() {
                let _ = write_site(done.rva, done.write, done.expect);
            }
            return RrPatchOutcome::Failed { name: site.name, rva: site.rva, error };
        }
    }
    RrPatchOutcome::Applied(sites.len())
}

/// Applies the checked shadow-only Ray Reconstruction denoiser-bypass patches to a
/// mapped title image of `size` bytes at `base`. Verifies every site before writing
/// any byte; rolls back all earlier writes if any write fails.
///
/// # Safety
/// `base..base + size` must be a readable mapped PE image and no title thread may run
/// concurrently while patches are applied.
#[cfg(windows)]
pub unsafe fn apply_rr_patches(base: usize, size: usize, sites: &[CodePatch]) -> RrPatchOutcome {
    // SAFETY: caller guarantees `base..base + size` is a readable mapped image.
    let image = unsafe { std::slice::from_raw_parts(base as *const u8, size) };
    apply_rr_patches_with(image, sites, |rva, expect, write| {
        // SAFETY: `rva..rva + expect.len()` was bounds- and byte-checked above,
        // and no title thread has started yet.
        unsafe { xiaohu_loader::patch(base + rva, expect, write) }.map_err(|e| e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rr_shadow_patches_contain_only_the_two_shadow_denoiser_sites() {
        for build in KNOWN_BUILDS {
            assert_eq!(build.rr_shadow_patches.len(), 2, "{}", build.label);
            assert_eq!(
                build
                    .rr_shadow_patches
                    .iter()
                    .map(|p| p.rva)
                    .collect::<Vec<_>>(),
                vec![0x142_8187, 0x142_81d4]
            );
            for p in build.rr_shadow_patches {
                assert!(
                    p.name.starts_with("shadows:"),
                    "non-shadow patch {} leaked into rr_shadow_patches",
                    p.name
                );
                assert!(!p.write.is_empty(), "{}", p.name);
                assert_eq!(p.expect.len(), p.write.len(), "{}", p.name);
            }
        }
    }

    #[test]
    fn reflection_full_grid_switch_parses() {
        assert_eq!(parse_reflection_full_grid(None), Ok(0));
        for off in ["", " 0 ", "off", "OFF", "\"0\""] {
            assert_eq!(parse_reflection_full_grid(Some(off)), Ok(0), "{off:?}");
        }
        assert_eq!(parse_reflection_full_grid(Some("all")), Ok(7));
        assert_eq!(parse_reflection_full_grid(Some("4")), Ok(4));
        assert_eq!(parse_reflection_full_grid(Some(" Water ")), Ok(4));
        assert_eq!(parse_reflection_full_grid(Some("7")), Ok(7));
        for bad in ["8", "-1", "glass", "2,3"] {
            assert!(parse_reflection_full_grid(Some(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_full_grid_is_the_waters_alone() {
        // The opaque surfaces and the glass have no program for it.
        for mask in 0..=FULL_GRID_REFUSED {
            assert!(reflection_full_grid_patches(mask).is_empty(), "{mask}");
        }
        for mask in FULL_GRID_WATER..=7 {
            assert_eq!(reflection_full_grid_patches(mask).len(), 5, "{mask}");
        }
        let sites = &REFLECTION_FULL_GRID_WATER;
        assert_eq!(
            sites.iter().map(|s| s.rva).collect::<Vec<_>>(),
            vec![0x6b4_d788, 0x6b4_d888, 0x6b4_d988, 0x4d_7671, 0x4d_79fa]
        );
        for (i, s) in sites.iter().enumerate() {
            let end = s.rva + s.expect.len();
            assert_eq!(s.expect.len(), s.write.len(), "{}", s.name);
            assert_ne!(s.expect, s.write, "{}", s.name);
            for o in &sites[i + 1..] {
                assert!(end <= o.rva || o.rva + o.expect.len() <= s.rva, "{}", s.name);
            }
            for w in &weather::SITES {
                assert!(end <= w.rva || w.rva + w.old.len() <= s.rva, "{}", s.name);
            }
            for r in KNOWN_BUILDS[0].rr_shadow_patches {
                assert!(end <= r.rva || r.rva + r.expect.len() <= s.rva, "{}", s.name);
            }
        }
        // The table and the title's code go together: the full grid without
        // its program leaves the water unresolved. A program's place counts
        // 24 bytes.
        let place = |code: &[u8]| u32::from_le_bytes([code[4], code[5], code[6], code[7]]) / 24;
        assert_eq!((place(sites[3].expect), place(sites[3].write)), (0x11, 0x16));
        let tiles = |code: &[u8]| u32::from_le_bytes([code[2], code[3], code[4], code[5]]);
        assert_eq!((tiles(sites[4].expect), tiles(sites[4].write)), (0x40, 0));
    }

    #[test]
    fn a_differing_site_leaves_the_water_on_the_half_grid() {
        // The first and the last site lie 100 MB apart: an image that holds
        // the title's code alone is enough to differ.
        let code = &REFLECTION_FULL_GRID_WATER[3..];
        let end = code.iter().map(|s| s.rva + s.expect.len()).max().unwrap();
        let mut image = vec![0u8; end];
        for s in code {
            image[s.rva..s.rva + s.expect.len()].copy_from_slice(s.expect);
        }
        let mut written = Vec::new();
        let outcome = apply_rr_patches_with(&image, code, |rva, _, _| {
            written.push(rva);
            Ok(())
        });
        assert!(matches!(outcome, RrPatchOutcome::Applied(2)));
        assert_eq!(written, vec![0x4d_7671, 0x4d_79fa]);
        image[0x4d_79fc] = 0x41;
        let outcome = apply_rr_patches_with(&image, code, |_, _, _| panic!("nothing is written"));
        assert!(matches!(outcome, RrPatchOutcome::Differs { rva: 0x4d_79fa, .. }));
    }

    #[test]
    fn rr_shadow_patches_are_disjoint_and_overlap_no_weather_site() {
        let sites = KNOWN_BUILDS[0].rr_shadow_patches;
        for (i, a) in sites.iter().enumerate() {
            let a_end = a.rva + a.expect.len();
            for b in &sites[i + 1..] {
                let b_end = b.rva + b.expect.len();
                assert!(
                    a_end <= b.rva || b_end <= a.rva,
                    "RR shadow patches overlap: {} ({:#x}..{:#x}) vs {} ({:#x}..{:#x})",
                    a.name,
                    a.rva,
                    a_end,
                    b.name,
                    b.rva,
                    b_end
                );
            }
            for w in &weather::SITES {
                let w_end = w.rva + w.old.len();
                assert!(
                    a_end <= w.rva || w_end <= a.rva,
                    "RR shadow patch {} overlaps weather site {:#x}",
                    a.name,
                    w.rva
                );
            }
        }
    }

    #[test]
    fn rr_patcher_verifies_all_sites_before_writing_and_rolls_back_on_error() {
        let patches = [
            CodePatch { name: "p1", rva: 4, expect: &[0x11, 0x22], write: &[0xAA, 0xBB] },
            CodePatch { name: "p2", rva: 10, expect: &[0x33, 0x44, 0x55], write: &[0xCC, 0xDD, 0xEE] },
        ];
        let mut stock = vec![0u8; 32];
        stock[4..6].copy_from_slice(&[0x11, 0x22]);
        stock[10..13].copy_from_slice(&[0x33, 0x44, 0x55]);

        // Mismatch on second site writes nothing.
        let mut bad = stock.clone();
        bad[11] = 0x99;
        let mut writes = 0usize;
        let out = apply_rr_patches_with(&bad, &patches, |_, _, _| {
            writes += 1;
            Ok(())
        });
        assert_eq!(out, RrPatchOutcome::Differs { name: "p2", rva: 10 });
        assert_eq!(writes, 0);

        // Out-of-bounds site writes nothing.
        let out_oob = apply_rr_patches_with(&stock[..12], &patches, |_, _, _| {
            writes += 1;
            Ok(())
        });
        assert_eq!(out_oob, RrPatchOutcome::Differs { name: "p2", rva: 10 });
        assert_eq!(writes, 0);

        // Mid-way failure on p2 rolls back p1 to stock bytes.
        let mut mem = stock.clone();
        let mut calls = 0usize;
        let out_fail = apply_rr_patches_with(&stock, &patches, |rva, expect, write| {
            calls += 1;
            if calls == 2 {
                return Err("injected write fault".to_owned());
            }
            assert_eq!(&mem[rva..rva + expect.len()], expect);
            mem[rva..rva + write.len()].copy_from_slice(write);
            Ok(())
        });
        assert_eq!(
            out_fail,
            RrPatchOutcome::Failed {
                name: "p2",
                rva: 10,
                error: "injected write fault".to_owned(),
            }
        );
        assert_eq!(mem, stock, "rollback must restore every earlier site");

        // All sites matching applies cleanly.
        let mut mem_ok = stock.clone();
        let out_ok = apply_rr_patches_with(&stock, &patches, |rva, expect, write| {
            assert_eq!(&mem_ok[rva..rva + expect.len()], expect);
            mem_ok[rva..rva + write.len()].copy_from_slice(write);
            Ok(())
        });
        assert_eq!(out_ok, RrPatchOutcome::Applied(2));
        assert_eq!(&mem_ok[4..6], &[0xAA, 0xBB]);
        assert_eq!(&mem_ok[10..13], &[0xCC, 0xDD, 0xEE]);
    }
}
