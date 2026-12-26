//! Mesh groups that are hidden in this very frame, and that the title's own
//! test lets through (`XIAOHU_SKIP_HIDDEN`, or `XIAOHU_BRAIN_PARTS=tight`; off).
//!
//! Licensed under GPL-3.0-or-later.
//!
//! The title draws its depth prepass, makes a depth pyramid of it, and at the
//! begin of each phase of the g-buffer a program of its own tests every mesh
//! group against that pyramid and writes the draws' counts. The test is safe
//! but loose: it puts a cube round the group's bounding sphere and takes the
//! cube's nearest corner (up to 1.7 radii in front of the middle) and the
//! rectangle of its eight corners, and it keeps every group that reaches over
//! the edge of the picture.
//!
//! This part binds a program of ours in the place of the two most used of
//! those programs (`tight_cull.hlsl`): the same inputs, outputs and other
//! tests, but the sphere's exact outline and exact nearest depth. It is not a
//! pass more: the title's own dispatch runs it, with the title's bindings, root
//! signature and barriers. Nothing is added to a frame, no query, no wait, no
//! copy, and nothing is carried over from another frame, so nothing can come
//! into view late.
//!
//! What it rests on is what the title's test rests on: that a group lies in its
//! sphere, and that the pyramid is of the camera the test is given. The cube
//! forgives more there than the sphere does (leaves in the wind). That is what
//! `XIAOHU_TIGHT_CHECK=1` is for: the title's test decides, everything is
//! drawn, and in one frame of [`EVERY`] the samples of each draw are held
//! against what ours would have kept of it.
//!
//! Neither is bound before it has shown, beside the title's own and without
//! touching anything of the title's, that it reads what that reads
//! (`crate::tight_trial`). `XIAOHU_TIGHT_CHECK=trial` stops there.
//!
//! In a cutscene, a menu and Photo Mode the title's own programs run.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;
use xiaohu_shader::RootType;
use xiaohu_shader::emit::{HostShader, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, USER_GROUP_BASE};

use crate::host::HostList;
use crate::pipeline::host::HostPipeline;
use crate::tight_trial::Ledger;

/// The groups of single objects: props, houses, cars, distant buildings.
const OBJECTS: u8 = 1;
/// The groups of what the title draws in batches: trees, plants, the distant city.
const BATCHES: u8 = 2;
/// Bit of [`NOW`]: the title's test decides, ours is counted.
const CHECKS: u8 = 4;

/// Bit of [`NOW`]: trials alone, nothing is bound for the title's.
const STAYS: u8 = 8;

/// The forms of `tight_cull.hlsl`, by their number there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    /// The closer test in the title's place.
    Real = 0,
    /// The title's test decides, ours is counted in the draws' records.
    Check = 1,
    /// What it would keep goes into a buffer of ours (`crate::tight_trial`), and
    /// what stands before and behind that.
    Trial = 2,
    Before = 3,
    Compare = 4,
}
const FORMS: usize = 5;

pub(crate) struct Program {
    /// First 16 digits of the title program's hash.
    pub(crate) hash: u64,
    bit: u8,
    pub(crate) name: &'static str,
    /// Ours, by [`Form`].
    code: [&'static [u8]; FORMS],
    /// Where it reads its user data: (index, root parameter, dword).
    user: &'static [(u32, RootType, u8, u32)],
}

pub(crate) static PROGRAMS: [Program; 2] = [
    Program {
        hash: 0x3b47_1c12_2be7_9b3e,
        bit: OBJECTS,
        name: "objects",
        code: [
            include_bytes!("tight_cull/objects-real.dxil"),
            include_bytes!("tight_cull/objects-check.dxil"),
            include_bytes!("tight_cull/objects-trial.dxil"),
            include_bytes!("tight_cull/objects-before.dxil"),
            include_bytes!("tight_cull/objects-compare.dxil"),
        ],
        user: &[
            (4, RootType::Table, 0, 0),
            (5, RootType::Constants, 1, 0),
            (6, RootType::Constants, 1, 1),
            (8, RootType::Other(USER_GROUP_BASE), 0, 0),
        ],
    },
    Program {
        hash: 0x4fb4_1636_9fc5_0b6e,
        bit: BATCHES,
        name: "batches",
        code: [
            include_bytes!("tight_cull/batches-real.dxil"),
            include_bytes!("tight_cull/batches-check.dxil"),
            include_bytes!("tight_cull/batches-trial.dxil"),
            include_bytes!("tight_cull/batches-before.dxil"),
            include_bytes!("tight_cull/batches-compare.dxil"),
        ],
        user: &[
            (4, RootType::Table, 0, 0),
            (5, RootType::Constants, 1, 0),
            (6, RootType::Constants, 1, 1),
            (9, RootType::Other(USER_GROUP_BASE), 0, 0),
        ],
    },
];

// ---------------------------------------------------------------- the switches

const UNREAD: u8 = u8::MAX;
/// [`OBJECTS`], [`BATCHES`] or both.
static WHERE: AtomicU8 = AtomicU8::new(UNREAD);
/// 0: no; 1: the check; 2: no further than the trials.
static CHECK: AtomicU8 = AtomicU8::new(UNREAD);

fn parse_where(text: &str) -> Option<u8> {
    match xiaohu_core::switch::unquoted(text).trim() {
        "objects" => Some(OBJECTS),
        "batches" => Some(BATCHES),
        "all" => Some(OBJECTS | BATCHES),
        _ => None,
    }
}

fn said(names: [&str; 2]) -> Option<String> {
    names
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
}

fn places() -> u8 {
    let now = WHERE.load(Relaxed);
    if now != UNREAD {
        return now;
    }
    let read = said(["XIAOHU_TIGHT_WHERE", "VICTORY_TIGHT_WHERE"]).map_or(OBJECTS, |text| {
        parse_where(&text).unwrap_or_else(|| {
            tracing::warn!(
                "XIAOHU_TIGHT_WHERE: {text:?} is none of objects, batches and all; objects"
            );
            OBJECTS
        })
    });
    let _ = WHERE.compare_exchange(UNREAD, read, Relaxed, Relaxed);
    WHERE.load(Relaxed)
}

fn parse_check(text: &str) -> Option<u8> {
    let text = xiaohu_core::switch::unquoted(text).trim();
    if text.eq_ignore_ascii_case("trial") {
        return Some(2);
    }
    xiaohu_core::switch::on_off(text).map(u8::from)
}

fn check() -> u8 {
    let now = CHECK.load(Relaxed);
    if now != UNREAD {
        return now;
    }
    // (Not understood: no further than the trials.)
    let read = said(["XIAOHU_TIGHT_CHECK", "VICTORY_TIGHT_CHECK"])
        .map_or(0, |text| parse_check(&text).unwrap_or(2));
    let _ = CHECK.compare_exchange(UNREAD, read, Relaxed, Relaxed);
    CHECK.load(Relaxed)
}

/// A step of the frame plan (`crate::frameplan`): `tight_check=1|0|trial` and
/// `tight_where=objects|batches|all`. False: not known.
pub(crate) fn ask_word(what: &str, value: &str) -> bool {
    match what {
        "tight_check" => {
            let Some(check) = parse_check(value) else {
                return false;
            };
            CHECK.store(check, Relaxed);
        }
        "tight_where" => {
            let Some(places) = parse_where(value) else {
                return false;
            };
            WHERE.store(places, Relaxed);
        }
        _ => return false,
    }
    true
}

// ------------------------------------------------------------------ the frame

/// Whose programs are ours in what is recorded now; 0: all the title's. A list
/// that is recorded across the change is right with either: a dispatch and the
/// draws that read its counts know nothing of the test behind them.
static NOW: AtomicU8 = AtomicU8::new(0);
/// Frames since the last report: with ours, all the title's own way.
static FRAMES: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
/// Dispatches bound with ours, by [`PROGRAMS`]; and those that would have been, but
/// whose pipeline is not (yet) there.
static BOUND: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static MISSED: AtomicU32 = AtomicU32::new(0);

const fn word(open: bool, places: u8, check: u8) -> u8 {
    if !open || places == 0 {
        return 0;
    }
    match check {
        0 => places,
        1 => places | CHECKS,
        _ => places | STAYS,
    }
}

/// The title's render thread begins frame `begun`, behind the brain's decision
/// (`crate::turns::frame_begins`).
pub(crate) fn frame_begins(begun: u64) {
    if !crate::brain::tight() {
        if NOW.load(Relaxed) != 0 {
            NOW.store(0, Relaxed);
            LOOKED.off();
            crate::tight_trial::frame_begins(begun, false);
        }
        return;
    }
    let open = crate::moment::guard() == Some(0) && !crate::turns::full_rate();
    let now = word(open, places(), check());
    NOW.store(now, Relaxed);
    let bound = (0..PROGRAMS.len()).any(|i| wants(now, i) && crate::tight_trial::proven(i));
    if bound && now & (CHECKS | STAYS) == 0 {
        // For those who judge the picture and the cutscenes.
        crate::brain_marks::set_on(begun);
    }
    FRAMES[usize::from(now == 0)].fetch_add(1, Relaxed);
    look_at_frame(begun, bound && now & CHECKS != 0);
    let tries = (0..PROGRAMS.len()).any(|i| wants(now, i) && !crate::tight_trial::proven(i));
    crate::tight_trial::frame_begins(begun, tries);
}

/// Whether program `which` is among those of `now`.
fn wants(now: u8, which: usize) -> bool {
    now & PROGRAMS[which].bit != 0
}

/// Whether program `which` is asked for in what is recorded now.
pub(crate) fn wanted(which: usize) -> bool {
    wants(NOW.load(Relaxed), which)
}

/// Whether a dispatch recorded now is asked about.
#[inline(always)]
pub(crate) fn now() -> bool {
    NOW.load(Relaxed) != 0
}

// -------------------------------------------------------------- the pipelines

struct Made {
    pso: ID3D12PipelineState,
    /// The title pipeline's root signature, held so that its address stays its own.
    root: ID3D12RootSignature,
}
// SAFETY: pipelines and root signatures do not change once made, and are counted
// across threads.
unsafe impl Send for Made {}
// SAFETY: as above.
unsafe impl Sync for Made {}

/// By program and [`Form`]. `None` inside: it cannot be made.
static MADE: [[OnceLock<Option<Made>>; FORMS]; 2] =
    [const { [const { OnceLock::new() }; FORMS] }; 2];
static ASKED: [[AtomicBool; FORMS]; 2] = [const { [const { AtomicBool::new(false) }; FORMS] }; 2];

/// The pipeline a dispatch of `p` is bound with instead of its own; none: its own.
#[inline(never)]
pub(crate) fn pipeline(p: &HostPipeline) -> Option<&'static ID3D12PipelineState> {
    let now = NOW.load(Relaxed);
    let hash = p.stages.first()?.shader.hash_u64;
    let which = PROGRAMS.iter().position(|q| q.hash == hash)?;
    if !wants(now, which) || now & STAYS != 0 || !crate::tight_trial::proven(which) {
        return None;
    }
    let form = bound_form(now, which)?;
    let ours = made(which, form, p);
    let count = if ours.is_some() {
        &BOUND[which]
    } else {
        &MISSED
    };
    count.fetch_add(1, Relaxed);
    ours
}

/// The form program `which` is bound in, for its turn in `now`. The check writes the
/// fourth word of the title's records. Those of single objects lie in buffers that
/// nobody but the title's culls, the program that sets all four words again and the
/// draws' arguments touch (seen in a recorded frame). Those of batches lie in its
/// graphics heap among what other programs read and write: not checked so, the
/// title's own stays.
fn bound_form(now: u8, which: usize) -> Option<Form> {
    if now & CHECKS == 0 {
        Some(Form::Real)
    } else {
        (PROGRAMS[which].bit == OBJECTS).then_some(Form::Check)
    }
}

/// Program `which` in form `form`, for a dispatch of the title's `p`; made if it is
/// not there yet. None: not (yet) for this one.
pub(crate) fn made(
    which: usize,
    form: Form,
    p: &HostPipeline,
) -> Option<&'static ID3D12PipelineState> {
    let Some(made) = MADE[which][form as usize].get() else {
        make(which, form, p);
        return None;
    };
    // (A pipeline of the title's made anew can have another root signature: then
    // what is bound to it is not what ours was made for.)
    made.as_ref()
        .filter(|m| m.root.as_raw() == p.root.as_raw())
        .map(|m| &m.pso)
}

/// The view heap `tight_cull.hlsl` is made for: its null slot, the null slot that
/// ends the title's, and the raw view of the title's heap.
const HEAP: [u32; 3] = [999_999, 606_782, 606_783];

/// The first dwords of the user data are the trial's (`tight_cull.hlsl`, `ud[0]`).
pub(crate) const OURS: u32 = 4;

/// Whether the translation of the title's program is given what ours reads, where
/// ours reads it. Switches of the translator can move or pack it.
fn fits(
    program: &Program,
    host: &HostShader,
    replaced: bool,
    heap: [u32; 3],
) -> Result<(), &'static str> {
    if heap != HEAP {
        return Err("the view heap has another size");
    }
    if replaced {
        return Err("it has a replacement");
    }
    if host.packed_shifts {
        return Err("its table words are packed (XIAOHU_DIRECT_BINDINGS)");
    }
    if !host.promoted_cbvs.is_empty() || !host.promoted_srvs.is_empty() {
        return Err("some of its views are bound to its root (XIAOHU_DIRECT_BINDINGS)");
    }
    if ![SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES]
        .iter()
        .all(|slot| host.root_srvs.contains(slot))
    {
        return Err("it does not read its views through lists");
    }
    let there = |&(index, root, slot, dword): &(u32, RootType, u8, u32)| {
        host.user_data.iter().any(|u| {
            u.index == index
                && u.root == root
                && (matches!(root, RootType::Other(_)) || (u.slot == slot && u.dword == dword))
        })
    };
    if !program.user.iter().all(there) {
        return Err("its user data lies elsewhere");
    }
    if host.user_data.iter().any(|u| u.index < OURS) {
        return Err("it reads the user data the trial puts its own into");
    }
    Ok(())
}

/// Makes a pipeline of ours on a thread of its own, once: the title's program runs
/// until it is there.
#[cold]
fn make(which: usize, form: Form, p: &HostPipeline) {
    if ASKED[which][form as usize].swap(true, Relaxed) {
        return;
    }
    let program = &PROGRAMS[which];
    let slot = &MADE[which][form as usize];
    let Some(stage) = p.stages.first() else {
        return;
    };
    let translated = stage.translated();
    let heap = [
        xiaohu_shader::emit::view_heap_limit(),
        xiaohu_shader::emit::view_title_limit(),
        xiaohu_shader::emit::heap_view_slot(),
    ];
    if let Err(why) = fits(program, &translated.host, translated.replaced, heap) {
        tracing::warn!(
            "tight cull: the title's own program culls {}: {why}",
            program.name
        );
        let _ = slot.set(None);
        return;
    }
    struct Root(ID3D12RootSignature);
    // SAFETY: a root signature does not change once made, and is counted across threads.
    unsafe impl Send for Root {}
    let root = Root(p.root.clone());
    let spawned = std::thread::Builder::new()
        .name("xiaohu-tight-cull".into())
        .spawn(move || {
            let root = root;
            let start = std::time::Instant::now();
            let made = create(&root.0, program.code[form as usize]);
            match &made {
                Ok(_) => tracing::info!(
                    ms = start.elapsed().as_millis() as u64,
                    ?form,
                    "tight cull: the program for {} is made",
                    program.name
                ),
                Err(error) => {
                    tracing::warn!(%error, "tight cull: the title's own program culls {}", program.name);
                }
            }
            let _ = slot.set(made.ok().map(|pso| Made { pso, root: root.0 }));
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "tight cull: no thread to make a program on");
        let _ = slot.set(None);
    }
}

fn create(root: &ID3D12RootSignature, code: &[u8]) -> windows::core::Result<ID3D12PipelineState> {
    let host = crate::host::host().ok_or_else(windows::core::Error::empty)?;
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: a borrowed pointer the description does not release; `root` outlives it.
        pRootSignature: unsafe { std::mem::transmute_copy(root) },
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: code.as_ptr().cast(),
            BytecodeLength: code.len(),
        },
        ..Default::default()
    };
    // SAFETY: a live device, root signature and code.
    let pso: ID3D12PipelineState = unsafe { host.device.CreateComputePipelineState(&desc) }?;
    crate::host::name(&pso, || "layer: tight cull".to_owned());
    Ok(pso)
}

// ------------------------------------------------------------------ the check

/// In the check, one frame of so many is looked at.
const EVERY: u64 = 30;
/// The most draws looked at in a frame.
const MOST: usize = 4096;
/// A draw's record: groups, 1, 1, and the word our check writes.
const RECORD: usize = 16;

/// The queries and what is read back of one looked-at frame. There are two, used in
/// turn, each only when all lists of its last frame are over (`Ledger`).
struct Looks {
    samples: ID3D12QueryHeap,
    /// [`MOST`] counts of samples, then as many records.
    back: ID3D12Resource,
    at: *const u8,
}
// SAFETY: made once, only the card writes it; the pointer is of a buffer that stays
// mapped, and is read when the card is done with it.
unsafe impl Send for Looks {}
// SAFETY: as above.
unsafe impl Sync for Looks {}

static LOOKS: [OnceLock<Option<Looks>>; 2] = [const { OnceLock::new() }; 2];
/// Whose lists use them. (A read of a set, too, only behind it.)
pub(crate) static LOOKED: Ledger<MOST> = Ledger::new();
static SUMS: Mutex<Sums> = Mutex::new(Sums::NONE);

/// What the looks said since the last report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sums {
    frames: u32,
    /// Draws whose groups all went through a program of ours.
    draws: u64,
    /// Their groups, and those ours would keep.
    groups: u64,
    kept: u64,
    /// Draws ours would leave nothing of.
    gone: u64,
    /// Of those, the ones that left samples after all, and how many.
    mistakes: u64,
    samples: u64,
    most: u64,
}

impl Sums {
    const NONE: Self = Self {
        frames: 0,
        draws: 0,
        groups: 0,
        kept: 0,
        gone: 0,
        mistakes: 0,
        samples: 0,
        most: 0,
    };

    /// One draw: its samples, its groups and the word beside them.
    fn add(&mut self, samples: u64, groups: u32, beside: u32) {
        let (title, ours) = (beside >> 16, beside & 0xffff);
        // Others write counts too (bodies, the groups of a full list): a draw they had
        // a part in says nothing of ours.
        if groups == 0 || title != groups {
            return;
        }
        self.draws += 1;
        self.groups += u64::from(groups);
        self.kept += u64::from(ours);
        if ours == 0 {
            self.gone += 1;
            if samples != 0 {
                self.mistakes += 1;
                self.samples += samples;
                self.most = self.most.max(samples);
            }
        }
    }
}

fn make_looks() -> Option<Looks> {
    let device = &crate::host::host()?.device;
    let made = || -> windows::core::Result<Looks> {
        let desc = D3D12_QUERY_HEAP_DESC {
            Type: D3D12_QUERY_HEAP_TYPE_OCCLUSION,
            Count: MOST as u32,
            NodeMask: 0,
        };
        let readback = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let buffer = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: (MOST * (8 + RECORD)) as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut samples: Option<ID3D12QueryHeap> = None;
        let mut back: Option<ID3D12Resource> = None;
        let mut at = std::ptr::null_mut();
        // SAFETY: plain object creation; a read-back buffer may stay mapped.
        unsafe {
            device.CreateQueryHeap(&desc, &mut samples)?;
            device.CreateCommittedResource(
                &readback,
                D3D12_HEAP_FLAG_NONE,
                &buffer,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut back,
            )?;
            let back = back.ok_or_else(windows::core::Error::empty)?;
            back.Map(0, None, Some(&mut at))?;
            Ok(Looks {
                samples: samples.ok_or_else(windows::core::Error::empty)?,
                back,
                at: at.cast_const().cast(),
            })
        }
    };
    match made() {
        Ok(looks) if !looks.at.is_null() => Some(looks),
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(%error, "tight cull: no queries for the check; nothing is counted");
            None
        }
    }
}

/// Frame `begun` begins: whether its draws are looked at, and with what.
fn look_at_frame(begun: u64, check: bool) {
    LOOKED.off();
    if !check || !begun.is_multiple_of(EVERY) {
        return;
    }
    let set = (begun / EVERY % 2) as usize;
    let Some(looks) = LOOKS[set].get_or_init(make_looks).as_ref() else {
        return;
    };
    let Some(landed) = LOOKED.settled(set) else {
        // Its lists are under way: nothing is looked at in this frame.
        return;
    };
    let mut sums = SUMS.lock().unwrap_or_else(|e| e.into_inner());
    let mut any = false;
    for (i, _) in landed {
        // SAFETY: both lie in the mapped buffer; the list that wrote them has landed, and
        // no other has this place.
        let (samples, record) = unsafe {
            (
                looks.at.cast::<u64>().add(i).read_volatile(),
                looks
                    .at
                    .add(MOST * 8 + i * RECORD)
                    .cast::<[u32; RECORD / 4]>()
                    .read_volatile(),
            )
        };
        sums.add(samples, record[0], record[3]);
        any = true;
    }
    sums.frames += u32::from(any);
    drop(sums);
    LOOKED.begins(set);
}

/// A look under way: which of [`LOOKS`], and its place there.
pub(crate) type Look = Option<(usize, usize)>;

/// Right before an indirect call of kind `kind` with `max` records is recorded
/// into `list`; `counted`: the title gives it a count.
#[inline(always)]
pub(crate) fn look_begins(list: &HostList, (kind, max): (u32, u32), counted: bool) -> Look {
    if !LOOKED.on() || kind != 10 || max != 1 || counted {
        return None;
    }
    look(list)
}

#[cold]
fn look(list: &HostList) -> Look {
    if list.is_compute() || list.queries().open() || crate::vis_audit::now() || crate::unseen::now()
    {
        return None;
    }
    let (set, place) = LOOKED.takes()?;
    list.tight.note(true, (set, place));
    let looks = LOOKS[set].get()?.as_ref()?;
    // SAFETY: an open list and our heap; no other query of the kind is open on it, and
    // nobody else has this place.
    unsafe {
        list.list
            .BeginQuery(&looks.samples, D3D12_QUERY_TYPE_OCCLUSION, place as u32);
    }
    Some((set, place))
}

/// Right behind that call; `record`: the title's own arguments, as the card holds
/// them, and where in them the draw's begin.
#[inline(always)]
pub(crate) fn look_ends(list: &HostList, look: Look, record: (&ID3D12Resource, u64)) {
    if let Some(look) = look {
        end(list, look, record);
    }
}

#[cold]
fn end(list: &HostList, (set, place): (usize, usize), (arguments, at): (&ID3D12Resource, u64)) {
    let Some(looks) = LOOKS[set].get().and_then(Option::as_ref) else {
        return;
    };
    let to = (MOST * 8 + place * RECORD) as u64;
    let query = place as u32;
    // SAFETY: a live buffer.
    let whole = at + RECORD as u64 <= unsafe { arguments.GetDesc() }.Width;
    crate::barriers::drop_covered::work(list);
    // SAFETY: an open list; the query was begun on it, the read-back buffer is ours, and
    // the place in it nobody else's.
    unsafe {
        list.list
            .EndQuery(&looks.samples, D3D12_QUERY_TYPE_OCCLUSION, query);
        list.list.ResolveQueryData(
            &looks.samples,
            D3D12_QUERY_TYPE_OCCLUSION,
            query,
            1,
            &looks.back,
            place as u64 * 8,
        );
    }
    if !whole {
        // Three words at the end of a buffer: not a record of the culling.
        return;
    }
    crate::barriers::copy_buffers_before(list, &[arguments], &[]);
    // SAFETY: as above; the arguments are kept alive by the list, and the record lies in
    // them.
    unsafe {
        list.list
            .CopyBufferRegion(&looks.back, to, arguments, at, RECORD as u64);
    }
    crate::barriers::dirty_stages::mark_copy(list);
    crate::barriers::copy_buffers_after(list, &[arguments], &[]);
    LOOKED.recorded((set, place), 1);
}

// ----------------------------------------------------------------- the report

fn line(sums: &Sums) -> String {
    let per = |n: u64| n / u64::from(sums.frames.max(1));
    let percent = 100.0 * (sums.groups - sums.kept) as f64 / sums.groups.max(1) as f64;
    format!(
        "tight cull: CHECK, everything is drawn; a frame, over {} looked at: {} draws with {} mesh groups went through \
         ours, which would leave out {percent:.1} % of the groups and {} draws whole; of these seen after all: {} in all, \
         {} samples, {} in one draw at most",
        sums.frames,
        per(sums.draws),
        per(sums.groups),
        per(sums.gone),
        sums.mistakes,
        sums.samples,
        sums.most,
    )
}

/// Every five seconds, with the other lines (`crate::host`).
pub(crate) fn report() {
    let [ours, own] = [&FRAMES[0], &FRAMES[1]].map(|n| n.swap(0, Relaxed));
    if ours == 0 {
        return;
    }
    let bound = [&BOUND[0], &BOUND[1]].map(|n| n.swap(0, Relaxed) / ours);
    tracing::info!(
        "tight cull: {ours} frames, and {own} all the title's own way; dispatches a frame with ours: {} {}, {} {}; \
         without for want of a pipeline: {} in all{}",
        bound[0],
        PROGRAMS[0].name,
        bound[1],
        PROGRAMS[1].name,
        MISSED.swap(0, Relaxed),
        if NOW.load(Relaxed) & STAYS != 0 {
            "; trials alone"
        } else {
            ""
        },
    );
    crate::tight_trial::report();
    let sums = std::mem::take(&mut *SUMS.lock().unwrap_or_else(|e| e.into_inner()));
    if sums.frames != 0 {
        tracing::info!("{}", line(&sums));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xiaohu_shader::HwStage;
    use xiaohu_shader::emit::UserData;

    fn host(program: &Program) -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: Vec::new(),
            user_data: program
                .user
                .iter()
                .map(|&(index, root, slot, dword)| UserData {
                    index,
                    slot,
                    root,
                    dword,
                })
                .collect(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: vec![SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES],
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            packed_shifts: false,
            promoted_cbvs: Vec::new(),
            promoted_srvs: Vec::new(),
        }
    }

    #[test]
    fn the_words_of_the_switches() {
        assert_eq!(parse_where("objects"), Some(OBJECTS));
        assert_eq!(parse_where(" batches "), Some(BATCHES));
        assert_eq!(parse_where("all"), Some(OBJECTS | BATCHES));
        assert_eq!(parse_where("trees"), None);
        assert!(!ask_word("tight_where", "trees"));
        assert!(!ask_word("tight_check", "maybe"));
        assert!(!ask_word("tight", "1"), "the brain's word, not ours");
        assert_eq!(parse_check("1"), Some(1));
        assert_eq!(parse_check("off"), Some(0));
        assert_eq!(parse_check("\"Trial\""), Some(2));
        assert_eq!(parse_check("maybe"), None);
    }

    #[test]
    fn nothing_is_ours_while_the_moment_is_the_titles() {
        assert_eq!(word(false, OBJECTS | BATCHES, 0), 0);
        assert_eq!(word(false, OBJECTS, 1), 0);
        assert_eq!(word(true, 0, 2), 0);
        assert_eq!(word(true, OBJECTS, 0), OBJECTS);
        assert_eq!(word(true, BATCHES, 1), BATCHES | CHECKS);
        assert_eq!(word(true, BATCHES, 2), BATCHES | STAYS);
        assert_eq!((OBJECTS | BATCHES) & (CHECKS | STAYS), 0);
        assert!(wants(OBJECTS | STAYS, 0) && !wants(OBJECTS | STAYS, 1));
        assert_eq!(bound_form(OBJECTS | BATCHES, 1), Some(Form::Real));
        assert_eq!(bound_form(OBJECTS | BATCHES | CHECKS, 0), Some(Form::Check));
        assert_eq!(bound_form(OBJECTS | BATCHES | CHECKS, 1), None);
    }

    /// What hung the card: the programs know the slots of one size of heap only.
    #[test]
    fn the_heap_is_the_one_the_source_is_made_for() {
        let views = crate::descriptor::host::views_for(false);
        // As `crate::descriptor::host::title_end` has it.
        let end = views - (2 + (1 << 17) + (1 << 18));
        assert_eq!(HEAP, [views - 1, end, end + 1]);
        let source = include_str!("tight_cull.hlsl");
        assert!(source.contains("NULL_SLOT = 1000000u - 1u;"));
        assert!(source.contains("TITLE_END = NULL_SLOT - 1u - (1u << 17u) - (1u << 18u);"));
        assert!(source.contains("HEAP_VIEW = TITLE_END + 1u;"));
        // No index goes into the heap that is not held inside it.
        for line in source
            .lines()
            .filter(|l| l.contains("ResourceDescriptorHeap["))
        {
            assert!(
                line.contains("ResourceDescriptorHeap[Held(")
                    || line.contains("ResourceDescriptorHeap[places]"),
                "{line}"
            );
        }
        assert!(source.contains("const uint places = Held("));
        for program in &PROGRAMS {
            let wide = [2_097_151, 1_703_934, 1_703_935];
            assert!(fits(program, &host(program), false, wide).is_err());
            assert!(fits(program, &host(program), false, [0, 0, 1]).is_err());
        }
    }

    #[test]
    fn a_program_that_is_given_something_else_stays_the_titles() {
        for program in &PROGRAMS {
            assert_eq!(fits(program, &host(program), false, HEAP), Ok(()));
            assert!(fits(program, &host(program), true, HEAP).is_err());
            let mut packed = host(program);
            packed.packed_shifts = true;
            assert!(fits(program, &packed, false, HEAP).is_err());
            // One that reads a dword the trial writes.
            let mut early = host(program);
            early.user_data.push(UserData {
                index: 2,
                slot: 0,
                root: RootType::Constants,
                dword: 9,
            });
            assert!(fits(program, &early, false, HEAP).is_err());
            let mut listless = host(program);
            listless.root_srvs.pop();
            assert!(fits(program, &listless, false, HEAP).is_err());
            for i in 0..program.user.len() {
                let mut moved = host(program);
                moved.user_data[i].index += 16;
                assert!(
                    fits(program, &moved, false, HEAP).is_err(),
                    "{} {i}",
                    program.name
                );
            }
        }
    }

    #[test]
    fn the_check_counts_only_draws_that_are_wholly_ours() {
        let mut sums = Sums::default();
        // Empty; and one the title's other culling program wrote.
        sums.add(9, 0, 0);
        sums.add(9, 5, 0);
        // One the two shared.
        sums.add(9, 5, 3 << 16);
        assert_eq!(sums, Sums::NONE);
        // Some of it stays: its samples say nothing.
        sums.add(9, 5, 5 << 16 | 2);
        // All of it goes: rightly, and wrongly.
        sums.add(0, 4, 4 << 16);
        sums.add(7, 1, 1 << 16);
        sums.add(30, 2, 2 << 16);
        assert_eq!(
            sums,
            Sums {
                frames: 0,
                draws: 4,
                groups: 12,
                kept: 2,
                gone: 3,
                mistakes: 2,
                samples: 37,
                most: 30,
            }
        );
        sums.frames = 1;
        let said = line(&sums);
        assert!(
            said.contains("83.3 % of the groups and 3 draws whole"),
            "{said}"
        );
        assert!(
            said.contains("2 in all, 37 samples, 30 in one draw"),
            "{said}"
        );
    }

    /// `tight_cull/build.ps1` must run again after a change of the source.
    #[test]
    fn the_programs_are_made_from_this_source() {
        let hash = include_bytes!("tight_cull.hlsl")
            .iter()
            .filter(|b| **b != b'\r')
            .fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
                (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
            });
        assert_eq!(
            format!("{hash:016x}"),
            include_str!("tight_cull/made-from.txt").trim(),
            "run tight_cull/build.ps1"
        );
        for code in PROGRAMS.iter().flat_map(|p| p.code) {
            assert_eq!(&code[..4], b"DXBC");
            assert_ne!(&code[4..20], [0; 16], "signed");
            assert_eq!(
                u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize,
                code.len()
            );
        }
    }
}
