//! Builds libopus (the reference library of Xiph.Org, BSD-3-Clause; its COPYING beside its sources) from the source
//! folder `XIAOHU_NATIVE_OPUS_SRC` names, by default `third-party/opus-1.5.2` of this workspace (the sources this build
//! compiles, their headers and their licence, as Xiph.Org released them). The float build, as its own CMake makes it, without its DNN parts (no deep PLC, no DRED,
//! no OSCE): the CELT, SILK and Opus sources its `*_sources.mk` name, the x86 fast paths with run-time detection
//! (`OPUS_HAVE_RTCD`, `CPU_INFO_BY_C`): SSE and SSE2 presumed on x86-64 as its CMake does, SSE4.1 and AVX2 asked of
//! the processor at the decoder's making, the AVX2 files compiled with their own flags (MSVC `/arch:AVX2`, else
//! `-mavx2 -mfma -mavx`), so one binary suits every x86-64 processor. Other targets: the plain C build.
//!
//! `XIAOHU_NATIVE_OPUS_FOR_AVX2=1` when it is built (off; to be tried): the common files too are compiled for AVX2, which the program around it needs
//! anyway (`x86-64-v3`). The samples must stay the same to the bit, so a multiplication and an addition are not made one: MSVC is told so at the head of
//! each file (`#pragma fp_contract(off)`, by `/FI`), the others get no FMA at all. The test `the_samples_are_the_same_to_the_bit...` in `src/lib.rs` says
//! whether they did.
//!
//! On x86-64 `celt_decoder.c` is compiled with another name for the library's inverse transform, routed through plain-flag `src/choose.c` to the library's own
//! until it is told to call AVX2+FMA `src/inverse.c`. No source of the library is changed for it.

use std::path::{Path, PathBuf};

/// Says that the common files too are to be compiled for AVX2.
const FOR_AVX2: &str = "XIAOHU_NATIVE_OPUS_FOR_AVX2";

/// A make line's continuation mark.
const BACKSLASH: char = 92 as char;

/// The source names a `*_sources.mk` lists under `var` (`VAR = \ a.c \ b.c`).
fn listed(root: &Path, mk: &str, var: &str) -> Vec<PathBuf> {
    let text = std::fs::read_to_string(root.join(mk)).unwrap_or_else(|e| panic!("libopus: {mk}: {e}"));
    let mut out = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let line = line.trim();
        if !inside {
            if let Some(rest) = line.strip_prefix(var) {
                let rest = rest.trim_start();
                if let Some(rest) = rest.strip_prefix('=') {
                    inside = true;
                    for word in rest.split_whitespace().filter(|w| *w != "\\") {
                        out.push(root.join(word));
                    }
                    if !line.ends_with(BACKSLASH) {
                        inside = false;
                    }
                }
            }
            continue;
        }
        for word in line.split_whitespace().filter(|w| *w != "\\") {
            out.push(root.join(word));
        }
        if !line.ends_with(BACKSLASH) {
            inside = false;
        }
    }
    out
}

fn main() {
    let root = std::env::var_os("XIAOHU_NATIVE_OPUS_SRC").map(PathBuf::from).unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("third-party").join("opus-1.5.2")
    });
    println!("cargo:rerun-if-env-changed=XIAOHU_NATIVE_OPUS_SRC");
    println!("cargo:rerun-if-changed={}", root.display());
    if !root.join("include").join("opus.h").exists() {
        panic!("libopus: no sources at {} (set XIAOHU_NATIVE_OPUS_SRC)", root.display());
    }
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let x86 = arch == "x86_64";

    let mut common: Vec<PathBuf> = Vec::new();
    common.extend(listed(&root, "celt_sources.mk", "CELT_SOURCES"));
    common.extend(listed(&root, "silk_sources.mk", "SILK_SOURCES"));
    common.extend(listed(&root, "silk_sources.mk", "SILK_SOURCES_FLOAT"));
    common.extend(listed(&root, "opus_sources.mk", "OPUS_SOURCES"));
    common.extend(listed(&root, "opus_sources.mk", "OPUS_SOURCES_FLOAT"));
    let mut avx2: Vec<PathBuf> = Vec::new();
    let mut sse41: Vec<PathBuf> = Vec::new();
    if x86 {
        common.extend(listed(&root, "celt_sources.mk", "CELT_SOURCES_X86_RTCD"));
        common.extend(listed(&root, "celt_sources.mk", "CELT_SOURCES_SSE"));
        common.extend(listed(&root, "celt_sources.mk", "CELT_SOURCES_SSE2"));
        common.extend(listed(&root, "silk_sources.mk", "SILK_SOURCES_X86_RTCD"));
        sse41.extend(listed(&root, "celt_sources.mk", "CELT_SOURCES_SSE4_1"));
        sse41.extend(listed(&root, "silk_sources.mk", "SILK_SOURCES_SSE4_1"));
        avx2.extend(listed(&root, "celt_sources.mk", "CELT_SOURCES_AVX2"));
        avx2.extend(listed(&root, "silk_sources.mk", "SILK_SOURCES_AVX2"));
        avx2.extend(listed(&root, "silk_sources.mk", "SILK_SOURCES_FLOAT_AVX2"));
    }
    let setup = |b: &mut cc::Build| {
        b.include(root.join("include"))
            .include(&root)
            .include(root.join("celt"))
            .include(root.join("silk"))
            .include(root.join("silk").join("float"))
            .include(root.join("src"))
            .define("OPUS_BUILD", None)
            .define("USE_ALLOCA", None)
            .define("HAVE_LRINTF", None)
            .define("HAVE_LRINT", None)
            .define("ENABLE_HARDENING", None)
            .warnings(false)
            .opt_level(2);
        if x86 {
            b.define("OPUS_HAVE_RTCD", None)
                .define("CPU_INFO_BY_C", None)
                .define("OPUS_X86_MAY_HAVE_SSE", None)
                .define("OPUS_X86_MAY_HAVE_SSE2", None)
                .define("OPUS_X86_PRESUME_SSE", None)
                .define("OPUS_X86_PRESUME_SSE2", None)
                .define("OPUS_X86_MAY_HAVE_SSE4_1", None)
                .define("OPUS_X86_MAY_HAVE_AVX2", None);
        }
    };
    // MSVC accepts these intrinsics directly. clang-cl (including cargo-xwin)
    // needs the same per-file target feature as clang, even on an MSVC target.
    if !sse41.is_empty() {
        let mut b = cc::Build::new();
        setup(&mut b);
        if msvc && !b.get_compiler().is_like_clang_cl() {
            common.extend(sse41);
        } else {
            b.flag("-msse4.1").files(&sse41).compile("xiaohu_native_opus_sse41");
        }
    }
    let with_avx2 = |b: &mut cc::Build| {
        setup(b);
        if msvc {
            b.flag("/arch:AVX2");
        } else {
            b.flag("-mavx2").flag("-mfma").flag("-mavx");
        }
    };
    if !avx2.is_empty() {
        let mut b = cc::Build::new();
        with_avx2(&mut b);
        b.files(&avx2).compile("xiaohu_native_opus_avx2");
    }
    println!("cargo:rerun-if-env-changed={FOR_AVX2}");
    let for_avx2 = x86 && std::env::var(FOR_AVX2).is_ok_and(|said| said.trim() == "1");
    let exact_head = for_avx2.then(|| {
        let head = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("xiaohu_native_opus_exact.h");
        if msvc {
            std::fs::write(&head, "#pragma fp_contract(off)\n").unwrap_or_else(|e| panic!("libopus: {}: {e}", head.display()));
        }
        head
    });
    let apply_for_avx2 = |b: &mut cc::Build| {
        if let Some(head) = &exact_head {
            if msvc {
                b.flag("/arch:AVX2").flag(&format!("/FI{}", head.display()));
                if b.get_compiler().is_like_clang_cl() {
                    b.flag("/clang:-ffp-contract=off");
                }
            } else {
                b.flag("-mavx2").flag("-mavx").flag("-ffp-contract=off");
            }
        }
    };
    // (Objects of the one library below, for each of them needs something of the other.)
    let mut objects: Vec<PathBuf> = Vec::new();
    if x86 {
        println!("cargo:rerun-if-changed=src/choose.c");
        println!("cargo:rerun-if-changed=src/inverse.c");
        let decoder = root.join("celt").join("celt_decoder.c");
        let before = common.len();
        common.retain(|file| *file != decoder);
        assert_eq!(common.len() + 1, before, "libopus: its list of sources has celt_decoder.c once");
        let mut b = cc::Build::new();
        setup(&mut b);
        apply_for_avx2(&mut b);
        b.define("clt_mdct_backward_c", "xiaohu_mdct_backward").file(&decoder);
        objects.extend(b.compile_intermediates());
        // Plain flags (no AVX2): called on every decode even with XIAOHU_NATIVE_OPUS_FAST=0.
        let mut b = cc::Build::new();
        setup(&mut b);
        b.file("src/choose.c");
        objects.extend(b.compile_intermediates());
        let mut b = cc::Build::new();
        with_avx2(&mut b);
        b.file("src/inverse.c");
        objects.extend(b.compile_intermediates());
    }
    let mut b = cc::Build::new();
    setup(&mut b);
    apply_for_avx2(&mut b);
    if for_avx2 {
        println!("cargo:warning=libopus: its common files are compiled for AVX2 ({FOR_AVX2}=1)");
    }
    b.files(&common).objects(&objects).compile("xiaohu_native_opus");
}
