//! Transitive `Cargo.lock` dependency-closure extractor for scoped cache keys.
//!
//! Parses Cargo v3/v4 lockfiles strictly so only the dependency closure of a
//! target crate (specifically `xiaohu-shader`) enters the scoped cache key,
//! while unrelated workspace crates and their dependencies never bust the
//! cache. Any unrecognized syntax, duplicate package, or ambiguous reference
//! fails closed so a potential build input is never silently dropped.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::OnceLock;

const CARGO_LOCK_BYTES: &[u8] = include_bytes!("../../../../Cargo.lock");
const CLOSURE_DOMAIN: &[u8] = b"xiaohu-lock-closure-v1\n";
const FALLBACK_DOMAIN: &[u8] = b"xiaohu-lock-closure-fallback-raw-v1\n";

/// Result of extracting a crate's transitive dependency closure from `Cargo.lock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LockClosure {
    pub(crate) canonical: String,
    pub(crate) digest: [u8; 32],
    pub(crate) closure_packages: usize,
    pub(crate) total_packages: usize,
}

/// Cached result for `xiaohu-shader` against the compiled-in workspace `Cargo.lock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CachedLockClosure {
    pub(crate) digest: [u8; 32],
    pub(crate) closure_packages: usize,
    pub(crate) total_packages: usize,
    pub(crate) fell_back_to_raw: bool,
}

/// Returns the cached BLAKE3 digest of `xiaohu-shader`'s transitive dependency
/// closure in the workspace `Cargo.lock`. Fails closed to hashing the raw
/// `Cargo.lock` if strict parsing ever fails.
pub(crate) fn xiaohu_shader_lock_closure() -> CachedLockClosure {
    static CACHED: OnceLock<CachedLockClosure> = OnceLock::new();
    *CACHED.get_or_init(|| match std::str::from_utf8(CARGO_LOCK_BYTES) {
        Ok(text) => match extract_crate_closure(text, "xiaohu-shader") {
            Ok(closure) => CachedLockClosure {
                digest: closure.digest,
                closure_packages: closure.closure_packages,
                total_packages: closure.total_packages,
                fell_back_to_raw: false,
            },
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "cache key: Cargo.lock closure parse failed; falling back to full Cargo.lock"
                );
                CachedLockClosure {
                    digest: raw_fallback_digest(CARGO_LOCK_BYTES),
                    closure_packages: 0,
                    total_packages: 0,
                    fell_back_to_raw: true,
                }
            }
        },
        Err(err) => {
            tracing::warn!(
                error = %err,
                "cache key: Cargo.lock is not UTF-8; falling back to full Cargo.lock"
            );
            CachedLockClosure {
                digest: raw_fallback_digest(CARGO_LOCK_BYTES),
                closure_packages: 0,
                total_packages: 0,
                fell_back_to_raw: true,
            }
        }
    })
}

fn raw_fallback_digest(raw: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(FALLBACK_DOMAIN);
    h.update(&(raw.len() as u64).to_le_bytes());
    h.update(raw);
    *h.finalize().as_bytes()
}

fn unquote_toml_str(raw: &str) -> Result<&str, String> {
    let inner = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or_else(|| format!("expected quoted string, got `{raw}`"))?;
    if inner.is_empty() || inner.contains(['"', '\\']) || inner.chars().any(char::is_control) {
        return Err(format!("invalid quoted string `{raw}`"));
    }
    Ok(inner)
}

fn is_lower_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn is_valid_crate_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_valid_version(ver: &str) -> bool {
    if ver.is_empty() || ver.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let (core_and_pre, _build) = ver.split_once('+').unwrap_or((ver, ""));
    let (core, _pre) = core_and_pre.split_once('-').unwrap_or((core_and_pre, ""));
    let mut parts = core.split('.');
    let Some(major) = parts.next() else {
        return false;
    };
    let Some(minor) = parts.next() else {
        return false;
    };
    let Some(patch) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    [major, minor, patch].into_iter().all(|seg| {
        !seg.is_empty()
            && seg.bytes().all(|b| b.is_ascii_digit())
            && (seg == "0" || !seg.starts_with('0'))
            && seg.parse::<u64>().is_ok()
    })
}

type PkgId<'a> = (&'a str, &'a str, &'a str);

/// Parses a Cargo v3/v4 `Cargo.lock` document and extracts the canonical
/// transitive dependency closure of `root_crate` (which must be a local
/// workspace package with no external `source`).
pub(crate) fn extract_crate_closure(
    lock_text: &str,
    root_crate: &str,
) -> Result<LockClosure, String> {
    let mut lines = lock_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .peekable();

    match lines.next() {
        Some("version = 3" | "version = 4") => {}
        Some(other) => return Err(format!("unsupported Cargo.lock header `{other}`")),
        None => return Err("empty Cargo.lock".to_owned()),
    }

    let mut raw_packages: BTreeMap<PkgId<'_>, (&str, Vec<&str>)> = BTreeMap::new();
    let mut lookup: BTreeMap<String, Option<PkgId<'_>>> = BTreeMap::new();

    while let Some(header) = lines.next() {
        if header != "[[package]]" {
            return Err(format!("unexpected Cargo.lock entry `{header}`"));
        }

        let mut name: Option<&str> = None;
        let mut version: Option<&str> = None;
        let mut source: Option<&str> = None;
        let mut checksum: Option<&str> = None;
        let mut deps: Option<Vec<&str>> = None;

        while let Some(&line) = lines.peek() {
            if line == "[[package]]" {
                break;
            }
            lines.next();
            if let Some(rest) = line.strip_prefix("name = ") {
                if name.replace(unquote_toml_str(rest)?).is_some() {
                    return Err("duplicate `name` field in [[package]]".to_owned());
                }
            } else if let Some(rest) = line.strip_prefix("version = ") {
                if version.replace(unquote_toml_str(rest)?).is_some() {
                    return Err("duplicate `version` field in [[package]]".to_owned());
                }
            } else if let Some(rest) = line.strip_prefix("source = ") {
                if source.replace(unquote_toml_str(rest)?).is_some() {
                    return Err("duplicate `source` field in [[package]]".to_owned());
                }
            } else if let Some(rest) = line.strip_prefix("checksum = ") {
                if checksum.replace(unquote_toml_str(rest)?).is_some() {
                    return Err("duplicate `checksum` field in [[package]]".to_owned());
                }
            } else if line == "dependencies = []" {
                if deps.replace(Vec::new()).is_some() {
                    return Err("duplicate `dependencies` field in [[package]]".to_owned());
                }
            } else if line == "dependencies = [" {
                let mut list = Vec::new();
                loop {
                    let dep_line = lines
                        .next()
                        .ok_or_else(|| "unterminated `dependencies` array".to_owned())?;
                    if dep_line == "]" {
                        break;
                    }
                    let stripped = dep_line
                        .strip_suffix(',')
                        .ok_or_else(|| format!("malformed dependency entry `{dep_line}`"))?;
                    list.push(unquote_toml_str(stripped)?);
                }
                if deps.replace(list).is_some() {
                    return Err("duplicate `dependencies` field in [[package]]".to_owned());
                }
            } else {
                return Err(format!("unrecognized Cargo.lock field `{line}`"));
            }
        }

        let name = name.ok_or_else(|| "[[package]] missing `name`".to_owned())?;
        let version = version.ok_or_else(|| format!("package `{name}` missing `version`"))?;
        let source = source.unwrap_or("");
        let checksum = checksum.unwrap_or("");
        let deps = deps.unwrap_or_default();

        if !is_valid_crate_name(name) {
            return Err(format!("invalid package name `{name}`"));
        }
        if !is_valid_version(version) {
            return Err(format!("invalid package version `{version}` for `{name}`"));
        }
        if source.chars().any(char::is_whitespace)
            || !(source.is_empty()
                || source.starts_with("registry+")
                || source.starts_with("git+"))
        {
            return Err(format!("invalid source `{source}` for `{name}`"));
        }
        if source.starts_with("registry+") && checksum.is_empty() {
            return Err(format!("registry package `{name} {version}` missing checksum"));
        }
        if !checksum.is_empty() && !is_lower_hex64(checksum) {
            return Err(format!("invalid checksum `{checksum}` for `{name} {version}`"));
        }

        let id: PkgId<'_> = (name, version, source);
        if raw_packages.insert(id, (checksum, deps)).is_some() {
            return Err(format!("duplicate package `{name} {version}` ({source})"));
        }

        let mut register = |spec: String| {
            lookup
                .entry(spec)
                .and_modify(|slot| *slot = None)
                .or_insert(Some(id));
        };
        register(name.to_owned());
        register(format!("{name} {version}"));
        if !source.is_empty() {
            let base_source = source.split_once('#').map_or(source, |(base, _)| base);
            register(format!("{name} {version} ({base_source})"));
        }
    }

    let total_packages = raw_packages.len();
    let resolve = |spec: &str| -> Result<PkgId<'_>, String> {
        lookup
            .get(spec)
            .copied()
            .flatten()
            .ok_or_else(|| format!("missing or ambiguous Cargo.lock dependency `{spec}`"))
    };

    let root = resolve(root_crate)?;
    if !root.2.is_empty() {
        return Err(format!(
            "expected `{root_crate}` to be a local workspace package, found source `{}`",
            root.2
        ));
    }

    let mut graph: BTreeMap<PkgId<'_>, (&str, BTreeSet<PkgId<'_>>)> = BTreeMap::new();
    for (id, (checksum, raw_deps)) in raw_packages {
        let mut resolved = BTreeSet::new();
        for dep in raw_deps {
            let target = resolve(dep)?;
            if !resolved.insert(target) {
                return Err(format!("duplicate resolved dependency `{dep}` in `{}`", id.0));
            }
        }
        graph.insert(id, (checksum, resolved));
    }

    let mut closure: BTreeSet<PkgId<'_>> = BTreeSet::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if closure.insert(id)
            && let Some((_, edges)) = graph.get(&id)
        {
            stack.extend(edges.iter().copied());
        }
    }

    let mut canonical = String::new();
    for id @ (name, version, source) in &closure {
        let (checksum, edges) = &graph[id];
        let _ = writeln!(canonical, "pkg\t{name}\t{version}\t{source}\t{checksum}");
        for (dn, dv, ds) in edges {
            let _ = writeln!(canonical, "dep\t{dn}\t{dv}\t{ds}");
        }
    }

    let mut hasher = blake3::Hasher::new();
    hasher.update(CLOSURE_DOMAIN);
    hasher.update(canonical.as_bytes());
    let digest = *hasher.finalize().as_bytes();

    Ok(LockClosure {
        canonical,
        digest,
        closure_packages: closure.len(),
        total_packages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_LOCK: &str = r#"# This file is automatically @generated by Cargo.
version = 4

[[package]]
name = "victory"
version = "3.3.10"
dependencies = [
 "clap",
 "xiaohu-shader",
]

[[package]]
name = "clap"
version = "4.6.9"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "1111111111111111111111111111111111111111111111111111111111111111"

[[package]]
name = "xiaohu-shader"
version = "0.1.0"
dependencies = [
 "blake3",
 "zlib-rs",
]

[[package]]
name = "blake3"
version = "1.8.7"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "2222222222222222222222222222222222222222222222222222222222222222"

[[package]]
name = "zlib-rs"
version = "0.6.8"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "3333333333333333333333333333333333333333333333333333333333333333"
"#;

    #[test]
    fn real_workspace_cargo_lock_parses_cleanly_and_excludes_unrelated_crates() {
        let cached = xiaohu_shader_lock_closure();
        assert!(!cached.fell_back_to_raw, "real Cargo.lock must parse without fallback");
        assert!(cached.closure_packages > 0);
        assert!(
            cached.closure_packages < cached.total_packages,
            "closure ({}) must be strictly smaller than full lockfile ({})",
            cached.closure_packages,
            cached.total_packages
        );

        let text = std::str::from_utf8(CARGO_LOCK_BYTES).unwrap();
        let closure = extract_crate_closure(text, "xiaohu-shader").unwrap();
        assert_eq!(closure.digest, cached.digest);
        assert!(closure.canonical.contains("pkg\txiaohu-shader\t"));
        assert!(closure.canonical.contains("pkg\tzlib-rs\t"));
        assert!(closure.canonical.contains("pkg\tblake3\t"));
        assert!(closure.canonical.contains("pkg\txiaohu-core\t"));
        for unrelated in [
            "pkg\tvictory\t",
            "pkg\txiaohu-gpu\t",
            "pkg\txiaohu-hle\t",
            "pkg\txiaohu-game\t",
            "pkg\txiaohu-loader\t",
            "pkg\tclap\t",
            "pkg\ticed-x86\t",
            "pkg\topus-pure\t",
            "pkg\tfast-bcpack\t",
            "pkg\twalkdir\t",
        ] {
            assert!(
                !closure.canonical.contains(unrelated),
                "unrelated crate `{unrelated}` must not enter xiaohu-shader closure"
            );
        }
    }

    #[test]
    fn unrelated_crate_bump_keeps_digest_while_shader_dep_bump_changes_it() {
        let base = extract_crate_closure(SAMPLE_LOCK, "xiaohu-shader").unwrap();
        assert_eq!(base.closure_packages, 3);
        assert_eq!(base.total_packages, 5);

        // App version bump (`3.3.10` -> `3.3.11`) and unrelated crate (`clap`) bump: identical!
        let app_and_clap_bumped = SAMPLE_LOCK
            .replace("3.3.10", "3.3.11")
            .replace("4.6.9", "4.7.0")
            .replace(
                "1111111111111111111111111111111111111111111111111111111111111111",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            );
        let same = extract_crate_closure(&app_and_clap_bumped, "xiaohu-shader").unwrap();
        assert_eq!(same.digest, base.digest);

        // Direct translator dependency (`zlib-rs`) version or checksum bump: MUST change!
        let zlib_bumped = SAMPLE_LOCK.replace("0.6.8", "0.6.9");
        let changed_ver = extract_crate_closure(&zlib_bumped, "xiaohu-shader").unwrap();
        assert_ne!(changed_ver.digest, base.digest);

        let zlib_checksum = SAMPLE_LOCK.replace(
            "3333333333333333333333333333333333333333333333333333333333333333",
            "4444444444444444444444444444444444444444444444444444444444444444",
        );
        let changed_sum = extract_crate_closure(&zlib_checksum, "xiaohu-shader").unwrap();
        assert_ne!(changed_sum.digest, base.digest);
    }

    #[test]
    fn rewiring_dual_version_dependency_edge_changes_digest() {
        let dual_a = r#"version = 4

[[package]]
name = "xiaohu-shader"
version = "0.1.0"
dependencies = [
 "helper 1.0.0",
 "other",
]

[[package]]
name = "other"
version = "0.1.0"
dependencies = [
 "helper 2.0.0",
]

[[package]]
name = "helper"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "1111111111111111111111111111111111111111111111111111111111111111"

[[package]]
name = "helper"
version = "2.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "2222222222222222222222222222222222222222222222222222222222222222"
"#;
        let dual_b = dual_a
            .replace("helper 1.0.0", "HELPER_SWAP")
            .replace("helper 2.0.0", "helper 1.0.0")
            .replace("HELPER_SWAP", "helper 2.0.0");
        let a = extract_crate_closure(dual_a, "xiaohu-shader").unwrap();
        let b = extract_crate_closure(&dual_b, "xiaohu-shader").unwrap();
        assert_eq!(a.closure_packages, b.closure_packages);
        assert_ne!(a.digest, b.digest, "rewired edges must produce distinct digests");
    }

    #[test]
    fn unknown_field_or_unsupported_version_fails_closed() {
        let unknown_field = format!("{SAMPLE_LOCK}\nunknown_key = \"x\"\n");
        assert!(extract_crate_closure(&unknown_field, "xiaohu-shader").is_err());

        let v5 = SAMPLE_LOCK.replace("version = 4", "version = 5");
        assert!(extract_crate_closure(&v5, "xiaohu-shader").is_err());
    }
}
