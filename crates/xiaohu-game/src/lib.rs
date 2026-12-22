//! Everything specific to the title: its container formats, build
//! identities, and the hooks we place in its code (located by per-build
//! offsets or byte-pattern signatures).

pub mod hooks;
pub mod manifest;
pub mod mips;
pub mod prompts;
pub mod rt_local_shadows;
pub mod settings;
pub mod sgd5;
pub mod subrender;
pub mod sun_shadow;
pub mod weather;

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

/// The title's reflection-grid table (Xbox Series master): three rows, one
/// per reflection tier, of three little-endian `u32` grid shifts each
/// (`1` = the half-resolution grid the stock title traces and resolves its
/// reflections on, `0` = the full render-resolution grid). Read from the
/// `post/dlss-rr2` work (rr-into-line.md: "opaque/glass/water reflection
/// grid"); which entry is which layer is not established, so the switch
/// below names entries by index.
pub const REFLECTION_GRID_ROWS: [usize; 3] = [0x6b4_d780, 0x6b4_d880, 0x6b4_d980];

const HALF_GRID_ENTRY: &[u8] = &[1, 0, 0, 0];
const FULL_GRID_ENTRY: &[u8] = &[0, 0, 0, 0];

const fn grid_entry(name: &'static str, row: usize, entry: usize) -> CodePatch {
    CodePatch {
        name,
        rva: REFLECTION_GRID_ROWS[row] + 4 * entry,
        expect: HALF_GRID_ENTRY,
        write: FULL_GRID_ENTRY,
    }
}

/// Every single-entry full-grid patch, entry-major: `[entry * 3 + row]`.
const REFLECTION_FULL_GRID: [CodePatch; 9] = [
    grid_entry("reflections: full grid, entry 0, tier row 0", 0, 0),
    grid_entry("reflections: full grid, entry 0, tier row 1", 1, 0),
    grid_entry("reflections: full grid, entry 0, tier row 2", 2, 0),
    grid_entry("reflections: full grid, entry 1, tier row 0", 0, 1),
    grid_entry("reflections: full grid, entry 1, tier row 1", 1, 1),
    grid_entry("reflections: full grid, entry 1, tier row 2", 2, 1),
    grid_entry("reflections: full grid, entry 2, tier row 0", 0, 2),
    grid_entry("reflections: full grid, entry 2, tier row 1", 1, 2),
    grid_entry("reflections: full grid, entry 2, tier row 2", 2, 2),
];

/// Parses `XIAOHU_REFL_FULL_GRID` (alias `VICTORY_REFL_FULL_GRID`): a bit
/// mask of grid entries to trace on the full render-resolution grid (bit
/// `i` = entry `i` of every tier row), `all` for the three. Unset, empty,
/// `0` or `off` is the stock half grid (`Ok(0)`). Anything else is
/// `Err(value)` and leaves the title untouched.
pub fn parse_reflection_full_grid(value: Option<&str>) -> Result<u8, String> {
    let Some(raw) = value else { return Ok(0) };
    let v = raw.trim().trim_matches('"').trim().to_ascii_lowercase();
    match v.as_str() {
        "" | "0" | "off" | "false" | "no" => Ok(0),
        "all" | "on" => Ok(0b111),
        _ => match v.parse::<u8>() {
            Ok(mask @ 1..=7) => Ok(mask),
            _ => Err(raw.to_owned()),
        },
    }
}

/// The checked full-grid patches for the entries in `mask` (bits 0-2), each
/// entry in all three tier rows.
pub fn reflection_full_grid_patches(mask: u8) -> Vec<CodePatch> {
    (0..3)
        .filter(|e| mask & (1 << e) != 0)
        .flat_map(|e| REFLECTION_FULL_GRID[e * 3..e * 3 + 3].iter().copied())
        .collect()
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
    fn reflection_full_grid_switch_parses_and_selects_entries() {
        assert_eq!(parse_reflection_full_grid(None), Ok(0));
        for off in ["", " 0 ", "off", "OFF", "\"0\""] {
            assert_eq!(parse_reflection_full_grid(Some(off)), Ok(0), "{off:?}");
        }
        assert_eq!(parse_reflection_full_grid(Some("all")), Ok(7));
        assert_eq!(parse_reflection_full_grid(Some("4")), Ok(4));
        assert_eq!(parse_reflection_full_grid(Some("7")), Ok(7));
        for bad in ["8", "-1", "water", "2,3"] {
            assert!(parse_reflection_full_grid(Some(bad)).is_err(), "{bad:?}");
        }
        assert!(reflection_full_grid_patches(0).is_empty());
        let p = reflection_full_grid_patches(4);
        assert_eq!(
            p.iter().map(|s| s.rva).collect::<Vec<_>>(),
            vec![0x6b4_d788, 0x6b4_d888, 0x6b4_d988]
        );
        let all = reflection_full_grid_patches(7);
        assert_eq!(all.len(), 9);
        for s in &all {
            assert_eq!(s.expect, &[1, 0, 0, 0]);
            assert_eq!(s.write, &[0, 0, 0, 0]);
            assert!(s.name.starts_with("reflections: full grid"));
            for w in &weather::SITES {
                assert!(s.rva + 4 <= w.rva || w.rva + w.old.len() <= s.rva, "{}", s.name);
            }
            for r in KNOWN_BUILDS[0].rr_shadow_patches {
                assert!(s.rva + 4 <= r.rva || r.rva + r.expect.len() <= s.rva, "{}", s.name);
            }
        }
        // Entry-wise patches tile each 12-byte row exactly (the dlss-rr2 row patch).
        let mut rvas: Vec<_> = all.iter().map(|s| s.rva).collect();
        rvas.sort_unstable();
        let want: Vec<_> = REFLECTION_GRID_ROWS
            .iter()
            .flat_map(|r| [*r, r + 4, r + 8])
            .collect();
        assert_eq!(rvas, want);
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
