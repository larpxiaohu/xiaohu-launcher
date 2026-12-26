//! Ensures `xiaohu_gpu::manifest_pipeline_sources()` stays complete relative to
//! `crates/xiaohu-gpu/src/{pipeline,descriptor}` files and transitive `crate::` /
//! `super::` imports from all listed pipeline manifest sources.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};

/// Modules imported by `PIPELINE_SOURCES` files that do not change PSO
/// descriptors, root signatures, descriptor/sampler heap limits, shader DXIL
/// translation/replacement, or pipeline blob naming (either runtime-only or
/// captured directly by `translation_settings()` / `Parts`).
const NON_DESCRIPTOR_MODULES: &[(&str, &str)] = &[
    ("admission", "counts bytes of the card's memory before the driver is asked for them: no PSO, root signature or descriptor layout"),
    ("adapter_ids", "which vendor's card the adapter is; what depends on it is captured by `translation_settings()` and `Parts` (driver, AMD, static samplers)"),
    ("antilag2", "its vendor number alone is read (which replacement files a card takes, chosen by name): no PSO, root signature or descriptor layout"),
    ("affinity", "runtime CPU placement of background pipeline workers"),
    ("alloc_bg", "background allocation lane (heap refills, ahead-made texture objects, spare upload buffers): runtime work, no PSO, root signature or blob name"),
    ("devloss", "device-removal diagnostics: a bind ring and a summary line, no PSO, root signature or descriptor layout"),
    ("poolsrv", "the layout in which pooled colour textures are read (XIAOHU_POOL_SRV_LAYOUT): runtime states only, no PSO, root signature or descriptor layout"),
    ("roomy_card", "which finished switches are on together for cards with room to spare (XIAOHU_ROOMY_CARD): a rule of defaults, no PSO, root signature or blob name"),
    ("cache_turns", "how many cells the light caches take by turns in a frame (XIAOHU_LIGHT_CACHE_HZ): constants at run time, no PSO, root signature or descriptor layout"),
    ("bind_scout", "a thread that binds finished pipelines on a list never sent (XIAOHU_BIND_SCOUT): it changes no PSO, root signature or descriptor layout"),
    ("ceiling", "the priority of our own background threads while frames wait for them (XIAOHU_LOCK_CEILING, XIAOHU_TEX_LEND): no PSO, root signature or descriptor layout"),
    ("group_vote", "whether a replaced mesh program's groups vote (XIAOHU_GROUP_VOTE): the value of a dword the user data has already, given at bind time; the switch and the builds it takes are in the replacements' identity and the warm manifest: no PSO, root signature or descriptor layout"),
    ("framerec", "diagnostics builds only: whole frames as text in the order recorded (XIAOHU_FRAME_RECORD), nothing the card is given changes: no PSO, root signature or descriptor layout"),
    ("lane_guard", "which bytes of the card's memory a list reads and writes (XIAOHU_LANE_GUARD), for the order of lists only: no PSO, root signature or descriptor layout"),
    ("lanes", "on which queue and in which order lists of the title's compute work run (XIAOHU_LANES): no PSO, root signature or descriptor layout"),
    ("long_first", "the order of host lists around one long dispatch (XIAOHU_LONG_FIRST): no PSO, root signature or descriptor layout"),
    ("fuse_groups", "runs of one-group dispatches sent as one (XIAOHU_FUSE_GROUPS): a compute pipeline of its own that no blob holds, under the title pipeline's own root signature"),
    ("fill_waits", "the order in which the dispatches of a list are recorded (XIAOHU_FILL_WAITS): the same calls with the same arguments, no PSO, root signature or descriptor layout"),
    ("twin_late", "copies of depth twins left out by the order of the submissions (XIAOHU_DEPTH_COPY_LISTS, XIAOHU_DEPTH_UPSCALE_LAZY): no PSO, root signature or descriptor layout"),
    ("tick_trace", "bench only: a line of numbers for each game tick (XIAOHU_TICK_TRACE): no PSO, root signature or descriptor layout"),
    ("live_words", "words that turn finished speed switches on and off while the game runs (XIAOHU_AT) and count what they did: no PSO, root signature or descriptor layout"),
    ("unseen", "leaves out draws that left no sample when last looked at (XIAOHU_BRAIN_PARTS=unseen): queries of ours and a count at run time, no PSO, root signature or descriptor layout"),
    ("tight_cull", "its own pipelines are never stored. Dense translations keep the console layout for its program hashes, keyed by value in warm_map_fingerprint"),
    ("tight_trial", "runs three small programs of `tight_cull` beside the title's culling until they have shown that they agree: a buffer and pipelines of its own, no title PSO, root signature or blob name changes"),
    ("vis_audit", "bench only: queries of ours round the title's draws (XIAOHU_VIS_AUDIT): no PSO, root signature or descriptor layout"),
    ("bind_watch", "diagnostics: times the calls that bind pipelines while the hitch explainer is on; it changes no PSO, root signature or descriptor layout"),
    ("discard_zero", "decides which pooled discards skip the zero-fill: runtime work, no PSO, root signature or descriptor layout"),
    ("indirect_coalesce", "merges consecutive compatible indirect draws at record time: runtime work, no PSO, root signature or descriptor layout"),
    ("allocators", "D3D12 command allocator pool and reset offloading"),
    ("hairtables", "opt-in snapshots of hair colour table uploads; the pipeline only carries a mark by shader hash"),
    ("refl_calm", "our own passes behind the ray-traced reflections, with pipelines of their own that no blob holds"),
    ("lite_cache", "our own compute passes ahead of the light caches' check, with pipelines of their own that no blob holds"),
    ("refl_record", "diagnostic recorder of the reflections at run time"),
    ("later", "when a texture of the layer's own that could not be made is tried again: run time only"),
    ("freeze", "names what stood while the card held a frame (one log line): clocks and counts at run time, no PSO, root signature or descriptor layout"),
    ("ambient", "ambient stand-in texture runtime tracking"),
    ("amdgen", "AMD GPU generation lookup helper"),
    ("askwhy", "stall diagnostics and GPU hang wait reporting"),
    ("barriers", "runtime resource state transition emission on command lists"),
    ("bufobj", "buffer allocation and GPU address placement, not PSO descriptions"),
    ("cache_space", "cache drive free-space reserve: pauses cache writes, never changes a pipeline or a blob's name"),
    ("capture", "runtime frame capture triggers and PIX/RenderDoc markers"),
    ("cardmem", "VRAM budget and memory pool reporting"),
    ("cardzones", "VRAM heap allocation zone counters and logging"),
    ("commit_pressure", "runtime Windows system-commit headroom sampler for mip and texture-heap trimming"),
    ("constcheck", "diagnostics-only constant buffer content validation"),
    ("copyback", "runtime GPU-to-CPU staging readbacks"),
    ("copystat", "allocation/copy statistics counters"),
    ("cullfirst", "runtime-only classification of dependent culling shader pipelines and their skip guard"),
    ("device", "Xbox D3D12X device COM wrapper; wave min lane count is hashed in warm_map_fingerprint"),
    ("dlss", "upscaler dispatch runtime state, not shader/PSO naming"),
    ("ngxmem", "makes the memory DLSS asks for (XIAOHU_NGX_PRIORITY): runtime allocations, no PSO, root signature or blob name"),
    ("dlss_rr", "opt-in shadows-only DLSS Ray Reconstruction guide capture and runtime timing, not shader/PSO naming"),
    ("dlssfg", "frame generation runtime dispatch state, not shader/PSO naming"),
    ("drawpairs", "diagnostics-only draw pair tracking"),
    ("drivercache", "runtime-only NVIDIA DXCache working-set trimming; memory only, not PSO descriptions"),
    ("dxgi", "DXGI adapter and swapchain helpers"),
    ("fence", "host/title GPU fence wait and signal tracking"),
    ("finals", "present/final-target tracking and shutdown checks"),
    ("frame", "frame counters, pacing, and present hooks"),
    ("gi_fill", "own compute passes (hole fill, speck removal) recorded after the title's GI programs; its pipelines are its own, no title PSO, root signature or blob name changes"),
    ("rests", "leaves out dispatches of a few of the title's programs in frames where their last result holds; no title PSO, root signature or blob name changes"),
    ("light_check", "leaves out indirect dispatches of two of the title's programs by a clock at run time; no title PSO, root signature or blob name changes"),
    ("gi_fresh", "own compute passes (steadies indirect light without history) recorded after the title's GI programs; its pipelines are its own, no title PSO, root signature or blob name changes"),
    ("upscale_mask", "remembers the title's particle mask for the upscalers and runs a compute pass of its own; no title PSO, root signature or blob name changes"),
    ("heapfeed", "runtime descriptor copy batching into GPU heaps"),
    ("heaps", "descriptor heap allocation pools, not descriptor limits in translation"),
    ("hitch", "runtime frame-time hitch diagnostics"),
    ("late", "bench only: names what a late frame waited for (XIAOHU_LATE_FRAMES): no PSO, root signature or descriptor layout"),
    ("hitch_more", "runtime hitch-explainer card, title thread, display, and event telemetry"),
    ("host", "calls `set_host_max_wave`, `set_host_native16`, and `set_host_f32tof16` once at init (captured via `host_uses_wave32()`, `native_f16()`, and `host_f32tof16()` in `shader_cache`) and exposes adapter/driver/capability queries hashed in `warm_map_fingerprint`"),
    ("hostmem", "host-visible upload memory allocator"),
    ("hud_layout", "UI HUD overlay layout metadata"),
    ("hudless", "HUD-less frame capture output routing"),
    ("indirect_batch", "runtime batched GPU copy and check of ExecuteIndirect records in the fed heap, our own compute pipeline"),
    ("indirect_gate", "runtime CPU validation of title-written ExecuteIndirect draw records at submission"),
    ("indirect_prof", "diagnostics-only ExecuteIndirect profiling counters"),
    ("intelgen", "Intel GPU generation lookup and switches; the one that changes root signatures (`XIAOHU_INTEL_SHARED_ROOTS`) is hashed by value in the warm manifest"),
    ("latency", "frame latency marker helpers"),
    ("list", "D3D12 command list recording wrapper and COM state"),
    ("loadwatch", "watches presents for the time no world is on the screen: a log line and a flag, no pipeline description"),
    ("lockzone", "Tracy lock-contention instrumentation helper"),
    ("picturewatch", "counts the title's light draws for a log line and names overlay modules: no PSO, root signature or blob name"),
    ("loopreport", "diagnostics shader loop-limit telemetry buffer and readback"),
    ("made", "runtime created-resource tracking table"),
    ("memory", "title physical/virtual memory mapping bookkeeping"),
    ("mesh_rest", "runtime mesh-draw throttling and diagnostics"),
    ("mips", "streaming mip residency feedback tracking"),
    ("object", "D3D12 COM resource handle wrappers and lifetimes"),
    ("overlay", "debug overlay UI drawing and metrics"),
    ("overlap", "runtime-only recording of direct dispatches as indirect ones on Intel; no pipeline description or shader code"),
    ("pager", "virtual texture/resource page mapping runtime"),
    ("passes", "diagnostics-only render pass boundary counters"),
    ("passrec", "diagnostics-only render pass recording trace"),
    ("perf_flags", "runtime performance trace flags"),
    ("pickwatch", "diagnostics-only shader/view pick watchpoints"),
    ("pieces", "buffer sub-piece placement tracking"),
    ("pix", "PIX marker emission and DLL detection (also hashed via `warm_map_fingerprint`)"),
    ("placedrt", "optional placed render-target heap allocation; resource descriptions are unchanged"),
    ("poolheap", "pooled heap sub-allocator"),
    ("query", "timestamp/occlusion query heap management"),
    ("queue", "command queue submission wrapper"),
    ("queues", "host command queue indices and helpers"),
    ("ray_counters", "which host view of the traced rays' counters a bound replacement gets; runtime descriptors, not PSO descriptions"),
    ("ram_back", "memory given back to Windows once at the start or when commit runs short: run time only, no PSO, root signature or blob name"),
    ("depth_pixel", "which mesh pipelines get the empty pixel program (XIAOHU_DEPTH_ONLY_PIXELS): said by a mark in the pipeline state text that names the blob, and in warm_map_fingerprint"),
    ("rayless_hits", "which of the title's pipelines are neither made nor run with ray tracing off (XIAOHU_RAYLESS_HITS_SKIP): it leaves pipelines out, it changes no PSO, root signature or blob name"),
    ("reflect_fast", "runtime reflection cache helpers"),
    ("regions", "memory region alias tracking"),
    ("replay", "opt-in one-frame compute replay capture and offline replay runner; never changes PSO descriptors, root signatures, or pipeline blob naming"),
    ("residency", "MakeResident / Evict paging manager"),
    ("resident_words", "opt-in interning of descriptor-table words in upload memory: where a table's words live, never a pipeline or a blob's name"),
    ("rt_flags", "ray-tracing acceleration structure build flags and their once-per-set log: no pipeline description"),
    ("safecopy", "diagnostics-only safe buffer copy helpers"),
    ("shadow", "title address shadow table bookkeeping"),
    ("shows", "diagnostics-only descriptor inspection formatting"),
    ("skinstat", "diagnostics-only skinned mesh draw counters"),
    ("slotfree", "deferred view slot recycling across frames in flight"),
    ("slowtrace", "diagnostics-only slow-operation tracing"),
    ("sparse", "tiled/sparse resource page update runtime"),
    ("stall", "CPU/GPU wait and stall telemetry"),
    ("tablefill", "runtime descriptor table population helpers"),
    ("tableslots", "diagnostics-only material slot inspection"),
    ("texevents", "texture lifecycle logging events"),
    ("texheap", "texture allocation heap manager"),
    ("texlevels", "diagnostics-only texture mip level tracking"),
    ("texture", "texture resource creation and view formatting helpers"),
    ("upload_prep", "off-submit-thread upload preparation worker pool: runtime copy/detile work, no PSO, root signature or descriptor layout"),
    ("vram_stock", "dynamic DXGI VRAM stock budget controller: runtime memory headroom accounting, no PSO, root signature or descriptor layout"),
    ("vmcalls", "console VM/guest ABI helper wrappers"),
    ("warp_test_lock", "test-only mutex serializing WARP D3D12 device usage across parallel unit tests"),
    ("watch", "diagnostics-only resource watchpoints"),
    ("wcheap", "write-combined heap ownership and release notifications, not pipeline descriptions"),
];

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn is_test_only_file(rel: &str) -> bool {
    rel.ends_with("/tests.rs")
        || rel.ends_with("_tests.rs")
        || rel.ends_with("_test.rs")
}

fn strip_comments_and_strings(text: &str) -> String {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0;

    let is_ident_char = |b: u8| b.is_ascii_alphanumeric() || b == b'_';

    while i < n {
        // Line comment `// ...`
        if i + 1 < n && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            out.push(' ');
            continue;
        }
        // Nested block comment `/* ... */`
        if i + 1 < n && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < n && depth > 0 {
                if i + 1 < n && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if i + 1 < n && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            out.push(' ');
            continue;
        }
        // Raw string literal: `r#"..."#`, `br#"..."#`, `cr#"..."#`
        let boundary = i == 0 || !is_ident_char(bytes[i - 1]);
        if boundary {
            let prefix_len = if i + 1 < n && (bytes[i] == b'b' || bytes[i] == b'c') && bytes[i + 1] == b'r' {
                Some(2)
            } else if bytes[i] == b'r' {
                Some(1)
            } else {
                None
            };
            if let Some(plen) = prefix_len {
                let mut j = i + plen;
                while j < n && bytes[j] == b'#' {
                    j += 1;
                }
                if j < n && bytes[j] == b'"' {
                    let hashes = j - (i + plen);
                    j += 1;
                    while j < n {
                        if bytes[j] == b'"' && j + 1 + hashes <= n && bytes[j + 1..j + 1 + hashes].iter().all(|&b| b == b'#') {
                            j += 1 + hashes;
                            break;
                        }
                        j += 1;
                    }
                    out.push(' ');
                    i = j;
                    continue;
                }
            }
        }
        // Byte/C/normal string literal `"..."`
        if (boundary && (bytes[i] == b'b' || bytes[i] == b'c') && i + 1 < n && bytes[i + 1] == b'"')
            || bytes[i] == b'"'
        {
            if bytes[i] != b'"' {
                i += 1;
            }
            i += 1;
            while i < n {
                if bytes[i] == b'\\' {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push(' ');
            continue;
        }
        // Character/byte literal `'x'` or `b'x'` or `'\x..'`; leave lifetimes `'a` intact.
        if (boundary && bytes[i] == b'b' && i + 1 < n && bytes[i + 1] == b'\'') || bytes[i] == b'\'' {
            let q = if bytes[i] == b'b' { i + 1 } else { i };
            if q + 1 < n && bytes[q + 1] == b'\\' {
                let mut k = q + 3;
                while k < n && k < q + 12 {
                    if bytes[k] == b'\'' {
                        i = k + 1;
                        out.push(' ');
                        break;
                    }
                    k += 1;
                }
                if k < n && k < q + 12 && bytes[k] == b'\'' {
                    continue;
                }
            } else if q + 2 < n && bytes[q + 2] == b'\'' {
                i = q + 3;
                out.push(' ');
                continue;
            }
        }

        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
enum Tok<'a> {
    Ident(&'a str),
    ColonColon,
    LBrace,
    RBrace,
    Comma,
    Semi,
    Other(char),
}

fn tokenize(s: &str) -> Vec<Tok<'_>> {
    let mut toks = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
        } else if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            toks.push(Tok::Ident(&s[start..i]));
        } else if b == b':' && i + 1 < bytes.len() && bytes[i + 1] == b':' {
            toks.push(Tok::ColonColon);
            i += 2;
        } else {
            let ch = s[i..].chars().next().unwrap();
            i += ch.len_utf8();
            toks.push(match ch {
                '{' => Tok::LBrace,
                '}' => Tok::RBrace,
                ',' => Tok::Comma,
                ';' => Tok::Semi,
                c => Tok::Other(c),
            });
        }
    }
    toks
}

fn module_segments(file_rel: &str) -> Vec<&str> {
    if file_rel == "lib.rs" || file_rel == "main.rs" {
        return Vec::new();
    }
    let mut segs: Vec<&str> = file_rel.split('/').collect();
    if let Some(last) = segs.last_mut() {
        *last = last.strip_suffix(".rs").unwrap_or(last);
    }
    if segs.last() == Some(&"mod") {
        segs.pop();
    }
    segs
}

fn skip_balanced_braces(toks: &[Tok<'_>], pos: &mut usize) {
    if *pos >= toks.len() || toks[*pos] != Tok::LBrace {
        return;
    }
    let mut depth = 0usize;
    while *pos < toks.len() {
        match toks[*pos] {
            Tok::LBrace => depth += 1,
            Tok::RBrace => {
                depth -= 1;
                if depth == 0 {
                    *pos += 1;
                    return;
                }
            }
            _ => {}
        }
        *pos += 1;
    }
}

fn collect_root_suffix(toks: &[Tok<'_>], mut pos: usize, out: &mut BTreeSet<String>) {
    if pos >= toks.len() {
        return;
    }
    match toks[pos] {
        Tok::LBrace => {
            pos += 1;
            let mut expect_head = true;
            while pos < toks.len() {
                match toks[pos] {
                    Tok::RBrace => break,
                    Tok::Comma => {
                        expect_head = true;
                        pos += 1;
                    }
                    Tok::LBrace => {
                        skip_balanced_braces(toks, &mut pos);
                    }
                    Tok::Ident(name) => {
                        if expect_head && name != "self" && name != "super" && name != "crate" {
                            out.insert(name.to_owned());
                            expect_head = false;
                        } else {
                            expect_head = false;
                        }
                        pos += 1;
                    }
                    _ => {
                        expect_head = false;
                        pos += 1;
                    }
                }
            }
        }
        Tok::Ident(name) if name != "self" && name != "super" && name != "crate" => {
            out.insert(name.to_owned());
        }
        _ => {}
    }
}

fn extract_crate_modules_for_file(text: &str, file_rel: &str) -> BTreeSet<String> {
    let clean = strip_comments_and_strings(text);
    let toks = tokenize(&clean);
    let mut cur_mod_path: Vec<&str> = module_segments(file_rel);
    let mut brace_mods: Vec<Option<&str>> = Vec::new();
    let mut mods = BTreeSet::new();

    let mut i = 0;
    while i < toks.len() {
        if toks[i] == Tok::Ident("mod")
            && i + 2 < toks.len()
            && let Tok::Ident(mname) = toks[i + 1]
            && toks[i + 2] == Tok::LBrace
        {
            cur_mod_path.push(mname);
            brace_mods.push(Some(mname));
            i += 3;
            continue;
        }
        if toks[i] == Tok::LBrace {
            brace_mods.push(None);
            i += 1;
            continue;
        }
        if toks[i] == Tok::RBrace {
            if let Some(Some(_)) = brace_mods.pop() {
                cur_mod_path.pop();
            }
            i += 1;
            continue;
        }
        if toks[i] == Tok::Ident("crate") && i + 1 < toks.len() && toks[i + 1] == Tok::ColonColon {
            collect_root_suffix(&toks, i + 2, &mut mods);
            i += 2;
            continue;
        }
        if toks[i] == Tok::Ident("super") && i + 1 < toks.len() && toks[i + 1] == Tok::ColonColon {
            let mut supers = 0usize;
            let mut j = i;
            while j + 1 < toks.len() && toks[j] == Tok::Ident("super") && toks[j + 1] == Tok::ColonColon {
                supers += 1;
                j += 2;
            }
            assert!(
                supers <= cur_mod_path.len(),
                "{file_rel}: `super::` chain depth {supers} exceeds module depth {} ({cur_mod_path:?})",
                cur_mod_path.len()
            );
            let remaining = &cur_mod_path[..cur_mod_path.len() - supers];
            if let Some(&root) = remaining.first() {
                mods.insert(root.to_owned());
            } else {
                collect_root_suffix(&toks, j, &mut mods);
            }
            i = j;
            continue;
        }
        i += 1;
    }
    mods
}

#[test]
fn extract_crate_modules_handles_edge_cases() {
    let grouped = extract_crate_modules_for_file("use crate::{draw, rt::X};", "pipeline/make.rs");
    assert_eq!(grouped, BTreeSet::from(["draw".to_owned(), "rt".to_owned()]));

    let multiline = extract_crate_modules_for_file(
        "use crate::{\n    a::{b, c},\n    d::Item,\n};",
        "pipeline/make.rs",
    );
    assert_eq!(multiline, BTreeSet::from(["a".to_owned(), "d".to_owned()]));

    let spaced = extract_crate_modules_for_file("let _ = crate :: foo :: bar();", "pipeline.rs");
    assert_eq!(spaced, BTreeSet::from(["foo".to_owned()]));

    let ignored_comments_and_strings = extract_crate_modules_for_file(
        "// crate::comment_only\n/// crate::doc_only\n/* nested /* crate::block_nested */ crate::block */\nlet s = \"crate::in_string\";\nlet r = r#\"crate::in_raw\"#;\n",
        "pipeline.rs",
    );
    assert!(ignored_comments_and_strings.is_empty(), "{ignored_comments_and_strings:?}");

    let word_boundary = extract_crate_modules_for_file(
        "use my_crate::x; use notcrate::y;",
        "pipeline.rs",
    );
    assert!(word_boundary.is_empty(), "{word_boundary:?}");

    let super_root = extract_crate_modules_for_file(
        "use super::x; use super::{y, z::W};",
        "pipeline.rs",
    );
    assert_eq!(
        super_root,
        BTreeSet::from(["x".to_owned(), "y".to_owned(), "z".to_owned()])
    );

    let super_sub = extract_crate_modules_for_file("use super::blobs;", "pipeline/make.rs");
    assert_eq!(super_sub, BTreeSet::from(["pipeline".to_owned()]));

    let inline_mod = extract_crate_modules_for_file(
        "#[cfg(test)] mod tests { use super::packed_indices_len; }",
        "bvh.rs",
    );
    assert_eq!(inline_mod, BTreeSet::from(["bvh".to_owned()]));

    let inline_nested_mod = extract_crate_modules_for_file(
        "mod a { mod b { use super::super::super::ext; } }",
        "pipeline.rs",
    );
    assert_eq!(inline_nested_mod, BTreeSet::from(["ext".to_owned()]));

    let subfile_inline_mod = extract_crate_modules_for_file(
        "mod tests { use super::super::make; }",
        "pipeline/created.rs",
    );
    assert_eq!(subfile_inline_mod, BTreeSet::from(["pipeline".to_owned()]));
}

#[test]
fn manifest_pipeline_sources_cover_pipeline_descriptor_and_imports() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let listed: HashMap<&str, &str> = xiaohu_gpu::manifest_pipeline_sources().iter().copied().collect();
    assert_eq!(
        listed.len(),
        xiaohu_gpu::manifest_pipeline_sources().len(),
        "duplicate path in PIPELINE_SOURCES"
    );

    // Validate `NON_DESCRIPTOR_MODULES` entries are unique and documented.
    let mut non_desc: HashMap<&str, &str> = HashMap::new();
    for &(module, why) in NON_DESCRIPTOR_MODULES {
        assert!(!why.trim().is_empty(), "empty justification for `{module}`");
        assert!(
            non_desc.insert(module, why).is_none(),
            "duplicate NON_DESCRIPTOR_MODULES entry `{module}`"
        );
    }

    // Every listed entry exists under `src/` and matches its on-disk content.
    let mut covered_roots = BTreeSet::new();
    for (&rel, &embedded) in &listed {
        let on_disk = std::fs::read_to_string(src.join(rel))
            .unwrap_or_else(|e| panic!("missing source `{rel}`: {e}"));
        assert_eq!(embedded, on_disk, "stale include for `{rel}`");
        let root = rel
            .split('/')
            .next()
            .unwrap()
            .strip_suffix(".rs")
            .unwrap_or_else(|| rel.split('/').next().unwrap());
        covered_roots.insert(root.to_owned());
    }

    // Every non-test `.rs` file under any covered module directory (`pipeline/`, `descriptor/`, etc.) is covered.
    for root in &covered_roots {
        let sub_dir = src.join(root);
        if sub_dir.is_dir() {
            let mut files = Vec::new();
            collect_rs_files(&sub_dir, &mut files);
            files.sort();
            for path in files {
                let rel = path
                    .strip_prefix(&src)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if is_test_only_file(&rel) {
                    continue;
                }
                assert!(
                    listed.contains_key(rel.as_str()),
                    "`{rel}` missing from pipeline manifest PIPELINE_SOURCES"
                );
            }
        }
    }
    assert!(listed.contains_key("pipeline.rs"));
    assert!(listed.contains_key("descriptor.rs"));

    // Transitive BFS over all `PIPELINE_SOURCES`: every `crate::<mod>` / `super::<mod>`
    // referenced must be covered in `PIPELINE_SOURCES` or justified in `NON_DESCRIPTOR_MODULES`.
    let mut visited_files: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = listed
        .keys()
        .filter(|rel| !is_test_only_file(rel))
        .map(|&rel| rel.to_owned())
        .collect();

    while let Some(rel) = queue.pop_front() {
        if !visited_files.insert(rel.clone()) {
            continue;
        }
        let text = listed
            .get(rel.as_str())
            .copied()
            .map(str::to_owned)
            .unwrap_or_else(|| std::fs::read_to_string(src.join(&rel)).unwrap());
        for m in extract_crate_modules_for_file(&text, &rel) {
            if covered_roots.contains(&m) {
                for &cand in listed.keys() {
                    let cand_root = cand
                        .split('/')
                        .next()
                        .unwrap()
                        .strip_suffix(".rs")
                        .unwrap_or_else(|| cand.split('/').next().unwrap());
                    if cand_root == m && !visited_files.contains(cand) && !is_test_only_file(cand) {
                        queue.push_back(cand.to_owned());
                    }
                }
            } else {
                assert!(
                    non_desc.contains_key(m.as_str()),
                    "`{rel}` imports `crate::{m}`, which is neither in PIPELINE_SOURCES nor NON_DESCRIPTOR_MODULES"
                );
            }
        }
    }
}

#[test]
fn translator_setters_are_all_hashed_in_translation_settings() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src, &mut files);
    files.sort();

    let mut setters = BTreeSet::new();
    for path in files {
        let text = std::fs::read_to_string(&path).unwrap();
        let clean = strip_comments_and_strings(&text);
        let toks = tokenize(&clean);
        let mut i = 0;
        while i + 5 < toks.len() {
            if toks[i] == Tok::Ident("xiaohu_shader")
                && toks[i + 1] == Tok::ColonColon
                && toks[i + 2] == Tok::Ident("emit")
                && toks[i + 3] == Tok::ColonColon
                && let Tok::Ident(fn_name) = toks[i + 4]
                && fn_name.starts_with("set_")
            {
                setters.insert(fn_name.to_owned());
            }
            i += 1;
        }
    }

    let expected_getters: HashMap<&str, &str> = HashMap::from([
        ("set_view_heap_limit", "view_heap_limit"),
        ("set_view_title_limit", "view_title_limit"),
        ("set_wave_lane_count_min", "wave_lane_count_min"),
        ("set_host_max_wave", "host_uses_wave32"),
        ("set_host_native16", "native_f16"),
        ("set_host_f32tof16", "host_f32tof16"),
        ("set_host_nvidia", "nvidia_user_zero"),
        ("set_host_is_amd", "host_is_amd"),
        ("set_host_is_amd_gfx12", "amd_scalar_clamp"),
        ("set_host_intel", "host_is_intel"),
        ("set_host_on_wine", "host_on_wine"),
        ("set_ps_keep_waterfall_default", "ps_keep_waterfall_enabled"),
        ("set_emulate_barycentrics", "barycentrics_emulated"),
    ]);
    let blobs_text = std::fs::read_to_string(src.join("pipeline/blobs.rs")).unwrap();
    let blobs_code = strip_comments_and_strings(&blobs_text);
    let fingerprint = blobs_code
        .split_once("fn warm_map_fingerprint()")
        .map(|(_, rest)| rest)
        .expect("warm_map_fingerprint() in pipeline/blobs.rs");
    let (fingerprint, _) = fingerprint
        .split_once("\nstatic WARM_MAP")
        .expect("static WARM_MAP after warm_map_fingerprint() in pipeline/blobs.rs");
    assert!(
        fingerprint.contains("crate::shader_cache::settings_digest()"),
        "`warm_map_fingerprint()` must mix `crate::shader_cache::settings_digest()`"
    );

    let cache_text = std::fs::read_to_string(src.join("shader_cache.rs")).unwrap();
    let cache_code = strip_comments_and_strings(&cache_text);
    let (_, hash) = cache_code
        .split_once("fn hash_settings(")
        .expect("hash_settings() in shader_cache.rs");
    let (hash, _) = hash.split_once("\nfn ").expect("function after hash_settings()");
    let (_, capture) = cache_code
        .split_once("fn with_current_settings<")
        .expect("with_current_settings() in shader_cache.rs");
    let (capture, _) = capture
        .split_once("\npub(crate) fn settings_digest(")
        .expect("settings_digest() in shader_cache.rs");

    for setter in &setters {
        let getter = expected_getters
            .get(setter.as_str())
            .unwrap_or_else(|| panic!("untracked `xiaohu_shader::emit::{setter}` call in xiaohu-gpu"));
        let in_shared = capture.contains(&format!("xiaohu_shader::emit::{getter}()"))
            && hash.contains(&format!("settings.{getter}"));
        let in_manifest = fingerprint.contains(getter);
        assert!(
            in_shared || in_manifest,
            "shared translation settings or `warm_map_fingerprint()` must capture and hash `{getter}` for `{setter}`"
        );
    }
    assert!(
        fingerprint.contains("xiaohu_shader::emit::sites::counted()"),
        "`warm_map_fingerprint()` must capture `xiaohu_shader::emit::sites::counted()`"
    );
}

/// What the translator remembers for the whole process, and how the profile of
/// a digest list (`shader_cache/digest_manifest.rs`) knows it. A translation is
/// a function of the program, of these, of the switches (`xiaohu-shader`'s
/// `tests/switches.rs`) and of the overrides below: with every one of them in
/// the profile, no shader made under another answer can be taken.
const TRANSLATOR_STATE: &[(&str, Option<&str>)] = &[
    // Told by the host: named by the function that answers it.
    ("HOST_MAX_WAVE", Some("effective_wave")),
    ("HOST_MIN_WAVE", Some("wave_lane_count_min")),
    ("HOST_NVIDIA", Some("host_nvidia")),
    ("HOST_IS_AMD", Some("host_is_amd")),
    ("HOST_IS_AMD_GFX12", Some("host_is_amd_gfx12")),
    ("HOST_IS_INTEL", Some("host_is_intel")),
    ("HOST_ON_WINE", Some("host_on_wine")),
    ("HOST_NATIVE16", Some("native_f16")),
    ("HOST_F32TOF16", Some("host_f32tof16")),
    ("EMULATE_BARYCENTRICS", Some("barycentrics_emulated")),
    ("PS_KEEP_WATERFALL_DEFAULT", Some("ps_keep_waterfall_enabled")),
    ("HW_RT_CONFIGURED", Some("hw_rt")),
    ("VIEW_LIMIT", Some("view_heap_limit")),
    ("TITLE_LIMIT", Some("view_title_limit")),
    // Counts for the log, never read by the translation.
    ("AMD_RQ_LANE_GUARD_ATTRS", None),
    ("AMD_RQ_LANE_GUARD_LDS_FENCES", None),
    ("AMD_SCALAR_CLAMP_BUF_SITES", None),
    ("AMD_SCALAR_CLAMP_MEM_SITES", None),
    ("DERIV_LANES_SITES", None),
    ("FLAT_BRANCHES", None),
    ("FLAT_READS", None),
    ("FOLDED_TRANSLATIONS", None),
    ("FP_CLASS_REWRITTEN", None),
    ("HOT_SWAPS", None),
    ("FP_CLASS_SHADERS", None),
    ("FP_CLEAN_SHADERS", None),
    ("FP_CLEAN_SIMPLIFIED", None),
    ("KNOWN_BITS_SHADERS", None),
    ("KNOWN_BITS_SIMPLIFIED", None),
    ("NVIDIA_PROMOTED_ZERO_SITES", None),
    ("PLAIN_BRANCH_REWRITTEN", None),
    ("PLAIN_BRANCH_SHADERS", None),
    ("QUAD_MASK_ZERO_BUILT", None),
    ("ROAD_SAMPLE_GRAD_REWRITES", None),
];

/// Overrides of one translation this crate may ask for: each has cache ids of
/// its own (`host_shader*` in `shader_cache.rs`), and a list names what it holds
/// of them by those ids (`digest_manifest::other_form`).
const TRANSLATION_OVERRIDES: &[&str] = &["with_console_layout", "with_direct_bindings", "with_hw_rt_lift", "with_list_words"];

/// An override whose translation is kept nowhere, neither on disk nor in the shader
/// cache's memory: made anew in each run, by these files alone.
const KEPT_NOWHERE: &[(&str, &[&str])] = &[("with_fused_groups", &["pipeline.rs", "replay/runner.rs"])];

/// The names of the statics at the top level of `text`.
fn top_level_statics(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let line = match line.strip_prefix("pub") {
                Some(rest) => rest.trim_start_matches(|c: char| c != ' ').trim_start(),
                None => line,
            };
            let name = line.strip_prefix("static ")?.trim_start_matches("mut ");
            Some(name.split(':').next()?.trim().to_owned())
        })
        .collect()
}

#[test]
fn top_level_statics_are_found() {
    let text = "static A: AtomicU32 = X;\npub(crate) static B: Y = Z;\npub static C: Y = Z;\n    static INNER: O = P;\nfn static_d() {}\n";
    assert_eq!(top_level_statics(text), ["A", "B", "C"]);
}

#[test]
fn a_digest_lists_profile_knows_all_the_translator_remembers() {
    let gpu = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let shader = Path::new(env!("CARGO_MANIFEST_DIR")).join("../xiaohu-shader/src");
    let mut files = Vec::new();
    collect_rs_files(&shader, &mut files);
    let mut found = BTreeSet::new();
    for path in &files {
        let rel = path.strip_prefix(&shader).unwrap().to_string_lossy().replace('\\', "/");
        // Only tests and the host test runner compile these.
        if rel.ends_with("_tests.rs") || rel == "emit/host.rs" || rel == "emit/validator.rs" {
            continue;
        }
        let text = std::fs::read_to_string(path).unwrap().replace('\r', "");
        found.extend(top_level_statics(&text));
    }
    let named: BTreeSet<String> = TRANSLATOR_STATE.iter().map(|(n, _)| (*n).to_owned()).collect();
    assert_eq!(
        found, named,
        "the translator remembers something else for the whole process (left) than `TRANSLATOR_STATE` says (right): \
         put a fact it translates by into the digest profile and name it here"
    );

    let part = |file: &str, from: &str, to: &str| {
        let code = strip_comments_and_strings(&std::fs::read_to_string(gpu.join(file)).unwrap());
        let (_, rest) = code.split_once(from).unwrap_or_else(|| panic!("no `{from}` in {file}"));
        rest.split_once(to).unwrap_or_else(|| panic!("no `{to}` after `{from}` in {file}")).0.to_owned()
    };
    let profile = part("shader_cache.rs", "fn with_current_settings<", "\nfn build(")
        + &part("shader_cache/digest_manifest.rs", "fn current_profile_settings_digest(", "\nfn ");
    for (state, getter) in TRANSLATOR_STATE {
        if let Some(getter) = getter {
            assert!(profile.contains(&format!("{getter}()")), "`{state}`: the profile does not ask `{getter}()`");
        }
    }

    let mut files = Vec::new();
    collect_rs_files(&gpu, &mut files);
    for path in &files {
        let code = strip_comments_and_strings(&std::fs::read_to_string(path).unwrap());
        let file = path.strip_prefix(&gpu).unwrap().to_string_lossy().replace('\\', "/");
        for (at, _) in code.match_indices("xiaohu_shader::emit::") {
            let call = &code[at + "xiaohu_shader::emit::".len()..];
            let name: String = call.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            if KEPT_NOWHERE.iter().any(|(kept, files)| *kept == name && files.contains(&file.as_str())) {
                // The translator itself, and no function of `shader_cache` between.
                assert!(
                    call[name.len()..].starts_with("(|| xiaohu_shader::emit::translate("),
                    "{file}: `{name}` is translated by something that may keep it"
                );
                continue;
            }
            assert!(
                !name.starts_with("with_") || TRANSLATION_OVERRIDES.contains(&name.as_str()),
                "{}: `{name}` changes a translation; give it cache ids of its own and name it here",
                path.display()
            );
        }
    }
}
