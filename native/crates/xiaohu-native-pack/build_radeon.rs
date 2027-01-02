//! Compiles the forms of our own programs that only the pack for a Radeon has (`src/radeon.rs` chooses among them): `radeon.bin`, all their code,
//! and `radeon.rs`, where each has its own in it.
//!
//! - `careful`: every program that traces rays, with `careful_rays.hlsli` before it, and each branch on a ray's hit kept a branch.
//! - `boxless`: those of them whose rays look for boxes as well as triangles, told that there are none (`without_boxes`). Beside the first, for a switch.
//! - `held`: the program that gathers the indirect light over the frames, in strict floats, with what is no number kept out of the pictures the
//!   next frame reads.
//! - `classic`: three programs of the light probes and the mask of the reflections, as Classic builds them for a Radeon (`shaders/replace` beside
//!   this workspace, "Builds for a Radeon" in its README): plain products, and the few places where an infinity can come up held to a number.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[path = "../../../apps/xiaohu/build_support/dxil_fused.rs"]
#[allow(dead_code, reason = "Classic's own build uses all of it")]
mod dxil_fused;

struct Job {
    name: String,
    form: &'static str,
    from: PathBuf,
    /// The folder its includes lie in.
    beside: PathBuf,
    define: &'static str,
    /// Floats as written: no test for what is no number is taken out. The multiply-adds stay whole all the same (`dxil_fused`).
    strict: bool,
}

const HELD: &str = "34fb51b8a0312e82.compute";
/// What of [`HELD`] goes into a picture of floats that the next frame reads: a word that is no number would stay there, and spread.
const HOLDS: [(&str, &str); 3] = [
    ("float3 diffFinal = diffOut * expCur.y;", "float3 diffFinal = select(isnan(diffOut * expCur.y), 0.0f, diffOut * expCur.y);"),
    ("float3 specFinal = tonemap_inv(tmSpec, tonemapScale) * expCur.y;", "float3 specFinal = tonemap_inv(tmSpec, tonemapScale) * expCur.y; specFinal = select(isnan(specFinal), 0.0f, specFinal);"),
    ("transFinal = transVal * expCur.y;", "transFinal = select(isnan(transVal * expCur.y), 0.0f, transVal * expCur.y);"),
];

const CLASSIC: [&str; 3] = ["2dc364df5d3278b8.compute", "940c2635dc1312f4.compute", "f0c91b4d2578f5bf.compute"];

/// `text` with a branch that stays one wherever a program asks whether its ray hit something: of the query, or of a word it kept the answer in.
fn branches(text: &str) -> String {
    const HIT: &str = ".CommittedStatus() == COMMITTED_TRIANGLE_HIT";
    let is_name = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    let kept: std::collections::BTreeSet<&str> = text.lines().filter_map(|l| l.trim().strip_suffix(";")?.strip_suffix(HIT)?.split_once(" = ")).map(|(word, _)| word).filter(|w| is_name(w)).collect();
    let asks = |line: &str| {
        let asked = line.trim().strip_prefix("if (").and_then(|l| l.strip_suffix(")"));
        asked.is_some_and(|a| kept.contains(a) || a.strip_suffix(HIT).is_some_and(is_name))
    };
    text.lines().map(|l| if asks(l) { l.replacen("if (", "[branch] if (", 1) + "\n" } else { l.to_owned() + "\n" }).collect()
}

/// `text` with an end to each walk along a ray that the title lets go on for 4,294,967,295 hits: 65,536 of them, which no ray meets that is sound. What the
/// title does at its own end it does there.
fn ends(text: &str) -> String {
    let ended = text.replace("_count == 4294967295u)", "_count >= 65536u)");
    assert!(!ended.contains(".Proceed()") || !ended.contains("_count == 4294967295u"), "a walk along a ray without an end");
    ended
}

/// `text` with `!any(isnan(origin)) && !any(isnan(direction))` as the test for a sound ray (`careful_rays.hlsli`), and in how many places.
fn asks_for_more(text: &str) -> (String, usize) {
    const FIRST: &str = "!any(isnan(";
    const THEN: &str = ")) && !any(isnan(";
    let name = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    let (mut out, mut rest, mut places) = (String::with_capacity(text.len()), text, 0);
    while let Some((before, behind)) = rest.split_once(FIRST) {
        out += before;
        let both = behind.split_once(THEN).filter(|(origin, _)| name(origin)).and_then(|(origin, more)| {
            let (direction, more) = more.split_once("))")?;
            name(direction).then_some((origin, direction, more))
        });
        if let Some((origin, direction, more)) = both {
            out += &format!("careful_is_sound({origin}, {direction})");
            (rest, places) = (more, places + 1);
        } else {
            out += FIRST;
            rest = behind;
        }
    }
    (out + rest, places)
}

/// `text` with each of its queries told to pass over boxes, and how many had not been told. Direct3D then shows it none ("ray traversals done via `myRayQuery`
/// will not enumerate procedural primitives", DirectX-Specs, Raytracing.md, RayQuery), and AMD's compiler leaves the code for them out of the walk. What a
/// ray hits stays: no program here ever takes a box for a hit, and the game's structures have none.
fn without_boxes(text: &str) -> (String, usize) {
    const QUERY: &str = "RayQuery<";
    const TOLD: &str = "RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES";
    assert!(!text.contains("CommitProceduralPrimitiveHit") && !text.contains("RAY_FLAG_SKIP_TRIANGLES"), "a program that wants boxes");
    let (mut out, mut rest, mut untold) = (String::with_capacity(text.len()), text, 0);
    while let Some((before, behind)) = rest.split_once(QUERY) {
        let (flags, more) = behind.split_once('>').expect("the flags of a query");
        out += &format!("{before}{QUERY}{flags}");
        if !flags.contains(TOLD) {
            out += &format!(" | {TOLD}");
            untold += 1;
        }
        out.push('>');
        rest = more;
    }
    (out + rest, untold)
}

/// A program with rays as [`careful`] has it, without boxes, and in how many places that is something else. The one query that stands in a file several
/// share is changed in a copy of that file: the file itself is for the other cards' programs, too.
fn boxless(job: &Job) -> (String, usize) {
    const SHARED: &str = "#include \"trace_shadow_rays.hlsli\"\n";
    let text = careful(&read(&job.from));
    let whole = if text.contains(SHARED) { text.replacen(SHARED, &(read(&job.beside.join("trace_shadow_rays.hlsli")) + "\n"), 1) } else { text };
    without_boxes(&whole)
}

fn read(from: &Path) -> String {
    std::fs::read_to_string(from).unwrap_or_else(|e| panic!("{}: {e}", from.display()))
}

fn careful(text: &str) -> String {
    // (What the ray programs count for a log: nobody binds a place for that here.)
    let kept: String = text.lines().filter(|l| !l.trim_start().starts_with("rt_counts.") && !l.contains("rt_counts : register(u252")).map(|l| l.to_owned() + "\n").collect();
    // (Where the program looks at each of its rays for a NaN itself, that place takes the whole test, and no ray is looked at twice.)
    let (asked, places) = asks_for_more(&kept);
    let (define, kept) = if places > 0 && places == kept.matches(".TraceRayInline(").count() { ("#define CAREFUL_ASKED_BEFORE\n", asked) } else { ("", kept) };
    define.to_owned() + "#include \"careful_rays.hlsli\"\n" + &ends(&branches(&kept))
}

fn source(job: &Job) -> String {
    let text = read(&job.from);
    match job.form {
        "careful" => careful(&text),
        "boxless" => boxless(job).0,
        "held" => HOLDS.iter().fold(text, |text, (old, new)| {
            assert_eq!(text.matches(old).count(), 1, "{}: `{old}`", job.name);
            text.replace(old, new)
        }),
        _ => text,
    }
}

fn compile(dxc: &Path, out: &Path, job: &Job) -> Result<(), String> {
    let (source_at, to) = (out.join(format!("{}.{}.hlsl", job.name, job.form)), out.join(format!("{}.{}.dxil", job.name, job.form)));
    std::fs::write(&source_at, source(job)).map_err(|e| format!("{}: {e}", source_at.display()))?;
    let mut run = Command::new(dxc);
    run.args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect", "-Qstrip_debug"]).arg(job.define);
    if job.strict {
        run.arg("-Gis");
    }
    if job.form == "classic" {
        run.arg("-DXIAOHU_RADEON_FLOATS");
    }
    let run = run.arg("-I").arg(&job.beside).arg(&source_at).arg("-Fo").arg(&to).output().map_err(|e| format!("{}: {e}; name the compiler in DXC", dxc.display()))?;
    if !run.status.success() {
        return Err(format!("{} ({}): {}", job.name, job.form, String::from_utf8_lossy(&run.stderr)));
    }
    if job.strict {
        let whole = std::fs::read(&to).map_err(|e| e.to_string()).and_then(|code| dxil_fused::without_precise(&code)).and_then(|(code, _)| std::fs::write(&to, code).map_err(|e| e.to_string()));
        whole.map_err(|e| format!("{} ({}): {e}", job.name, job.form))?;
    }
    Ok(())
}

/// `root`: the base's own programs (`shaders/replace` of this workspace).
pub fn main(dxc: &Path, root: &Path, out: &Path) {
    let classic = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../shaders/replace");
    println!("cargo:rerun-if-changed={}", classic.display());
    let mut names: Vec<String> = std::fs::read_dir(root).expect("shaders/replace").flatten().filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".views")?.to_owned())).collect();
    names.sort();
    let base = |name: &str, form, strict| Job {
        name: name.to_owned(),
        form,
        from: root.join(format!("{name}.hlsl")),
        beside: root.to_owned(),
        define: "-DXIAOHU_NATIVE_VIEW_HEAP_SIZE=1000000u",
        strict,
    };
    let mut jobs: Vec<Job> = names.iter().map(|name| base(name, "careful", false)).collect();
    let look_for_boxes: Vec<Job> = names.iter().map(|name| base(name, "boxless", false)).filter(|job| boxless(job).1 != 0).collect();
    jobs.extend(look_for_boxes);
    jobs.push(base(HELD, "held", true));
    jobs.extend(CLASSIC.iter().map(|name| Job {
        name: (*name).to_owned(),
        form: "classic",
        from: classic.join(format!("{name}.hlsl")),
        beside: classic.clone(),
        define: "-DXIAOHU_VIEW_HEAP_SIZE=1000000u",
        strict: true,
    }));
    let (next, failed) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some(job) = jobs.get(next.fetch_add(1, Relaxed)) {
                    if let Err(why) = compile(dxc, out, job) {
                        failed.lock().unwrap().push(why);
                    }
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    assert!(failed.is_empty(), "our programs for a Radeon:\n{}", failed.join("\n"));

    let (mut all, mut list) = (Vec::<u8>::new(), String::from("fn forms(all: &'static [u8]) -> Vec<Form> {\n    vec![\n"));
    for job in &jobs {
        let code = std::fs::read(out.join(format!("{}.{}.dxil", job.name, job.form))).expect("a compiled program");
        let from = all.len();
        all.extend(&code);
        let hash = job.name.split('.').next().expect("a hash");
        list += &format!("        Form {{ hash: 0x{hash}, kind: Kind::{}, code: &all[{from}..{}] }},\n", ["Careful", "Boxless", "Held", "Classic"][["careful", "boxless", "held", "classic"].iter().position(|f| *f == job.form).expect("a form")], all.len());
    }
    list += "    ]\n}\n";
    std::fs::write(out.join("radeon.bin"), &all).expect("our programs for a Radeon");
    std::fs::write(out.join("radeon.rs"), list).expect("the list of our programs for a Radeon");
    quick(dxc, out);
}

/// The programs of `shaders/radeon`, which take their views from the registers the translation has them in: `radeon_quick.rs`, where each has its code and
/// the list of those registers (the `.tabled` beside it).
fn quick(dxc: &Path, out: &Path) {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/radeon");
    println!("cargo:rerun-if-changed={}", folder.display());
    let mut names: Vec<String> = std::fs::read_dir(&folder).expect("shaders/radeon").flatten().filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".compute.hlsl")?.to_owned())).collect();
    names.sort();
    let mut list = String::from("static QUICK: &[Quick] = &[\n");
    for hash in &names {
        let from = folder.join(format!("{hash}.compute.hlsl"));
        let registers = folder.join(format!("{hash}.compute.tabled"));
        let to = out.join(format!("{hash}.quick.dxil"));
        let run = Command::new(dxc)
            .args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect", "-Qstrip_debug"])
            .arg(&from)
            .arg("-Fo")
            .arg(&to)
            .output()
            .unwrap_or_else(|e| panic!("{}: {e}; name the compiler in DXC", dxc.display()));
        assert!(run.status.success(), "{hash} (quick): {}", String::from_utf8_lossy(&run.stderr));
        list += &format!("    Quick {{ hash: 0x{hash}, registers: include_str!({registers:?}), code: include_bytes!({to:?}) }},\n");
    }
    list += "];\n";
    std::fs::write(out.join("radeon_quick.rs"), list).expect("the list of the quick programs");
}
