//! The colour of a presented frame without the title's interface, for
//! frame generation's UI exclusion (DLSS-G's `DLSSG.HUDLess`, FSR's
//! `hudless`): where the interface is drawn into the texture the title
//! presents by one triangle of the interface composite, the texture as it
//! is before that draw is copied into one of our textures in front of it,
//! and the present after the list's submission tags the frame with the
//! copy. Mirrors `victory-gpu`'s `streamline.rs` hudless capture.
//!
//! A copy is recorded by [`before_target_draw`], called from
//! `crate::draw` before a draw into a single colour target with no
//! depth, while a generator that reads it is on ([`wanted`]): the target is one
//! the title presents ([`SHOWN`]) and the draw is the title's interface
//! composite ([`INTERFACE_COMPOSITE`]; `triangle`: one triangle, one
//! instance). One copy a list ([`crate::host::HostList::hudless`]); a
//! list that recorded one has it taken at its submission
//! ([`submitted`], from `crate::host`), and the present of its target
//! ([`presented`], from `crate::dlssfg`) takes the first copy submitted
//! for it since the target's last present attempt. A skipped present
//! discards its target's submitted copies without tagging a frame.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST,
    ID3D12Resource,
};
use windows::core::Interface;

use crate::dlssfg::Generator;
use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;

/// The title's interface composite where the interface is no plane of the
/// present: one triangle that blends the interface target over the
/// frame's colour, the frame's last draw into the texture it presents.
/// The hashes are the shaders' content hashes (`pipeline.rs` `Shader::hash`,
/// blake3's first 16 hex digits), as `victory-gpu` names the same draw.
pub(crate) const INTERFACE_COMPOSITE: [&str; 2] = ["0602c2384acbb3b2", "a78d088fa55aa495"];

static EDITED_FRAME: AtomicU64 = AtomicU64::new(0);
static EDITED_EPOCH: AtomicU64 = AtomicU64::new(0);

pub(crate) fn request(frame: u64, epoch: u64) {
    EDITED_EPOCH.store(epoch, Ordering::Relaxed);
    EDITED_FRAME.store(frame, Ordering::Release);
}

pub(crate) fn requested(frame: u64) -> bool {
    frame != 0 && EDITED_FRAME.load(Ordering::Acquire) == frame
}

pub(crate) fn eligible(frame: u64) -> bool {
    requested(frame) && xiaohu_core::mod_api::VIEW_EPOCH.get().is_some_and(|query| {
        let epoch = query();
        epoch != 0 && epoch == EDITED_EPOCH.load(Ordering::Relaxed)
    })
}

/// Returns `Some((var, off))` for the highest-priority HUDless env var set:
/// `XIAOHU_FG_HUDLESS` > `VICTORY_FG_HUDLESS` > `VICTORY_FRAMEGEN_HUDLESS`.
fn parse_hudless_off(
    xiaohu: Option<&str>,
    victory_fg: Option<&str>,
    victory_framegen: Option<&str>,
) -> Option<(&'static str, bool)> {
    for (var, val) in [
        ("XIAOHU_FG_HUDLESS", xiaohu),
        ("VICTORY_FG_HUDLESS", victory_fg),
        ("VICTORY_FRAMEGEN_HUDLESS", victory_framegen),
    ] {
        let Some(raw) = val.map(str::trim).filter(|v| !v.is_empty()) else { continue };
        let off = xiaohu_core::switch::match_word(raw, &["0", "off", "false", "no"]).is_some();
        return Some((var, off));
    }
    None
}

/// Whether HUD-less interface capture has been explicitly switched off via
/// `XIAOHU_FG_HUDLESS=0`, `VICTORY_FG_HUDLESS=0`, or `VICTORY_FRAMEGEN_HUDLESS=0`.
#[inline]
pub(crate) fn is_off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| {
        let xiaohu = std::env::var("XIAOHU_FG_HUDLESS").ok();
        let v_fg = std::env::var("VICTORY_FG_HUDLESS").ok();
        let v_framegen = std::env::var("VICTORY_FRAMEGEN_HUDLESS").ok();
        let parsed = parse_hudless_off(xiaohu.as_deref(), v_fg.as_deref(), v_framegen.as_deref());
        let off = parsed.is_some_and(|(_, is_off)| is_off);
        if let Some((var, true)) = parsed {
            tracing::info!("Xiaohu hudless: {var}=0, interface capture off");
        }
        off
    })
}

/// Whether `generator` reads the colour without the interface: the vendors' do,
/// the layer's own says so itself ([`crate::mvfg::reads_bare`]).
pub(crate) fn read_by(generator: Generator) -> bool {
    match generator {
        Generator::Dlss | Generator::Fsr => true,
        Generator::Mvfg => crate::mvfg::reads_bare(),
    }
}

/// Whether the layer's own frame generation, making `each` frames to one of the
/// title's with `running`, reads the colour without the interface.
fn read_by_running(each: u32, running: Option<Generator>) -> bool {
    each != 0 && running.is_some_and(read_by)
}

/// Whether draws are looked at for the colour without the interface:
/// frame generation is on (`crate::dlssfg`) with a generator that reads it
/// ([`read_by`]) or Streamline's asks for it, and the capture has not been
/// switched off with `XIAOHU_FG_HUDLESS=0`, `VICTORY_FG_HUDLESS=0`, or
/// `VICTORY_FRAMEGEN_HUDLESS=0` (the escape hatch if the composite detection
/// ever misbehaves on a machine: frame generation then works without UI
/// exclusion).
#[inline]
pub(crate) fn wanted() -> bool {
    !is_off()
        && (read_by_running(crate::dlssfg::generated_each(), crate::dlssfg::running())
            || crate::slfg::title_hudless_now())
}

/// The host textures of the last presents (their addresses): the textures
/// the title presents (it has two, in turn).
static SHOWN: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static SHOWN_NEXT: AtomicU32 = AtomicU32::new(0);

/// A copy of a presented texture taken in front of the interface composite.
pub(crate) struct Copied<T = ID3D12Resource> {
    /// The recording's identifier on the command list.
    pub(crate) id: u64,
    pub(crate) editor_frame: u64,
    /// The host texture copied (its address).
    pub(crate) target: usize,
    /// The colour captured before the interface draw.
    pub(crate) texture: T,
}

/// The copies recorded in lists not submitted yet, and those submitted and
/// not presented yet, in submission order.
static HUD_PENDING: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_SUBMITTED: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Maximum number of textures in the title HUD-less ring.
const HUD_RING_CAP: usize = 4;

/// The textures the copies go to in turn (a present reads one while later
/// lists may already be recorded), with their size and format.
struct HudlessTextures {
    size: [u32; 2],
    format: i32,
    bytes_each: u64,
    textures: Vec<ID3D12Resource>,
}

static HUD_TEXTURES: Mutex<Option<HudlessTextures>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HudlessPick {
    Reuse(usize),
    Grow,
    Full,
}

/// Pure slot picker for the lazily grown title HUD-less ring under
/// `XIAOHU_FG_COMPACT`: reuses the first free slot starting at `start`,
/// grows lazily by one texture up to `cap` when all existing slots are busy,
/// or reports `Full`.
fn pick_hudless_slot(busy: &[bool], cap: usize, start: usize) -> HudlessPick {
    let n = busy.len();
    for i in 0..n {
        let pick = (start + i) % n;
        if !busy[pick] {
            return HudlessPick::Reuse(pick);
        }
    }
    if n < cap {
        HudlessPick::Grow
    } else {
        HudlessPick::Full
    }
}

/// Pure retention mask for compacting `HUD_TEXTURES` under `XIAOHU_FG_COMPACT`:
/// keeps every busy slot plus up to `keep_idle` idle spares (1 under active
/// FG pressure, 0 when HUD-less capture is no longer wanted).
fn plan_hudless_trim(busy: &[bool], keep_idle: usize) -> Vec<bool> {
    let mut kept_idle = 0usize;
    busy.iter()
        .map(|&is_busy| {
            if is_busy {
                true
            } else if kept_idle < keep_idle {
                kept_idle += 1;
                true
            } else {
                false
            }
        })
        .collect()
}

/// Compacts idle title HUD-less textures under `XIAOHU_FG_COMPACT`:
/// - When `!wanted()`, retires all idle slots (`keep_idle = 0`).
/// - When `wanted() && under_pressure`, trims idle slots down to 1 spare.
pub(crate) fn compact_under_pressure(under_pressure: bool) {
    if !crate::perf_flags::fg_compact() {
        return;
    }
    let active = wanted();
    if active && !under_pressure {
        return;
    }
    let keep_idle = if active { 1 } else { 0 };
    let (evicted, bytes) = {
        let Ok(mut slot) = HUD_TEXTURES.try_lock() else {
            return;
        };
        let Some(ring) = slot.as_mut() else {
            return;
        };
        if ring.textures.len() <= keep_idle {
            return;
        }
        let pending = lock(&HUD_PENDING);
        let submitted = lock(&HUD_SUBMITTED);
        let busy_flags: Vec<bool> = ring
            .textures
            .iter()
            .map(|t| {
                let at = t.as_raw() as usize;
                pending
                    .iter()
                    .chain(submitted.iter())
                    .any(|c| c.texture.as_raw() as usize == at)
            })
            .collect();
        drop((pending, submitted));
        let keep = plan_hudless_trim(&busy_flags, keep_idle);
        if keep.iter().all(|&k| k) {
            return;
        }
        let bytes_each = ring.bytes_each;
        let mut kept = Vec::with_capacity(ring.textures.len());
        let mut out = Vec::new();
        for (tex, k) in ring.textures.drain(..).zip(keep) {
            if k {
                kept.push(tex);
            } else {
                out.push(tex);
            }
        }
        let reclaimed = bytes_each.saturating_mul(out.len() as u64);
        if kept.is_empty() {
            *slot = None;
        } else {
            ring.textures = kept;
        }
        (out, reclaimed)
    };
    if !evicted.is_empty() {
        crate::host::retire(evicted);
        let reason = if active {
            "title_hudless_pressure"
        } else {
            "title_hudless_inactive"
        };
        crate::dlssfg::note_fg_compact_saved(reason, bytes);
    }
}

// Since the last line about it (every ten seconds): copies recorded,
// presents tagged with one, presents with frame generation on that had
// none, composite draws, those after a copy in their list, draws of other
// pipelines into a presented texture, copies with no free texture.
static HUD_COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const HUD_COPIES: usize = 0;
const HUD_TAGGED: usize = 1;
const HUD_MISSING: usize = 2;
const HUD_COMPOSITES: usize = 3;
const HUD_AGAIN: usize = 4;
const HUD_OTHERS: usize = 5;
const HUD_BUSY: usize = 6;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the card's time in the copy [`before_target_draw`] records goes
/// under (`crate::cardzones`): the draw behind it takes a mark of its own.
pub(crate) const CARD_COPY: &str =
    "layer: frame generation's copy of the colour without the interface";

/// Before a draw of `pipeline` into `target` alone (no depth), with frame
/// generation: if `target` is a texture the title presents and the draw is
/// the title's interface composite ([`INTERFACE_COMPOSITE`]; `triangle`:
/// one triangle, one instance), the target as it is now, the frame
/// without the interface, is copied into a texture of ours, recorded into
/// `list` in front of the draw; the present after the list's submission
/// takes it as the colour without the interface. One copy a list. Other
/// pipelines that draw into a presented texture are named in the log once
/// each with their shader hashes: the interface is in the copy if one of
/// them draws it before the composite, and the hashes say whether the
/// composite's are [`INTERFACE_COMPOSITE`]'s.
pub(crate) fn before_target_draw(
    list: &HostList, target: This, pipeline: &HostPipeline, triangle: bool, editor_frame: u64, resume_draw_zone: impl FnOnce(),
) {
    let Some(texture) = crate::resource::host_resource(target) else { return };
    let shown = texture.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == shown) {
        return;
    }
    let composite =
        triangle && INTERFACE_COMPOSITE.iter().all(|hash| pipeline.stages.iter().any(|s| s.shader.hash == *hash));
    if !composite {
        HUD_COUNTS[HUD_OTHERS].fetch_add(1, Ordering::Relaxed);
        static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        let key = std::ptr::from_ref(pipeline) as usize;
        let mut seen = lock(&SEEN);
        if !seen.contains(&key) && seen.len() < 24 {
            seen.push(key);
            let hashes: Vec<&str> = pipeline.stages.iter().map(|s| s.shader.hash.as_str()).collect();
            tracing::info!(
                pipeline = %pipeline.name,
                state = %pipeline.state_str(),
                triangle,
                hashes = ?hashes,
                after_the_copy_in_its_list = list.hudless() != 0,
                "frame generation: this pipeline draws into the texture the title presents (the scene's \
                 composite does; an interface drawn here before the interface composite would be in the \
                 colour without the interface)"
            );
        }
        return;
    }
    HUD_COUNTS[HUD_COMPOSITES].fetch_add(1, Ordering::Relaxed);
    if list.hudless() != 0 {
        HUD_COUNTS[HUD_AGAIN].fetch_add(1, Ordering::Relaxed);
        return;
    }
    let id = HUD_NEXT_ID.fetch_add(1, Ordering::Relaxed) + 1;
    // The target's host copy and the layout it is in at this point of the
    // list's recording: the copy's barriers bracket from and back to it.
    let Some(host_texture) = crate::resource::host_copy(target) else { return };
    let Some(layout) = list.layout_now(&host_texture) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "frame generation: the presented texture has more than one subresource; no colour without \
                 the interface is copied for it (said once)"
            );
        }
        return;
    };
    let Some(copy) = hudless_texture(texture, id) else { return };
    crate::cardzones::own(list, CARD_COPY);
    crate::indirect_coalesce::flush(list);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_copy(list);
    // Draw preparation already bound the graphics pipeline. Only change the
    // target layout around the copy, leaving its bindings ready for the draw.
    let [to, back] = crate::barriers::around(texture, crate::barriers::WHOLE, layout, crate::barriers::ACCESS_COPY_SOURCE);
    crate::barriers::record_textures(&list.list, std::slice::from_ref(&to));
    // SAFETY: an open list; the source is in a copy-source layout in it,
    // ours is a copy's destination; same size, one level, formats of one
    // family.
    unsafe { list.list.CopyResource(&copy, texture) };
    crate::barriers::record_textures(&list.list, std::slice::from_ref(&back));
    resume_draw_zone();
    list.keep(&copy);
    // The host copy outlives the title's release of its resource until the
    // list has run.
    list.hold(Box::new(host_texture));
    let mut pending = lock(&HUD_PENDING);
    pending.retain(|c| id.saturating_sub(c.id) < 16);
    pending.push(Copied { id, editor_frame, target: shown, texture: copy });
    drop(pending);
    list.mark_hudless(id);
    HUD_COUNTS[HUD_COPIES].fetch_add(1, Ordering::Relaxed);
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        // SAFETY: a live texture.
        let desc = unsafe { texture.GetDesc() };
        tracing::info!(
            width = desc.Width,
            height = desc.Height,
            format = desc.Format.0,
            pipeline = %pipeline.name,
            state = %pipeline.state_str(),
            "frame generation: the colour without the interface is copied in front of the title's \
             interface composite (first time)"
        );
    }
}

/// One of the four textures the colour without the interface is copied to
/// (the first of them, from `id` on, that no pending or submitted copy
/// still names), made like `target` in the swap chain's format; `None` if
/// `target` is no plain 2D texture of a format that is shown, or all four
/// are in use.
fn hudless_texture(target: &ID3D12Resource, id: u64) -> Option<ID3D12Resource> {
    // SAFETY: a live texture.
    let desc = unsafe { target.GetDesc() };
    let plain = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1;
    let format = crate::host::swap_format(desc.Format).filter(|_| plain);
    let Some(format) = format else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                format = desc.Format.0,
                levels = desc.MipLevels,
                samples = desc.SampleDesc.Count,
                "frame generation: the presented texture cannot be copied for the colour without the \
                 interface; none is tagged (said once)"
            );
        }
        return None;
    };
    let size = [desc.Width as u32, desc.Height];
    let compact = crate::perf_flags::fg_compact();
    let mut ours = desc;
    ours.Format = format;
    ours.Flags = D3D12_RESOURCE_FLAG_NONE;
    ours.Alignment = 0;
    let mut replaced: Option<(Vec<ID3D12Resource>, u64)> = None;
    let picked = {
        let mut slot = lock(&HUD_TEXTURES);
        if slot.as_ref().is_none_or(|t| t.size != size || t.format != format.0) {
            if let Some(old) = slot.take() {
                let bytes = old.bytes_each.saturating_mul(old.textures.len() as u64);
                replaced = Some((old.textures, bytes));
            }
            let bytes_each = crate::dlssfg::texture_alloc_bytes(&ours);
            let initial_count = if compact { 1 } else { HUD_RING_CAP };
            let textures = (0..initial_count)
                .map(|_| crate::dlssfg::texture(&ours, D3D12_RESOURCE_STATE_COPY_DEST))
                .collect::<Option<Vec<_>>>();
            let Some(textures) = textures else {
                drop(slot);
                if let Some((old, bytes)) = replaced {
                    crate::host::retire(old);
                    if compact {
                        crate::dlssfg::note_fg_compact_saved("title_hudless_mismatch", bytes);
                    }
                }
                return None;
            };
            *slot = Some(HudlessTextures { size, format: format.0, bytes_each, textures });
        }
        let ring = slot.as_mut()?;
        // A texture a copy still to be presented names is not written over.
        let busy_flags: Vec<bool> = {
            let pending = lock(&HUD_PENDING);
            let submitted = lock(&HUD_SUBMITTED);
            ring.textures
                .iter()
                .map(|t| {
                    let at = t.as_raw() as usize;
                    pending
                        .iter()
                        .chain(submitted.iter())
                        .any(|c| c.texture.as_raw() as usize == at)
                })
                .collect()
        };
        match pick_hudless_slot(&busy_flags, HUD_RING_CAP, id as usize) {
            HudlessPick::Reuse(pick) => Some(ring.textures[pick].clone()),
            HudlessPick::Grow => {
                let made = crate::dlssfg::texture(&ours, D3D12_RESOURCE_STATE_COPY_DEST)?;
                ring.textures.push(made.clone());
                Some(made)
            }
            HudlessPick::Full => {
                HUD_COUNTS[HUD_BUSY].fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    };
    if let Some((old, bytes)) = replaced {
        crate::host::retire(old);
        if compact {
            crate::dlssfg::note_fg_compact_saved("title_hudless_mismatch", bytes);
        }
    }
    picked
}

/// A host list that recorded copy `id` of the colour without the interface
/// is submitted (in submission order, before the present that follows it).
pub(crate) fn submitted(id: u64) {
    if id == 0 {
        return;
    }
    // Same lock order as hudless_texture: pending, then submitted.
    let mut pending = lock(&HUD_PENDING);
    let mut submitted = lock(&HUD_SUBMITTED);
    submit_copy(&mut pending, &mut submitted, id);
}

/// Move a recorded copy to the end of the bounded submission queue.
pub(crate) fn submit_copy<T>(pending: &mut Vec<Copied<T>>, submitted: &mut Vec<Copied<T>>, id: u64) {
    if let Some(i) = pending.iter().position(|c| c.id == id) {
        let copied = pending.swap_remove(i);
        if submitted.len() >= 8 {
            submitted.remove(0);
        }
        submitted.push(copied);
    }
}

/// Remove just this target's copies, in order, for release outside the queue lock.
pub(crate) fn discard_submitted_for_target<T>(submitted: &mut Vec<Copied<T>>, target: usize) -> Vec<Copied<T>> {
    submitted.extract_if(.., |c| c.target == target).collect()
}

/// A skipped frame never reaches `presented`. Retire its submitted colours
/// without registering the target as shown or consuming pending recordings.
pub(crate) fn discard_skipped_present(shown: &ID3D12Resource) {
    let discarded = {
        let mut submitted = lock(&HUD_SUBMITTED);
        discard_submitted_for_target(&mut submitted, shown.as_raw() as usize)
    };
    drop(discarded);
}

/// Take the first submitted colour matching `target` (and optional `editor_frame`)
/// and return any duplicates for release after unlocking.
pub(crate) fn take_presented_copy_for<T>(
    submitted: &mut Vec<Copied<T>>,
    target: usize,
    editor_frame: Option<u64>,
) -> (Option<T>, Vec<Copied<T>>) {
    let mut matched = None;
    let mut extras = Vec::new();
    for c in submitted.extract_if(.., |c| c.target == target) {
        if matched.is_none() && editor_frame.is_none_or(|f| c.editor_frame == f) {
            matched = Some(c.texture);
        } else {
            extras.push(c);
        }
    }
    (matched, extras)
}

/// Take the first submitted colour and return any duplicates for release after unlocking.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn take_presented_copy<T>(
    submitted: &mut Vec<Copied<T>>,
    target: usize,
) -> (Option<T>, Vec<Copied<T>>) {
    take_presented_copy_for(submitted, target, None)
}

/// At a present of host texture `shown`: it is one the title presents
/// ([`SHOWN`]), and the first copy of it submitted since its last present,
/// if any, is the frame's colour without the interface. Called for every
/// present, frame generation or not: a copy is never left for a later
/// frame's present to take.
pub(crate) fn presented(shown: &ID3D12Resource, editor_frame: Option<u64>) -> Option<ID3D12Resource> {
    let shown_addr = shown.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == shown_addr) {
        SHOWN[SHOWN_NEXT.fetch_add(1, Ordering::Relaxed) as usize % SHOWN.len()].store(shown_addr, Ordering::Relaxed);
    }
    let (first, duplicates) = take_presented_copy_for(&mut lock(&HUD_SUBMITTED), shown_addr, editor_frame);
    drop(duplicates);
    if first.is_some() {
        HUD_COUNTS[HUD_TAGGED].fetch_add(1, Ordering::Relaxed);
    } else if wanted() {
        HUD_COUNTS[HUD_MISSING].fetch_add(1, Ordering::Relaxed);
    }
    // Every ten seconds: where the copies stand.
    static REPORT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut report = lock(&REPORT);
    let now = std::time::Instant::now();
    if report.is_none_or(|last| now.duration_since(last) >= std::time::Duration::from_secs(10)) {
        *report = Some(now);
        drop(report);
        let take = |n: usize| HUD_COUNTS[n].swap(0, Ordering::Relaxed);
        tracing::debug!(
            copies = take(HUD_COPIES),
            tagged = take(HUD_TAGGED),
            missing = take(HUD_MISSING),
            composites = take(HUD_COMPOSITES),
            again = take(HUD_AGAIN),
            others = take(HUD_OTHERS),
            busy = take(HUD_BUSY),
            "frame generation: hudless copies, last ten seconds"
        );
    }
    first
}

/// Releases the HUD-less capture textures once nothing reads them any more
/// (frame generation off, or a generator that does not) and no pending or
/// submitted copies still reference them.
pub(crate) fn reclaim_idle_textures() {
    if wanted() {
        return;
    }
    let Ok(mut slot) = HUD_TEXTURES.try_lock() else { return };
    if slot.is_none() {
        return;
    }
    let Ok(pending) = HUD_PENDING.try_lock() else { return };
    let Ok(submitted) = HUD_SUBMITTED.try_lock() else { return };
    if !pending.is_empty() || !submitted.is_empty() {
        return;
    }
    let old = slot.take();
    drop((submitted, pending, slot));
    if let Some(old) = old {
        crate::host::retire_references(old.textures);
    }
}

#[cfg(test)]
#[test]
fn editor_capture_expires_with_the_frame() {
    request(836, 17);
    assert!(requested(836));
    assert!(!requested(837));
    assert!(!requested(0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hudless_env_aliases_and_precedence() {
        assert_eq!(parse_hudless_off(None, None, None), None);
        assert_eq!(parse_hudless_off(Some("0"), None, None), Some(("XIAOHU_FG_HUDLESS", true)));
        assert_eq!(parse_hudless_off(None, Some("off"), None), Some(("VICTORY_FG_HUDLESS", true)));
        assert_eq!(parse_hudless_off(None, None, Some("0")), Some(("VICTORY_FRAMEGEN_HUDLESS", true)));
        // XIAOHU_FG_HUDLESS=1 overrides VICTORY_FG_HUDLESS=0.
        assert_eq!(parse_hudless_off(Some("1"), Some("0"), Some("0")), Some(("XIAOHU_FG_HUDLESS", false)));
        // VICTORY_FG_HUDLESS=1 overrides VICTORY_FRAMEGEN_HUDLESS=0.
        assert_eq!(parse_hudless_off(None, Some("1"), Some("0")), Some(("VICTORY_FG_HUDLESS", false)));
    }

    /// Run with `cargo test -p xiaohu-gpu --lib --locked -- --ignored --exact hudless::tests::discard_on_hardware`.
    #[test]
    #[ignore = "requires a hardware D3D12 device"]
    fn discard_on_hardware() {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4,
        };

        crate::host::alone_in_process::alone(module_path!(), "discard_on_hardware", &[], || {
            let adapter = crate::host::host().and_then(|host| {
                // SAFETY: query the live device's adapter through a local DXGI factory.
                unsafe {
                    CreateDXGIFactory1::<IDXGIFactory4>().ok()?
                        .EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid()).ok()?
                        .GetDesc1().ok()
                }
            });
            let Some(card) = adapter.filter(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0) else {
                eprintln!("skipped: no host GPU here");
                return;
            };
            println!("hudless: {}", String::from_utf16_lossy(&card.Description).trim_end_matches('\0'));
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 16,
                Height: 16,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let make = || crate::dlssfg::texture(&desc, D3D12_RESOURCE_STATE_COPY_DEST).expect("test texture");
            let (a, b, copy_b, future) = (make(), make(), make(), make());
            let record = |id, target: &ID3D12Resource, texture| Copied {
                id,
                editor_frame: 0,
                target: target.as_raw() as usize,
                texture,
            };
            let recordings = [
                record(20, &a, make()),
                record(21, &b, copy_b.clone()),
                record(22, &a, future.clone()),
                record(23, &a, make()),
            ];
            lock(&HUD_PENDING).extend(recordings);
            for id in [20, 21, 23] {
                submitted(id);
            }
            let queued = || lock(&HUD_SUBMITTED).iter().map(|c| c.id).collect::<Vec<_>>();
            assert_eq!(queued(), [20, 21, 23]);
            let stats = || HUD_COUNTS.each_ref().map(|n| n.load(Ordering::Relaxed));
            let shown = || (SHOWN_NEXT.load(Ordering::Relaxed), SHOWN.each_ref().map(|s| s.load(Ordering::Relaxed)));
            let before = (stats(), shown());
            discard_skipped_present(&a);
            assert_eq!((stats(), shown()), before);
            assert_eq!(queued(), [21]);
            assert_eq!(presented(&a, None), None);
            assert_eq!(presented(&b, None), Some(copy_b));
            submitted(22);
            assert_eq!(presented(&a, None), Some(future));
            assert!(lock(&HUD_PENDING).is_empty());
            assert!(lock(&HUD_SUBMITTED).is_empty());
        });
    }

    #[test]
    fn submission_order_survives_eviction_presentation_and_discard() {
        let mut pending: Vec<_> = (1..=10)
            .map(|id| Copied { id, editor_frame: 0, target: id as usize % 3, texture: id })
            .collect();
        let mut submitted = Vec::new();
        for id in [2, 1, 4, 3, 5, 6, 8, 7, 9, 4, 42] {
            submit_copy(&mut pending, &mut submitted, id);
        }
        assert_eq!(pending.iter().map(|c| c.id).collect::<Vec<_>>(), [10]);
        let ids = |copies: &[Copied<u64>]| copies.iter().map(|c| c.texture).collect::<Vec<_>>();
        assert_eq!(ids(&submitted), [1, 4, 3, 5, 6, 8, 7, 9]);
        let (first, extras) = take_presented_copy(&mut submitted, 1);
        assert_eq!(first, Some(1));
        assert_eq!(ids(&extras), [4, 7]);
        assert_eq!(ids(&submitted), [3, 5, 6, 8, 9]);
        assert_eq!(ids(&discard_submitted_for_target(&mut submitted, 0)), [3, 6, 9]);
        assert_eq!(ids(&submitted), [5, 8]);
        assert_eq!(take_presented_copy(&mut submitted, 0).0, None);
    }
    /// For MVFG its own rule holds (`crate::mvfg::reads_bare`): where that says no,
    /// nothing is copied, no texture is made and no barrier recorded for it, at any
    /// number of generated frames.
    #[test]
    fn only_a_generator_that_reads_the_picture_without_the_interface_has_it_copied() {
        for each in 1..=5 {
            assert!(read_by_running(each, Some(Generator::Dlss)), "DLSS, {each}");
            assert!(read_by_running(each, Some(Generator::Fsr)), "FSR, {each}");
            assert_eq!(
                read_by_running(each, Some(Generator::Mvfg)),
                crate::mvfg::reads_bare(),
                "MVFG, {each}"
            );
        }
        for generator in [Generator::Dlss, Generator::Fsr, Generator::Mvfg] {
            assert!(!read_by_running(0, Some(generator)), "{generator:?} is off");
        }
        assert!(!read_by_running(1, None));
        assert_eq!(read_by(Generator::Mvfg), crate::mvfg::reads_bare());
    }

    #[test]
    fn hudless_off_words_are_case_insensitive() {
        for value in [
            "0", "off", "OFF", "Off", "oFf", " off ", "false", "FALSE", "False", "fAlSe",
            " FALSE ", "no", "NO", "No", "nO",
        ] {
            assert_eq!(
                parse_hudless_off(Some(value), None, None),
                Some(("XIAOHU_FG_HUDLESS", true)),
                "{value:?} should switch the capture off"
            );
        }
        assert_eq!(parse_hudless_off(Some(""), None, None), None);
        for value in ["1", "on", "true", "yes", "offf", "nop"] {
            assert_eq!(
                parse_hudless_off(Some(value), None, None),
                Some(("XIAOHU_FG_HUDLESS", false)),
                "{value:?} should leave the capture on"
            );
        }
    }

    #[test]
    fn hudless_compact_lazy_pick_and_pressure_trim() {
        // Lazy pick reuses free slot, grows up to cap when all busy, reports Full at cap.
        assert_eq!(pick_hudless_slot(&[false], 4, 0), HudlessPick::Reuse(0));
        assert_eq!(pick_hudless_slot(&[true], 4, 0), HudlessPick::Grow);
        assert_eq!(pick_hudless_slot(&[true, false], 4, 0), HudlessPick::Reuse(1));
        assert_eq!(pick_hudless_slot(&[true, true, true, true], 4, 2), HudlessPick::Full);

        // Trim under pressure keeps all busy slots + 1 idle spare.
        assert_eq!(
            plan_hudless_trim(&[true, false, false, false], 1),
            vec![true, true, false, false]
        );
        // Trim when inactive keeps only busy slots (0 idle spares).
        assert_eq!(
            plan_hudless_trim(&[false, true, false], 0),
            vec![false, true, false]
        );
    }
}
