//! Directional RT sun-shadow rate override (`XIAOHU_SUN_SHADOW_RATE=4|2|1`,
//! default `4` = unchanged, byte-identical) for Xbox Series build 1.0.2.1
//! (`b99f876b...`).
//!
//! Two mutually-exclusive RT directional sun-shadow paths live in
//! `rtdirectionalshadows` (`g_rtdirectionalshadows` at image `+0x8fdc570`):
//!
//! 1. **Distant RT sun shadows (`RTDistantShadow_Tiled`, default
//!    `rt_directional_shadows = low`)**:
//!    - `InitTargets` (`+0x5d42ad0`) allocates ping-pong shadow and depth
//!      targets at half render resolution (`W/2 x H/2`) and hardcodes
//!      `mode = 2` (`+0x5d42df2`: `mov dword ptr [rsi+8], 2`,
//!      `TemporalUpsample4X`).
//!    - `g_shadow_tile_mgr::Init` (`+0x5a8c200`) hardcodes the indirect
//!      dispatch workgroup multiplier for distant buckets 18 and 20
//!      (`cb0[1].w`) at `+0x5a8c7de` (`mov ecx, 1` -> `table[1] = 0.5f`
//!      workgroups per `16x16` tile).
//!    - In this default (`4`), buckets 18 and 20 run
//!      `CS_RTDistantShadowTraceTemporalUpsample4X32_Tiled` (`17829ac71aab4e8d`)
//!      and `CS_RTDistantShadowTraceLeakPlugTemporalUpsample4X32_Tiled`
//!      (`afeea48bbb9913ad`): 1 ray per `2x2` half-res texels (`4x4` render
//!      pixels, `1/16` RPP), temporally reprojecting the other 3 half-res
//!      texels and duplicating the single ray across the `4x4` block on
//!      history rejection.
//!    - Raising to `2` or `1` rewrites `+0x5d42df2` (`mode = 2 -> 1`) and
//!      `+0x5a8c7de` (`ecx = 1 -> 0`, `table[0] = 2.0f` wg/tile) so buckets
//!      18 and 20 run `CS_RTDistantShadowTrace32_Tiled` (`a1b20bc47e3c9597`)
//!      and `CS_RTDistantShadowTraceLeakPlug32_Tiled` (`e8c962358d862e3f`)
//!      at full half-res (`1` ray per `2x2` render pixels, `1/4` RPP, 4x
//!      more distant rays, zero 4x temporal-upsample blocks).
//!
//! 2. **Full-resolution near+far RT sun shadows (`RTShadow_Tiled`,
//!    `rt_directional_shadows = high` / `ultra`)**:
//!    - `RTShadow_Tiled` (`+0x15cd680`) hardcodes pass `2 + r13d` (or
//!      `7 + r13d` for `FarOnly`) across buckets 22/23/24 (`OneOver2RPP`,
//!      `OneOver4RPP`, `OneOver8RPP`), with `g_shadow_tile_mgr::Init` loading
//!      `table[6] = 4.0f`, `table[7] = 2.0f`, `default = 1.0f` wg/tile at
//!      `+0x5a8c7b0`, `+0x5a8c7ba`, `+0x5a8c7cc`, and `+0x3283fb0` updating
//!      the non-tiled fallback mode to `7/8/9`.
//!    - At `2`, buckets 22/23/24 all run pass `2`/`7` (`OneOver2RPP_Tiled`,
//!      `ffd9788ba9fec033` / `a41f0b553a07e79d`, `4.0` wg/tile, `1/2` RPP
//!      floor everywhere; no `1/4` or `1/8` RPP tiles).
//!    - At `1`, buckets 22/23/24 all run pass `1`/`6` (`TemporalHQ_Tiled`,
//!      `1250dc0656b3c091` / `813783478ebb80e6`, `8.0` wg/tile, `1.0` RPP
//!      full render resolution everywhere).
//!
//! All sites are verified against the mapped image before any byte is written.
//! If any site cannot be written, every earlier site is restored in reverse
//! order. Leaving `XIAOHU_SUN_SHADOW_RATE` unset or `4` writes zero bytes and
//! keeps shader cache keys completely unchanged.

use crate::weather::{PatchOutcome, Site};

/// Requested directional RT sun-shadow rate (`XIAOHU_SUN_SHADOW_RATE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SunShadowRate {
    /// `4` (default): leave the title untouched (byte-identical).
    Quarter,
    /// `2`: half-res full rate (`2x2` render px) on `RTDistantShadow`, and
    /// `1/2` RPP floor across all buckets on `RTShadow`.
    Half,
    /// `1`: full `1.0` RPP on all `RTShadow` buckets (`rt_directional_shadows`
    /// `high`/`ultra`), plus full half-res (`2x2`) on `RTDistantShadow`.
    Full,
}

impl SunShadowRate {
    /// Parses a `XIAOHU_SUN_SHADOW_RATE` / `VICTORY_SUN_SHADOW_RATE` value.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "4" | "default" | "quarter" => Some(Self::Quarter),
            "2" | "half" => Some(Self::Half),
            "1" | "full" => Some(Self::Full),
            _ => None,
        }
    }

    /// Canonical numeric value (`"4"`, `"2"`, or `"1"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Quarter => "4",
            Self::Half => "2",
            Self::Full => "1",
        }
    }
}

/// Per-build patch tables for `XIAOHU_SUN_SHADOW_RATE`.
#[derive(Debug, Clone, Copy)]
pub struct BuildSites {
    /// Sites applied for `XIAOHU_SUN_SHADOW_RATE=2`.
    pub rate_2: &'static [Site],
    /// Sites applied for `XIAOHU_SUN_SHADOW_RATE=1`.
    pub rate_1: &'static [Site],
}

impl BuildSites {
    /// Returns the exact patch slice for `rate` (`&[]` for `Quarter`).
    pub const fn sites_for(self, rate: SunShadowRate) -> &'static [Site] {
        match rate {
            SunShadowRate::Quarter => &[],
            SunShadowRate::Half => self.rate_2,
            SunShadowRate::Full => self.rate_1,
        }
    }
}

/// Verified build 1.0.2.1 (`b99f876b...`) sites for `XIAOHU_SUN_SHADOW_RATE=2`.
pub const RATE_2_SITES: [Site; 6] = [
    // +0x5d42df2 (7 B): g_rtdirectionalshadows::InitTargets
    // old: mov dword ptr [rsi+0x8], 2   (RTDistantShadow TemporalUpsample4X)
    // new: mov dword ptr [rsi+0x8], 1   (RTDistantShadow full half-res 32_Tiled)
    Site {
        rva: 0x5D4_2DF2,
        old: &[0xC7, 0x46, 0x08, 0x02, 0x00, 0x00, 0x00],
        new: &[0xC7, 0x46, 0x08, 0x01, 0x00, 0x00, 0x00],
    },
    // +0x5a8c7de (5 B): g_shadow_tile_mgr::Init — distant buckets 18 & 20 cb0[1].w
    // old: mov ecx, 1   (table[1] = 0.5 wg/tile for TemporalUpsample4X)
    // new: mov ecx, 0   (table[0] = 2.0 wg/tile for 32_Tiled)
    Site {
        rva: 0x5A8_C7DE,
        old: &[0xB9, 0x01, 0x00, 0x00, 0x00],
        new: &[0xB9, 0x00, 0x00, 0x00, 0x00],
    },
    // +0x15cd711 (3 B): RTShadow_Tiled indirect dispatch loop
    // old: add ecx, r13d  (buckets 22/23/24 -> passes 2/3/4 = OneOver2/4/8RPP)
    // new: nop; nop; nop  (all 3 buckets -> pass 2/7 = OneOver2RPP)
    Site {
        rva: 0x15C_D711,
        old: &[0x44, 0x01, 0xE9],
        new: &[0x90, 0x90, 0x90],
    },
    // +0x5a8c7ba (5 B): g_shadow_tile_mgr::Init — RTShadow bucket 23 cb0[1].y
    // old: mov ecx, 7   (table[7] = 2.0 wg/tile for OneOver4RPP)
    // new: mov ecx, 6   (table[6] = 4.0 wg/tile for OneOver2RPP)
    Site {
        rva: 0x5A8_C7BA,
        old: &[0xB9, 0x07, 0x00, 0x00, 0x00],
        new: &[0xB9, 0x06, 0x00, 0x00, 0x00],
    },
    // +0x5a8c7cc (5 B): g_shadow_tile_mgr::Init — RTShadow bucket 24 cb0[1].z
    // old: mov ecx, 8   (default = 1.0 wg/tile for OneOver8RPP)
    // new: mov ecx, 6   (table[6] = 4.0 wg/tile for OneOver2RPP)
    Site {
        rva: 0x5A8_C7CC,
        old: &[0xB9, 0x08, 0x00, 0x00, 0x00],
        new: &[0xB9, 0x06, 0x00, 0x00, 0x00],
    },
    // +0x3283fb0 (6 B): g_rtdirectionalshadows per-frame RTShadow mode update
    // old: mov eax, dword ptr [rdi+0x10]; add eax, 7  (mode = 7/8/9)
    // new: mov eax, 7; nop                            (clamp non-tiled fallback to OneOver2RPP)
    Site {
        rva: 0x328_3FB0,
        old: &[0x8B, 0x47, 0x10, 0x83, 0xC0, 0x07],
        new: &[0xB8, 0x07, 0x00, 0x00, 0x00, 0x90],
    },
];

/// Verified build 1.0.2.1 (`b99f876b...`) sites for `XIAOHU_SUN_SHADOW_RATE=1`.
pub const RATE_1_SITES: [Site; 8] = [
    // +0x5d42df2 (7 B): RTDistantShadow mode 2 -> 1 (full half-res 32_Tiled)
    Site {
        rva: 0x5D4_2DF2,
        old: &[0xC7, 0x46, 0x08, 0x02, 0x00, 0x00, 0x00],
        new: &[0xC7, 0x46, 0x08, 0x01, 0x00, 0x00, 0x00],
    },
    // +0x5a8c7de (5 B): RTDistantShadow buckets 18 & 20 cb0[1].w: 0.5 -> 2.0 wg/tile
    Site {
        rva: 0x5A8_C7DE,
        old: &[0xB9, 0x01, 0x00, 0x00, 0x00],
        new: &[0xB9, 0x00, 0x00, 0x00, 0x00],
    },
    // +0x15cd691 (4 B): RTShadow_Tiled base pass offset
    // old: lea ebx, [rax+rax*4+0x2]  (pass 2/7 = OneOver2RPP_Tiled[FarOnly])
    // new: lea ebx, [rax+rax*4+0x1]  (pass 1/6 = TemporalHQ_Tiled[FarOnly], 1.0 RPP)
    Site {
        rva: 0x15C_D691,
        old: &[0x8D, 0x5C, 0x80, 0x02],
        new: &[0x8D, 0x5C, 0x80, 0x01],
    },
    // +0x15cd711 (3 B): RTShadow_Tiled indirect dispatch loop
    // old: add ecx, r13d
    // new: nop; nop; nop  (all 3 buckets 22/23/24 -> pass 1/6 = TemporalHQ_Tiled)
    Site {
        rva: 0x15C_D711,
        old: &[0x44, 0x01, 0xE9],
        new: &[0x90, 0x90, 0x90],
    },
    // +0x5a8c7b0 (5 B): g_shadow_tile_mgr::Init — RTShadow bucket 22 cb0[1].x
    // old: mov ecx, 6   (table[6] = 4.0 wg/tile for OneOver2RPP)
    // new: mov ecx, 5   (table[5] = 8.0 wg/tile for TemporalHQ 1.0 RPP)
    Site {
        rva: 0x5A8_C7B0,
        old: &[0xB9, 0x06, 0x00, 0x00, 0x00],
        new: &[0xB9, 0x05, 0x00, 0x00, 0x00],
    },
    // +0x5a8c7ba (5 B): g_shadow_tile_mgr::Init — RTShadow bucket 23 cb0[1].y
    // old: mov ecx, 7   (table[7] = 2.0 wg/tile for OneOver4RPP)
    // new: mov ecx, 5   (table[5] = 8.0 wg/tile for TemporalHQ 1.0 RPP)
    Site {
        rva: 0x5A8_C7BA,
        old: &[0xB9, 0x07, 0x00, 0x00, 0x00],
        new: &[0xB9, 0x05, 0x00, 0x00, 0x00],
    },
    // +0x5a8c7cc (5 B): g_shadow_tile_mgr::Init — RTShadow bucket 24 cb0[1].z
    // old: mov ecx, 8   (default = 1.0 wg/tile for OneOver8RPP)
    // new: mov ecx, 5   (table[5] = 8.0 wg/tile for TemporalHQ 1.0 RPP)
    Site {
        rva: 0x5A8_C7CC,
        old: &[0xB9, 0x08, 0x00, 0x00, 0x00],
        new: &[0xB9, 0x05, 0x00, 0x00, 0x00],
    },
    // +0x3283fb0 (6 B): g_rtdirectionalshadows per-frame RTShadow mode update
    // old: mov eax, dword ptr [rdi+0x10]; add eax, 7  (mode = 7/8/9)
    // new: mov eax, 6; nop                            (TemporalHQ, 1.0 RPP, shift 0,0)
    Site {
        rva: 0x328_3FB0,
        old: &[0x8B, 0x47, 0x10, 0x83, 0xC0, 0x07],
        new: &[0xB8, 0x06, 0x00, 0x00, 0x00, 0x90],
    },
];

/// Patch bundle for retail Xbox Series build 1.0.2.1 (`b99f876b...`).
pub const BUILD_1021: BuildSites = BuildSites {
    rate_2: &RATE_2_SITES,
    rate_1: &RATE_1_SITES,
};

/// Returns `true` if every site in `sites` lies within `image` and holds its
/// exact expected `old` bytes.
pub fn all_match(image: &[u8], sites: &[Site]) -> bool {
    crate::weather::all_match(image, sites)
}

/// Pure core of the all-or-nothing patcher: verifies every site against
/// `image` first, then applies them in order via `write_site`, rolling back
/// any earlier sites in reverse order if a write fails.
fn apply_sites_with<F>(image: &[u8], sites: &[Site], mut write_site: F) -> PatchOutcome
where
    F: FnMut(usize, &[u8], &[u8]) -> Result<(), String>,
{
    if sites.is_empty() {
        return PatchOutcome::Applied;
    }
    if !all_match(image, sites) {
        return PatchOutcome::Differs;
    }
    for (i, site) in sites.iter().enumerate() {
        if let Err(err) = write_site(site.rva, site.old, site.new) {
            for done in sites[..i].iter().rev() {
                let _ = write_site(done.rva, done.new, done.old);
            }
            return PatchOutcome::Failed(err);
        }
    }
    PatchOutcome::Applied
}

/// Applies the sun-shadow rate rewrites for `rate` to a mapped title image of
/// `size` bytes at `base`. For `SunShadowRate::Quarter`, returns
/// `PatchOutcome::Applied` immediately without reading or writing any byte.
///
/// # Safety
/// `base..base + size` must be a mapped, readable PE image and no title thread
/// may execute or concurrently modify its code while this runs.
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, build: BuildSites, rate: SunShadowRate) -> PatchOutcome {
    let sites = build.sites_for(rate);
    if sites.is_empty() {
        return PatchOutcome::Applied;
    }
    // SAFETY: caller guarantees `base..base + size` is a readable mapped image.
    let image = unsafe { std::slice::from_raw_parts(base as *const u8, size) };
    apply_sites_with(image, sites, |rva, old, new| {
        // SAFETY: `rva..rva + old.len()` lies inside the mapped image verified
        // above, and no title thread is running yet (caller contract).
        unsafe { xiaohu_loader::patch(base + rva, old, new) }.map_err(|e| e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_parsing_accepts_4_2_1_and_aliases_and_rejects_unknown() {
        assert_eq!(SunShadowRate::parse(""), Some(SunShadowRate::Quarter));
        assert_eq!(SunShadowRate::parse("4"), Some(SunShadowRate::Quarter));
        assert_eq!(SunShadowRate::parse(" 4 "), Some(SunShadowRate::Quarter));
        assert_eq!(SunShadowRate::parse("default"), Some(SunShadowRate::Quarter));
        assert_eq!(SunShadowRate::parse("quarter"), Some(SunShadowRate::Quarter));
        assert_eq!(SunShadowRate::parse("2"), Some(SunShadowRate::Half));
        assert_eq!(SunShadowRate::parse("HALF"), Some(SunShadowRate::Half));
        assert_eq!(SunShadowRate::parse("1"), Some(SunShadowRate::Full));
        assert_eq!(SunShadowRate::parse("full"), Some(SunShadowRate::Full));
        assert_eq!(SunShadowRate::parse("0"), None);
        assert_eq!(SunShadowRate::parse("3"), None);
        assert_eq!(SunShadowRate::parse("8"), None);
        assert_eq!(SunShadowRate::parse("auto"), None);
        assert_eq!(SunShadowRate::Quarter.as_str(), "4");
        assert_eq!(SunShadowRate::Half.as_str(), "2");
        assert_eq!(SunShadowRate::Full.as_str(), "1");
    }

    #[test]
    fn quarter_rate_has_zero_sites_and_writes_nothing() {
        assert!(BUILD_1021.sites_for(SunShadowRate::Quarter).is_empty());
        let mut writes = 0usize;
        let out = apply_sites_with(&[], BUILD_1021.sites_for(SunShadowRate::Quarter), |_, _, _| {
            writes += 1;
            Ok(())
        });
        assert_eq!(out, PatchOutcome::Applied);
        assert_eq!(writes, 0);
    }

    #[test]
    fn every_site_is_non_empty_same_length_and_changes_bytes() {
        for (label, sites) in [("rate_2", RATE_2_SITES.as_slice()), ("rate_1", RATE_1_SITES.as_slice())] {
            for s in sites {
                assert!(!s.is_empty(), "{label}: empty site at title+{:#x}", s.rva);
                assert_eq!(s.old.len(), s.new.len(), "{label}: length mismatch at title+{:#x}", s.rva);
                assert_ne!(s.old, s.new, "{label}: no-op site at title+{:#x}", s.rva);
            }
        }
    }

    #[test]
    fn all_match_rejects_any_mismatched_byte_or_short_image() {
        for sites in [RATE_2_SITES.as_slice(), RATE_1_SITES.as_slice()] {
            let end = sites.iter().map(|s| s.rva + s.len()).max().unwrap();
            let mut image = vec![0xCCu8; end];
            for s in sites {
                image[s.rva..s.rva + s.len()].copy_from_slice(s.old);
            }
            assert!(all_match(&image, sites));
            for s in sites {
                let mut mutated = image.clone();
                mutated[s.rva + s.len() - 1] ^= 1;
                assert!(!all_match(&mutated, sites), "title+{:#x}", s.rva);
            }
            assert!(!all_match(&image[..end - 1], sites));
        }
    }

    #[test]
    fn failed_write_rolls_back_earlier_sites_and_differs_writes_nothing() {
        let sites = [
            Site { rva: 0, old: &[0x11, 0x22], new: &[0xAA, 0xBB] },
            Site { rva: 4, old: &[0x33, 0x44], new: &[0xCC, 0xDD] },
            Site { rva: 8, old: &[0x55, 0x66], new: &[0xEE, 0xFF] },
        ];
        // Mismatch at site 2 -> zero writes.
        let mut buf = vec![0x11, 0x22, 0, 0, 0x33, 0x44, 0, 0, 0x55, 0x99];
        let mut writes = 0usize;
        let out = apply_sites_with(&buf, &sites, |_, _, _| {
            writes += 1;
            Ok(())
        });
        assert_eq!(out, PatchOutcome::Differs);
        assert_eq!(writes, 0);

        // Failure on site 2 after sites 0 and 1 succeed -> sites 0 and 1 reverted.
        buf[9] = 0x66;
        let orig = buf.clone();
        let snapshot = buf.clone();
        let out = apply_sites_with(&snapshot, &sites, |rva, expected, replacement| {
            if rva == 8 && replacement == [0xEE, 0xFF] {
                return Err("VirtualProtect failed".to_owned());
            }
            assert_eq!(&buf[rva..rva + expected.len()], expected);
            buf[rva..rva + replacement.len()].copy_from_slice(replacement);
            Ok(())
        });
        assert_eq!(out, PatchOutcome::Failed("VirtualProtect failed".to_owned()));
        assert_eq!(buf, orig, "earlier sites must be restored verbatim on failure");

        // All succeed -> all updated.
        let out = apply_sites_with(&snapshot, &sites, |rva, expected, replacement| {
            assert_eq!(&buf[rva..rva + expected.len()], expected);
            buf[rva..rva + replacement.len()].copy_from_slice(replacement);
            Ok(())
        });
        assert_eq!(out, PatchOutcome::Applied);
        assert_eq!(&buf[0..2], &[0xAA, 0xBB]);
        assert_eq!(&buf[4..6], &[0xCC, 0xDD]);
        assert_eq!(&buf[8..10], &[0xEE, 0xFF]);
    }

    #[test]
    fn sites_within_each_rate_are_disjoint_and_overlap_no_other_title_patch() {
        for (label, sites) in [("rate_2", RATE_2_SITES.as_slice()), ("rate_1", RATE_1_SITES.as_slice())] {
            // 1. Disjoint from one another within the same rate table.
            for (i, a) in sites.iter().enumerate() {
                for b in &sites[i + 1..] {
                    let apart = a.rva + a.len() <= b.rva || b.rva + b.len() <= a.rva;
                    assert!(apart, "{label}: {:#x} overlaps {:#x}", a.rva, b.rva);
                }
            }
        }

        // Union of all sun-shadow patch ranges.
        let mut ours: Vec<(String, usize, usize)> = Vec::new();
        for s in RATE_1_SITES.iter().chain(RATE_2_SITES.iter()) {
            let entry = (format!("sun_shadow {:#x}", s.rva), s.rva, s.len());
            if !ours.iter().any(|(_, r, l)| *r == s.rva && *l == s.len()) {
                ours.push(entry);
            }
        }

        // Disjoint from weather sites and all hooks in KNOWN_BUILDS.
        let mut other_patches: Vec<(String, usize, usize)> = crate::weather::SITES
            .iter()
            .map(|s| (format!("weather {:#x}", s.rva), s.rva, s.len()))
            .collect();
        other_patches.push((
            "weather.story_hook".to_owned(),
            crate::weather::STORY_HOOK_RVA,
            crate::weather::STORY_HOOK_PROLOGUE.len(),
        ));

        for build in crate::KNOWN_BUILDS {
            other_patches.push((
                "prompts.string_assign".to_owned(),
                build.key_prompts.string_assign.0 as usize,
                19,
            ));
            other_patches.push((
                "prompts.movie_address_builder".to_owned(),
                build.key_prompts.movie_address_builder.0 as usize,
                8,
            ));
            if let Some(h) = crate::hooks::hooks(build.blake3) {
                fn push_fn(dst: &mut Vec<(String, usize, usize)>, name: &str, f: crate::hooks::Function) {
                    dst.push((name.to_owned(), f.rva, f.entry.len()));
                }
                if let Some(p) = h.pieces {
                    for (n, f) in [
                        ("pieces.create", p.create),
                        ("pieces.lock", p.lock),
                        ("pieces.graphics_root_view", p.graphics_root_view),
                        ("pieces.compute_root_view", p.compute_root_view),
                        ("pieces.bvh_geometry", p.bvh_geometry),
                        ("pieces.uav_alias", p.uav_alias),
                    ] {
                        push_fn(&mut other_patches, n, f);
                    }
                    for l in p.loads {
                        other_patches.push(("pieces.load".to_owned(), l.rva, l.old.len()));
                    }
                }
                if let Some(s) = h.streamed {
                    push_fn(&mut other_patches, "streamed.place", s.place);
                    push_fn(&mut other_patches, "streamed.release", s.release);
                    push_fn(&mut other_patches, "streamed.release_map", s.release_map);
                    for f in s.vertex_copy_fills {
                        push_fn(&mut other_patches, "streamed.vertex_copy_fill", f);
                    }
                }
                if let Some(sp) = h.stream_pager {
                    push_fn(&mut other_patches, "stream_pager.init", sp.init);
                    push_fn(&mut other_patches, "stream_pager.alloc_map", sp.alloc_map);
                    push_fn(&mut other_patches, "stream_pager.free_map", sp.free_map);
                    push_fn(&mut other_patches, "stream_pager.span_encode", sp.span_encode);
                    push_fn(&mut other_patches, "stream_pager.readback_dest", sp.readback_dest);
                }
                if let Some(rp) = h.render_phases {
                    push_fn(&mut other_patches, "render_phases.invoke", rp.invoke);
                }
                if let Some(f) = h.render_phases_create {
                    push_fn(&mut other_patches, "render_phases_create", f);
                }
                if let Some(f) = h.ingame_tick {
                    push_fn(&mut other_patches, "ingame_tick", f);
                }
                if let Some(f) = h.post_frame_token {
                    push_fn(&mut other_patches, "post_frame_token", f);
                }
                if let Some(fw) = h.fence_wait {
                    push_fn(&mut other_patches, "fence_wait.wait", fw.wait);
                }
                if let Some(gt) = h.global_tables {
                    for f in gt.binds {
                        push_fn(&mut other_patches, "global_tables.bind", f);
                    }
                }
                if let Some(bp) = h.boot_pool_guard {
                    push_fn(&mut other_patches, "boot_pool_guard.pools_init", bp.pools_init);
                    push_fn(&mut other_patches, "boot_pool_guard.overlay_flush", bp.overlay_flush);
                }
                if let Some(dt) = h.descriptor_tables {
                    for f in dt.fills {
                        push_fn(&mut other_patches, "descriptor_tables.fill", f);
                    }
                }
                if let Some(wc) = h.wcheap {
                    push_fn(&mut other_patches, "wcheap.ring_lock", wc.ring_lock);
                    push_fn(&mut other_patches, "wcheap.unlock", wc.unlock);
                    push_fn(&mut other_patches, "wcheap.release", wc.release);
                    push_fn(&mut other_patches, "wcheap.ring_fill", wc.ring_fill);
                    for f in wc.taken_rings {
                        push_fn(&mut other_patches, "wcheap.taken_ring", f);
                    }
                    for f in wc.object_rings {
                        push_fn(&mut other_patches, "wcheap.object_ring", f);
                    }
                    push_fn(&mut other_patches, "wcheap.buffer_release", wc.buffer_release);
                }
                if let Some(u) = h.upscaler_mode {
                    push_fn(&mut other_patches, "upscaler_mode.pick", u.pick);
                    push_fn(&mut other_patches, "upscaler_mode.render_size", u.render_size);
                    push_fn(&mut other_patches, "upscaler_mode.reset_sizes", u.reset_sizes);
                }
                if let Some(c) = h.capacities {
                    for (rva, _) in c.wc_heap {
                        other_patches.push(("capacities.wc_heap".to_owned(), rva, 8));
                    }
                    push_fn(&mut other_patches, "capacities.wc_heap_alloc", c.wc_heap_alloc);
                    push_fn(&mut other_patches, "capacities.wc_heap_free", c.wc_heap_free);
                    for (rva, _, _) in c.alias_pages {
                        other_patches.push(("capacities.alias_pages".to_owned(), rva, 5));
                    }
                    for (rva, _) in c.alias_page_table_uses {
                        other_patches.push(("capacities.alias_page_table_use".to_owned(), rva, 7));
                    }
                }
                if let Some(ra) = h.range_allocator {
                    push_fn(&mut other_patches, "range_allocator.slot_ensure", ra.slot_ensure);
                    other_patches.push((
                        "range_allocator.is_free_node_head".to_owned(),
                        ra.is_free_node_head.rva,
                        ra.is_free_node_head.old.len(),
                    ));
                }
                if let Some(sr) = h.subrender {
                    other_patches.push(("subrender.run_phases".to_owned(), sr.run_phases, 19));
                    other_patches.push(("subrender.count".to_owned(), sr.count.rva, sr.count.old.len()));
                    other_patches.push(("subrender.index_store".to_owned(), sr.index_store.rva, sr.index_store.old.len()));
                    other_patches.push(("subrender.tag_index".to_owned(), sr.tag_index.rva, sr.tag_index.old.len()));
                    for b in sr.rank_bounds {
                        other_patches.push(("subrender.rank_bound".to_owned(), b.rva, b.old.len()));
                    }
                }
                if let Some(cb) = h.copy_back {
                    push_fn(&mut other_patches, "copy_back.view_init", cb.view_init);
                    push_fn(&mut other_patches, "copy_back.views_setup", cb.views_setup);
                    push_fn(&mut other_patches, "copy_back.target_create", cb.target_create);
                    push_fn(&mut other_patches, "copy_back.targets_a_clear", cb.targets_a_clear);
                    push_fn(&mut other_patches, "copy_back.copy_from_texture", cb.copy_from_texture);
                    push_fn(&mut other_patches, "copy_back.free_copy_dest", cb.free_copy_dest);
                    push_fn(&mut other_patches, "copy_back.query_item_create", cb.query_item_create);
                    other_patches.push(("copy_back.query_read".to_owned(), cb.query_read.rva, cb.query_read.bytes.len()));
                    push_fn(&mut other_patches, "copy_back.region_sample", cb.region_sample);
                    push_fn(&mut other_patches, "copy_back.set_b_sample", cb.set_b_sample);
                    push_fn(&mut other_patches, "copy_back.set_a_sample", cb.set_a_sample);
                }
                if let Some(mc) = h.mip_counts {
                    push_fn(&mut other_patches, "mip_counts.add_entry", mc.add_entry);
                    push_fn(&mut other_patches, "mip_counts.eligible", mc.eligible);
                    push_fn(&mut other_patches, "mip_counts.lower_caps", mc.lower_caps);
                    push_fn(&mut other_patches, "mip_counts.expire", mc.expire);
                    push_fn(&mut other_patches, "mip_counts.release", mc.release);
                    push_fn(&mut other_patches, "mip_counts.record_init", mc.record_init);
                    push_fn(&mut other_patches, "mip_counts.set_band", mc.set_band);
                }
                if let Some(vp) = h.video_planes {
                    push_fn(&mut other_patches, "video_planes.writeback", vp.writeback);
                }
                if let Some(he) = h.heap_events {
                    push_fn(&mut other_patches, "heap_events.writeback", he.writeback);
                    push_fn(&mut other_patches, "heap_events.flip", he.flip);
                    push_fn(&mut other_patches, "heap_events.enqueue_lists", he.enqueue_lists);
                    push_fn(&mut other_patches, "heap_events.enqueue_batch", he.enqueue_batch);
                    push_fn(&mut other_patches, "heap_events.discard_batch", he.discard_batch);
                    push_fn(&mut other_patches, "heap_events.kick", he.kick);
                    push_fn(&mut other_patches, "heap_events.kick_async", he.kick_async);
                    push_fn(&mut other_patches, "heap_events.end_phase_submit", he.end_phase_submit);
                    push_fn(&mut other_patches, "heap_events.material_create", he.material_create);
                    push_fn(&mut other_patches, "heap_events.material_set_param", he.material_set_param);
                    push_fn(&mut other_patches, "heap_events.material_copy_param", he.material_copy_param);
                    push_fn(&mut other_patches, "heap_events.material_set_texture", he.material_set_texture);
                    push_fn(&mut other_patches, "heap_events.material_rebuild_textures", he.material_rebuild_textures);
                    push_fn(&mut other_patches, "heap_events.material_bind", he.material_bind);
                    push_fn(&mut other_patches, "heap_events.hit_record", he.hit_record);
                    push_fn(&mut other_patches, "heap_events.record_rebuild", he.record_rebuild);
                    push_fn(&mut other_patches, "heap_events.drawpacket_build", he.drawpacket_build);
                    push_fn(&mut other_patches, "heap_events.view_finish", he.view_finish);
                }
                if let Some(rh) = h.rain_height_range {
                    push_fn(&mut other_patches, "rain_height_range.prepare", rh.prepare);
                    for cs in rh.reads {
                        other_patches.push(("rain_height_range.read".to_owned(), cs.rva, cs.bytes.len()));
                    }
                }
                if let Some(sp) = h.speech {
                    push_fn(&mut other_patches, "speech.line_play", sp.line_play);
                    push_fn(&mut other_patches, "speech.prepare_sound", sp.prepare_sound);
                    push_fn(&mut other_patches, "speech.prepare_with_dsp", sp.prepare_with_dsp);
                }
                if let Some(tl) = h.turn_limit {
                    other_patches.push(("turn_limit".to_owned(), tl.rva, tl.old.len()));
                }
                if let Some(fp) = h.first_person {
                    push_fn(&mut other_patches, "first_person.select", fp.select);
                }
                if let Some(al) = h.audio_lock_fix {
                    other_patches.push(("audio_lock_fix.branch".to_owned(), al.branch_rva, al.old.len()));
                    other_patches.push(("audio_lock_fix.epilogue".to_owned(), al.epilogue_rva, al.epilogue_bytes.len()));
                }
                if let Some(sa) = h.spatial_audio_init {
                    push_fn(&mut other_patches, "spatial_audio_init.init", sa.init);
                }
                for &rva in h.constant_alignments {
                    other_patches.push(("constant_alignment".to_owned(), rva, 6));
                }
            }
            if let Some(m) = crate::mips::mips(build.blake3) {
                fn push_fn(dst: &mut Vec<(String, usize, usize)>, name: &str, f: crate::hooks::Function) {
                    dst.push((name.to_owned(), f.rva, f.entry.len()));
                }
                push_fn(&mut other_patches, "mips.residency_update", m.residency_update);
                push_fn(&mut other_patches, "mips.release_levels", m.release_levels);
                push_fn(&mut other_patches, "mips.release_ready", m.release_ready);
                push_fn(&mut other_patches, "mips.drop_ready", m.drop_ready);
                push_fn(&mut other_patches, "mips.swap_in", m.swap_in);
                push_fn(&mut other_patches, "mips.slot_free_memory", m.slot_free_memory);
                push_fn(&mut other_patches, "mips.gpu_address", m.gpu_address);
                push_fn(&mut other_patches, "mips.write_view", m.write_view);
                push_fn(&mut other_patches, "mips.rewrite_view", m.rewrite_view);
                push_fn(&mut other_patches, "mips.readback_once", m.readback_once);
                push_fn(&mut other_patches, "mips.init_loaded", m.init_loaded);
                push_fn(&mut other_patches, "mips.release", m.release);
                for vf in m.fills {
                    push_fn(&mut other_patches, "mips.fill", vf.function);
                }
                push_fn(&mut other_patches, "mips.bc_level0", m.bc_level0);
                push_fn(&mut other_patches, "mips.wind_levels", m.wind_levels);
                push_fn(&mut other_patches, "mips.rows_from_memory", m.rows_from_memory);
                other_patches.push(("mips.ramp_address".to_owned(), m.ramp_address.rva, m.ramp_address.bytes.len()));
                other_patches.push(("mips.ramp_layout".to_owned(), m.ramp_layout.rva, m.ramp_layout.bytes.len()));
            }
        }

        for (name, rva, len) in &ours {
            for (other, o_rva, o_len) in &other_patches {
                let apart = rva + len <= *o_rva || o_rva + o_len <= *rva;
                assert!(
                    apart,
                    "{name} ({rva:#x}..{:#x}) overlaps {other} ({o_rva:#x}..{:#x})",
                    rva + len,
                    o_rva + o_len
                );
            }
        }

        // Neither original nor replacement bytes contain console-only instructions
        // rewritten by xiaohu_loader's CLWB patcher.
        #[cfg(windows)]
        {
            for s in RATE_1_SITES.iter().chain(RATE_2_SITES.iter()) {
                assert!(
                    !xiaohu_loader::contains_console_insn(s.old, s.rva as u32),
                    "old bytes at {:#x} contain a console-only instruction",
                    s.rva
                );
                assert!(
                    !xiaohu_loader::contains_console_insn(s.new, s.rva as u32),
                    "new bytes at {:#x} contain a console-only instruction",
                    s.rva
                );
            }
        }
    }
}
