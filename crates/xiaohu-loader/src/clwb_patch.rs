//! Ahead-of-time in-memory patching and detouring of AMD/console-only
//! instructions (`clwb`, `clzero`, `monitorx`, `mwaitx`, SSE4a `insertq`) on
//! mapped title images before any title thread runs.
//!
//! Decided by the host processor's CPUID (zero work and zero pages touched on
//! AMD Zen 2+ CPUs where all features are present; overridable for testing via
//! `XIAOHU_TEST_INTEL=1|old` and `XIAOHU_TEST_NO_CLWB`).
//!
//! - `clwb`: cache-writeback hint; replaced in-place with canonical multi-byte NOPs.
//! - `monitorx` / `mwaitx`: spin-wait hints inside loops that re-check and call
//!   `Sleep(0)` / `Sleep(1)`; replaced in-place with canonical NOP (`0F 1F 00`)
//!   and `pause; nop` (`F3 90 90`), preserving all registers and flags.
//! - `clzero`: 3-byte cache-line zeroing inside tight head- and tail-form loops;
//!   each verified loop (with no interior branch targets) is detoured via
//!   `call rel32` + NOPs to a GPR-only zeroing stub in a near executable page
//!   that preserves all non-loop GPRs, all XMM/YMM/ZMM registers, exact final
//!   loop registers, exact `EFLAGS`, and page-fault semantics.
//! - SSE4a `insertq` (immediate form, 6-7 bytes): detoured per-site via
//!   `call rel32` + NOPs to a `movq`+`pinsrq` stub that preserves all GPRs,
//!   all `EFLAGS`, `xmm_dst[127:64]`, and all other XMM/YMM/ZMM registers.
//! - `console_insn::emulate()` and `crash::sse4a_with_standin()` retain full
//!   batched VEH emulation underneath as a fallback (`XIAOHU_INSN_PATCH=0`
//!   disables ahead-of-time patching).

#![cfg(windows)]

use std::collections::BTreeMap;
use std::ffi::c_void;

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic};
use windows_sys::Win32::System::Diagnostics::Debug::{
    FlushInstructionCache, IMAGE_RUNTIME_FUNCTION_ENTRY, RtlAddFunctionTable,
};
use windows_sys::Win32::System::Memory::{
    PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use xiaohu_pe::ImageInfo;

use crate::console_insn;

const PAGE_SIZE: usize = 0x1000;
const SCN_MEM_EXECUTE: u32 = 0x2000_0000;

/// A verified `clwb` instruction inside a mapped image.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClwbSite {
    pub rva: u32,
    pub len: usize,
    pub opcode_offset: usize,
}

/// Kind of AMD/console-only instruction discovered in a mapped image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InsnSiteKind {
    Clwb,
    Clzero,
    Monitorx,
    Mwaitx,
    Insertq { immediate: bool },
    Extrq { immediate: bool },
}

/// Verified ahead-of-time detour metadata attached to a scanned site when the
/// enclosing span (`>= 5` bytes) has no interior branch targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SiteDetour {
    /// Head-form `clzero` loop starting at `loop_rva` of length `loop_len`.
    ClzeroHeadLoop {
        loop_rva: u32,
        loop_len: usize,
        clzero_len: usize,
        kind: console_insn::ClzeroLoopKind,
    },
    /// Tail-form `clzero` loop starting at `loop_rva = site.rva - 7`.
    ClzeroTailLoop {
        loop_rva: u32,
        loop_len: usize,
        clzero_len: usize,
        ptr_reg: u8,
        end_reg: u8,
    },
    /// Immediate-form SSE4a `insertq xmm_dst, xmm_src, imm_len, imm_idx`.
    InsertqImm {
        dst: usize,
        src: usize,
        imm_len: u8,
        imm_idx: u8,
    },
}

/// A verified console-only instruction inside a mapped image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InsnSite {
    pub kind: InsnSiteKind,
    pub rva: u32,
    pub len: usize,
    pub opcode_offset: usize,
    pub detour: Option<SiteDetour>,
}

/// Which instruction families to scan for in a single pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScanFilter {
    pub clwb: bool,
    pub clzero: bool,
    pub monitorx: bool,
    pub sse4a: bool,
}

impl ScanFilter {
    pub(crate) fn any(self) -> bool {
        self.clwb || self.clzero || self.monitorx || self.sse4a
    }
}

/// Fills `dst` with Intel/AMD recommended canonical multi-byte NOPs (`0F 1F`
/// family, supported on every x86-64 processor). Never emits `clflushopt`,
/// which would evict cache lines and stall loops on memory traffic.
pub(crate) fn write_nops(mut dst: &mut [u8]) {
    while !dst.is_empty() {
        let pat: &[u8] = match dst.len() {
            1 => &[0x90],
            2 => &[0x66, 0x90],
            3 => &[0x0F, 0x1F, 0x00],
            4 => &[0x0F, 0x1F, 0x40, 0x00],
            5 => &[0x0F, 0x1F, 0x44, 0x00, 0x00],
            6 => &[0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00],
            7 => &[0x0F, 0x1F, 0x80, 0x00, 0x00, 0x00, 0x00],
            8 => &[0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
            _ => &[0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
        };
        dst[..pat.len()].copy_from_slice(pat);
        dst = &mut dst[pat.len()..];
    }
}

/// Fills `dst` with `pause` (`F3 90`, 2 bytes) followed by canonical NOPs for
/// any remaining bytes (e.g. `F3 90 90` for 3-byte `mwaitx`). Preserves every
/// register and flag.
pub(crate) fn write_mwaitx_pause(dst: &mut [u8]) {
    debug_assert!(dst.len() >= 2);
    dst[0] = 0xF3;
    dst[1] = 0x90;
    write_nops(&mut dst[2..]);
}

/// Opt-out switch (`XIAOHU_CLWB_PATCH=0` / `VICTORY_CLWB_PATCH=0`) to keep
/// `clwb` instructions unpatched so the VEH fallback path runs instead.
fn patch_disabled_by_env() -> bool {
    ["XIAOHU_CLWB_PATCH", "VICTORY_CLWB_PATCH"]
        .into_iter()
        .any(|k| std::env::var(k).is_ok_and(|v| v.trim() == "0"))
}

/// Scans an executable section slice for genuine `clwb` instructions.
#[cfg(test)]
pub(crate) fn find_clwb_sites_in_slice(
    code: &[u8],
    section_rva: u32,
    functions: &[(u32, u32)],
) -> Vec<ClwbSite> {
    let filter = ScanFilter {
        clwb: true,
        ..ScanFilter::default()
    };
    find_insn_sites_in_slice(code, section_rva, functions, filter)
        .into_iter()
        .map(|s| ClwbSite {
            rva: s.rva,
            len: s.len,
            opcode_offset: s.opcode_offset,
        })
        .collect()
}

/// Scans an executable section slice in one pass for all enabled instruction
/// families (`clwb`, `clzero`, `monitorx`/`mwaitx`, SSE4a `insertq`/`extrq`),
/// decoding each enclosing `.pdata` function (or gap) with `iced-x86` and
/// cross-checking every match against `console_insn`'s decoders.
pub(crate) fn find_insn_sites_in_slice(
    code: &[u8],
    section_rva: u32,
    functions: &[(u32, u32)],
    filter: ScanFilter,
) -> Vec<InsnSite> {
    if !filter.any() {
        return Vec::new();
    }
    let section_end = section_rva.saturating_add(code.len() as u32);
    // 1. Single fast byte pre-scan for `0F <op2> <op3>` candidates.
    let mut candidates: Vec<u32> = Vec::new();
    let mut i = 0usize;
    while i + 2 < code.len() {
        if code[i] == 0x0F {
            let op2 = code[i + 1];
            let op3 = code[i + 2];
            let hit = (filter.clwb
                && i >= 1
                && op2 == 0xAE
                && (op3 >> 6) != 3
                && ((op3 >> 3) & 7) == 6
                && code[i.saturating_sub(4)..i].contains(&0x66))
                || (op2 == 0x01
                    && ((filter.clzero && op3 == 0xFC)
                        || (filter.monitorx && matches!(op3, 0xFA | 0xFB))))
                || (filter.sse4a
                    && i >= 1
                    && matches!(op2, 0x78 | 0x79)
                    && (op3 >> 6) == 3
                    && (matches!(code[i - 1], 0x66 | 0xF2)
                        || (i >= 2
                            && (code[i - 1] & 0xF0) == 0x40
                            && matches!(code[i - 2], 0x66 | 0xF2))));
            if hit {
                candidates.push(section_rva + i as u32);
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    if candidates.is_empty() {
        return Vec::new();
    }

    // 2. Decode each candidate's enclosing `.pdata` function (or gap) once with
    //    `iced-x86` and cross-check every match with `console_insn`.
    let mut sites: Vec<InsnSite> = Vec::new();
    let mut done_until = section_rva;
    let mut ins = Instruction::default();
    for at in candidates {
        if at < done_until {
            continue;
        }
        let idx = functions.partition_point(|&(begin, _)| begin <= at);
        let (begin, end) = match idx.checked_sub(1).map(|k| functions[k]) {
            Some((b, e)) if at < e => (b.max(section_rva), e.min(section_end)),
            before => (
                before.map_or(section_rva, |(_, e)| e.max(section_rva)),
                functions
                    .get(idx)
                    .map_or(section_end, |&(b, _)| b.min(section_end)),
            ),
        };
        if begin >= end {
            continue;
        }
        let slice_start = (begin - section_rva) as usize;
        let slice_end = (end - section_rva) as usize;
        let fn_bytes = &code[slice_start..slice_end];
        let mut fn_sites: Vec<InsnSite> = Vec::new();
        let mut fn_branch_targets: Vec<u32> = Vec::new();
        let mut pos = 0usize;
        while pos < fn_bytes.len() {
            if fn_bytes[pos] == 0xCC {
                pos += 1;
                continue;
            }
            let mut decoder = Decoder::with_ip(
                64,
                &fn_bytes[pos..],
                u64::from(begin) + pos as u64,
                DecoderOptions::NONE,
            );
            let mut good = 0usize;
            while decoder.can_decode() {
                decoder.decode_out(&mut ins);
                if ins.is_invalid() {
                    break;
                }
                let tgt = ins.near_branch_target();
                if tgt != 0 {
                    fn_branch_targets.push(tgt as u32);
                }
                let ins_rva = ins.ip() as u32;
                let ins_len = ins.len();
                let rel = (ins_rva - section_rva) as usize;
                match ins.mnemonic() {
                    Mnemonic::Clwb if filter.clwb => {
                        if let Some(ins_slice) = code.get(rel..rel + ins_len)
                            && let Some(decoded) = console_insn::decode_clwb(ins_slice)
                            && decoded.len == ins_len
                        {
                            fn_sites.push(InsnSite {
                                kind: InsnSiteKind::Clwb,
                                rva: ins_rva,
                                len: ins_len,
                                opcode_offset: decoded.opcode_offset,
                                detour: None,
                            });
                        }
                    }
                    Mnemonic::Clzero if filter.clzero => {
                        if let Some(ins_slice) = code.get(rel..rel + ins_len)
                            && let Some(decoded) = console_insn::decode_0f01_amd(ins_slice, false)
                            && decoded.len == ins_len
                            && decoded.sub_op == 0xFC
                        {
                            fn_sites.push(InsnSite {
                                kind: InsnSiteKind::Clzero,
                                rva: ins_rva,
                                len: ins_len,
                                opcode_offset: decoded.opcode_offset,
                                detour: None,
                            });
                        }
                    }
                    Mnemonic::Monitorx if filter.monitorx => {
                        if let Some(ins_slice) = code.get(rel..rel + ins_len)
                            && let Some(decoded) = console_insn::decode_0f01_amd(ins_slice, false)
                            && decoded.len == ins_len
                            && decoded.sub_op == 0xFA
                        {
                            fn_sites.push(InsnSite {
                                kind: InsnSiteKind::Monitorx,
                                rva: ins_rva,
                                len: ins_len,
                                opcode_offset: decoded.opcode_offset,
                                detour: None,
                            });
                        }
                    }
                    Mnemonic::Mwaitx if filter.monitorx => {
                        if let Some(ins_slice) = code.get(rel..rel + ins_len)
                            && let Some(decoded) = console_insn::decode_0f01_amd(ins_slice, false)
                            && decoded.len == ins_len
                            && decoded.sub_op == 0xFB
                        {
                            fn_sites.push(InsnSite {
                                kind: InsnSiteKind::Mwaitx,
                                rva: ins_rva,
                                len: ins_len,
                                opcode_offset: decoded.opcode_offset,
                                detour: None,
                            });
                        }
                    }
                    Mnemonic::Insertq | Mnemonic::Extrq if filter.sse4a => {
                        if let Some(ins_slice) = code.get(rel..rel + ins_len)
                            && let Some(decoded) = console_insn::decode_sse4a(ins_slice, false)
                            && decoded.len == ins_len
                        {
                            let kind = if decoded.is_insertq {
                                InsnSiteKind::Insertq {
                                    immediate: decoded.immediate,
                                }
                            } else {
                                InsnSiteKind::Extrq {
                                    immediate: decoded.immediate,
                                }
                            };
                            let detour = if decoded.is_insertq && decoded.immediate && ins_len >= 5
                            {
                                Some(SiteDetour::InsertqImm {
                                    dst: decoded.dst,
                                    src: decoded.src,
                                    imm_len: decoded.imm.0,
                                    imm_idx: decoded.imm.1,
                                })
                            } else {
                                None
                            };
                            fn_sites.push(InsnSite {
                                kind,
                                rva: ins_rva,
                                len: ins_len,
                                opcode_offset: decoded.opcode_offset,
                                detour,
                            });
                        }
                    }
                    _ => {}
                }
                good = decoder.position();
            }
            pos += good.max(1);
        }

        // Attach verified loop detours for `clzero` sites and reject any detour
        // whose replaced span has an interior branch target inside the function.
        let has_interior_target = |span_start: u32, span_len: usize| -> bool {
            let span_end = span_start.saturating_add(span_len as u32);
            fn_branch_targets
                .iter()
                .any(|&t| t > span_start && t < span_end)
        };
        for site in &mut fn_sites {
            match site.kind {
                InsnSiteKind::Clzero if site.opcode_offset == 0 => {
                    let rel = (site.rva - section_rva) as usize;
                    let fn_rel_end = (end - section_rva) as usize;
                    let post = &code[rel..fn_rel_end];
                    if let Some(lp) = console_insn::match_clzero_loop(post, site.len)
                        && lp.len >= 5
                        && !has_interior_target(site.rva, lp.len)
                    {
                        site.detour = Some(SiteDetour::ClzeroHeadLoop {
                            loop_rva: site.rva,
                            loop_len: lp.len,
                            clzero_len: lp.clzero_len,
                            kind: lp.kind,
                        });
                    } else if site.rva >= begin + 7
                        && let Some(pre) = code
                            .get(rel - 7..rel)
                            .and_then(|s| <[u8; 7]>::try_from(s).ok())
                        && let Some(lp) =
                            console_insn::match_clzero_tail_loop(&pre, post, site.len)
                        && lp.total_len >= 5
                        && !has_interior_target(site.rva - 7, lp.total_len)
                    {
                        site.detour = Some(SiteDetour::ClzeroTailLoop {
                            loop_rva: site.rva - 7,
                            loop_len: lp.total_len,
                            clzero_len: site.len,
                            ptr_reg: lp.ptr_reg,
                            end_reg: lp.end_reg,
                        });
                    }
                }
                InsnSiteKind::Insertq { immediate: true } => {
                    if has_interior_target(site.rva, site.len) {
                        site.detour = None;
                    }
                }
                _ => {}
            }
        }
        sites.extend(fn_sites);
        done_until = end;
    }
    sites
}

/// Returns `true` if `code` (positioned at `rva`) contains any AMD/console-only
/// instruction (`clwb`, `clzero`, `monitorx`, `mwaitx`, `insertq`, `extrq`)
/// that ahead-of-time instruction patching would rewrite.
pub fn contains_console_insn(code: &[u8], rva: u32) -> bool {
    let filter = ScanFilter {
        clwb: true,
        clzero: true,
        monitorx: true,
        sse4a: true,
    };
    let end = rva.saturating_add(code.len() as u32);
    !find_insn_sites_in_slice(code, rva, &[(rva, end)], filter).is_empty()
}

/// Reads the sorted `(begin_rva, end_rva)` `.pdata` function table of a mapped
/// PE32+ image at `base`. Returns an empty vector if unavailable.
///
/// # Safety
/// `base` is a mapped PE32+ image of at least `size_of_image` bytes.
unsafe fn read_pdata_functions(base: usize, size_of_image: u32) -> Vec<(u32, u32)> {
    // SAFETY: reading mapped PE headers within `size_of_image`.
    unsafe {
        let img_len = size_of_image as usize;
        if img_len < 0x100 {
            return Vec::new();
        }
        let u16_at = |at: usize| -> Option<u16> {
            (at.checked_add(2)? <= img_len)
                .then(|| ((base + at) as *const u16).read_unaligned())
        };
        let u32_at = |at: usize| -> Option<u32> {
            (at.checked_add(4)? <= img_len)
                .then(|| ((base + at) as *const u32).read_unaligned())
        };
        if u16_at(0) != Some(0x5A4D) {
            return Vec::new();
        }
        let Some(pe) = u32_at(0x3C).map(|v| v as usize) else {
            return Vec::new();
        };
        if u32_at(pe) != Some(0x4550) || u16_at(pe + 24) != Some(0x20B) {
            return Vec::new();
        }
        let optional = pe + 24;
        // Data directory 3 = IMAGE_DIRECTORY_ENTRY_EXCEPTION (.pdata).
        let (Some(table), Some(size)) = (u32_at(optional + 112 + 24), u32_at(optional + 112 + 28))
        else {
            return Vec::new();
        };
        if table == 0 || size < 12 {
            return Vec::new();
        }
        let table = table as usize;
        let Some(table_end) = table.checked_add(size as usize) else {
            return Vec::new();
        };
        if table_end > img_len {
            return Vec::new();
        }
        let count = (size as usize) / 12;
        let mut functions = Vec::with_capacity(count);
        for i in 0..count {
            let entry = table + 12 * i;
            let b = ((base + entry) as *const u32).read_unaligned();
            let e = ((base + entry + 4) as *const u32).read_unaligned();
            if b < e && e <= size_of_image {
                functions.push((b, e));
            }
        }
        functions.sort_unstable();
        functions
    }
}

/// Finds every verified instruction matching `filter` across all executable
/// sections of the mapped image at `base`.
///
/// # Safety
/// `base` is a mapped PE32+ image matching `info`, with no title thread writing
/// to its code sections.
pub(crate) unsafe fn find_insn_sites_in_image(
    base: usize,
    info: &ImageInfo,
    filter: ScanFilter,
) -> Vec<InsnSite> {
    if !filter.any() {
        return Vec::new();
    }
    // SAFETY: mapped image headers within `info.size_of_image`.
    let functions = unsafe { read_pdata_functions(base, info.size_of_image) };
    let mut sites = Vec::new();
    for section in &info.sections {
        if (section.characteristics & SCN_MEM_EXECUTE) == 0 {
            continue;
        }
        let avail = info.size_of_image.saturating_sub(section.rva);
        let len = section.virtual_size.min(avail) as usize;
        if len < 3 {
            continue;
        }
        // SAFETY: executable section lies inside the mapped image.
        let bytes = unsafe { std::slice::from_raw_parts((base + section.rva as usize) as *const u8, len) };
        sites.extend(find_insn_sites_in_slice(bytes, section.rva, &functions, filter));
    }
    sites
}

/// Applies `patch_one` to every site in `sites`, batching `VirtualProtect` and
/// `FlushInstructionCache` by 4 KiB page (falling back to per-site protection
/// if a site straddles a page boundary). Returns `(patched_sites, pages)`.
///
/// # Safety
/// Every site in `sites` lies in mapped code of `base`, and no thread is
/// executing those bytes.
#[cfg(test)]
pub(crate) unsafe fn apply_sites(
    base: usize,
    sites: &[ClwbSite],
    mut patch_one: impl FnMut(&mut [u8], ClwbSite),
) -> (usize, usize) {
    let insn_sites: Vec<InsnSite> = sites
        .iter()
        .map(|s| InsnSite {
            kind: InsnSiteKind::Clwb,
            rva: s.rva,
            len: s.len,
            opcode_offset: s.opcode_offset,
            detour: None,
        })
        .collect();
    // SAFETY: forwarded from caller.
    unsafe {
        apply_insn_sites(base, &insn_sites, |slice, s| {
            patch_one(
                slice,
                ClwbSite {
                    rva: s.rva,
                    len: s.len,
                    opcode_offset: s.opcode_offset,
                },
            );
        })
    }
}

/// Applies `patch_one` to every instruction site in `sites`, batching
/// `VirtualProtect` and `FlushInstructionCache` by 4 KiB page.
///
/// # Safety
/// Every site in `sites` lies in mapped code of `base`, and no thread is
/// executing those bytes.
pub(crate) unsafe fn apply_insn_sites(
    base: usize,
    sites: &[InsnSite],
    mut patch_one: impl FnMut(&mut [u8], InsnSite),
) -> (usize, usize) {
    let mut by_page: BTreeMap<usize, Vec<InsnSite>> = BTreeMap::new();
    let mut straddling: Vec<InsnSite> = Vec::new();
    for &site in sites {
        let addr = base + site.rva as usize;
        let page = addr & !(PAGE_SIZE - 1);
        let end_page = (addr + site.len - 1) & !(PAGE_SIZE - 1);
        if end_page == page {
            by_page.entry(page).or_default().push(site);
        } else {
            straddling.push(site);
        }
    }

    let mut patched = 0usize;
    let mut pages = 0usize;
    for (page, page_sites) in by_page {
        let mut old = 0u32;
        // SAFETY: `page` lies in mapped image code.
        if unsafe { VirtualProtect(page as *const c_void, PAGE_SIZE, PAGE_EXECUTE_READWRITE, &mut old) }
            == 0
        {
            tracing::warn!(
                target: "xiaohu_loader::console_insn",
                page = format_args!("{page:#x}"),
                error = %std::io::Error::last_os_error(),
                "insn_patch: VirtualProtect failed for page; falling back to exception handler"
            );
            continue;
        }
        for site in page_sites {
            let ptr = (base + site.rva as usize) as *mut u8;
            // SAFETY: inside `page`, now writable, no thread executing it.
            let slice = unsafe { std::slice::from_raw_parts_mut(ptr, site.len) };
            patch_one(slice, site);
            patched += 1;
        }
        let mut ignored = 0u32;
        // SAFETY: restoring original page protection and flushing icache.
        unsafe {
            VirtualProtect(page as *const c_void, PAGE_SIZE, old, &mut ignored);
            FlushInstructionCache(GetCurrentProcess(), page as *const c_void, PAGE_SIZE);
        }
        pages += 1;
    }

    for site in straddling {
        let addr = base + site.rva as usize;
        let mut old = 0u32;
        // SAFETY: straddling site lies in mapped image code.
        if unsafe { VirtualProtect(addr as *const c_void, site.len, PAGE_EXECUTE_READWRITE, &mut old) }
            == 0
        {
            tracing::warn!(
                target: "xiaohu_loader::console_insn",
                rva = format_args!("{:#x}", site.rva),
                error = %std::io::Error::last_os_error(),
                "insn_patch: VirtualProtect failed for straddling site; falling back to exception handler"
            );
            continue;
        }
        // SAFETY: writable span of length `site.len`.
        let slice = unsafe { std::slice::from_raw_parts_mut(addr as *mut u8, site.len) };
        patch_one(slice, site);
        patched += 1;
        let mut ignored = 0u32;
        // SAFETY: restoring original protection and flushing icache.
        unsafe {
            VirtualProtect(addr as *const c_void, site.len, old, &mut ignored);
            FlushInstructionCache(GetCurrentProcess(), addr as *const c_void, site.len);
        }
        pages += 2;
    }
    (patched, pages)
}

/// Installs a same-length `#UD` stand-in byte in place of an AMD/console-only
/// instruction so that on an AMD Zen host it raises `EXCEPTION_ILLEGAL_INSTRUCTION`
/// (`0xC000001D`) and is decoded faithfully by the VEH handler:
/// - `clwb` (`66 [REX] 0F AE /6 ...`) -> `66 [REX] 0F 0B /6 ...` (`UD2`)
/// - `clzero`/`monitorx`/`mwaitx` (`0F 01 FC/FA/FB`) -> `0F B9 FC/FA/FB` (`UD1`)
/// - `insertq`/`extrq` imm (`F2/66 [REX] 0F 78 /r ib ib`) -> `... 0F 0B /r ib ib` (`UD2`)
/// - `insertq`/`extrq` reg (`F2/66 [REX] 0F 79 /r`) -> `... 0F B9 /r` (`UD1`)
pub(crate) fn write_standin(slice: &mut [u8], site: InsnSite) {
    let op2 = match site.kind {
        InsnSiteKind::Clwb => 0x0B,
        InsnSiteKind::Clzero | InsnSiteKind::Monitorx | InsnSiteKind::Mwaitx => 0xB9,
        InsnSiteKind::Insertq { immediate: true } | InsnSiteKind::Extrq { immediate: true } => 0x0B,
        InsnSiteKind::Insertq { immediate: false } | InsnSiteKind::Extrq { immediate: false } => {
            0xB9
        }
    };
    slice[site.opcode_offset + 1] = op2;
}

/// Picks two scratch registers from `[rcx, rdx, r8, r9, r10, r11]` disjoint
/// from `avoid`. None has low 3 bits == 4 (rsp/r12) or 5 (rbp/r13), so
/// `[rBase + disp8]` never needs a SIB byte or special displacement.
fn pick_two_scratch(avoid: &[u8]) -> (u8, u8) {
    const POOL: [u8; 6] = [1, 2, 8, 9, 10, 11];
    let mut out = [0u8; 2];
    let mut n = 0usize;
    for &r in &POOL {
        if !avoid.contains(&r) {
            out[n] = r;
            n += 1;
            if n == 2 {
                return (out[0], out[1]);
            }
        }
    }
    unreachable!("6-register scratch pool always yields 2 registers disjoint from <= 3 avoided regs")
}

fn emit_push(buf: &mut Vec<u8>, reg: u8) {
    if reg >= 8 {
        buf.push(0x41);
    }
    buf.push(0x50 | (reg & 7));
}

fn emit_pop(buf: &mut Vec<u8>, reg: u8) {
    if reg >= 8 {
        buf.push(0x41);
    }
    buf.push(0x58 | (reg & 7));
}

fn emit_zero_cache_line_from_rax(buf: &mut Vec<u8>, r_base: u8, r_zero: u8) {
    // mov rBase, rax
    buf.extend_from_slice(&[0x48 | (r_base >> 3), 0x89, 0xC0 | (r_base & 7)]);
    // and rBase, -64
    buf.extend_from_slice(&[0x48 | (r_base >> 3), 0x83, 0xE0 | (r_base & 7), 0xC0]);
    // 8 x mov qword ptr [rBase + 8*k], rZero (GPR-only: preserves XMM/YMM/ZMM).
    let rex = 0x48 | ((r_zero >> 3) << 2) | (r_base >> 3);
    let modrm_base = ((r_zero & 7) << 3) | (r_base & 7);
    buf.extend_from_slice(&[rex, 0x89, modrm_base]);
    for disp in (8u8..=56).step_by(8) {
        buf.extend_from_slice(&[rex, 0x89, 0x40 | modrm_base, disp]);
    }
}

/// Emits a position-independent GPR-only stub replacing a head-form `clzero`
/// loop (`clzero; add rax, 0x40; cmp/sub/dec; jcc -loop_len`).
/// Preserves every non-loop GPR, all XMM/YMM/ZMM registers, exact final `rax`
/// and `EFLAGS`, and page-fault semantics.
pub(crate) fn emit_clzero_head_loop_stub(
    orig_loop: &[u8],
    clzero_len: usize,
    kind: console_insn::ClzeroLoopKind,
) -> Option<Vec<u8>> {
    if orig_loop.len() < clzero_len + 6 {
        return None;
    }
    let live_reg = match kind {
        console_insn::ClzeroLoopKind::PointerCmp { end_reg, .. } => end_reg,
        console_insn::ClzeroLoopKind::Counted { count_reg, .. } => count_reg,
    };
    let (r_base, r_zero) = pick_two_scratch(&[0, live_reg]);
    let mut code = Vec::with_capacity(72);
    emit_push(&mut code, r_base);
    emit_push(&mut code, r_zero);
    // xor rZero32, rZero32
    if r_zero >= 8 {
        code.push(0x45);
    }
    code.extend_from_slice(&[0x31, 0xC0 | ((r_zero & 7) << 3) | (r_zero & 7)]);

    let loop_top = code.len();
    emit_zero_cache_line_from_rax(&mut code, r_base, r_zero);
    // add rax, 0x40
    code.extend_from_slice(&[0x48, 0x83, 0xC0, 0x40]);
    // Exact original compare/decrement bytes (`cmp ...` / `sub rCnt, 1` / `dec rCnt`).
    code.extend_from_slice(&orig_loop[clzero_len + 4..orig_loop.len() - 2]);
    let jcc_op = orig_loop[orig_loop.len() - 2];
    let back = -i32::try_from(code.len() + 2 - loop_top).ok()?;
    let rel8 = i8::try_from(back).ok()?;
    code.extend_from_slice(&[jcc_op, rel8 as u8]);

    // `pop` and `ret` do not modify `EFLAGS`.
    emit_pop(&mut code, r_zero);
    emit_pop(&mut code, r_base);
    code.push(0xC3);
    Some(code)
}

/// Emits a position-independent GPR-only stub replacing a tail-form `clzero`
/// loop (`mov rax, rPtr; add rPtr, 0x40; clzero; cmp rPtr, rEnd; jcc -15`).
pub(crate) fn emit_clzero_tail_loop_stub(
    orig_loop: &[u8],
    clzero_len: usize,
    ptr_reg: u8,
    end_reg: u8,
) -> Option<Vec<u8>> {
    if orig_loop.len() < 7 + clzero_len + 5 {
        return None;
    }
    let (r_base, r_zero) = pick_two_scratch(&[0, ptr_reg, end_reg]);
    let mut code = Vec::with_capacity(80);
    emit_push(&mut code, r_base);
    emit_push(&mut code, r_zero);
    if r_zero >= 8 {
        code.push(0x45);
    }
    code.extend_from_slice(&[0x31, 0xC0 | ((r_zero & 7) << 3) | (r_zero & 7)]);

    let loop_top = code.len();
    // Exact original `mov rax, rPtr; add rPtr, 0x40` (7 bytes).
    code.extend_from_slice(&orig_loop[..7]);
    emit_zero_cache_line_from_rax(&mut code, r_base, r_zero);
    // Exact original `cmp` bytes (3 bytes).
    code.extend_from_slice(&orig_loop[7 + clzero_len..orig_loop.len() - 2]);
    let jcc_op = orig_loop[orig_loop.len() - 2];
    let back = -i32::try_from(code.len() + 2 - loop_top).ok()?;
    let rel8 = i8::try_from(back).ok()?;
    code.extend_from_slice(&[jcc_op, rel8 as u8]);

    emit_pop(&mut code, r_zero);
    emit_pop(&mut code, r_base);
    code.push(0xC3);
    Some(code)
}

/// Emits a position-independent stub replacing SSE4a immediate-form
/// `insertq xmm_dst, xmm_src, imm_len, imm_idx`. Preserves all GPRs, all
/// `EFLAGS`, `xmm_dst[127:64]`, and all other XMM/YMM/ZMM registers.
pub(crate) fn emit_insertq_imm_stub(dst: usize, src: usize, imm_len: u8, imm_idx: u8) -> Vec<u8> {
    let n = u32::from(imm_len & 63);
    let bits = if n == 0 { 64 } else { n };
    let idx = imm_idx & 63;
    let mask: u64 = if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 };
    let clear_mask: u64 = !(mask << u32::from(idx));

    let mut code = Vec::with_capacity(72);
    // push rax; push rcx; push rdx; pushfq
    code.extend_from_slice(&[0x50, 0x51, 0x52, 0x9C]);
    // movq rax, xmm_src   (`66 REX.W(+R) 0F 7E /r`; reg=src, rm=rax)
    let s_rex = 0x48u8 | (((src as u8) >> 3) << 2);
    let s_modrm = 0xC0u8 | (((src as u8) & 7) << 3);
    code.extend_from_slice(&[0x66, s_rex, 0x0F, 0x7E, s_modrm]);
    // movq rcx, xmm_dst   (`66 REX.W(+R) 0F 7E /r`; reg=dst, rm=rcx)
    let d_rex = 0x48u8 | (((dst as u8) >> 3) << 2);
    let d_modrm = 0xC1u8 | (((dst as u8) & 7) << 3);
    code.extend_from_slice(&[0x66, d_rex, 0x0F, 0x7E, d_modrm]);
    // movabs rdx, mask; and rax, rdx
    code.extend_from_slice(&[0x48, 0xBA]);
    code.extend_from_slice(&mask.to_le_bytes());
    code.extend_from_slice(&[0x48, 0x21, 0xD0]);
    // if idx != 0: shl rax, idx
    if idx != 0 {
        code.extend_from_slice(&[0x48, 0xC1, 0xE0, idx]);
    }
    // movabs rdx, clear_mask; and rcx, rdx; or rcx, rax
    code.extend_from_slice(&[0x48, 0xBA]);
    code.extend_from_slice(&clear_mask.to_le_bytes());
    code.extend_from_slice(&[0x48, 0x21, 0xD1, 0x48, 0x09, 0xC1]);
    // pinsrq xmm_dst, rcx, 0  (`66 REX.W(+R) 0F 3A 22 /r 00`; preserves xmm_dst[127:64])
    code.extend_from_slice(&[0x66, d_rex, 0x0F, 0x3A, 0x22, d_modrm, 0x00]);
    // popfq; pop rdx; pop rcx; pop rax; ret
    code.extend_from_slice(&[0x9D, 0x5A, 0x59, 0x58, 0xC3]);
    code
}

/// `XIAOHU_INSN_STUB_UNWIND` (alias `VICTORY_INSN_STUB_UNWIND`), on by
/// default: the stubs have unwind data, so that a stack walk from inside one
/// goes on to the title's code. `0`: none, as before.
fn stub_unwind() -> bool {
    xiaohu_core::switch::asked_either("XIAOHU_INSN_STUB_UNWIND", "VICTORY_INSN_STUB_UNWIND").unwrap_or(true)
}

/// Bytes of a RUNTIME_FUNCTION entry.
const FUNCTION_ENTRY: usize = 12;

/// The UNWIND_INFO (version 1, padded to four bytes) of a stub that starts
/// with pushes and undoes them in reverse before its `ret`: what each push
/// at its start put on the stack. `None` for a stub without any.
fn unwind_info(stub: &[u8]) -> Option<Vec<u8>> {
    let mut codes: Vec<[u8; 2]> = Vec::new();
    let mut at = 0usize;
    loop {
        let (len, code) = match stub.get(at..)? {
            // pushfq: UWOP_ALLOC_SMALL (2) of eight bytes.
            [0x9C, ..] => (1, 0x02),
            // push reg: UWOP_PUSH_NONVOL (0) with the register's number.
            [reg @ 0x50..=0x57, ..] => (1, (reg & 7) << 4),
            [0x41, reg @ 0x50..=0x57, ..] => (2, ((reg & 7) | 8) << 4),
            _ => break,
        };
        at += len;
        codes.push([at as u8, code]);
    }
    if codes.is_empty() {
        return None;
    }
    let mut info = vec![0x01, at as u8, codes.len() as u8, 0];
    // The last push first.
    for code in codes.iter().rev() {
        info.extend_from_slice(code);
    }
    info.resize(info.len().next_multiple_of(4), 0);
    Some(info)
}

/// Allocates a single executable block within `rel32` reach of
/// `[base, base + size_of_image)` via `crate::tls::near_block`, writes each
/// stub at 16-byte alignment, seals the block `PAGE_EXECUTE_READ`, and returns
/// each stub's runtime address. With `unwind` the stubs' unwind data lies
/// behind them in the block (which is never freed) and is registered.
unsafe fn install_near_stubs(
    base: usize,
    size_of_image: usize,
    stubs: &[Vec<u8>],
    unwind: bool,
) -> Option<Vec<usize>> {
    if stubs.is_empty() {
        return Some(Vec::new());
    }
    let mut offsets = Vec::with_capacity(stubs.len());
    let mut total = 0usize;
    for s in stubs {
        offsets.push(total);
        total += s.len().next_multiple_of(16);
    }
    // The table of functions, in the order of their addresses, then what each
    // entry points to; all offsets are from the block's start.
    let infos: Option<Vec<Vec<u8>>> = unwind.then(|| stubs.iter().map(|s| unwind_info(s)).collect::<Option<Vec<_>>>()).flatten();
    let functions = total;
    let mut table = Vec::new();
    if let Some(infos) = &infos {
        let mut info_at = functions + infos.len() * FUNCTION_ENTRY;
        for ((stub, &off), info) in stubs.iter().zip(&offsets).zip(infos) {
            for field in [off, off + stub.len(), info_at] {
                table.extend_from_slice(&(field as u32).to_le_bytes());
            }
            info_at += info.len();
        }
        table.extend(infos.iter().flatten());
        total += table.len();
    }
    let alloc_len = total.next_multiple_of(PAGE_SIZE);
    let block = crate::tls::near_block(base, size_of_image, alloc_len).ok()?;
    // SAFETY: `block` is freshly allocated RW memory of `alloc_len` bytes.
    unsafe {
        std::ptr::write_bytes(block, 0xCC, alloc_len);
        for (stub, &off) in stubs.iter().zip(&offsets) {
            std::ptr::copy_nonoverlapping(stub.as_ptr(), block.add(off), stub.len());
        }
        std::ptr::copy_nonoverlapping(table.as_ptr(), block.add(functions), table.len());
        let mut old = 0u32;
        if VirtualProtect(block as *const c_void, alloc_len, PAGE_EXECUTE_READ, &mut old) == 0 {
            return None;
        }
        FlushInstructionCache(GetCurrentProcess(), block as *const c_void, alloc_len);
    }
    if infos.is_some() {
        // SAFETY: the entries lie at a multiple of 16 in the block, which holds
        // them and the code they describe for the life of the process.
        let taken = unsafe {
            RtlAddFunctionTable(
                block.add(functions) as *const IMAGE_RUNTIME_FUNCTION_ENTRY,
                stubs.len() as u32,
                block as u64,
            )
        };
        if !taken {
            tracing::warn!(
                target: "xiaohu_loader::console_insn",
                "insn_patch: the stubs' unwind data was refused; stack walks end inside them"
            );
        }
    }
    let block_addr = block as usize;
    Some(offsets.into_iter().map(|o| block_addr + o).collect())
}

/// One concrete in-memory byte replacement applied in a single batched pass.
struct PlannedPatch {
    rva: u32,
    bytes: Vec<u8>,
}

/// Applies `patches` to mapped code at `base`, batching `VirtualProtect` and
/// `FlushInstructionCache` by 4 KiB page. Returns `(applied, pages)`.
///
/// # Safety
/// Every span in `patches` lies in mapped code of `base`, and no thread is
/// executing those bytes.
unsafe fn apply_planned_patches(base: usize, patches: &[PlannedPatch]) -> (usize, usize) {
    let mut by_page: BTreeMap<usize, Vec<&PlannedPatch>> = BTreeMap::new();
    let mut straddling: Vec<&PlannedPatch> = Vec::new();
    for p in patches {
        if p.bytes.is_empty() {
            continue;
        }
        let addr = base + p.rva as usize;
        let page = addr & !(PAGE_SIZE - 1);
        let end_page = (addr + p.bytes.len() - 1) & !(PAGE_SIZE - 1);
        if end_page == page {
            by_page.entry(page).or_default().push(p);
        } else {
            straddling.push(p);
        }
    }
    let mut applied = 0usize;
    let mut pages = 0usize;
    for (page, page_patches) in by_page {
        let mut old = 0u32;
        // SAFETY: `page` lies in mapped image code.
        if unsafe { VirtualProtect(page as *const c_void, PAGE_SIZE, PAGE_EXECUTE_READWRITE, &mut old) }
            == 0
        {
            tracing::warn!(
                target: "xiaohu_loader::console_insn",
                page = format_args!("{page:#x}"),
                error = %std::io::Error::last_os_error(),
                "insn_patch: VirtualProtect failed for page; falling back to exception handler"
            );
            continue;
        }
        for p in page_patches {
            let ptr = (base + p.rva as usize) as *mut u8;
            // SAFETY: inside writable `page`, no thread executing it.
            unsafe { std::ptr::copy_nonoverlapping(p.bytes.as_ptr(), ptr, p.bytes.len()) };
            applied += 1;
        }
        let mut ignored = 0u32;
        // SAFETY: restoring original protection and flushing icache.
        unsafe {
            VirtualProtect(page as *const c_void, PAGE_SIZE, old, &mut ignored);
            FlushInstructionCache(GetCurrentProcess(), page as *const c_void, PAGE_SIZE);
        }
        pages += 1;
    }
    for p in straddling {
        let addr = base + p.rva as usize;
        let mut old = 0u32;
        // SAFETY: straddling span lies in mapped image code.
        if unsafe {
            VirtualProtect(addr as *const c_void, p.bytes.len(), PAGE_EXECUTE_READWRITE, &mut old)
        } == 0
        {
            tracing::warn!(
                target: "xiaohu_loader::console_insn",
                rva = format_args!("{:#x}", p.rva),
                error = %std::io::Error::last_os_error(),
                "insn_patch: VirtualProtect failed for straddling site; falling back to exception handler"
            );
            continue;
        }
        // SAFETY: writable span of `p.bytes.len()`.
        unsafe { std::ptr::copy_nonoverlapping(p.bytes.as_ptr(), addr as *mut u8, p.bytes.len()) };
        applied += 1;
        let mut ignored = 0u32;
        // SAFETY: restoring original protection and flushing icache.
        unsafe {
            VirtualProtect(addr as *const c_void, p.bytes.len(), old, &mut ignored);
            FlushInstructionCache(GetCurrentProcess(), addr as *const c_void, p.bytes.len());
        }
        pages += 2;
    }
    (applied, pages)
}

/// Patches and detours AMD/console-only instructions in a freshly loaded image
/// based on the host CPU's CPUID (or simulated via `XIAOHU_TEST_INTEL=1|old` /
/// `XIAOHU_TEST_NO_CLWB`). On AMD Zen 2+ hosts with no test switch set, returns
/// immediately without scanning or modifying any page.
///
/// # Safety
/// `base` was just mapped with `LoadLibraryExW` and matches `info`; no thread
/// is executing code in this image yet.
pub(crate) unsafe fn patch_loaded_image(base: usize, info: &ImageInfo) {
    let clwb_test = console_insn::test_no_clwb_mode();
    let intel_test = console_insn::test_intel_mode();
    let eff = console_insn::effective_features();
    let global_patch_off = console_insn::insn_patch_disabled_by_env();
    let clwb_patch_off = global_patch_off || patch_disabled_by_env();

    let clwb_standin = clwb_test.uses_standin()
        || (intel_test == console_insn::TestIntelMode::Old
            && clwb_patch_off
            && clwb_test != console_insn::TestNoClwbMode::AheadOfTimePatch);
    let clwb_aot = !clwb_standin
        && (clwb_test == console_insn::TestNoClwbMode::AheadOfTimePatch
            || (clwb_test == console_insn::TestNoClwbMode::Off && !eff.clwb && !clwb_patch_off));

    let want_clzero = !eff.clzero;
    let want_monitorx = !eff.monitorx;
    let want_sse4a = !eff.sse4a;

    let filter = ScanFilter {
        clwb: clwb_standin || clwb_aot,
        clzero: want_clzero,
        monitorx: want_monitorx,
        sse4a: want_sse4a,
    };
    if !filter.any() {
        return;
    }
    // SAFETY: forwarded from caller.
    let sites = unsafe { find_insn_sites_in_image(base, info, filter) };
    if sites.is_empty() {
        return;
    }

    let intel_standin_fallback = intel_test.is_active();
    let allow_intel_aot = !global_patch_off;
    let allow_insertq_aot = allow_intel_aot && console_insn::insertq_patch_allowed_by_env();

    let mut planned: Vec<PlannedPatch> = Vec::new();
    let mut standin_sites: Vec<InsnSite> = Vec::new();
    let mut pending_detours: Vec<(InsnSite, u32, usize, Vec<u8>)> = Vec::new();

    let mut aot_clwb = 0usize;
    let mut aot_clzero = 0usize;
    let mut aot_monitorx = 0usize;
    let mut aot_mwaitx = 0usize;
    let mut aot_insertq = 0usize;

    for site in sites {
        match site.kind {
            InsnSiteKind::Clwb => {
                if clwb_aot {
                    let mut buf = vec![0u8; site.len];
                    write_nops(&mut buf);
                    planned.push(PlannedPatch { rva: site.rva, bytes: buf });
                    aot_clwb += 1;
                } else if clwb_standin {
                    standin_sites.push(site);
                }
            }
            InsnSiteKind::Monitorx if want_monitorx => {
                if allow_intel_aot {
                    let mut buf = vec![0u8; site.len];
                    write_nops(&mut buf);
                    planned.push(PlannedPatch { rva: site.rva, bytes: buf });
                    aot_monitorx += 1;
                } else if intel_standin_fallback {
                    standin_sites.push(site);
                }
            }
            InsnSiteKind::Mwaitx if want_monitorx => {
                if allow_intel_aot && site.len >= 2 {
                    let mut buf = vec![0u8; site.len];
                    write_mwaitx_pause(&mut buf);
                    planned.push(PlannedPatch { rva: site.rva, bytes: buf });
                    aot_mwaitx += 1;
                } else if intel_standin_fallback {
                    standin_sites.push(site);
                }
            }
            InsnSiteKind::Clzero if want_clzero => {
                let mut queued = false;
                if allow_intel_aot {
                    match site.detour {
                        Some(SiteDetour::ClzeroHeadLoop {
                            loop_rva,
                            loop_len,
                            clzero_len,
                            kind,
                        }) => {
                            // SAFETY: mapped image code within verified loop span.
                            let orig = unsafe {
                                std::slice::from_raw_parts(
                                    (base + loop_rva as usize) as *const u8,
                                    loop_len,
                                )
                            };
                            if let Some(stub) = emit_clzero_head_loop_stub(orig, clzero_len, kind) {
                                pending_detours.push((site, loop_rva, loop_len, stub));
                                queued = true;
                            }
                        }
                        Some(SiteDetour::ClzeroTailLoop {
                            loop_rva,
                            loop_len,
                            clzero_len,
                            ptr_reg,
                            end_reg,
                        }) => {
                            // SAFETY: mapped image code within verified tail-loop span.
                            let orig = unsafe {
                                std::slice::from_raw_parts(
                                    (base + loop_rva as usize) as *const u8,
                                    loop_len,
                                )
                            };
                            if let Some(stub) =
                                emit_clzero_tail_loop_stub(orig, clzero_len, ptr_reg, end_reg)
                            {
                                pending_detours.push((site, loop_rva, loop_len, stub));
                                queued = true;
                            }
                        }
                        _ => {}
                    }
                }
                if !queued && intel_standin_fallback {
                    standin_sites.push(site);
                }
            }
            InsnSiteKind::Insertq { .. } if want_sse4a => {
                let mut queued = false;
                if allow_insertq_aot
                    && let Some(SiteDetour::InsertqImm {
                        dst,
                        src,
                        imm_len,
                        imm_idx,
                    }) = site.detour
                    && site.len >= 5
                {
                    let stub = emit_insertq_imm_stub(dst, src, imm_len, imm_idx);
                    pending_detours.push((site, site.rva, site.len, stub));
                    queued = true;
                }
                if !queued && intel_standin_fallback {
                    standin_sites.push(site);
                }
            }
            InsnSiteKind::Extrq { .. } if want_sse4a => {
                if intel_standin_fallback {
                    standin_sites.push(site);
                }
            }
            _ => {}
        }
    }

    if !pending_detours.is_empty() {
        let stub_vecs: Vec<Vec<u8>> = pending_detours.iter().map(|d| d.3.clone()).collect();
        // SAFETY: `base` is a mapped image of `info.size_of_image` bytes.
        match unsafe { install_near_stubs(base, info.size_of_image as usize, &stub_vecs, stub_unwind()) } {
            Some(addrs) => {
                for ((site, patch_rva, patch_len, _), stub_addr) in
                    pending_detours.into_iter().zip(addrs)
                {
                    let call_site_end = (base + patch_rva as usize + 5) as i64;
                    if let Ok(rel) = i32::try_from(stub_addr as i64 - call_site_end) {
                        let mut buf = vec![0u8; patch_len];
                        buf[0] = 0xE8;
                        buf[1..5].copy_from_slice(&rel.to_le_bytes());
                        write_nops(&mut buf[5..]);
                        planned.push(PlannedPatch { rva: patch_rva, bytes: buf });
                        match site.kind {
                            InsnSiteKind::Clzero => aot_clzero += 1,
                            InsnSiteKind::Insertq { .. } => aot_insertq += 1,
                            _ => {}
                        }
                    } else if intel_standin_fallback {
                        standin_sites.push(site);
                    }
                }
            }
            None => {
                tracing::warn!(
                    target: "xiaohu_loader::console_insn",
                    count = pending_detours.len(),
                    "insn_patch: failed to allocate near stub page; falling back to exception handler"
                );
                if intel_standin_fallback {
                    for (site, _, _, _) in pending_detours {
                        standin_sites.push(site);
                    }
                }
            }
        }
    }

    if !planned.is_empty() {
        // SAFETY: mapped image code, no title thread executing yet.
        let (applied, pages) = unsafe { apply_planned_patches(base, &planned) };
        let mut summary_parts = Vec::new();
        if aot_clwb > 0 {
            summary_parts.push(format!("clwb ({aot_clwb})"));
        }
        if aot_clzero > 0 {
            summary_parts.push(format!("clzero ({aot_clzero})"));
        }
        if aot_monitorx > 0 {
            summary_parts.push(format!("monitorx ({aot_monitorx})"));
        }
        if aot_mwaitx > 0 {
            summary_parts.push(format!("mwaitx ({aot_mwaitx})"));
        }
        if aot_insertq > 0 {
            summary_parts.push(format!("insertq ({aot_insertq})"));
        }
        let patched_str = if summary_parts.is_empty() {
            "none".to_owned()
        } else {
            summary_parts.join(", ")
        };
        let missing = eff.missing_names();
        let lacks_str = if missing.is_empty() {
            "none".to_owned()
        } else {
            missing.join(", ")
        };
        tracing::info!(
            target: "xiaohu_loader::console_insn",
            sites = applied,
            pages,
            clwb = aot_clwb,
            clzero = aot_clzero,
            monitorx = aot_monitorx,
            mwaitx = aot_mwaitx,
            insertq = aot_insertq,
            "this processor lacks: {lacks_str}; patched ahead of time: {patched_str}"
        );
    } else if !info.is_dll() {
        let missing = eff.missing_names();
        if !missing.is_empty() {
            tracing::info!(
                target: "xiaohu_loader::console_insn",
                "this processor lacks: {}; patched ahead of time: none",
                missing.join(", ")
            );
        }
    }

    if !standin_sites.is_empty() {
        let mut n_clwb = 0usize;
        let mut n_clzero = 0usize;
        let mut n_monitorx = 0usize;
        let mut n_mwaitx = 0usize;
        let mut n_insertq = 0usize;
        let mut n_extrq = 0usize;
        for &s in &standin_sites {
            match s.kind {
                InsnSiteKind::Clwb => n_clwb += 1,
                InsnSiteKind::Clzero => n_clzero += 1,
                InsnSiteKind::Monitorx => n_monitorx += 1,
                InsnSiteKind::Mwaitx => n_mwaitx += 1,
                InsnSiteKind::Insertq { .. } => n_insertq += 1,
                InsnSiteKind::Extrq { .. } => n_extrq += 1,
            }
        }
        // SAFETY: forwarded from caller; no thread is executing the image yet.
        let (patched, pages) = unsafe { apply_insn_sites(base, &standin_sites, write_standin) };
        if intel_standin_fallback {
            tracing::info!(
                target: "xiaohu_loader::console_insn",
                sites = patched,
                pages,
                mode = ?intel_test,
                clwb = n_clwb,
                clzero = n_clzero,
                monitorx = n_monitorx,
                mwaitx = n_mwaitx,
                insertq = n_insertq,
                extrq = n_extrq,
                "XIAOHU_TEST_INTEL={intel_test:?}: replaced {patched} sites with #UD stand-ins across {pages} pages (clzero={n_clzero}, monitorx={n_monitorx}, mwaitx={n_mwaitx}, insertq={n_insertq}, extrq={n_extrq}, clwb={n_clwb})"
            );
        } else {
            tracing::info!(
                target: "xiaohu_loader::console_insn",
                sites = patched,
                pages,
                mode = ?clwb_test,
                "clwb: replaced {patched} sites with #UD stand-in across {pages} pages (XIAOHU_TEST_NO_CLWB)"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc,
        VirtualFree,
    };

    /// One stub of each kind, with low and high scratch registers.
    fn stubs_of_each_kind() -> Vec<Vec<u8>> {
        // clzero; add rax, 40h; cmp rax, rdx; jb; ret.
        let head = [0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF4, 0xC3];
        let tail = [0x4C, 0x89, 0xD0, 0x49, 0x83, 0xC2, 0x40, 0x0F, 0x01, 0xFC, 0x4D, 0x39, 0xDA, 0x72, 0xF1];
        let filter = ScanFilter { clzero: true, ..ScanFilter::default() };
        let sites = find_insn_sites_in_slice(&head, 0, &[(0, head.len() as u32)], filter);
        let Some(SiteDetour::ClzeroHeadLoop { loop_len, clzero_len, kind, .. }) = sites[0].detour else {
            panic!("no head loop");
        };
        vec![
            emit_clzero_head_loop_stub(&head[..loop_len], clzero_len, kind).unwrap(),
            emit_clzero_tail_loop_stub(&tail, 3, 10, 11).unwrap(),
            emit_clzero_tail_loop_stub(&tail, 3, 1, 2).unwrap(),
            emit_insertq_imm_stub(3, 12, 16, 8),
        ]
    }

    #[test]
    fn a_stubs_unwind_data_undoes_its_pushes_last_first() {
        // push rcx; push r9; xor ...
        assert_eq!(unwind_info(&[0x51, 0x41, 0x51, 0x45, 0x31, 0xC9]).unwrap(), [1, 3, 2, 0, 3, 0x90, 1, 0x10]);
        // push rax; push rcx; push rdx; pushfq; movq ...
        assert_eq!(
            unwind_info(&emit_insertq_imm_stub(0, 1, 8, 0)).unwrap(),
            [1, 4, 4, 0, 4, 0x02, 3, 0x20, 2, 0x10, 1, 0x00]
        );
        // An odd count is padded; without a push there is nothing to say.
        assert_eq!(unwind_info(&[0x50, 0x90]).unwrap(), [1, 1, 1, 0, 1, 0, 0, 0]);
        assert_eq!(unwind_info(&[0x90, 0xC3]), None);
    }

    /// From every instruction of every stub, Windows' own walk finds the
    /// caller and the stack as it was at the call.
    #[test]
    fn a_walk_from_inside_a_stub_reaches_its_caller() {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
        };
        let stubs = stubs_of_each_kind();
        let near = unwind_info as *const () as usize & !0xFFFF;
        // SAFETY: only an address to look for room near; nothing there is changed.
        let addrs = unsafe { install_near_stubs(near, 0x1_0000, &stubs, true) }.expect("a block near the test");
        const TOP: usize = 8;
        const CALLER: u64 = 0x1234_5678_9ABC;
        for (stub, &addr) in stubs.iter().zip(&addrs) {
            // The stack at the call, the return address on top; below it what
            // the stub's pushes wrote (their values do not matter here).
            let mut stack = [0x7777_7777u64; TOP + 2];
            stack[TOP] = CALLER;
            let mut depth = 0usize;
            let mut deepest = 0;
            let mut decoder = Decoder::with_ip(64, stub, addr as u64, DecoderOptions::NONE);
            while decoder.can_decode() {
                let insn: Instruction = decoder.decode();
                // SAFETY: zeroed is a valid CONTEXT; the walk reads `stack` only.
                unsafe {
                    let mut context = crate::crash::Aligned16(std::mem::zeroed());
                    context.0.Rip = insn.ip();
                    context.0.Rsp = &stack[TOP - depth] as *const u64 as u64;
                    let mut image = 0;
                    let entry = RtlLookupFunctionEntry(insn.ip(), &mut image, std::ptr::null_mut());
                    assert!(!entry.is_null(), "no entry at +{:#x}", insn.ip() - addr as u64);
                    let (mut data, mut frame) = (std::ptr::null_mut(), 0);
                    RtlVirtualUnwind(
                        UNW_FLAG_NHANDLER,
                        image,
                        insn.ip(),
                        entry,
                        &mut context.0,
                        &mut data,
                        &mut frame,
                        std::ptr::null_mut(),
                    );
                    let at = insn.ip() - addr as u64;
                    assert_eq!(context.0.Rip, CALLER, "+{at:#x}");
                    assert_eq!(context.0.Rsp, &stack[TOP + 1] as *const u64 as u64, "+{at:#x}");
                }
                match insn.mnemonic() {
                    Mnemonic::Push | Mnemonic::Pushfq => depth += 1,
                    Mnemonic::Pop | Mnemonic::Popfq => depth -= 1,
                    _ => {}
                }
                deepest = deepest.max(depth);
            }
            assert_eq!(depth, 0);
            assert!((2..=4).contains(&deepest));
        }
    }

    #[test]
    fn write_nops_decodes_cleanly_for_every_length_1_to_15() {
        for len in 1..=15usize {
            let mut buf = vec![0xCCu8; len];
            write_nops(&mut buf);
            let mut decoder = Decoder::with_ip(64, &buf, 0x1000, DecoderOptions::NONE);
            let mut total = 0usize;
            while decoder.can_decode() {
                let ins = decoder.decode();
                assert!(!ins.is_invalid(), "len={len}: invalid nop bytes {buf:02x?}");
                assert_eq!(ins.mnemonic(), Mnemonic::Nop, "len={len}: non-nop {ins:?}");
                total += ins.len();
            }
            assert_eq!(total, len, "len={len}: decoded byte count mismatch");
        }
    }

    #[test]
    fn scanner_finds_all_real_clwb_and_skips_immediates_and_clflushopt() {
        let mut code = Vec::new();
        // False positive 1: `call rel32` whose displacement holds `66 0F AE 30`.
        code.extend_from_slice(&[0xE8, 0x66, 0x0F, 0xAE, 0x30]);
        // False positive 2: `mov rax, imm64` whose immediate holds `66 41 0F AE 31`.
        code.extend_from_slice(&[0x48, 0xB8, 0x90, 0x66, 0x41, 0x0F, 0xAE, 0x31, 0x00, 0x00]);
        // False positive 3: `clflushopt [rax]` (`/7`, NOT `clwb` `/6`).
        code.extend_from_slice(&[0x66, 0x0F, 0xAE, 0x38]);

        // Real site 1: video loop `clwb [rax]` (4 bytes).
        let r1 = 0x1000 + code.len() as u32;
        code.extend_from_slice(&[
            0x66, 0x0F, 0xAE, 0x30, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xC8, 0x76, 0xF3,
        ]);
        // Real site 2: gameplay loop `clwb [rcx]` (4 bytes).
        let r2 = 0x1000 + code.len() as u32;
        code.extend_from_slice(&[
            0x66, 0x0F, 0xAE, 0x31, 0x48, 0x83, 0xC1, 0x40, 0x48, 0x39, 0xC1, 0x76, 0xF3,
        ]);
        // Real site 3: `clwb [r9]` (5 bytes).
        let r3 = 0x1000 + code.len() as u32;
        code.extend_from_slice(&[
            0x66, 0x41, 0x0F, 0xAE, 0x31, 0x49, 0x83, 0xC1, 0x40, 0x49, 0x39, 0xC1, 0x76, 0xF2,
        ]);
        // Real site 4: `clwb [r8]` (5 bytes).
        let r4 = 0x1000 + code.len() as u32;
        code.extend_from_slice(&[
            0x66, 0x41, 0x0F, 0xAE, 0x30, 0x49, 0x83, 0xC0, 0x40, 0x4D, 0x39, 0xC8, 0x76, 0xF2,
        ]);
        // Real site 5: 10-byte `clwb [r12 + 0x140]`.
        let r5 = 0x1000 + code.len() as u32;
        code.extend_from_slice(&[0x66, 0x41, 0x0F, 0xAE, 0xB4, 0x24, 0x40, 0x01, 0x00, 0x00]);
        code.push(0xC3); // ret

        let funcs = [(0x1000u32, 0x1000u32 + code.len() as u32)];
        let found = find_clwb_sites_in_slice(&code, 0x1000, &funcs);
        assert_eq!(
            found,
            vec![
                ClwbSite { rva: r1, len: 4, opcode_offset: 1 },
                ClwbSite { rva: r2, len: 4, opcode_offset: 1 },
                ClwbSite { rva: r3, len: 5, opcode_offset: 2 },
                ClwbSite { rva: r4, len: 5, opcode_offset: 2 },
                ClwbSite { rva: r5, len: 10, opcode_offset: 2 },
            ]
        );
    }

    #[test]
    fn patch_in_memory_executes_patched_loop_natively() {
        // Function (win64 ABI: rcx = start, rdx = limit -> rax = final pointer):
        //   mov rax, rcx         ; 48 89 c8
        //   mov rcx, rdx         ; 48 89 d1
        // top:
        //   clwb [rax]           ; 66 0f ae 30  (offset 6)
        //   add rax, 0x40        ; 48 83 c0 40
        //   cmp rax, rcx         ; 48 39 c8
        //   jbe top              ; 76 f3
        //   ret                  ; c3
        let fn_bytes: [u8; 20] = [
            0x48, 0x89, 0xC8,
            0x48, 0x89, 0xD1,
            0x66, 0x0F, 0xAE, 0x30,
            0x48, 0x83, 0xC0, 0x40,
            0x48, 0x39, 0xC8,
            0x76, 0xF3,
            0xC3,
        ];
        // SAFETY: allocate private executable page, patch `clwb` to NOP, execute natively, free.
        unsafe {
            let mem = VirtualAlloc(
                std::ptr::null(),
                PAGE_SIZE,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            assert!(!mem.is_null());
            std::ptr::copy_nonoverlapping(fn_bytes.as_ptr(), mem.cast::<u8>(), fn_bytes.len());
            let mut old = 0u32;
            assert_ne!(VirtualProtect(mem, PAGE_SIZE, PAGE_EXECUTE_READ, &mut old), 0);

            let sites = find_clwb_sites_in_slice(&fn_bytes, 0, &[(0, fn_bytes.len() as u32)]);
            assert_eq!(sites, vec![ClwbSite { rva: 6, len: 4, opcode_offset: 1 }]);

            let (patched, pages) = apply_sites(mem as usize, &sites, |slice, _| write_nops(slice));
            assert_eq!((patched, pages), (1, 1));
            assert_eq!(
                std::slice::from_raw_parts((mem as usize + 6) as *const u8, 4),
                &[0x0F, 0x1F, 0x40, 0x00]
            );

            // Call with a dummy unmapped address range! Because `clwb` was
            // replaced by a NOP, no memory access or `#UD` occurs at all.
            let func: extern "win64" fn(u64, u64) -> u64 = std::mem::transmute(mem);
            assert_eq!(func(0x10000, 0x10000 + 64 * 50 - 1), 0x10000 + 64 * 50);

            assert_ne!(VirtualFree(mem, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn ud2_standin_traps_live_and_distinguishes_batched_vs_single_veh() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use windows_sys::Win32::Foundation::EXCEPTION_ILLEGAL_INSTRUCTION;
        use windows_sys::Win32::System::Diagnostics::Debug::{
            AddVectoredExceptionHandler, EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
        };

        // Bare `UD2` (`0F 0B`) must NEVER match the `66 [REX] 0F 0B /6` stand-in.
        assert_eq!(console_insn::decode_clwb_with_standin(&[0x0F, 0x0B, 0x30, 0x90], true), None);
        // Stand-in must NOT match when `allow_standin == false`.
        assert_eq!(console_insn::decode_clwb_with_standin(&[0x66, 0x0F, 0x0B, 0x30], false), None);

        static TRAP_COUNT: AtomicUsize = AtomicUsize::new(0);
        static FORCE_SINGLE: AtomicBool = AtomicBool::new(false);
        static PAGE_LO: AtomicUsize = AtomicUsize::new(0);
        static PAGE_HI: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "system" fn test_veh(info: *mut EXCEPTION_POINTERS) -> i32 {
            // SAFETY: system-provided exception pointers during live `#UD` trap.
            unsafe {
                let rec = &*(*info).ExceptionRecord;
                let ctx = &mut *(*info).ContextRecord;
                let rip = ctx.Rip as usize;
                if rec.ExceptionCode == EXCEPTION_ILLEGAL_INSTRUCTION
                    && rip >= PAGE_LO.load(Ordering::Acquire)
                    && rip < PAGE_HI.load(Ordering::Acquire)
                {
                    TRAP_COUNT.fetch_add(1, Ordering::Relaxed);
                    return console_insn::emulate_with_options(
                        ctx,
                        true,
                        FORCE_SINGLE.load(Ordering::Acquire),
                        false,
                    );
                }
            }
            0
        }

        // Function 1: 4-byte video loop (`clwb [rax]; add rax, 0x40; cmp rax, rcx; jbe -13; ret`).
        let fn1: [u8; 20] = [
            0x48, 0x89, 0xC8, // mov rax, rcx
            0x48, 0x89, 0xD1, // mov rcx, rdx
            0x66, 0x0F, 0xAE, 0x30, // clwb [rax]
            0x48, 0x83, 0xC0, 0x40, // add rax, 0x40
            0x48, 0x39, 0xC8, // cmp rax, rcx
            0x76, 0xF3, // jbe -13
            0xC3, // ret
        ];
        // Function 2: 5-byte REX loop (`clwb [r9]; add r9, 0x40; cmp r9, rax; jbe -14; mov rax, r9; ret`).
        let fn2: [u8; 27] = [
            0x49, 0x89, 0xC9, // mov r9, rcx
            0x48, 0x89, 0xD0, // mov rax, rdx
            0x66, 0x41, 0x0F, 0xAE, 0x31, // clwb [r9]
            0x49, 0x83, 0xC1, 0x40, // add r9, 0x40
            0x49, 0x39, 0xC1, // cmp r9, rax
            0x76, 0xF2, // jbe -14
            0x4C, 0x89, 0xC8, // mov rax, r9
            0xC3, // ret
            0xCC, 0xCC, 0xCC,
        ];

        // SAFETY: allocate private executable page, apply `#UD` stand-in, run live under VEH, clean up.
        unsafe {
            let mem = VirtualAlloc(
                std::ptr::null(),
                PAGE_SIZE,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            assert!(!mem.is_null());
            let base = mem as usize;
            std::ptr::copy_nonoverlapping(fn1.as_ptr(), base as *mut u8, fn1.len());
            std::ptr::copy_nonoverlapping(fn2.as_ptr(), (base + 64) as *mut u8, fn2.len());
            let mut old = 0u32;
            assert_ne!(VirtualProtect(mem, PAGE_SIZE, PAGE_EXECUTE_READ, &mut old), 0);

            let mut sites = find_clwb_sites_in_slice(&fn1, 0, &[(0, fn1.len() as u32)]);
            sites.extend(find_clwb_sites_in_slice(
                &fn2,
                64,
                &[(64, 64 + fn2.len() as u32)],
            ));
            assert_eq!(sites.len(), 2);
            let (patched, _) = apply_sites(base, &sites, |slice, site| {
                slice[site.opcode_offset + 1] = 0x0B;
            });
            assert_eq!(patched, 2);

            PAGE_LO.store(base, Ordering::Release);
            PAGE_HI.store(base + PAGE_SIZE, Ordering::Release);
            let veh = AddVectoredExceptionHandler(1, Some(test_veh));
            assert!(!veh.is_null());

            let f1: extern "win64" fn(u64, u64) -> u64 = std::mem::transmute(base);
            let f2: extern "win64" fn(u64, u64) -> u64 = std::mem::transmute(base + 64);

            // Released single-instruction order: 100 lines -> 100 traps.
            FORCE_SINGLE.store(true, Ordering::Release);
            TRAP_COUNT.store(0, Ordering::Relaxed);
            assert_eq!(f1(0x10000, 0x10000 + 64 * 100 - 1), 0x10000 + 64 * 100);
            assert_eq!(TRAP_COUNT.load(Ordering::Relaxed), 100);

            // Fixed batched-loop path: 100 lines -> 1 trap for both 4B and 5B REX loops.
            FORCE_SINGLE.store(false, Ordering::Release);
            TRAP_COUNT.store(0, Ordering::Relaxed);
            assert_eq!(f1(0x10000, 0x10000 + 64 * 100 - 1), 0x10000 + 64 * 100);
            assert_eq!(TRAP_COUNT.load(Ordering::Relaxed), 1);

            TRAP_COUNT.store(0, Ordering::Relaxed);
            assert_eq!(f2(0x20000, 0x20000 + 64 * 40 - 1), 0x20000 + 64 * 40);
            assert_eq!(TRAP_COUNT.load(Ordering::Relaxed), 1);

            RemoveVectoredExceptionHandler(veh);
            assert_ne!(VirtualFree(mem, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn scanner_finds_all_intel_missing_instructions_and_skips_false_positives() {
        let mut code = Vec::new();
        // False positive 1: `call rel32` containing `0F 01 FC` (like title 0x4c81c97).
        code.extend_from_slice(&[0xE8, 0x0F, 0x01, 0xFC, 0xFF]);
        // False positive 2: `call rel32` containing `0F 01 FB` (like title DLL 0x5558d).
        code.extend_from_slice(&[0xE8, 0x0F, 0x01, 0xFB, 0xFF]);
        // Real `clzero`
        let r_clz = 0x1000 + code.len() as u32;
        code.extend_from_slice(&[0x0F, 0x01, 0xFC]);
        // Real `monitorx` & `mwaitx`
        let r_mon = 0x1000 + code.len() as u32;
        code.extend_from_slice(&[0x0F, 0x01, 0xFA]);
        let r_mw = 0x1000 + code.len() as u32;
        code.extend_from_slice(&[0x0F, 0x01, 0xFB]);
        // Real `insertq xmm9, xmm7, 0x8, 0x0` (title 0x27c8f2, 7B)
        let r_ins_imm = 0x1000 + code.len() as u32;
        code.extend_from_slice(&[0xF2, 0x44, 0x0F, 0x78, 0xCF, 0x08, 0x00]);
        // Real `insertq xmm0, xmm1` (reg form, 4B)
        let r_ins_reg = 0x1000 + code.len() as u32;
        code.extend_from_slice(&[0xF2, 0x0F, 0x79, 0xC1]);
        // Real `extrq xmm0, 0x10, 0x08` (imm form, 6B)
        let r_ext_imm = 0x1000 + code.len() as u32;
        code.extend_from_slice(&[0x66, 0x0F, 0x78, 0xC0, 0x10, 0x08]);
        // Real `extrq xmm2, xmm3` (reg form, 4B)
        let r_ext_reg = 0x1000 + code.len() as u32;
        code.extend_from_slice(&[0x66, 0x0F, 0x79, 0xD3]);
        code.push(0xC3);

        let filter = ScanFilter {
            clwb: true,
            clzero: true,
            monitorx: true,
            sse4a: true,
        };
        let found = find_insn_sites_in_slice(
            &code,
            0x1000,
            &[(0x1000, 0x1000 + code.len() as u32)],
            filter,
        );
        assert_eq!(
            found,
            vec![
                InsnSite {
                    kind: InsnSiteKind::Clzero,
                    rva: r_clz,
                    len: 3,
                    opcode_offset: 0,
                    detour: None,
                },
                InsnSite {
                    kind: InsnSiteKind::Monitorx,
                    rva: r_mon,
                    len: 3,
                    opcode_offset: 0,
                    detour: None,
                },
                InsnSite {
                    kind: InsnSiteKind::Mwaitx,
                    rva: r_mw,
                    len: 3,
                    opcode_offset: 0,
                    detour: None,
                },
                InsnSite {
                    kind: InsnSiteKind::Insertq { immediate: true },
                    rva: r_ins_imm,
                    len: 7,
                    opcode_offset: 2,
                    detour: Some(SiteDetour::InsertqImm {
                        dst: 9,
                        src: 7,
                        imm_len: 8,
                        imm_idx: 0,
                    }),
                },
                InsnSite {
                    kind: InsnSiteKind::Insertq { immediate: false },
                    rva: r_ins_reg,
                    len: 4,
                    opcode_offset: 1,
                    detour: None,
                },
                InsnSite {
                    kind: InsnSiteKind::Extrq { immediate: true },
                    rva: r_ext_imm,
                    len: 6,
                    opcode_offset: 1,
                    detour: None,
                },
                InsnSite {
                    kind: InsnSiteKind::Extrq { immediate: false },
                    rva: r_ext_reg,
                    len: 4,
                    opcode_offset: 1,
                    detour: None,
                },
            ]
        );
    }

    #[test]
    fn intel_standins_trap_live_and_emulate_faithfully() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use windows_sys::Win32::Foundation::EXCEPTION_ILLEGAL_INSTRUCTION;
        use windows_sys::Win32::System::Diagnostics::Debug::{
            AddVectoredExceptionHandler, EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
        };

        static TRAPS: AtomicUsize = AtomicUsize::new(0);
        static LO: AtomicUsize = AtomicUsize::new(0);
        static HI: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "system" fn intel_test_veh(info: *mut EXCEPTION_POINTERS) -> i32 {
            // SAFETY: system-provided exception pointers during live `#UD` trap.
            unsafe {
                let rec = &*(*info).ExceptionRecord;
                let ctx = &mut *(*info).ContextRecord;
                let rip = ctx.Rip as usize;
                if rec.ExceptionCode == EXCEPTION_ILLEGAL_INSTRUCTION
                    && rip >= LO.load(Ordering::Acquire)
                    && rip < HI.load(Ordering::Acquire)
                {
                    TRAPS.fetch_add(1, Ordering::Relaxed);
                    let r = console_insn::emulate_with_options(ctx, false, false, true);
                    if r != 0 {
                        return r;
                    }
                    let room = 0x1000 - (rip & 0xFFF);
                    let mut bytes = [0u8; 16];
                    let n = room.min(bytes.len());
                    std::ptr::copy_nonoverlapping(rip as *const u8, bytes.as_mut_ptr(), n);
                    if let Some(len) = crate::crash::sse4a_with_standin(
                        &bytes[..n],
                        &mut ctx.Anonymous.FltSave.XmmRegisters,
                        true,
                    ) {
                        ctx.Rip += len as u64;
                        return -1;
                    }
                }
            }
            0
        }

        // fn_clz_batched(start=rcx, end=rdx):
        //   mov rax, rcx; clzero; add rax, 0x40; cmp rax, rdx; jb -12; ret
        let fn_clz_batched: [u8; 16] = [
            0x48, 0x89, 0xC8,
            0x0F, 0x01, 0xFC,
            0x48, 0x83, 0xC0, 0x40,
            0x48, 0x39, 0xD0,
            0x72, 0xF4,
            0xC3,
        ];
        // fn_clz_tail(start=rcx, end=rdx) -> exact title tail loop shape (unbatched):
        //   mov rax, rcx; add rcx, 0x40; clzero; cmp rcx, rdx; jb -15; ret
        let fn_clz_tail: [u8; 16] = [
            0x48, 0x89, 0xC8,
            0x48, 0x83, 0xC1, 0x40,
            0x0F, 0x01, 0xFC,
            0x48, 0x39, 0xD1,
            0x72, 0xF1,
            0xC3,
        ];
        // fn_mon_mw(addr=rcx):
        //   mov rax, rcx; xor ecx, ecx; xor edx, edx; monitorx; mov ecx, 2; xor eax, eax; mwaitx; ret
        let fn_mon_mw: [u8; 21] = [
            0x48, 0x89, 0xC8,
            0x31, 0xC9,
            0x31, 0xD2,
            0x0F, 0x01, 0xFA,
            0xB9, 0x02, 0x00, 0x00, 0x00,
            0x31, 0xC0,
            0x0F, 0x01, 0xFB,
            0xC3,
        ];
        // fn_insertq_imm(dst_lo=rcx, src_lo=rdx) -> rax:
        //   movq xmm0, rcx; movq xmm1, rdx; insertq xmm0, xmm1, 0x10, 0x10; movq rax, xmm0; ret
        let fn_insertq_imm: [u8; 22] = [
            0x66, 0x48, 0x0F, 0x6E, 0xC1,
            0x66, 0x48, 0x0F, 0x6E, 0xCA,
            0xF2, 0x0F, 0x78, 0xC1, 0x10, 0x10,
            0x66, 0x48, 0x0F, 0x7E, 0xC0,
            0xC3,
        ];
        // fn_extrq_imm(val=rcx) -> rax:
        //   movq xmm0, rcx; extrq xmm0, 0x10, 0x08; movq rax, xmm0; ret
        let fn_extrq_imm: [u8; 17] = [
            0x66, 0x48, 0x0F, 0x6E, 0xC1,
            0x66, 0x0F, 0x78, 0xC0, 0x10, 0x08,
            0x66, 0x48, 0x0F, 0x7E, 0xC0,
            0xC3,
        ];

        // SAFETY: allocate private executable page, install `#UD` stand-ins, execute under live VEH.
        unsafe {
            let mem = VirtualAlloc(
                std::ptr::null(),
                PAGE_SIZE,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            assert!(!mem.is_null());
            let base = mem as usize;
            let chunks: &[(usize, &[u8])] = &[
                (0x00, &fn_clz_batched),
                (0x40, &fn_clz_tail),
                (0x80, &fn_mon_mw),
                (0xC0, &fn_insertq_imm),
                (0x100, &fn_extrq_imm),
            ];
            let mut sites = Vec::new();
            let filter = ScanFilter {
                clwb: false,
                clzero: true,
                monitorx: true,
                sse4a: true,
            };
            for &(off, bytes) in chunks {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), (base + off) as *mut u8, bytes.len());
                sites.extend(find_insn_sites_in_slice(
                    bytes,
                    off as u32,
                    &[(off as u32, (off + bytes.len()) as u32)],
                    filter,
                ));
            }
            assert_eq!(sites.len(), 6);
            let mut old = 0u32;
            assert_ne!(VirtualProtect(mem, PAGE_SIZE, PAGE_EXECUTE_READ, &mut old), 0);
            let (patched, _) = apply_insn_sites(base, &sites, write_standin);
            assert_eq!(patched, 6);

            LO.store(base, Ordering::Release);
            HI.store(base + PAGE_SIZE, Ordering::Release);
            let veh = AddVectoredExceptionHandler(1, Some(intel_test_veh));
            assert!(!veh.is_null());

            #[repr(C, align(64))]
            struct Buf([u8; 64 * 6]);
            let mut buf = Buf([0xAA; 64 * 6]);
            let s = buf.0.as_mut_ptr() as usize + 64;
            let e = s + 64 * 4;

            // 1. Batched clzero loop: 4 lines -> 1 trap.
            let f_batched: extern "win64" fn(u64, u64) = std::mem::transmute(base);
            TRAPS.store(0, Ordering::Relaxed);
            f_batched(s as u64, e as u64);
            assert_eq!(TRAPS.load(Ordering::Relaxed), 1);
            assert!(buf.0[..64].iter().all(|&b| b == 0xAA));
            assert!(buf.0[64..64 * 5].iter().all(|&b| b == 0));
            assert!(buf.0[64 * 5..].iter().all(|&b| b == 0xAA));

            // 2. Tail clzero loop (now also batched in VEH fallback): 4 lines -> 1 trap.
            buf.0.fill(0x55);
            let f_tail: extern "win64" fn(u64, u64) = std::mem::transmute(base + 0x40);
            TRAPS.store(0, Ordering::Relaxed);
            f_tail(s as u64, e as u64);
            assert_eq!(TRAPS.load(Ordering::Relaxed), 1);
            assert!(buf.0[..64].iter().all(|&b| b == 0x55));
            assert!(buf.0[64..64 * 5].iter().all(|&b| b == 0));
            assert!(buf.0[64 * 5..].iter().all(|&b| b == 0x55));

            // 3. monitorx + mwaitx: 2 traps.
            let f_mw: extern "win64" fn(u64) = std::mem::transmute(base + 0x80);
            TRAPS.store(0, Ordering::Relaxed);
            f_mw(s as u64);
            assert_eq!(TRAPS.load(Ordering::Relaxed), 2);

            // 4. insertq imm (len=16, idx=16): 1 trap, exact bit insertion.
            let f_ins: extern "win64" fn(u64, u64) -> u64 = std::mem::transmute(base + 0xC0);
            TRAPS.store(0, Ordering::Relaxed);
            let res = f_ins(0x1122_3344_5566_7788, 0xAAAA_BBBB_CCCC_DEAD);
            assert_eq!(TRAPS.load(Ordering::Relaxed), 1);
            assert_eq!(res, 0x1122_3344_DEAD_7788);

            // 5. extrq imm (len=16, idx=8): 1 trap, exact bit extraction.
            let f_ext: extern "win64" fn(u64) -> u64 = std::mem::transmute(base + 0x100);
            TRAPS.store(0, Ordering::Relaxed);
            let res = f_ext(0x1122_3344_5566_7788);
            assert_eq!(TRAPS.load(Ordering::Relaxed), 1);
            assert_eq!(res, 0x6677);

            RemoveVectoredExceptionHandler(veh);
            assert_ne!(VirtualFree(mem, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn monitorx_and_mwaitx_aot_patches_decode_cleanly_and_preserve_state() {
        for len in 2..=8usize {
            let mut buf = vec![0xCCu8; len];
            write_mwaitx_pause(&mut buf);
            let mut dec = Decoder::with_ip(64, &buf, 0x1000, DecoderOptions::NONE);
            let first = dec.decode();
            assert_eq!(first.mnemonic(), Mnemonic::Pause, "len={len}");
            let mut total = first.len();
            while dec.can_decode() {
                let ins = dec.decode();
                assert_eq!(ins.mnemonic(), Mnemonic::Nop, "len={len}");
                total += ins.len();
            }
            assert_eq!(total, len);
        }

        // Function returning (rax ^ rdx) with EFLAGS bits preserved across patched monitorx + mwaitx:
        //   mov rax, rcx         ; 48 89 c8
        //   cmp rcx, rdx         ; 48 39 d1  (sets flags)
        //   monitorx             ; 0f 01 fa  (offset 6)
        //   mwaitx               ; 0f 01 fb  (offset 9)
        //   pushfq; pop r8       ; 9c 41 58
        //   mov [r9], r8         ; 4d 89 01
        //   xor rax, rdx         ; 48 31 d0
        //   ret                  ; c3
        let fn_bytes: [u8; 22] = [
            0x48, 0x89, 0xC8,
            0x48, 0x39, 0xD1,
            0x0F, 0x01, 0xFA,
            0x0F, 0x01, 0xFB,
            0x9C, 0x41, 0x58,
            0x4D, 0x89, 0x01,
            0x48, 0x31, 0xD0,
            0xC3,
        ];
        // SAFETY: allocate executable page, patch monitorx->NOP and mwaitx->pause+nop, run natively.
        unsafe {
            let mem = VirtualAlloc(
                std::ptr::null(),
                PAGE_SIZE,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            assert!(!mem.is_null());
            let base = mem as usize;
            std::ptr::copy_nonoverlapping(fn_bytes.as_ptr(), base as *mut u8, fn_bytes.len());
            let mut old = 0u32;
            assert_ne!(VirtualProtect(mem, PAGE_SIZE, PAGE_EXECUTE_READ, &mut old), 0);

            let sites = find_insn_sites_in_slice(
                &fn_bytes,
                0,
                &[(0, fn_bytes.len() as u32)],
                ScanFilter {
                    monitorx: true,
                    ..ScanFilter::default()
                },
            );
            assert_eq!(sites.len(), 2);
            let patches: Vec<PlannedPatch> = sites
                .iter()
                .map(|s| {
                    let mut b = vec![0u8; s.len];
                    if s.kind == InsnSiteKind::Monitorx {
                        write_nops(&mut b);
                    } else {
                        write_mwaitx_pause(&mut b);
                    }
                    PlannedPatch { rva: s.rva, bytes: b }
                })
                .collect();
            let (applied, _) = apply_planned_patches(base, &patches);
            assert_eq!(applied, 2);
            assert_eq!(
                std::slice::from_raw_parts((base + 6) as *const u8, 6),
                &[0x0F, 0x1F, 0x00, 0xF3, 0x90, 0x90]
            );

            let f: extern "win64" fn(u64, u64, u64, *mut u64) -> u64 = std::mem::transmute(base);
            let mut flags = 0u64;
            // `cmp 5, 10` -> CF=1, SF=1, ZF=0. Must survive monitorx+mwaitx untouched!
            let out = f(5, 10, 0, &mut flags);
            assert_eq!(out, 5 ^ 10);
            assert_ne!(flags & 1, 0, "CF preserved");
            assert_ne!(flags & (1 << 7), 0, "SF preserved");
            assert_eq!(flags & (1 << 6), 0, "ZF preserved");
            assert_ne!(VirtualFree(mem, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn interior_branch_target_blocks_clzero_loop_detour() {
        // `je +5` jumps directly onto `add rax, 0x40` inside the 12-byte clzero loop ->
        // detour MUST be refused so the interior jump target is never clobbered.
        let code: [u8; 15] = [
            0x74, 0x03, // je +3 -> lands at offset 5 (inside clzero loop 2..14)
            0x0F, 0x01, 0xFC, // clzero (offset 2)
            0x48, 0x83, 0xC0, 0x40, // add rax, 0x40 (offset 5, interior target!)
            0x48, 0x39, 0xD0, // cmp rax, rdx
            0x72, 0xF4, // jb -12
            0xC3, // ret
        ];
        let found = find_insn_sites_in_slice(
            &code,
            0x1000,
            &[(0x1000, 0x1000 + code.len() as u32)],
            ScanFilter {
                clzero: true,
                ..ScanFilter::default()
            },
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].detour, None, "interior branch target must block loop detour");
    }

    #[test]
    fn clzero_head_and_tail_loop_detours_match_native_hardware_bit_identically() {
        // Test every head-loop form (`jb`, `jbe`, `sub`, `dec` preserving CF) and
        // all 4 exact title tail-loop forms, comparing memory, final rax, final
        // loop register, and status EFLAGS against native execution (when host has
        // clzero) AND exact architectural expectations, including unaligned `rax`.
        #[repr(C)]
        #[derive(Default, PartialEq, Eq, Debug)]
        struct LoopResult {
            rax: u64,
            other: u64,
            eflags: u64,
        }

        // Helper builds a callable wrapper:
        //   extern "win64" fn(start_rax=rcx, arg2=rdx, init_cf=r8, out=*mut LoopResult=r9)
        // Sets initial CF from r8, moves args into loop regs, runs `loop_bytes`,
        // captures (rax, other_reg, eflags) into *r9, restores callee-saved regs.
        fn build_head_harness(loop_bytes: &[u8], arg2_reg: u8) -> Vec<u8> {
            let mut c = Vec::new();
            // Save rbx, r10, r11, r12? Only use caller-saved regs in tests (`rdx, r10, r11, r8, r9`).
            // Keep `out` in r11 (unless arg2_reg == 11, then r10).
            let out_reg = if arg2_reg == 11 { 10u8 } else { 11u8 };
            // mov out_reg, r9
            c.extend_from_slice(&[0x4D, 0x89, 0xC8 | (out_reg & 7)]);
            // bt r8d, 0  (loads CF = r8 & 1)
            c.extend_from_slice(&[0x41, 0x0F, 0xBA, 0xE0, 0x00]);
            // mov rax, rcx  (preserves CF)
            c.extend_from_slice(&[0x48, 0x89, 0xC8]);
            // mov arg2_reg, rdx (if arg2_reg != 2)
            if arg2_reg != 2 {
                c.extend_from_slice(&[0x48 | (arg2_reg >> 3), 0x89, 0xD0 | (arg2_reg & 7)]);
            }
            c.extend_from_slice(loop_bytes);
            // pushfq; pop rcx
            c.extend_from_slice(&[0x9C, 0x59]);
            // mov [out_reg], rax
            c.extend_from_slice(&[0x49, 0x89, out_reg & 7]);
            // mov [out_reg + 8], arg2_reg
            c.extend_from_slice(&[
                0x49 | ((arg2_reg >> 3) << 2),
                0x89,
                0x40 | ((arg2_reg & 7) << 3) | (out_reg & 7),
                0x08,
            ]);
            // mov [out_reg + 16], rcx
            c.extend_from_slice(&[0x49, 0x89, 0x48 | (out_reg & 7), 0x10]);
            c.push(0xC3);
            c
        }

        // Tail harness: extern "win64" fn(start_ptr=rcx, end_val=rdx, _=r8, out=r9)
        fn build_tail_harness(loop_bytes: &[u8], ptr_reg: u8, end_reg: u8) -> Vec<u8> {
            let mut c = Vec::new();
            // push r12 (callee-saved, holds `out`)
            c.extend_from_slice(&[0x41, 0x54]);
            // mov r12, r9
            c.extend_from_slice(&[0x4D, 0x89, 0xCC]);
            // mov end_reg, rdx (copy rdx before clobbering it if ptr_reg == rdx)
            if end_reg != 2 {
                c.extend_from_slice(&[0x48 | (end_reg >> 3), 0x89, 0xD0 | (end_reg & 7)]);
            }
            // mov ptr_reg, rcx
            if ptr_reg != 1 {
                c.extend_from_slice(&[0x48 | (ptr_reg >> 3), 0x89, 0xC8 | (ptr_reg & 7)]);
            }
            c.extend_from_slice(loop_bytes);
            // pushfq; pop rcx
            c.extend_from_slice(&[0x9C, 0x59]);
            // mov [r12], rax
            c.extend_from_slice(&[0x49, 0x89, 0x04, 0x24]);
            // mov [r12 + 8], ptr_reg
            c.extend_from_slice(&[
                0x49 | ((ptr_reg >> 3) << 2),
                0x89,
                0x44 | ((ptr_reg & 7) << 3),
                0x24,
                0x08,
            ]);
            // mov [r12 + 16], rcx
            c.extend_from_slice(&[0x49, 0x89, 0x4C, 0x24, 0x10]);
            // pop r12; ret
            c.extend_from_slice(&[0x41, 0x5C, 0xC3]);
            c
        }

        let head_cases: &[(&str, &[u8], u8, bool)] = &[
            (
                "title fast-path jb r10",
                &[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x4C, 0x39, 0xD0, 0x72, 0xF4],
                10,
                false,
            ),
            (
                "title fast-path jb rdx",
                &[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x48, 0x39, 0xD0, 0x72, 0xF4],
                2,
                false,
            ),
            (
                "counted sub r10, 1",
                &[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x49, 0x83, 0xEA, 0x01, 0x75, 0xF3],
                10,
                true,
            ),
            (
                "counted dec r10 (preserves CF from add)",
                &[0x0F, 0x01, 0xFC, 0x48, 0x83, 0xC0, 0x40, 0x49, 0xFF, 0xCA, 0x75, 0xF4],
                10,
                true,
            ),
        ];

        let tail_cases: &[(&str, [u8; 15], u8, u8)] = &[
            (
                "title tail 0x4e8ab4c (r10/r11)",
                [0x4C, 0x89, 0xD0, 0x49, 0x83, 0xC2, 0x40, 0x0F, 0x01, 0xFC, 0x4D, 0x39, 0xDA, 0x72, 0xF1],
                10,
                11,
            ),
            (
                "title tail 0x4e8ab6b (r9/r10)",
                [0x4C, 0x89, 0xC8, 0x49, 0x83, 0xC1, 0x40, 0x0F, 0x01, 0xFC, 0x4D, 0x39, 0xD1, 0x72, 0xF1],
                9,
                10,
            ),
            (
                "title tail 0x4e8ab8a (r8/r9)",
                [0x4C, 0x89, 0xC0, 0x49, 0x83, 0xC0, 0x40, 0x0F, 0x01, 0xFC, 0x4D, 0x39, 0xC8, 0x72, 0xF1],
                8,
                9,
            ),
            (
                "title tail 0x4e8abad (rdx/r8)",
                [0x48, 0x89, 0xD0, 0x48, 0x83, 0xC2, 0x40, 0x0F, 0x01, 0xFC, 0x4C, 0x39, 0xC2, 0x72, 0xF1],
                2,
                8,
            ),
        ];

        let has_hw_clzero = console_insn::host_features().clzero;
        #[repr(C, align(64))]
        struct Buf([u8; 64 * 10]);

        for &(name, loop_bytes, arg2_reg, is_counted) in head_cases {
            let h = build_head_harness(loop_bytes, arg2_reg);
            let sites = find_insn_sites_in_slice(
                &h,
                0,
                &[(0, h.len() as u32)],
                ScanFilter { clzero: true, ..ScanFilter::default() },
            );
            assert_eq!(sites.len(), 1, "{name}");
            let Some(SiteDetour::ClzeroHeadLoop {
                loop_rva,
                loop_len,
                clzero_len,
                kind,
            }) = sites[0].detour
            else {
                panic!("{name}: expected ClzeroHeadLoop detour");
            };
            let stub = emit_clzero_head_loop_stub(
                &h[loop_rva as usize..loop_rva as usize + loop_len],
                clzero_len,
                kind,
            )
            .expect("stub");
            // Verify stub decodes cleanly with iced-x86.
            let mut dec = Decoder::with_ip(64, &stub, 0x1000, DecoderOptions::NONE);
            while dec.can_decode() {
                assert!(!dec.decode().is_invalid(), "{name}: invalid stub instruction");
            }

            // SAFETY: allocate executable page with native (off 0) and detoured (off 256) copies.
            unsafe {
                let mem = VirtualAlloc(
                    std::ptr::null(),
                    PAGE_SIZE,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                );
                assert!(!mem.is_null());
                let base = mem as usize;
                std::ptr::copy_nonoverlapping(h.as_ptr(), base as *mut u8, h.len());
                std::ptr::copy_nonoverlapping(h.as_ptr(), (base + 256) as *mut u8, h.len());
                std::ptr::copy_nonoverlapping(stub.as_ptr(), (base + 512) as *mut u8, stub.len());
                let call_at = base + 256 + loop_rva as usize;
                let rel = (base + 512) as i64 - (call_at + 5) as i64;
                let mut patch = vec![0u8; loop_len];
                patch[0] = 0xE8;
                patch[1..5].copy_from_slice(&(rel as i32).to_le_bytes());
                write_nops(&mut patch[5..]);
                std::ptr::copy_nonoverlapping(patch.as_ptr(), call_at as *mut u8, patch.len());
                let mut old = 0u32;
                assert_ne!(VirtualProtect(mem, PAGE_SIZE, PAGE_EXECUTE_READ, &mut old), 0);
                FlushInstructionCache(GetCurrentProcess(), mem, PAGE_SIZE);

                let f_native: extern "win64" fn(u64, u64, u64, *mut LoopResult) =
                    std::mem::transmute(base);
                let f_detour: extern "win64" fn(u64, u64, u64, *mut LoopResult) =
                    std::mem::transmute(base + 256);

                // Test aligned 6 lines, unaligned (+19) 6 lines, and single-line boundary.
                for &(offset_in_line, lines) in &[(0usize, 6usize), (19, 6), (63, 1)] {
                    let mut buf_det = Buf([0xAA; 64 * 10]);
                    let start_det = buf_det.0.as_mut_ptr() as usize + 64 + offset_in_line;
                    let arg2_det = if is_counted {
                        lines as u64
                    } else {
                        (start_det + lines * 64) as u64
                    };
                    let mut res_det = LoopResult::default();
                    f_detour(start_det as u64, arg2_det, 1, &mut res_det);
                    assert!(buf_det.0[..64].iter().all(|&b| b == 0xAA), "{name}: lead guard");
                    assert!(
                        buf_det.0[64..64 * (1 + lines)].iter().all(|&b| b == 0),
                        "{name}: zeroed"
                    );
                    assert!(
                        buf_det.0[64 * (1 + lines)..].iter().all(|&b| b == 0xAA),
                        "{name}: trail guard"
                    );
                    assert_eq!(res_det.rax, (start_det + lines * 64) as u64, "{name}: rax");

                    if has_hw_clzero {
                        let mut buf_hw = Buf([0xAA; 64 * 10]);
                        let start_hw = buf_hw.0.as_mut_ptr() as usize + 64 + offset_in_line;
                        let arg2_hw = if is_counted {
                            lines as u64
                        } else {
                            (start_hw + lines * 64) as u64
                        };
                        let mut res_hw = LoopResult::default();
                        f_native(start_hw as u64, arg2_hw, 1, &mut res_hw);
                        assert_eq!(buf_det.0, buf_hw.0, "{name}: memory bit-identical");
                        assert_eq!(
                            res_det.rax - start_det as u64,
                            res_hw.rax - start_hw as u64,
                            "{name}: rax delta"
                        );
                        if is_counted {
                            assert_eq!(res_det.other, res_hw.other, "{name}: count");
                        }
                        assert_eq!(
                            res_det.eflags & 0x08D5,
                            res_hw.eflags & 0x08D5,
                            "{name}: EFLAGS bit-identical"
                        );
                    }
                }
                assert_ne!(VirtualFree(mem, 0, MEM_RELEASE), 0);
            }
        }

        for &(name, loop_bytes, ptr_reg, end_reg) in tail_cases {
            let h = build_tail_harness(&loop_bytes, ptr_reg, end_reg);
            let sites = find_insn_sites_in_slice(
                &h,
                0,
                &[(0, h.len() as u32)],
                ScanFilter { clzero: true, ..ScanFilter::default() },
            );
            assert_eq!(sites.len(), 1, "{name}");
            let Some(SiteDetour::ClzeroTailLoop {
                loop_rva,
                loop_len,
                clzero_len,
                ptr_reg: pr,
                end_reg: er,
            }) = sites[0].detour
            else {
                panic!("{name}: expected ClzeroTailLoop detour");
            };
            assert_eq!((pr, er), (ptr_reg, end_reg));
            let stub = emit_clzero_tail_loop_stub(
                &h[loop_rva as usize..loop_rva as usize + loop_len],
                clzero_len,
                pr,
                er,
            )
            .expect("tail stub");

            // SAFETY: allocate executable page with native and detoured copies, run side-by-side.
            unsafe {
                let mem = VirtualAlloc(
                    std::ptr::null(),
                    PAGE_SIZE,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                );
                assert!(!mem.is_null());
                let base = mem as usize;
                std::ptr::copy_nonoverlapping(h.as_ptr(), base as *mut u8, h.len());
                std::ptr::copy_nonoverlapping(h.as_ptr(), (base + 256) as *mut u8, h.len());
                std::ptr::copy_nonoverlapping(stub.as_ptr(), (base + 512) as *mut u8, stub.len());
                let call_at = base + 256 + loop_rva as usize;
                let rel = (base + 512) as i64 - (call_at + 5) as i64;
                let mut patch = vec![0u8; loop_len];
                patch[0] = 0xE8;
                patch[1..5].copy_from_slice(&(rel as i32).to_le_bytes());
                write_nops(&mut patch[5..]);
                std::ptr::copy_nonoverlapping(patch.as_ptr(), call_at as *mut u8, patch.len());
                let mut old = 0u32;
                assert_ne!(VirtualProtect(mem, PAGE_SIZE, PAGE_EXECUTE_READ, &mut old), 0);
                FlushInstructionCache(GetCurrentProcess(), mem, PAGE_SIZE);

                let f_native: extern "win64" fn(u64, u64, u64, *mut LoopResult) =
                    std::mem::transmute(base);
                let f_detour: extern "win64" fn(u64, u64, u64, *mut LoopResult) =
                    std::mem::transmute(base + 256);

                for &(off_in_line, lines) in &[(0usize, 7usize), (13, 5), (0, 1)] {
                    let mut buf_det = Buf([0x55; 64 * 10]);
                    let start_det = buf_det.0.as_mut_ptr() as usize + 64 + off_in_line;
                    let end_det = start_det + lines * 64;
                    let mut res_det = LoopResult::default();
                    f_detour(start_det as u64, end_det as u64, 0, &mut res_det);
                    assert!(buf_det.0[..64].iter().all(|&b| b == 0x55), "{name}: lead guard");
                    assert!(
                        buf_det.0[64..64 * (1 + lines)].iter().all(|&b| b == 0),
                        "{name}: zeroed"
                    );
                    assert!(
                        buf_det.0[64 * (1 + lines)..].iter().all(|&b| b == 0x55),
                        "{name}: trail guard"
                    );
                    assert_eq!(res_det.rax, (end_det - 64) as u64, "{name}: final rax");
                    assert_eq!(res_det.other, end_det as u64, "{name}: final ptr");

                    if has_hw_clzero {
                        let mut buf_hw = Buf([0x55; 64 * 10]);
                        let start_hw = buf_hw.0.as_mut_ptr() as usize + 64 + off_in_line;
                        let end_hw = start_hw + lines * 64;
                        let mut res_hw = LoopResult::default();
                        f_native(start_hw as u64, end_hw as u64, 0, &mut res_hw);
                        assert_eq!(buf_det.0, buf_hw.0, "{name}: memory bit-identical");
                        assert_eq!(
                            res_det.rax - start_det as u64,
                            res_hw.rax - start_hw as u64,
                            "{name}: rax delta"
                        );
                        assert_eq!(
                            res_det.other - start_det as u64,
                            res_hw.other - start_hw as u64,
                            "{name}: ptr delta"
                        );
                        assert_eq!(
                            res_det.eflags & 0x08D5,
                            res_hw.eflags & 0x08D5,
                            "{name}: EFLAGS bit-identical"
                        );
                    }
                }
                assert_ne!(VirtualFree(mem, 0, MEM_RELEASE), 0);
            }
        }
    }

    #[test]
    fn insertq_detour_matches_native_hardware_bit_identically() {
        // Tests representative encodings covering ALL title insertq patterns
        // (low & high XMM regs xmm0..xmm15, dst == src, len=0 (64-bit), len=1,
        // len=8/16/24, idx=0/8/16/24/48/63) against native AMD SSE4a hardware
        // AND checks full GPR, EFLAGS, and xmm_dst[127:64] preservation.
        #[repr(C, align(16))]
        #[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
        struct State {
            dst_lo: u64,
            dst_hi: u64,
            src_lo: u64,
            src_hi: u64,
            rax: u64,
            rcx: u64,
            rdx: u64,
            eflags: u64,
        }

        // Encode `insertq xmm_dst, xmm_src, imm_len, imm_idx`.
        fn encode_insertq(dst: usize, src: usize, len: u8, idx: u8) -> Vec<u8> {
            let mut v = vec![0xF2];
            let rex = 0x40 | (((dst as u8) >> 3) << 2) | ((src as u8) >> 3);
            if rex != 0x40 {
                v.push(rex);
            }
            v.extend_from_slice(&[
                0x0F,
                0x78,
                0xC0 | (((dst as u8) & 7) << 3) | ((src as u8) & 7),
                len,
                idx,
            ]);
            v
        }

        // Harness: extern "win64" fn(state: *mut State = rcx)
        // Loads dst & src XMMs from *rcx (using xmm0..xmm15 directly, saving
        // callee-saved xmm6..xmm15 around the test), seeds rax/rcx/rdx + EFLAGS,
        // runs `insn`, stores back dst/src/rax/rcx/rdx/eflags.
        fn build_insertq_harness(dst: usize, src: usize, insn: &[u8]) -> Vec<u8> {
            let mut c = Vec::new();
            // push r12; sub rsp, 48  (save dst/src XMMs on stack so win64 callee-saved xmm6..15 stay intact)
            c.extend_from_slice(&[0x41, 0x54, 0x48, 0x83, 0xEC, 0x30]);
            // mov r12, rcx
            c.extend_from_slice(&[0x49, 0x89, 0xCC]);
            // movdqu [rsp+0], xmm_dst; movdqu [rsp+16], xmm_src
            let emit_movdqu_store = |c: &mut Vec<u8>, reg: usize, disp: u8| {
                c.push(0xF3);
                if reg >= 8 {
                    c.push(0x44);
                }
                c.extend_from_slice(&[0x0F, 0x7F, 0x44 | (((reg as u8) & 7) << 3), 0x24, disp]);
            };
            let emit_movdqu_load_rsp = |c: &mut Vec<u8>, reg: usize, disp: u8| {
                c.push(0xF3);
                if reg >= 8 {
                    c.push(0x44);
                }
                c.extend_from_slice(&[0x0F, 0x6F, 0x44 | (((reg as u8) & 7) << 3), 0x24, disp]);
            };
            let emit_movdqu_load_r12 = |c: &mut Vec<u8>, reg: usize, disp: u8| {
                c.push(0xF3);
                let rex = 0x41 | (((reg as u8) >> 3) << 2);
                c.extend_from_slice(&[rex, 0x0F, 0x6F, 0x44 | (((reg as u8) & 7) << 3), 0x24, disp]);
            };
            let emit_movdqu_store_r12 = |c: &mut Vec<u8>, reg: usize, disp: u8| {
                c.push(0xF3);
                let rex = 0x41 | (((reg as u8) >> 3) << 2);
                c.extend_from_slice(&[rex, 0x0F, 0x7F, 0x44 | (((reg as u8) & 7) << 3), 0x24, disp]);
            };
            emit_movdqu_store(&mut c, dst, 0);
            if src != dst {
                emit_movdqu_store(&mut c, src, 16);
            }
            // Load test inputs into xmm_dst ([r12+0]) and xmm_src ([r12+16], if src != dst).
            emit_movdqu_load_r12(&mut c, dst, 0);
            if src != dst {
                emit_movdqu_load_r12(&mut c, src, 16);
            }
            // Load sentinel GPRs rax/rcx/rdx and set known EFLAGS (`cmp 1, 2` -> CF=1, SF=1, PF=1, AF=1, ZF=0, OF=0).
            c.extend_from_slice(&[0x49, 0x8B, 0x44, 0x24, 0x20]); // mov rax, [r12+32]
            c.extend_from_slice(&[0x49, 0x8B, 0x4C, 0x24, 0x28]); // mov rcx, [r12+40]
            c.extend_from_slice(&[0x49, 0x8B, 0x54, 0x24, 0x30]); // mov rdx, [r12+48]
            c.extend_from_slice(&[0x48, 0x83, 0xF8, 0xFF]); // cmp rax, -1 (sets deterministic status flags)
            // Target instruction (`insertq`)!
            c.extend_from_slice(insn);
            // Capture post-instruction GPRs & EFLAGS before touching anything.
            c.extend_from_slice(&[0x49, 0x89, 0x44, 0x24, 0x20]); // mov [r12+32], rax
            c.extend_from_slice(&[0x49, 0x89, 0x4C, 0x24, 0x28]); // mov [r12+40], rcx
            c.extend_from_slice(&[0x49, 0x89, 0x54, 0x24, 0x30]); // mov [r12+48], rdx
            c.extend_from_slice(&[0x9C, 0x58]); // pushfq; pop rax
            c.extend_from_slice(&[0x49, 0x89, 0x44, 0x24, 0x38]); // mov [r12+56], rax
            // Store output XMMs.
            emit_movdqu_store_r12(&mut c, dst, 0);
            if src != dst {
                emit_movdqu_store_r12(&mut c, src, 16);
            }
            // Restore saved XMMs, stack, r12, ret.
            if src != dst {
                emit_movdqu_load_rsp(&mut c, src, 16);
            }
            emit_movdqu_load_rsp(&mut c, dst, 0);
            c.extend_from_slice(&[0x48, 0x83, 0xC4, 0x30, 0x41, 0x5C, 0xC3]);
            c
        }

        let cases: &[(usize, usize, u8, u8)] = &[
            (0, 1, 16, 16),  // title hot site 0x2e7ff1
            (9, 7, 8, 0),    // title 0x27c8f2 (high dst, low src)
            (8, 7, 24, 0),   // title 0x27e9f1
            (11, 12, 16, 16),// title 0x7f1ac9 (high dst & src)
            (14, 13, 16, 16),// title 0xf75fb3..8b0
            (4, 5, 16, 48),  // title 0x269dcb2 (top word)
            (0, 0, 8, 8),    // title 0x43d440e (dst == src)
            (1, 1, 8, 16),   // title 0x455bac7 (dst == src)
            (0, 0, 8, 24),   // title 0x5084782 (dst == src)
            (15, 15, 0, 0),  // edge: len=0 means 64 bits, high reg self
            (2, 3, 1, 63),   // edge: single MSB bit
            (5, 6, 32, 32),  // edge: upper dword
        ];

        let has_hw_sse4a = console_insn::host_features().sse4a;

        for &(dst, src, len, idx) in cases {
            let insn = encode_insertq(dst, src, len, idx);
            let h = build_insertq_harness(dst, src, &insn);
            let sites = find_insn_sites_in_slice(
                &h,
                0,
                &[(0, h.len() as u32)],
                ScanFilter { sse4a: true, ..ScanFilter::default() },
            );
            assert_eq!(sites.len(), 1, "case ({dst},{src},{len},{idx})");
            let Some(SiteDetour::InsertqImm {
                dst: d,
                src: s,
                imm_len: il,
                imm_idx: ii,
            }) = sites[0].detour
            else {
                panic!("expected InsertqImm detour");
            };
            assert_eq!((d, s, il, ii), (dst, src, len, idx));
            let stub = emit_insertq_imm_stub(d, s, il, ii);
            let mut dec = Decoder::with_ip(64, &stub, 0x1000, DecoderOptions::NONE);
            while dec.can_decode() {
                assert!(!dec.decode().is_invalid(), "invalid insertq stub instruction");
            }

            // SAFETY: allocate executable page with native + detoured harness and stub.
            unsafe {
                let mem = VirtualAlloc(
                    std::ptr::null(),
                    PAGE_SIZE,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                );
                assert!(!mem.is_null());
                let base = mem as usize;
                std::ptr::copy_nonoverlapping(h.as_ptr(), base as *mut u8, h.len());
                std::ptr::copy_nonoverlapping(h.as_ptr(), (base + 256) as *mut u8, h.len());
                std::ptr::copy_nonoverlapping(stub.as_ptr(), (base + 512) as *mut u8, stub.len());
                let call_at = base + 256 + sites[0].rva as usize;
                let rel = (base + 512) as i64 - (call_at + 5) as i64;
                let mut patch = vec![0u8; sites[0].len];
                patch[0] = 0xE8;
                patch[1..5].copy_from_slice(&(rel as i32).to_le_bytes());
                write_nops(&mut patch[5..]);
                std::ptr::copy_nonoverlapping(patch.as_ptr(), call_at as *mut u8, patch.len());
                let mut old = 0u32;
                assert_ne!(VirtualProtect(mem, PAGE_SIZE, PAGE_EXECUTE_READ, &mut old), 0);
                FlushInstructionCache(GetCurrentProcess(), mem, PAGE_SIZE);

                let f_native: extern "win64" fn(*mut State) = std::mem::transmute(base);
                let f_detour: extern "win64" fn(*mut State) = std::mem::transmute(base + 256);

                let inputs = [
                    (0x1122_3344_5566_7788u64, 0xDEAD_BEEF_CAFE_BABEu64),
                    (0xFFFF_FFFF_FFFF_FFFF, 0x0000_0000_0000_0000),
                    (0x0000_0000_0000_0000, 0xA5A5_5A5A_F0F0_0F0F),
                ];
                for (dst_lo, src_lo) in inputs {
                    let init = State {
                        dst_lo,
                        dst_hi: 0x0123_4567_89AB_CDEF,
                        src_lo: if dst == src { dst_lo } else { src_lo },
                        src_hi: 0xFEDC_BA98_7654_3210,
                        rax: 0x1111_2222_3333_4444,
                        rcx: 0x5555_6666_7777_8888,
                        rdx: 0x9999_AAAA_BBBB_CCCC,
                        eflags: 0,
                    };
                    let mut st_det = init;
                    f_detour(&mut st_det);

                    // Compute architectural expected low 64 bits.
                    let bits = if (len & 63) == 0 { 64 } else { u32::from(len & 63) };
                    let m = if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 };
                    let s_in = if dst == src { dst_lo } else { src_lo };
                    let expected_lo = (dst_lo & !(m << u32::from(idx & 63)))
                        | ((s_in & m) << u32::from(idx & 63));
                    assert_eq!(st_det.dst_lo, expected_lo, "arch mismatch ({dst},{src},{len},{idx})");
                    assert_eq!(st_det.dst_hi, init.dst_hi, "xmm_dst[127:64] preserved");
                    assert_eq!(st_det.rax, init.rax, "rax preserved");
                    assert_eq!(st_det.rcx, init.rcx, "rcx preserved");
                    assert_eq!(st_det.rdx, init.rdx, "rdx preserved");
                    if dst != src {
                        assert_eq!(st_det.src_lo, init.src_lo, "src_lo preserved");
                        assert_eq!(st_det.src_hi, init.src_hi, "src_hi preserved");
                    }

                    if has_hw_sse4a {
                        let mut st_hw = init;
                        f_native(&mut st_hw);
                        assert_eq!(st_det.dst_lo, st_hw.dst_lo, "hw bit-identical ({dst},{src},{len},{idx})");
                        assert_eq!(
                            st_det.eflags & 0x08D5,
                            st_hw.eflags & 0x08D5,
                            "EFLAGS bit-identical ({dst},{src},{len},{idx})"
                        );
                    }
                }
                assert_ne!(VirtualFree(mem, 0, MEM_RELEASE), 0);
            }
        }
    }
}
