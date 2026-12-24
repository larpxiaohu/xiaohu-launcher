//! Weather-cycle fixes (`XIAOHU_WEATHER=game|story|varied`, default `game` =
//! unchanged) for Xbox Series build 1.0.2.1 (`b99f876b...`).
//!
//! By default (`game`) the title's active weather cycle stays stuck on the same
//! sunny weather day after day. Two opt-in modes are offered (F1 menu
//! **Weather: Game / Story / Varied**, applied at next start):
//!
//! - `story` (after ZiZc3's VI-Patch 3.3): places one verified entry hook at
//!   `CWeather::UpdateDynamic` (`STORY_HOOK_RVA = +0x2370f50`) in `xiaohu_hle::weather`
//!   so expired weather holds clear, stale script locks are released after a
//!   save or a full in-game day, and the season advances forward-only to match
//!   the furthest story chapter reached while leaving mission weather untouched.
//! - `varied` (after ZiZc3's VI-Patch "Weather fix Classic"): six same-length
//!   rewrites of whole instructions make the weather entry `clock * 67 % types`
//!   (capped at 181 types) and use it directly as the weather type, with the
//!   previous entry `(entry - 67) mod types`, so rain, storms, and fog return on
//!   the game clock (seasons and story chapters are no longer followed).
//!
//! Title globals on build 1.0.2.1 (image RVAs):
//! - `+0xab46528`: weather type table pointer (80-byte entries)
//! - `+0xab46530`: weather type count (`u16`)
//! - `+0xab46538`: weather cycle sets (24-byte entries, cycles at `+8`)
//! - `+0xab46548`: weather state `{set, cycle, entry}` (`entry` at `+0xab46550`)
//!
//! All sites are verified against the mapped image before any byte is written.
//! If any site cannot be written, every site written before it is restored to
//! its original bytes.

/// Entry RVA of `CWeather::UpdateDynamic` on build 1.0.2.1 (`b99f876b...`),
/// hooked by `XIAOHU_WEATHER=story`.
pub const STORY_HOOK_RVA: usize = 0x237_0F50;

/// Expected first-instruction prologue (`push rsi; sub rsp, 0x50`) at
/// [`STORY_HOOK_RVA`] on build 1.0.2.1.
pub const STORY_HOOK_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xEC, 0x50];

/// One same-length instruction rewrite in the title executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Site {
    /// Offset from the title image base (RVA).
    pub rva: usize,
    /// Exact original bytes expected before patching.
    pub old: &'static [u8],
    /// Replacement bytes (same length as `old`).
    pub new: &'static [u8],
}

impl Site {
    /// Number of bytes rewritten at `self.rva`.
    pub const fn len(&self) -> usize {
        self.old.len()
    }

    /// Always false for valid non-empty sites.
    pub const fn is_empty(&self) -> bool {
        self.old.is_empty()
    }
}

/// Weather mode requested by `XIAOHU_WEATHER` / settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeatherMode {
    /// Leave the title's weather code untouched (default).
    Game,
    /// Follow the story chapters' seasons and clear stuck holds / stale locks
    /// via one verified hook on `CWeather::UpdateDynamic` (mission weather untouched).
    Story,
    /// Walk every weather type on the game clock (six same-length rewrites).
    Varied,
}

impl WeatherMode {
    /// Parses a `XIAOHU_WEATHER` / settings value.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "default" | "game" | "off" | "0" => Some(Self::Game),
            "story" | "chapters" => Some(Self::Story),
            "varied" | "classic" => Some(Self::Varied),
            _ => None,
        }
    }

    /// Canonical setting text.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Game => "game",
            Self::Story => "story",
            Self::Varied => "varied",
        }
    }
}

/// Outcome of attempting to apply the weather patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchOutcome {
    /// All six sites matched and were rewritten.
    Applied,
    /// At least one site did not match the expected 1.0.2.1 bytes; nothing was written.
    Differs,
    /// Writing a site failed; every site written earlier was reverted.
    Failed(String),
}

/// The six same-length rewrites for build 1.0.2.1 (`game_scarlett_master.exe`).
pub const SITES: [Site; 6] = [
    // +0x1581320 (29 B): turn game clock `t` into `t * 67 % min(type_count, 181)`.
    // old: mov rdx,[sets]; lea rcx,[rcx+rcx*2]; mov r8d,[rdi+4]; mov rcx,[rdx+rcx*8+8];
    //      lea rdx,[r8+r8*4]; movzx ecx,word [rcx+rdx*8+10h]
    // new: mov r8d,[rdi+4]; imul eax,eax,67; movzx ecx,word [types_count];
    //      cmp ecx,181; jbe +5; mov ecx,181; nop
    Site {
        rva: 0x158_1320,
        old: &[
            0x48, 0x8B, 0x15, 0x11, 0x52, 0x5C, 0x09, 0x48, 0x8D, 0x0C, 0x49, 0x44, 0x8B, 0x47,
            0x04, 0x48, 0x8B, 0x4C, 0xCA, 0x08, 0x4B, 0x8D, 0x14, 0x80, 0x0F, 0xB7, 0x4C, 0xD1,
            0x10,
        ],
        new: &[
            0x44, 0x8B, 0x47, 0x04, 0x6B, 0xC0, 0x43, 0x0F, 0xB7, 0x0D, 0x02, 0x52, 0x5C, 0x09,
            0x81, 0xF9, 0xB5, 0x00, 0x00, 0x00, 0x76, 0x05, 0xB9, 0xB5, 0x00, 0x00, 0x00, 0x66,
            0x90,
        ],
    },
    // +0x15813dd (9 B): use state entry directly as weather type index.
    // old: mov rax,[rax+rdx*8+8]; mov eax,[rax+r8*4]
    // new: mov eax,r8d; nop
    Site {
        rva: 0x158_13DD,
        old: &[0x48, 0x8B, 0x44, 0xD0, 0x08, 0x42, 0x8B, 0x04, 0x80],
        new: &[0x44, 0x89, 0xC0, 0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00],
    },
    // +0x2370f00 (66 B): previous weather type = types[(entry + 67*n - 67) % n].
    // new: mov eax,[rcx+8]; movzx ecx,word [types_count]; cmp ecx,181; jbe +5; mov ecx,181;
    //      imul edx,ecx,67; add eax,edx; sub eax,67; xor edx,edx; div ecx; mov eax,edx;
    //      lea rax,[rax+rax*4]; shl rax,4; add rax,[types]; ret; int3...
    Site {
        rva: 0x237_0F00,
        old: &[
            0x8B, 0x11, 0x48, 0x8B, 0x05, 0x2F, 0x56, 0x7D, 0x08, 0x44, 0x8B, 0x41, 0x04, 0x48,
            0x8D, 0x14, 0x52, 0x4F, 0x8D, 0x04, 0x80, 0x48, 0x8B, 0x54, 0xD0, 0x08, 0x8B, 0x41,
            0x08, 0x4E, 0x8B, 0x4C, 0xC2, 0x08, 0x42, 0x0F, 0xB7, 0x4C, 0xC2, 0x10, 0xFF, 0xC8,
            0x31, 0xD2, 0xF7, 0xF1, 0x41, 0x8B, 0x04, 0x91, 0x48, 0x8D, 0x04, 0x80, 0x48, 0xC1,
            0xE0, 0x04, 0x48, 0x03, 0x05, 0xE7, 0x55, 0x7D, 0x08, 0xC3,
        ],
        new: &[
            0x8B, 0x41, 0x08, 0x0F, 0xB7, 0x0D, 0x26, 0x56, 0x7D, 0x08, 0x81, 0xF9, 0xB5, 0x00,
            0x00, 0x00, 0x76, 0x05, 0xB9, 0xB5, 0x00, 0x00, 0x00, 0x6B, 0xD1, 0x43, 0x01, 0xD0,
            0x83, 0xE8, 0x43, 0x31, 0xD2, 0xF7, 0xF1, 0x89, 0xD0, 0x48, 0x8D, 0x04, 0x80, 0x48,
            0xC1, 0xE0, 0x04, 0x48, 0x03, 0x05, 0xF4, 0x55, 0x7D, 0x08, 0xC3, 0xCC, 0xCC, 0xCC,
            0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        ],
    },
    // +0x5eab53a (16 B): read state entry directly as weather type index.
    // old: mov r8d,[entry]; mov rax,[rax+rdx*8+8]; mov eax,[rax+r8*4]
    // new: mov eax,[entry]; nop
    Site {
        rva: 0x5EA_B53A,
        old: &[
            0x44, 0x8B, 0x05, 0x0F, 0xB0, 0xC9, 0x04, 0x48, 0x8B, 0x44, 0xD0, 0x08, 0x42, 0x8B,
            0x04, 0x80,
        ],
        new: &[
            0x8B, 0x05, 0x10, 0xB0, 0xC9, 0x04, 0x66, 0x2E, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00,
            0x00, 0x00,
        ],
    },
    // +0x2371eec (8 B): use state entry directly as weather type index.
    // old: mov rax,[rax+rdx*8+8]; mov eax,[rax+rcx*4]
    // new: mov eax,ecx; nop
    Site {
        rva: 0x237_1EEC,
        old: &[0x48, 0x8B, 0x44, 0xD0, 0x08, 0x8B, 0x04, 0x88],
        new: &[0x89, 0xC8, 0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00],
    },
    // +0x2371f50 (8 B): use state entry directly as weather type index.
    // old: mov rax,[rax+rdx*8+8]; mov ecx,[rax+rcx*4]
    // new: mov ecx,ecx; nop
    Site {
        rva: 0x237_1F50,
        old: &[0x48, 0x8B, 0x44, 0xD0, 0x08, 0x8B, 0x0C, 0x88],
        new: &[0x89, 0xC9, 0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00],
    },
];

/// Returns `true` if every site in `sites` lies within `image` and holds its
/// exact expected `old` bytes.
pub fn all_match(image: &[u8], sites: &[Site]) -> bool {
    sites.iter().all(|s| {
        s.old.len() == s.new.len()
            && !s.old.is_empty()
            && s.rva
                .checked_add(s.old.len())
                .and_then(|end| image.get(s.rva..end))
                == Some(s.old)
    })
}

/// Pure core of the all-or-nothing patcher: verifies every site in `sites`
/// against `image` first, then applies them in order via `write_site`, rolling
/// back any earlier sites in reverse order if a write fails.
fn apply_sites_with<F>(image: &[u8], sites: &[Site], mut write_site: F) -> PatchOutcome
where
    F: FnMut(usize, &[u8], &[u8]) -> Result<(), String>,
{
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

/// Applies the six weather-cycle rewrites to a mapped title image of `size`
/// bytes at `base`. Compares all six sites before writing any byte; if a write
/// fails, reverts every earlier site back to its original bytes.
///
/// # Safety
/// `base..base + size` must be a mapped, readable PE image and no title thread
/// may execute or concurrently modify its code while this runs.
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, sites: &[Site]) -> PatchOutcome {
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
    fn each_site_is_non_empty_and_same_length() {
        for s in &SITES {
            assert!(!s.is_empty(), "empty site at title+{:#x}", s.rva);
            assert_eq!(s.old.len(), s.new.len(), "length mismatch at title+{:#x}", s.rva);
        }
    }

    #[test]
    fn rip_relative_operands_reach_weather_globals() {
        let target = |site_idx: usize, disp_off: usize, next_off: usize| -> i64 {
            let s = &SITES[site_idx];
            let disp = i32::from_le_bytes(s.new[disp_off..disp_off + 4].try_into().unwrap());
            (s.rva + next_off) as i64 + i64::from(disp)
        };
        assert_eq!(target(0, 10, 14), 0xAB4_6530); // movzx ecx, word [types_count]
        assert_eq!(target(2, 6, 10), 0xAB4_6530); // movzx ecx, word [types_count]
        assert_eq!(target(2, 0x30, 0x34), 0xAB4_6528); // add rax, [types]
        assert_eq!(target(3, 2, 6), 0xAB4_6550); // mov eax, [state.entry]
    }

    #[test]
    fn previous_entry_formula_matches_previous_tick() {
        for n in [5u32, 100, 181] {
            for t in 1..2000u32 {
                let entry = t * 67 % n;
                assert_eq!((entry + 67 * n - 67) % n, (t - 1) * 67 % n);
            }
        }
    }

    #[test]
    fn mode_parsing_accepts_game_story_varied_and_rejects_unknown() {
        assert_eq!(WeatherMode::parse(""), Some(WeatherMode::Game));
        assert_eq!(WeatherMode::parse("default"), Some(WeatherMode::Game));
        assert_eq!(WeatherMode::parse("game"), Some(WeatherMode::Game));
        assert_eq!(WeatherMode::parse("GAME"), Some(WeatherMode::Game));
        assert_eq!(WeatherMode::parse("off"), Some(WeatherMode::Game));
        assert_eq!(WeatherMode::parse("0"), Some(WeatherMode::Game));
        assert_eq!(WeatherMode::parse("story"), Some(WeatherMode::Story));
        assert_eq!(WeatherMode::parse("STORY"), Some(WeatherMode::Story));
        assert_eq!(WeatherMode::parse("chapters"), Some(WeatherMode::Story));
        assert_eq!(WeatherMode::parse("varied"), Some(WeatherMode::Varied));
        assert_eq!(WeatherMode::parse("VARIED"), Some(WeatherMode::Varied));
        assert_eq!(WeatherMode::parse("classic"), Some(WeatherMode::Varied));
        assert_eq!(WeatherMode::parse("1"), None);
        assert_eq!(WeatherMode::parse("on"), None);
        assert_eq!(WeatherMode::parse("storm"), None);
        assert_eq!(WeatherMode::Game.as_str(), "game");
        assert_eq!(WeatherMode::Story.as_str(), "story");
        assert_eq!(WeatherMode::Varied.as_str(), "varied");
    }

    #[test]
    fn all_match_rejects_any_mismatched_byte_or_short_image() {
        let end = SITES.iter().map(|s| s.rva + s.len()).max().unwrap();
        let mut image = vec![0xCCu8; end];
        for s in &SITES {
            image[s.rva..s.rva + s.len()].copy_from_slice(s.old);
        }
        assert!(all_match(&image, &SITES));
        for s in &SITES {
            let mut mutated = image.clone();
            mutated[s.rva] ^= 1;
            assert!(!all_match(&mutated, &SITES), "title+{:#x}", s.rva);
        }
        assert!(!all_match(&image[..end - 1], &SITES));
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

    /// Verifies that the six `varied` weather sites and the `story` entry hook
    /// do not overlap each other, any build hook in `crate::hooks` (including
    /// subrender, range allocator, audio lock fix, spatial audio, constant
    /// alignments), `crate::mips`, `crate::KNOWN_BUILDS`'s key prompts hook, or
    /// any console instruction patched by `xiaohu_loader::contains_console_insn`.
    #[test]
    fn weather_sites_overlap_no_other_title_code_patch() {
        let mut ours: Vec<(String, usize, usize)> = SITES
            .iter()
            .map(|s| (format!("weather site {:#x}", s.rva), s.rva, s.len()))
            .collect();
        ours.push((
            format!("weather story hook {STORY_HOOK_RVA:#x}"),
            STORY_HOOK_RVA,
            STORY_HOOK_PROLOGUE.len(),
        ));

        // 1. Disjoint from one another.
        for (i, (name, rva, len)) in ours.iter().enumerate() {
            for (other, o_rva, o_len) in &ours[i + 1..] {
                let apart = rva + len <= *o_rva || o_rva + o_len <= *rva;
                assert!(apart, "{name} overlaps {other}");
            }
        }

        // 2. Collect every other title-code patch range across all known builds.
        let mut checked_builds = 0usize;
        for build in crate::KNOWN_BUILDS {
            let mut other_patches: Vec<(String, usize, usize)> = Vec::new();
            // Prompts hook (detour entry + pointer slot).
            other_patches.push((
                "prompts string_assign".to_owned(),
                build.key_prompts.string_assign.0 as usize,
                19,
            ));
            other_patches.push((
                "prompts movie_address_builder".to_owned(),
                build.key_prompts.movie_address_builder.0 as usize,
                8,
            ));

            if let Some(h) = crate::hooks::hooks(build.blake3) {
                fn push_fn(
                    dst: &mut Vec<(String, usize, usize)>,
                    name: &str,
                    f: crate::hooks::Function,
                ) {
                    dst.push((name.to_owned(), f.rva, f.entry.len()));
                }
                if let Some(p) = h.pieces {
                    push_fn(&mut other_patches, "pieces.create", p.create);
                    push_fn(&mut other_patches, "pieces.lock", p.lock);
                    push_fn(&mut other_patches, "pieces.graphics_root_view", p.graphics_root_view);
                    push_fn(&mut other_patches, "pieces.compute_root_view", p.compute_root_view);
                    push_fn(&mut other_patches, "pieces.bvh_geometry", p.bvh_geometry);
                    push_fn(&mut other_patches, "pieces.uav_alias", p.uav_alias);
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
                    other_patches.push(("subrender.async_compute".to_owned(), sr.async_compute.rva, sr.async_compute.old.len()));
                    other_patches.push(("subrender.async_queue.alloc".to_owned(), sr.async_queue.alloc.rva, sr.async_queue.alloc.old.len()));
                    other_patches.push(("subrender.async_queue.free".to_owned(), sr.async_queue.free.rva, sr.async_queue.free.old.len()));
                    other_patches.push(("subrender.async_queue.construct".to_owned(), sr.async_queue.construct.rva, sr.async_queue.construct.bytes.len()));
                    other_patches.push(("subrender.context_slots".to_owned(), sr.context_slots.rva, sr.context_slots.old.len()));
                    for ts in sr.track_slots {
                        other_patches.push(("subrender.track_slot".to_owned(), ts.rva, ts.old.len()));
                    }
                    for sv in sr.shadow_views {
                        other_patches.push(("subrender.shadow_view".to_owned(), sv.rva, sv.old.len()));
                    }
                    other_patches.push(("subrender.track_made".to_owned(), sr.track_made.rva, sr.track_made.bytes.len()));
                    for b in sr.built {
                        other_patches.push(("subrender.built".to_owned(), b.call.rva, b.call.bytes.len()));
                    }
                    other_patches.push(("subrender.slot_viewports.create".to_owned(), sr.slot_viewports.create, 19));
                    other_patches.push(("subrender.slot_viewports.refresh".to_owned(), sr.slot_viewports.refresh, 19));
                    for &(g, _) in sr.grown {
                        other_patches.push(("subrender.grown".to_owned(), g.rva, g.old.len()));
                    }
                    other_patches.push(("subrender.reset".to_owned(), sr.reset.0, 19));
                    other_patches.push(("subrender.particles.alloc".to_owned(), sr.particles.alloc.rva, sr.particles.alloc.old.len()));
                    other_patches.push(("subrender.particles.free".to_owned(), sr.particles.free.rva, sr.particles.free.old.len()));
                    other_patches.push(("subrender.particles.constructor".to_owned(), sr.particles.constructor, 19));
                    for &(rva, _) in sr.particles.uses {
                        other_patches.push(("subrender.particles.use".to_owned(), rva, 4));
                    }
                    for &(rva, _) in sr.replay {
                        other_patches.push(("subrender.replay".to_owned(), rva, 19));
                    }
                    for t in sr.tables {
                        for &rva in t.extra {
                            other_patches.push(("subrender.table.extra".to_owned(), rva as usize, 7));
                        }
                        for &(rva, _) in t.fields {
                            other_patches.push(("subrender.table.field".to_owned(), rva as usize, 4));
                        }
                    }
                }
                if let Some(f) = h.bvh_alloc {
                    push_fn(&mut other_patches, "bvh_alloc", f);
                }
                if let Some(f) = h.bvh_free {
                    push_fn(&mut other_patches, "bvh_free", f);
                }
                if let Some(f) = h.view_pool_free {
                    push_fn(&mut other_patches, "view_pool_free", f);
                }
                if let Some(f) = h.stream_band {
                    push_fn(&mut other_patches, "stream_band", f);
                }
                if let Some(sm) = h.settings {
                    push_fn(&mut other_patches, "settings.apply", sm.apply);
                    push_fn(&mut other_patches, "settings.update", sm.update);
                    push_fn(&mut other_patches, "settings.needs_update", sm.needs_update);
                }
                if let Some(p) = h.title_presets {
                    push_fn(&mut other_patches, "title_presets.boot", p.boot);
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
                checked_builds += 1;
            }

            if let Some(m) = crate::mips::mips(build.blake3) {
                fn push_fn(
                    dst: &mut Vec<(String, usize, usize)>,
                    name: &str,
                    f: crate::hooks::Function,
                ) {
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

            for (name, rva, len) in &ours {
                for (other, o_rva, o_len) in &other_patches {
                    let apart = rva + len <= *o_rva || o_rva + o_len <= *rva;
                    assert!(
                        apart,
                        "{}: {name} overlaps {other} at {o_rva:#x}..{:#x}",
                        build.label,
                        o_rva + o_len
                    );
                }
            }
        }
        assert!(checked_builds > 0, "no known build had hooks to check");

        // 3. No weather site (old or new bytes) or story hook prologue contains
        // any console-only instruction rewritten by `xiaohu_loader`'s patcher.
        #[cfg(windows)]
        {
            for s in &SITES {
                assert!(
                    !xiaohu_loader::contains_console_insn(s.old, s.rva as u32),
                    "weather site title+{:#x} old bytes contain a console instruction",
                    s.rva
                );
                assert!(
                    !xiaohu_loader::contains_console_insn(s.new, s.rva as u32),
                    "weather site title+{:#x} new bytes contain a console instruction",
                    s.rva
                );
            }
            assert!(
                !xiaohu_loader::contains_console_insn(&STORY_HOOK_PROLOGUE, STORY_HOOK_RVA as u32),
                "weather story hook title+{STORY_HOOK_RVA:#x} prologue contains a console instruction"
            );
        }
    }
}
