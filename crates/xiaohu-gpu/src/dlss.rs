//! NVIDIA DLSS or AMD FSR in place of the title's FidelityFX upscaler
//! (on by default; `XIAOHU_UPSCALER=off` leaves the title as it is).
//!
//! The title calls FidelityFX through four imports of
//! `amd_fidelityfx_loader_xbox.dll`; `apps/xiaohu` puts [`create_context`],
//! [`destroy_context`], [`query`] and [`dispatch`] in their slots, so the
//! console's FidelityFX code never runs. The descriptions are FidelityFX's
//! public API (`ffx_api.h`, `ffx_upscale.h`): a context is an object of
//! ours, made for DLSS or for FSR ([`crate::fsr`]) as the upscaler taken
//! when the title makes it. On a DLSS context the jitter queries are
//! answered as FSR answers them, and a dispatch is a DLSS evaluation
//! recorded into the title's host list where the dispatch stands; on an
//! FSR context both are AMD's runtime's. The title picks the FidelityFX path
//! only on a Series S; `apps/xiaohu` detours its pick, after [`prepare`]
//! or [`crate::fsr::prepare`] said one of the two is ready.
//!
//! Which upscaler answers (the title's own, DLSS or FSR), and at what part
//! of the output size the title renders for DLSS or FSR, is asked for at any
//! time ([`ask_upscaler`], [`ask_scale`]: the layer's settings) and taken up
//! where the title takes up its own
//! settings: at its start and at its frame reset, which makes the
//! render-size targets, the upscaler and its context again from sizes it
//! asks for anew: every reset
//! destroys the title's FidelityFX context and makes it again (its callback
//! 18, "FidelityFX upscaler (FSR)"), so a change between DLSS and FSR is
//! a context of the other kind. The reset's
//! callback that sets those sizes is detoured ([`resetting`]) and what is
//! asked is taken there, so every size the reset reads is the new one and
//! none read before it is; outside a reset the title is answered as it was
//! at the last. A change asks the title for the reset by the request its
//! own settings raise, on the title's render thread as it begins a frame
//! ([`render_frame_begins`]). The thread matters: the render thread tests
//! the request twice at a frame's end, before and after it lets the update
//! thread go on. A reset found at the first test runs while the update
//! thread waits; one found only at the second runs while the update thread
//! builds the next frame, which is then recorded with pointers the reset
//! freed (the cascade shadows' shader instance, for one). Raised on the
//! render thread at its frame's begin, the request is there at the first test.
//!
//! NGX is called by function pointer from the driver's core library
//! (`_nvngx.dll`), not linked: nothing of NVIDIA's is part of this program.
//! Its parameter maps are a C++ interface, called through its table of
//! virtual functions, whose layout is checked at start ([`Layout`]).

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, ID3D12CommandAllocator, ID3D12GraphicsCommandList,
    ID3D12PipelineState, ID3D12Resource,
};
use windows::core::Interface;

use crate::object::This;

/// Reads a `XIAOHU_*` environment variable first, falling back to its `VICTORY_*`
/// alias when unset or empty.
fn env_var(victory: &str, xiaohu: &str) -> Option<String> {
    std::env::var(xiaohu)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var(victory).ok().filter(|v| !v.trim().is_empty()))
}

/// The title's upscaler is answered by DLSS or FSR where the host has one
/// (checked when the title loads; with neither, the title keeps its own).
/// `VICTORY_UPSCALER=off` or `XIAOHU_UPSCALER=off` (or `0`, its number) leaves the title's own, unhooked.
pub fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let v = env_var("VICTORY_UPSCALER", "XIAOHU_UPSCALER");
        if wanted_for(v.as_deref()) {
            return true;
        }
        // Self-heal stale VICTORY_UPSCALER=off left in victory-settings.txt when
        // DLSS or PC FSR is explicitly enabled (avoids Series S unhooked FSR4 black screen).
        let dlss_or_fsr_on = std::env::var("VICTORY_DLSS").is_ok_and(|x| x.trim() == "1")
            || std::env::var("VICTORY_PC_FSR").is_ok_and(|x| x.trim() == "1");
        if dlss_or_fsr_on {
            tracing::warn!(
                "dlss: ignoring stale VICTORY_UPSCALER=off because VICTORY_DLSS=1 / VICTORY_PC_FSR=1 is active"
            );
            return true;
        }
        false
    })
}

/// [`wanted`] for the variable's value: every value but `off` or `0`, the
/// settings' off by its text or its number (`xiaohu_hle::settings`).
fn wanted_for(value: Option<&str>) -> bool {
    value.is_none_or(|v| {
        let v = v.trim();
        !(v.eq_ignore_ascii_case("off") || v == "0")
    })
}

#[cfg(test)]
mod wanted_tests {
    use super::{DLSS, FSR, OWN, XESS, is_on_with, wanted_for};

    #[test]
    fn upscaler_off_by_text_or_number_is_unhooked() {
        assert!(wanted_for(None));
        for off in ["off", " OFF ", "0", " 0 "] {
            assert!(!wanted_for(Some(off)), "{off:?}");
        }
        for on in ["dlss", "fsr", "dittosr", "1", "2", "3", ""] {
            assert!(wanted_for(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn is_on_requires_wanted_used_and_layer_upscaler() {
        for up in [DLSS, FSR, XESS] {
            assert!(is_on_with(true, false, up));
            assert!(!is_on_with(false, false, up));
            assert!(!is_on_with(true, true, up));
        }
        assert!(!is_on_with(true, false, OWN));
        assert!(!is_on_with(false, true, OWN));
    }
}

/// The upscalers: the title's own (TAA2), DLSS, FSR, Intel XeSS.
pub const OWN: u32 = 0;
pub const DLSS: u32 = 1;
pub const FSR: u32 = 2;
pub const XESS: u32 = 3;
/// Asked for: the default ([`ask_upscaler`]).
const DEFAULT: u32 = u32::MAX;

/// What is asked for: the upscaler, and the render size as a part of the
/// output size (an `f32`'s bits).
static ASKED_UPSCALER: AtomicU32 = AtomicU32::new(DEFAULT);
static ASKED_SCALE: AtomicU32 = AtomicU32::new(0x3F00_0000);

/// What the title is answered with: the scale's bits, the upscaler above
/// them ([`UPSCALER_SHIFT`]); nothing until the title first asks.
static TAKEN: AtomicU64 = AtomicU64::new(NOT_TAKEN);
const NOT_TAKEN: u64 = u64::MAX;
const UPSCALER_SHIFT: u32 = 32;

/// Last live `(max_render_w << 32) | max_upscale_w` reported by the title's
/// FidelityFX context (`create_context`); cleared on frame reset until the new
/// context arrives.
static LAST_RENDER_OUTPUT_W: AtomicU64 = AtomicU64::new(0);

/// Why DLSS, FSR, and XeSS, by their number less one, cannot answer in this run.
static MISSING: [OnceLock<String>; 3] = [const { OnceLock::new() }; 3];

/// NGX refused to make super resolution's feature ([`refused_for_run`]):
/// DLSS answers no more in this run, and [`MISSING`] has why.
static DLSS_REFUSED: AtomicBool = AtomicBool::new(false);

/// NGX made super resolution's feature at least once in this run.
static SR_MADE: AtomicBool = AtomicBool::new(false);

/// The title's request for its frame reset (`g_frame_reset_request`, a
/// byte), as an address; 0 where the reset is not hooked, and what is asked
/// later than the start is then for the next start.
static RESET_REQUEST: AtomicUsize = AtomicUsize::new(0);

/// The title's render thread tells its frames' begins
/// ([`render_frame_begins`]); without them the request is not raised.
static RENDER_THREAD: AtomicBool = AtomicBool::new(false);

/// Why neither DLSS nor FSR answers in this run, where neither can.
static NOT_USED: OnceLock<String> = OnceLock::new();

/// Whether `upscaler` can answer in this run.
fn ready(upscaler: u32) -> bool {
    match upscaler {
        DLSS => dlss_ready(NGX.get().is_some(), DLSS_REFUSED.load(Relaxed)),
        FSR => crate::fsr::ready(),
        XESS => crate::xess::ready(),
        _ => true,
    }
}

fn dlss_ready(ngx_loaded: bool, refused: bool) -> bool {
    ngx_loaded && !refused
}

fn name(upscaler: u32) -> &'static str {
    match upscaler {
        DLSS => "DLSS",
        FSR => "FSR",
        XESS => "XeSS",
        _ => "the title's own",
    }
}

/// Default upscaler preference order for a GPU vendor:
/// - Intel (`0x8086`): XeSS when `xess\libxess.dll` is ready, else FSR.
/// - All other vendors: DLSS where ready, else FSR (unchanged).
fn default_order_for(vendor_id: u32) -> [u32; 2] {
    if vendor_id == crate::xess::PCI_VENDOR_INTEL {
        [XESS, FSR]
    } else {
        [DLSS, FSR]
    }
}

/// Fallback order when XeSS is missing or refuses the device: the upscaler the
/// card would have had without XeSS (FSR on Intel/AMD, DLSS else FSR on NVIDIA).
fn fallback_without_xess(is_ready: impl Fn(u32) -> bool) -> u32 {
    [DLSS, FSR].into_iter().find(|&u| is_ready(u)).unwrap_or(OWN)
}

/// Pure upscaler selection policy given what was asked, the GPU vendor ID,
/// and which backends are ready. The title's own answers where it was asked
/// for, and where none of ours is there: DLSS or FSR asked for and not there
/// have the card's default in their place, else XeSS. (With the title's own
/// the picture is made anew at another size, and frame generation ends.)
fn resolve_upscaler(asked: u32, vendor_id: u32, is_ready: impl Fn(u32) -> bool) -> u32 {
    let order = default_order_for(vendor_id);
    match asked {
        DEFAULT => order.into_iter().find(|&u| is_ready(u)).unwrap_or(OWN),
        XESS if is_ready(XESS) => XESS,
        XESS => fallback_without_xess(is_ready),
        OWN => OWN,
        u if is_ready(u) => u,
        _ => order.into_iter().chain([XESS]).find(|&u| is_ready(u)).unwrap_or(OWN),
    }
}

/// `XIAOHU_UPSCALER_STAND_IN` (alias `VICTORY_UPSCALER_STAND_IN`, default on):
/// another upscaler of ours stands in for DLSS or FSR that is not there.
fn stands_in() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_UPSCALER_STAND_IN", "VICTORY_UPSCALER_STAND_IN").unwrap_or(true)
    })
}

/// The vendor the default upscaler goes by: the one DXGI names, as whether DLSS is asked for at
/// all does (`crate::device::is_discrete_nvidia`).
fn active_vendor_id() -> u32 {
    match crate::device::told_adapter_ids().0 {
        0 => crate::host::host()
            .and_then(|h| h.adapter_vendor_id())
            .unwrap_or_else(crate::device::adapter_vendor_id),
        told => told,
    }
}

/// The upscaler of what is asked or taken.
fn upscaler_of(taken: u64) -> u32 {
    (taken >> UPSCALER_SHIFT) as u32
}

/// The upscaler asked for, as it can answer: on Intel (`0x8086`) the default is
/// XeSS where ready, else FSR; on all other cards DLSS where ready, else FSR.
/// If one was explicitly requested but is missing (or XeSS refused the device),
/// logs once and falls back to another of ours ([`resolve_upscaler`]). Asked
/// before the upscalers were looked for, nothing is said: none is ready then,
/// and the log called XeSS missing in runs it went on to upscale.
fn asked_upscaler() -> u32 {
    let asked = ASKED_UPSCALER.load(Relaxed);
    let chosen = if matches!(asked, DLSS | FSR) && !ready(asked) && !stands_in() {
        OWN
    } else {
        resolve_upscaler(asked, active_vendor_id(), ready)
    };
    if matches!(asked, DLSS | FSR | XESS) && chosen != asked {
        static SAID: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];
        let said = &SAID[asked as usize - 1];
        if !said.load(Relaxed) {
            let why = if asked == XESS { crate::xess::why_not() } else { why_missing(asked).map(str::to_owned) };
            if let Some(why) = why
                && !said.swap(true, Relaxed)
            {
                tracing::warn!(
                    "{} was chosen but is not there ({why}); in its place upscales: {}",
                    name(asked),
                    name(chosen)
                );
            }
        }
    }
    chosen
}

/// Whether the next frame reset is configured to use an external temporal
/// upscaler (DLSS, FSR, or XeSS) rather than the title's own TAA2.
pub fn external_requested() -> bool {
    wanted() && NOT_USED.get().is_none() && asked_upscaler() != OWN
}

fn asked_for() -> u64 {
    u64::from(ASKED_SCALE.load(Relaxed)) | u64::from(asked_upscaler()) << UPSCALER_SHIFT
}

/// Asks for an upscaler: [`OWN`], [`DLSS`], [`FSR`] or [`XESS`]; `None` (or any
/// other number) for the default. From any thread, taken at the title's frame
/// reset (module comment).
pub fn ask_upscaler(which: Option<u32>) {
    let which = which.filter(|w| matches!(*w, OWN | DLSS | FSR | XESS)).unwrap_or(DEFAULT);
    if ASKED_UPSCALER.swap(which, Relaxed) != which {
        crate::xess::try_again();
    }
}

/// `upscaler` ([`DLSS`], [`FSR`] or [`XESS`]) cannot answer in this run: why,
/// for [`status`].
pub fn missing(upscaler: u32, why: &str) {
    if let Some(slot) = upscaler.checked_sub(1).and_then(|i| MISSING.get(i as usize)) {
        let _ = slot.set(why.to_owned());
    }
}

/// Whether NGX's `result` for making the super-resolution feature ends DLSS
/// for this run: the picture of a dispatch it refuses is not written at all,
/// so the upscaler asked for next takes over ([`asked_upscaler`]) at the
/// title's frame reset, which [`render_frame_begins`] raises.
///
/// Only the results whose meaning ([`result_name`]) is the system, the driver
/// or the feature library, which no other request changes. Any other may be
/// of this request alone (its sizes, its mode, the card memory of the
/// moment): the slot keeps that shape as refused ([`find_or_make`]) and the
/// next shape asks NGX again. `made`: super resolution was made in this run,
/// so its library is there and a failed initialisation is of the request too.
fn refused_for_run(result: u32, made: bool) -> bool {
    const FEATURE_NOT_SUPPORTED: u32 = 0xBAD0_0001;
    const UNABLE_TO_INITIALIZE_FEATURE: u32 = 0xBAD0_000B;
    const OUT_OF_DATE: u32 = 0xBAD0_000C;
    const DENIED: u32 = 0xBAD0_0011;
    const NOT_IMPLEMENTED: u32 = 0xBAD0_0012;
    match result {
        FEATURE_NOT_SUPPORTED | OUT_OF_DATE | DENIED | NOT_IMPLEMENTED => true,
        UNABLE_TO_INITIALIZE_FEATURE => !made,
        _ => false,
    }
}

/// NGX refused super resolution with `result`: [`ready`] says so from here on.
fn dlss_refused(result: u32) {
    // (The reason first: `status` reads it once the other is set.)
    missing(DLSS, &result_text(result));
    if !DLSS_REFUSED.swap(true, Relaxed) {
        tracing::warn!(
            result = %result_text(result),
            instead = name(asked_upscaler()),
            live = live(),
            "DLSS: NGX refuses the feature; another upscaler answers from the title's next frame reset \
             (not live: DLSS stays until the end of this run)"
        );
    }
}

/// Why `upscaler` cannot answer in this run, where [`missing`] was told.
pub(crate) fn why_missing(upscaler: u32) -> Option<&'static str> {
    MISSING.get(upscaler.checked_sub(1)? as usize)?.get().map(String::as_str)
}

/// Asks for a render size of `scale` of the output size (to the title's
/// grid: [`render_size`]); from any thread, taken at the title's frame
/// reset.
pub fn ask_scale(scale: f64) {
    ASKED_SCALE.store((scale as f32).to_bits(), Relaxed);
}

/// The title's frame reset is hooked ([`resetting`] is called from it) and
/// its request is the byte at `request`.
pub fn reset_hooked(request: usize) {
    RESET_REQUEST.store(request, Relaxed);
}

/// The begin of the render thread's frames is hooked
/// ([`render_frame_begins`] is called from it).
pub fn render_thread_hooked() {
    RENDER_THREAD.store(true, Relaxed);
}

/// Neither DLSS nor FSR can answer in this run: why, for [`status`].
pub fn not_used(why: &str) {
    let _ = NOT_USED.set(why.to_owned());
}

/// What is asked for is taken while the title runs.
pub fn live() -> bool {
    NOT_USED.get().is_none() && RESET_REQUEST.load(Relaxed) != 0 && RENDER_THREAD.load(Relaxed)
}

/// For the settings menu: how the upscaler stands against what was asked
/// for: which answers (and FSR's version), why one asked is not there, or
/// when what is asked is taken; empty with nothing to say.
pub fn status() -> String {
    if let Some(why) = NOT_USED.get() {
        return xiaohu_core::i18n::format("status.not_there", &[why]);
    }
    let mut said = Vec::new();
    let refused = DLSS_REFUSED.load(Relaxed);
    let asked = match ASKED_UPSCALER.load(Relaxed) {
        // (The default is DLSS until it is refused.)
        DEFAULT if refused => DLSS,
        asked => asked,
    };
    if matches!(asked, DLSS | FSR | XESS) && !ready(asked) {
        let why = MISSING[asked as usize - 1]
            .get()
            .map(String::as_str)
            .unwrap_or_else(|| xiaohu_core::i18n::text("status.not_readied"));
        said.push(xiaohu_core::i18n::format("status.upscaler_missing", &[&name(asked), &why]));
    }
    match TAKEN.load(Relaxed) {
        // (The next start asks NGX again, so nothing is taken there.)
        taken if refused && !live() && taken != NOT_TAKEN && upscaler_of(taken) == DLSS => {}
        taken if taken != NOT_TAKEN && taken != asked_for() => {
            let key = if live() { "status.waits_frame_reset" } else { "status.taken_next_start" };
            said.push(xiaohu_core::i18n::text(key).to_owned());
        }
        taken => match upscaler_of(if taken == NOT_TAKEN { asked_for() } else { taken }) {
            DLSS => said.push(xiaohu_core::i18n::text("status.dlss_answers").to_owned()),
            FSR => said.push(match crate::fsr::version() {
                Some(v) => xiaohu_core::i18n::format("status.fsr_version_answers", &[&v]),
                None => xiaohu_core::i18n::text("status.fsr_answers").to_owned(),
            }),
            XESS => said.push(match crate::xess::version() {
                Some(v) => xiaohu_core::i18n::format("status.xess_version_answers", &[&v]),
                None => xiaohu_core::i18n::text("status.xess_answers").to_owned(),
            }),
            _ => {}
        },
    }
    said.join(" ")
}

/// `taken`, with `upscaler` in place of its own.
fn with_upscaler(taken: u64, upscaler: u32) -> u64 {
    (taken & u64::from(u32::MAX)) | (u64::from(upscaler) << UPSCALER_SHIFT)
}

/// XeSS could not be made and `upscaler` stands in for it in the context the
/// title makes now. What is asked is that upscaler as well while XeSS stands
/// refused: said here, the title need not reset its frame and make the same
/// context a second time. Where nothing stands in ([`OWN`]) it must: the
/// context it has upscales nothing.
fn stand_in_taken(slot: &AtomicU64, upscaler: u32) {
    let taken = slot.load(Relaxed);
    if upscaler != OWN && taken != NOT_TAKEN && upscaler_of(taken) == XESS {
        let _ = slot.compare_exchange(taken, with_upscaler(taken, upscaler), Relaxed, Relaxed);
    }
}

/// What the title is answered with: at its first question what is asked,
/// from then on what its last frame reset took ([`resetting`]).
fn taken() -> u64 {
    let asked = asked_for();
    match TAKEN.compare_exchange(NOT_TAKEN, asked, Relaxed, Relaxed) {
        Ok(_) => asked,
        Err(taken) => taken,
    }
}

/// The title's render thread begins a frame: while what is asked is not
/// what the title was answered with, its request for the frame reset is
/// raised, here and on this thread so that the frame's end finds it at its
/// first test (module comment), and at every frame until the reset has
/// taken it.
pub fn render_frame_begins() {
    let request = RESET_REQUEST.load(Relaxed);
    let taken = TAKEN.load(Relaxed);
    if request != 0 && taken != NOT_TAKEN && (taken != asked_for() || own_scale_pending(upscaler_of(taken))) {
        // SAFETY: the title's global in its mapped image, a byte its own
        // code sets to 1 (`frame_reset_request`) and reads on its update
        // and render threads.
        unsafe { (request as *mut u8).write_volatile(1) };
    }
}

/// The upscaler that answers as the title was last told, or as asked
/// before it was told anything (for the settings menu): [`OWN`], [`DLSS`],
/// [`FSR`] or [`XESS`].
pub fn upscaler() -> u32 {
    upscaler_of(match TAKEN.load(Relaxed) {
        NOT_TAKEN => asked_for(),
        taken => taken,
    })
}

/// Pure predicate for [`on`]: a layer upscaler is active only when upscaling
/// was not disabled at start (`wanted`), initialization did not mark it unused
/// (`!not_used`), and the active choice is not the title's own TAA2 ([`OWN`]).
fn is_on_with(wanted: bool, not_used: bool, upscaler: u32) -> bool {
    wanted && !not_used && upscaler != OWN
}

/// DLSS, FSR, or XeSS answers as the title was last told, or as asked before it
/// was told anything (for the settings menu, frame-generation stand-down, and
/// startup native-scene checks).
pub fn on() -> bool {
    is_on_with(wanted(), NOT_USED.get().is_some(), upscaler())
}

/// Whether live upscaler / render-size changes settle in-flight host flights,
/// reset frame generation, and force a one-shot upscaler history reset.
/// Default ON (`XIAOHU_UPSCALER_RESET=0` or `VICTORY_UPSCALER_RESET=0` disables).
static UPSCALER_RESET: OnceLock<bool> = OnceLock::new();

/// Parses `XIAOHU_UPSCALER_RESET` (alias `VICTORY_UPSCALER_RESET`, default ON).
fn parse_upscaler_reset(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> bool {
    fn non_empty<'a>(v: Option<&'a std::ffi::OsStr>) -> Option<&'a std::ffi::OsStr> {
        v.filter(|raw| raw.to_str().is_none_or(|s| !s.trim().is_empty()))
    }
    let Some(raw) = non_empty(primary).or_else(|| non_empty(alias)) else {
        return true;
    };
    let Some(text) = raw.to_str() else {
        tracing::warn!(
            "XIAOHU_UPSCALER_RESET: {raw:?} is not Unicode text, read as off; use 1 or 0"
        );
        return false;
    };
    let trimmed = text.trim();
    let word = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(str::trim)
        .unwrap_or(trimmed);
    if word.is_empty()
        || word == "1"
        || word.eq_ignore_ascii_case("on")
        || word.eq_ignore_ascii_case("true")
        || word.eq_ignore_ascii_case("yes")
    {
        true
    } else if word == "0"
        || word.eq_ignore_ascii_case("off")
        || word.eq_ignore_ascii_case("false")
        || word.eq_ignore_ascii_case("no")
    {
        false
    } else {
        tracing::warn!(
            "XIAOHU_UPSCALER_RESET: {raw:?} is not a switch word, read as on; use 1 or 0"
        );
        true
    }
}

/// Reads and logs `XIAOHU_UPSCALER_RESET` (alias `VICTORY_UPSCALER_RESET`) once
/// at startup.
pub fn init_upscaler_reset() -> bool {
    *UPSCALER_RESET.get_or_init(|| {
        let on = parse_upscaler_reset(
            std::env::var_os("XIAOHU_UPSCALER_RESET").as_deref(),
            std::env::var_os("VICTORY_UPSCALER_RESET").as_deref(),
        );
        tracing::info!(
            on,
            "upscaler: live renderer and history reset on upscaler or render-size change (XIAOHU_UPSCALER_RESET)"
        );
        on
    })
}

/// Whether live upscaler / render-size resets are enabled (`XIAOHU_UPSCALER_RESET`).
#[inline]
pub(crate) fn upscaler_reset_enabled() -> bool {
    init_upscaler_reset()
}

fn pack_render_size(width: i32, height: i32) -> Option<u64> {
    if width <= 0 || height <= 0 {
        return None;
    }
    Some((u64::from(width as u32) << 32) | u64::from(height as u32))
}

fn unpack_render_size(packed: u64) -> (i32, i32) {
    ((packed >> 32) as u32 as i32, packed as u32 as i32)
}

/// Whether a title frame reset actually changed the active upscaler or its
/// scale compared to what the title was previously running with.
fn frame_reset_changed(was: u64, asked: u64, own_was: u64, own_now: u64) -> bool {
    was != NOT_TAKEN && (was != asked || (upscaler_of(asked) == OWN && own_was != own_now))
}

/// Tracks the last render sizes handed to the title and whether the next
/// upscaler dispatch must force a one-shot temporal history reset after a live
/// upscaler, mode, or resolution change.
struct LiveResetState {
    last_fsr_size: AtomicU64,
    last_own_size: AtomicU64,
    history_reset_pending: AtomicBool,
}

impl LiveResetState {
    const fn new() -> Self {
        Self {
            last_fsr_size: AtomicU64::new(0),
            last_own_size: AtomicU64::new(0),
            history_reset_pending: AtomicBool::new(false),
        }
    }

    fn on_frame_reset(
        &self,
        enabled: bool,
        changed: bool,
        scope: &std::cell::Cell<u8>,
        reset_renderer: impl FnOnce(),
    ) -> bool {
        if !enabled || !changed {
            return false;
        }
        self.history_reset_pending
            .store(true, std::sync::atomic::Ordering::Release);
        if scope.get() == 2 {
            return false;
        }
        if scope.get() == 1 {
            scope.set(2);
        }
        reset_renderer();
        true
    }

    fn on_render_size(
        &self,
        slot: &AtomicU64,
        enabled: bool,
        width: i32,
        height: i32,
        scope: &std::cell::Cell<u8>,
        reset_renderer: impl FnOnce(),
    ) -> Option<((i32, i32), (i32, i32))> {
        if !enabled {
            return None;
        }
        let packed = pack_render_size(width, height)?;
        if slot.load(Relaxed) == packed {
            return None;
        }
        let prev = slot.swap(packed, Relaxed);
        if prev == 0 || prev == packed {
            return None;
        }
        self.history_reset_pending
            .store(true, std::sync::atomic::Ordering::Release);
        if scope.get() == 2 {
            return None;
        }
        if scope.get() == 1 {
            scope.set(2);
        }
        reset_renderer();
        Some((unpack_render_size(prev), (width, height)))
    }

    fn take_history_reset(&self, enabled: bool) -> bool {
        if !enabled {
            return false;
        }
        self.history_reset_pending
            .swap(false, std::sync::atomic::Ordering::AcqRel)
    }

    fn rearm_history_reset(&self, enabled: bool) {
        if enabled {
            self.history_reset_pending
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

static LIVE_RESET: LiveResetState = LiveResetState::new();

thread_local! {
    /// Coalesces `reset_sizes()` and the `fsr_render_size()` / `own_render_size()`
    /// calls made inside it so a single live settings change settles flights and
    /// resets frame generation once:
    /// - `0`: outside `reset_sizes()`
    /// - `1`: inside `reset_sizes()`, not yet settled
    /// - `2`: inside `reset_sizes()`, already settled
    static RESET_SCOPE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// RAII scope for the title's `frame_reset_cb_output_render_size` callback so
/// [`resetting`] and any render-size queries inside it settle the renderer at
/// most once.
pub struct ResetScope {
    prev: u8,
}

impl Drop for ResetScope {
    fn drop(&mut self) {
        RESET_SCOPE.with(|s| s.set(self.prev));
    }
}

/// Enters a [`ResetScope`] and runs [`resetting`].
pub fn resetting_scope() -> ResetScope {
    let prev = RESET_SCOPE.with(|s| {
        let prev = s.get();
        if prev == 0 {
            s.set(1);
        }
        prev
    });
    resetting();
    ResetScope { prev }
}

/// The title's frame reset is about to set its output and render size, the
/// first thing it makes again: what is asked is taken from here on.
pub fn resetting() {
    crate::turns::cut();
    crate::guard::note(crate::guard::sign::RESET);
    crate::slotfree::frame_reset();
    LAST_RENDER_OUTPUT_W.store(0, Relaxed);
    crate::discard_zero::on_frame_reset();
    let own_now = OWN_SCALE.load(Relaxed);
    let own_was = OWN_TAKEN.swap(own_now, Relaxed);
    // (The title makes its context again behind this: a moment for XeSS too.)
    crate::xess::try_again();
    let asked = asked_for();
    let was = TAKEN.swap(asked, Relaxed);
    if was != asked {
        tracing::info!(
            upscaler = name(upscaler_of(asked)),
            scale = f32::from_bits(asked as u32),
            "upscaler: the settings' choice taken at the title's frame reset"
        );
    }
    let changed = frame_reset_changed(was, asked, own_was, own_now);
    let settled = RESET_SCOPE.with(|s| {
        LIVE_RESET.on_frame_reset(upscaler_reset_enabled(), changed, s, crate::host::renderer_resetting)
    });
    if settled {
        tracing::info!(
            upscaler = name(upscaler_of(asked)),
            scale = f32::from_bits(asked as u32),
            "upscaler: live upscaler/mode change; settled flights, reset frame generation, and armed history reset"
        );
    }
}

/// Records the FidelityFX render size handed to the title; when it changes
/// mid-run (live quality or resolution change), settles in-flight host work,
/// resets frame generation, and arms a one-shot upscaler history reset.
pub fn note_fsr_render_size(width: i32, height: i32) {
    crate::tick_trace::note_size(width, height);
    let changed = RESET_SCOPE.with(|s| {
        LIVE_RESET.on_render_size(
            &LIVE_RESET.last_fsr_size,
            upscaler_reset_enabled(),
            width,
            height,
            s,
            crate::host::renderer_resetting,
        )
    });
    if let Some((from, to)) = changed {
        tracing::info!(
            from = format_args!("{}x{}", from.0, from.1),
            to = format_args!("{}x{}", to.0, to.1),
            "upscaler: render size changed live; settled flights, reset frame generation, and armed history reset"
        );
    }
}

/// Records the title's own upscaler (TAA2) render size; when it changes
/// mid-run (live render-scale or resolution change), settles in-flight host
/// work and resets frame generation.
pub fn note_own_render_size(width: i32, height: i32) {
    crate::tick_trace::note_size(width, height);
    crate::indirect::note_scene((width, height), (width, height));
    if width > 0 && height > 0 {
        crate::discard_zero::note_render_size(width as u32, height as u32);
    }
    let changed = RESET_SCOPE.with(|s| {
        LIVE_RESET.on_render_size(
            &LIVE_RESET.last_own_size,
            upscaler_reset_enabled(),
            width,
            height,
            s,
            crate::host::renderer_resetting,
        )
    });
    if let Some((from, to)) = changed {
        tracing::info!(
            from = format_args!("{}x{}", from.0, from.1),
            to = format_args!("{}x{}", to.0, to.1),
            "upscaler: title upscaler render size changed live; settled flights and reset frame generation"
        );
    }
}

fn take_pending_history_reset() -> bool {
    LIVE_RESET.take_history_reset(upscaler_reset_enabled())
}

fn rearm_pending_history_reset() {
    LIVE_RESET.rearm_history_reset(upscaler_reset_enabled());
}

/// DLSS or FSR answers in place of the title's own upscaler (for the
/// detour of its pick): the layer answers the title's FidelityFX path.
pub fn answers() -> bool {
    wanted() && NOT_USED.get().is_none() && upscaler_of(taken()) != OWN
}

/// Pure calculation of the render size on the path DLSS, FSR or XeSS answers
/// for an output of `width` x `height` (no side effects; safe for logging/UI).
pub fn preview_render_size(width: i32, height: i32) -> (i32, i32) {
    let asked = f64::from(f32::from_bits(taken() as u32));
    let scale = xiaohu_core::upscale::lit_scale(width, height, asked);
    xiaohu_core::upscale::scaled_size(width, height, scale)
}

/// The render size on the path DLSS, FSR or XeSS answers for an output of
/// `width` x `height`: the scale taken of it ([`xiaohu_core::upscale::lit_scale`]).
pub fn render_size(width: i32, height: i32) -> (i32, i32) {
    let asked = f64::from(f32::from_bits(taken() as u32));
    let scale = xiaohu_core::upscale::lit_scale(width, height, asked);
    let size = xiaohu_core::upscale::scaled_size(width, height, scale);
    crate::indirect::note_scene((width, height), size);
    if scale < asked {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                asked,
                scale,
                output = format_args!("{width}x{height}"),
                render = format_args!("{}x{}", size.0, size.1),
                "upscaler: the render size is held to 4096 pixels a side, the most the title's tiled lighting reaches \
                 (said once)"
            );
        }
    }
    if size.0 > 0 && size.1 > 0 && width > 0 && height > 0 {
        crate::discard_zero::publish_sizes((size.0 as u32, size.1 as u32), (width as u32, height as u32));
    }
    size
}

/// The title's render scale as the settings set it, for its own temporal
/// upscaler (TAA2): the numerator in the high half, the denominator in the
/// low; 0 while the settings leave it at the title's, which is two thirds
/// of the output whatever the scale says.
static OWN_SCALE: AtomicU64 = AtomicU64::new(0);
/// [`OWN_SCALE`] as the title's last frame reset took it.
static OWN_TAKEN: AtomicU64 = AtomicU64::new(0);
/// The title's own upscaler takes its sizes from [`own_sizes`]
/// ([`own_sizes_placed`]).
static OWN_PLACED: AtomicBool = AtomicBool::new(false);

/// The detours that give the title's own upscaler the sizes of
/// [`own_sizes`] are placed (`apps/xiaohu`): from here on a render scale asked
/// for it is taken by a frame reset.
pub fn own_sizes_placed() {
    OWN_PLACED.store(true, Relaxed);
}

/// Whether a frame reset is due for the render scale asked of the title's
/// own upscaler, `upscaler` answering ([`own_scale_waits`]).
pub fn own_scale_pending(upscaler: u32) -> bool {
    own_scale_waits(OWN_PLACED.load(Relaxed), upscaler, OWN_SCALE.load(Relaxed), OWN_TAKEN.load(Relaxed))
}

/// Whether the title's own upscaler, answering, still has its sizes from
/// another render scale than the settings ask: its frame reset is then
/// asked for ([`render_frame_begins`]). The title's settings manager asks
/// for one only when the value in its block changes, and the console
/// default leaves the block as it was (1/1 to the console default changes
/// nothing there). Never while the sizes are the title's own (not
/// `placed`): a reset would change nothing, and a scale kept in the
/// settings would ask for it at the first frame of every start, where the
/// title reads through a null pointer.
fn own_scale_waits(placed: bool, upscaler: u32, scale: u64, taken: u64) -> bool {
    placed && upscaler == OWN && scale != taken
}

/// Asks for a render size of `numerator / denominator` of the output size
/// on the title's own upscaler, or (`None`) for the title's own two thirds.
/// From any thread, taken at the title's next frame reset.
pub fn ask_own_scale(ratio: Option<(u32, u32)>) {
    let packed = match ratio {
        Some((n, d)) if n > 0 && d > 0 && n <= d => u64::from(n) << 32 | u64::from(d),
        _ => 0,
    };
    OWN_SCALE.store(packed, Relaxed);
}

/// The render size and the size it resolves to for an output of `width` x
/// `height` on the title's own upscaler, if the settings set its render
/// scale: each render side the output's times the scale as the title works
/// it out (`numerator * side / denominator`, rounding down), resolved to
/// the whole output as FidelityFX's is.
pub fn own_sizes(width: i32, height: i32) -> Option<((i32, i32), (i32, i32))> {
    own_sizes_at(OWN_SCALE.load(Relaxed), width, height)
}

fn own_sizes_at(packed: u64, width: i32, height: i32) -> Option<((i32, i32), (i32, i32))> {
    if packed == 0 || width <= 0 || height <= 0 {
        return None;
    }
    let (n, d) = (i64::from((packed >> 32) as u32), i64::from(packed as u32));
    let side = |output: i32| ((n * i64::from(output)) / d).clamp(1, i64::from(output)) as i32;
    Some(((side(width), side(height)), (width, height)))
}

#[cfg(test)]
mod own_scale_tests {
    use super::{DLSS, OWN, own_scale_waits, own_sizes_at};

    #[test]
    fn a_scale_change_the_block_does_not_show_still_resets_the_frame() {
        // 1/1 to the console default: the title's block holds 1/1 both ways.
        assert!(own_scale_waits(true, OWN, 0, packed(1, 1)));
        assert!(own_scale_waits(true, OWN, packed(1, 1), 0));
        assert!(!own_scale_waits(true, OWN, packed(1, 1), packed(1, 1)));
        // DLSS or FSR answering: the own upscaler's scale is not used.
        assert!(!own_scale_waits(true, DLSS, packed(1, 1), 0));
    }

    #[test]
    fn a_scale_the_title_does_not_read_asks_for_no_reset() {
        assert!(!own_scale_waits(false, OWN, packed(1, 1), 0));
        assert!(!own_scale_waits(false, OWN, 0, packed(1, 1)));
    }

    fn packed(n: u64, d: u64) -> u64 {
        n << 32 | d
    }

    #[test]
    fn the_titles_own_two_thirds_is_kept_while_nothing_is_set() {
        assert_eq!(own_sizes_at(0, 2560, 1440), None);
    }

    #[test]
    fn one_to_one_renders_the_whole_output() {
        assert_eq!(own_sizes_at(packed(1, 1), 2560, 1440), Some(((2560, 1440), (2560, 1440))));
    }

    #[test]
    fn a_part_is_of_the_output_not_of_two_thirds_of_it() {
        // 2/3 of 1440p, not 2/3 of the title's 1706x960.
        assert_eq!(own_sizes_at(packed(2, 3), 2560, 1440), Some(((1706, 960), (2560, 1440))));
        assert_eq!(own_sizes_at(packed(1, 2), 2560, 1440), Some(((1280, 720), (2560, 1440))));
        assert_eq!(own_sizes_at(packed(29, 30), 3840, 2160), Some(((3712, 2088), (3840, 2160))));
    }

    #[test]
    fn no_output_size_is_left_to_the_title() {
        assert_eq!(own_sizes_at(packed(1, 1), 0, 1440), None);
    }
}

// FidelityFX API constants (`ffx_api.h`, `ffx_upscale.h`).
const FFX_OK: u32 = 0;
const FFX_ERROR: u32 = 1;
const FFX_UNKNOWN_DESCTYPE: u32 = 2;
const FFX_PARAMETER: u32 = 6;
const CREATE_UPSCALE: u64 = 0x0001_0000;
const DISPATCH_UPSCALE: u64 = 0x0001_0001;
const QUERY_PHASE_COUNT: u64 = 0x0001_0004;
const QUERY_JITTER_OFFSET: u64 = 0x0001_0005;
const QUERY_GPU_MEMORY: u64 = 0x0001_0008;
/// `FFX_UPSCALE_ENABLE_*` create flags.
const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FFX_MV_JITTERED: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

// NGX constants (`nvsdk_ngx_defs.h`).
const NGX_VERSION_API: u32 = 0x15;
const NGX_ENGINE_CUSTOM: i32 = 0;
const NGX_FEATURE_SUPER_SAMPLING: i32 = 1;
const NGX_FEATURE_RAY_RECONSTRUCTION: i32 = 13;
const DLSS_IS_HDR: i32 = 1 << 0;
const DLSS_MV_LOW_RES: i32 = 1 << 1;
const DLSS_MV_JITTERED: i32 = 1 << 2;
const DLSS_DEPTH_INVERTED: i32 = 1 << 3;
const DLSS_AUTO_EXPOSURE: i32 = 1 << 6;
/// `NVSDK_NGX_DLSS_Hint_Render_Preset_*` constants (`nvsdk_ngx_defs.h`).
/// Preset M (13, Transformer Gen 2) is the default on RTX 30/40/50 while
/// Turing RTX 20 GPUs auto-default to CNN Preset E (5); Preset K (11), CNN
/// Presets E (5) / F (6), J (10), L (12), and NGX's own default (0) are selectable
/// via `VICTORY_DLSS_PRESET=m|k|e|f|j|l|0` (or `XIAOHU_DLSS_PRESET`); `auto` is the
/// card's default.
pub const PRESET_AUTO: u32 = 0;
pub const PRESET_E: u32 = 5;
pub const PRESET_F: u32 = 6;
pub const PRESET_J: u32 = 10;
pub const PRESET_K: u32 = 11;
pub const PRESET_L: u32 = 12;
pub const PRESET_M: u32 = 13;

/// Default DLSS render preset on non-Turing RTX GPUs when no env override is set (Preset M, Transformer Gen 2).
const DEFAULT_PRESET: u32 = PRESET_M;

/// PCI vendor ID for NVIDIA GPUs.
const PCI_VENDOR_NVIDIA: u32 = 0x10DE;

/// Returns `true` for NVIDIA Turing GPUs (RTX 20 / Quadro RTX TU102/TU104/TU106
/// and TU116/TU117 families) by PCI vendor and device ID.
///
/// Turing lacks FP8 Tensor Cores, so Transformer Gen 2 (`PRESET_M`) runs in
/// emulated FP16 with a heavy frame-time cost compared to CNN (`PRESET_E`).
fn is_turing_rtx20(vendor_id: u32, device_id: u32) -> bool {
    vendor_id == PCI_VENDOR_NVIDIA
        && matches!(device_id, 0x1E00..=0x1F9F | 0x2180..=0x21FF)
}

/// Belt-and-suspenders adapter name check for Turing GPUs (`"RTX 20"` / `"GTX 16"`),
/// excluding workstation `"Ada"` cards (e.g. RTX 2000 Ada).
fn is_turing_adapter_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    !upper.contains("ADA") && (upper.contains("RTX 20") || upper.contains("GTX 16"))
}

/// Identifies NVIDIA Ampere GeForce/RTX 30 GPUs (GA102/GA103/GA104/GA106/GA107
/// desktop & laptop) by PCI vendor and device ID, excluding Hopper (`0x23xx`)
/// and Ada/Blackwell (`0x26xx+`).
///
/// Ampere lacks native FP8 Tensor Cores (introduced in Ada RTX 40), so DLSS 4.5
/// Transformer Gen 2 (`PRESET_M`) runs in FP16 fallback (~5x heavier than
/// Transformer Gen 1 `PRESET_K` or CNN `PRESET_E`).
fn is_ampere_rtx30(vendor_id: u32, device_id: u32) -> bool {
    vendor_id == PCI_VENDOR_NVIDIA
        && matches!(device_id, 0x2200..=0x223F | 0x2400..=0x25FF)
}

/// Belt-and-suspenders adapter name check for Ampere RTX 30 GPUs, excluding
/// workstation `"Ada"` cards (e.g. RTX 3000 Ada).
fn is_ampere_adapter_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    !upper.contains("ADA") && upper.contains("RTX 30")
}

/// Returns true for laptop/mobile or entry-level 6-8 GB Ampere SKUs (`Laptop`,
/// `Mobile`, `Max-Q`, `RTX 3050`, `RTX 3060`) where CNN `PRESET_E` avoids
/// both FP16 Transformer compute overhead and laptop power/VRAM pressure.
fn is_ampere_cnn_preferred(device_id: u32, adapter_name: Option<&str>) -> bool {
    if let Some(name) = adapter_name {
        let upper = name.to_ascii_uppercase();
        if upper.contains("LAPTOP")
            || upper.contains("MOBILE")
            || upper.contains("MAX-Q")
            || upper.contains("RTX 3050")
            || upper.contains("RTX 3060")
        {
            return true;
        }
    }
    // GA106 (0x2500..=0x257F) and GA107 (0x2580..=0x25FF) + GA104 Mobile
    // (0x249C..=0x24DF) cover RTX 3050/3060/3070/3080 Laptop & 3050/3060 desktop.
    matches!(device_id, 0x249C..=0x24DF | 0x2500..=0x25FF)
}

/// Resolves the startup DLSS render preset and reason string given an optional
/// env override and the active GPU's PCI IDs and adapter name.
fn default_preset_for(
    env_raw: Option<&str>,
    vendor_id: u32,
    device_id: u32,
    adapter_name: Option<&str>,
) -> (u32, &'static str) {
    if let Some(p) = env_raw.and_then(parse_preset) {
        return (p, "explicit env override (VICTORY_DLSS_PRESET / XIAOHU_DLSS_PRESET)");
    }
    let turing_by_id = is_turing_rtx20(vendor_id, device_id);
    let turing_by_name = (vendor_id == 0 || vendor_id == PCI_VENDOR_NVIDIA)
        && adapter_name.is_some_and(is_turing_adapter_name);
    if turing_by_id || turing_by_name {
        return (
            PRESET_E,
            "Turing RTX 20 auto-default CNN preset (avoids emulated-FP16 Transformer Gen 2 cost; set VICTORY_DLSS_PRESET=m to override)",
        );
    }
    let ampere_by_id = is_ampere_rtx30(vendor_id, device_id);
    let ampere_by_name = (vendor_id == 0 || vendor_id == PCI_VENDOR_NVIDIA)
        && adapter_name.is_some_and(is_ampere_adapter_name);
    if ampere_by_id || ampere_by_name {
        if is_ampere_cnn_preferred(device_id, adapter_name) {
            return (
                PRESET_E,
                "Ampere RTX 30 Laptop/entry auto-default CNN preset (avoids FP16 Transformer Gen 2 cost; set VICTORY_DLSS_PRESET=k or m to override)",
            );
        }
        return (
            PRESET_K,
            "Ampere RTX 30 auto-default Transformer Gen 1 preset K (avoids FP16 Transformer Gen 2 cost; set VICTORY_DLSS_PRESET=m or e to override)",
        );
    }
    (DEFAULT_PRESET, "default Transformer Gen 2 preset")
}

/// Runtime preset override set via [`ask_preset`]; `u32::MAX` falls back to
/// the startup environment preset (`Ngx::preset`).
static ASKED_PRESET: AtomicU32 = AtomicU32::new(u32::MAX);

/// Requests a DLSS render preset (`PRESET_AUTO`, `PRESET_E`, `PRESET_F`, `PRESET_K`,
/// `PRESET_M`, ...; `None` resets to startup/env default). Taken on the next
/// dispatch that recreates the DLSS feature.
pub fn ask_preset(preset: Option<u32>) {
    ASKED_PRESET.store(preset.filter(|&p| p <= 15).unwrap_or(u32::MAX), Relaxed);
}

/// Active DLSS render preset (live override if set, else startup/env preset).
pub fn active_preset() -> u32 {
    match ASKED_PRESET.load(Relaxed) {
        u32::MAX => NGX.get().map_or_else(preset, |ngx| ngx.preset),
        p => p,
    }
}

/// Short human-readable name for a DLSS preset code.
pub fn preset_label(p: u32) -> &'static str {
    match p {
        PRESET_AUTO => "auto",
        PRESET_E => "E",
        PRESET_F => "F",
        PRESET_J => "J",
        PRESET_K => "K",
        PRESET_L => "L",
        PRESET_M => "M",
        _ => "custom",
    }
}

/// Currently configured upscaler render scale (`0.33..=1.0`).
pub fn current_scale() -> f64 {
    f64::from(f32::from_bits(ASKED_SCALE.load(Relaxed)))
}

fn own_ratio_of(packed: u64) -> f32 {
    let num = (packed >> 32) as u32;
    let den = packed as u32;
    if num > 0 && den > 0 {
        (num as f32 / den as f32).clamp(1.0 / 16.0, 1.0)
    } else {
        // Console default TAA2 render scale is 2/3.
        2.0 / 3.0
    }
}

#[allow(clippy::too_many_arguments)]
fn render_ratio_from(
    packed_sizes: u64,
    taken: u64,
    own_taken: u64,
    asked_upscaler: u32,
    asked_scale: u32,
    own_scale: u64,
    is_wanted: bool,
    is_not_used: bool,
) -> f32 {
    if packed_sizes != 0 {
        let rw = (packed_sizes >> 32) as u32;
        let ow = packed_sizes as u32;
        if rw > 0 && ow > 0 {
            return (rw as f32 / ow as f32).clamp(1.0 / 16.0, 1.0);
        }
    }
    if taken != NOT_TAKEN {
        if upscaler_of(taken) == OWN {
            return own_ratio_of(own_taken);
        }
        let scale = f32::from_bits(taken as u32);
        if scale.is_finite() && scale > 0.0 {
            return scale.clamp(1.0 / 16.0, 1.0);
        }
    }
    if asked_upscaler == OWN || !is_wanted || is_not_used {
        return own_ratio_of(own_scale);
    }
    let scale = f32::from_bits(asked_scale);
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(1.0 / 16.0, 1.0)
    } else {
        1.0
    }
}

/// Active `render_w / output_w` ratio in `(0.0, 1.0]` for upscaler-guided
/// sampler LOD bias (`crate::sampler`).
pub(crate) fn active_render_ratio() -> f32 {
    render_ratio_from(
        LAST_RENDER_OUTPUT_W.load(Relaxed),
        TAKEN.load(Relaxed),
        OWN_TAKEN.load(Relaxed),
        ASKED_UPSCALER.load(Relaxed),
        ASKED_SCALE.load(Relaxed),
        OWN_SCALE.load(Relaxed),
        wanted(),
        NOT_USED.get().is_some(),
    )
}

#[cfg(test)]
mod render_ratio_tests {
    use super::{DLSS, NOT_TAKEN, OWN, UPSCALER_SHIFT, render_ratio_from};

    #[test]
    fn live_context_widths_take_precedence_over_nominal_scale() {
        let packed = u64::from(2224u32) << 32 | u64::from(3840u32);
        let taken = u64::from(0.5f32.to_bits()) | u64::from(DLSS) << UPSCALER_SHIFT;
        let got = render_ratio_from(packed, taken, 0, DLSS, 0.5f32.to_bits(), 0, true, false);
        assert!((got - (2224.0 / 3840.0)).abs() < 1e-6);
    }

    #[test]
    fn falls_back_to_taken_and_asked_scale_and_own_ratio() {
        let taken_perf = u64::from(0.5f32.to_bits()) | u64::from(DLSS) << UPSCALER_SHIFT;
        assert_eq!(
            render_ratio_from(0, taken_perf, 0, DLSS, 0.667f32.to_bits(), 0, true, false),
            0.5
        );
        // Before first reset: uses ASKED_SCALE.
        assert_eq!(
            render_ratio_from(0, NOT_TAKEN, 0, DLSS, 1.0f32.to_bits(), 0, true, false),
            1.0
        );
        // Title's own upscaler: explicit 1/1 ratio or default 2/3.
        let taken_own = u64::from(0.5f32.to_bits()) | u64::from(OWN) << UPSCALER_SHIFT;
        let one_to_one = u64::from(1u32) << 32 | u64::from(1u32);
        assert_eq!(
            render_ratio_from(0, taken_own, one_to_one, OWN, 0.5f32.to_bits(), 0, true, false),
            1.0
        );
        assert!(
            (render_ratio_from(0, taken_own, 0, OWN, 0.5f32.to_bits(), 0, true, false)
                - (2.0 / 3.0))
                .abs()
                < 1e-6
        );
        // Upscaler disabled at startup: uses OWN_SCALE (default 2/3).
        assert!(
            (render_ratio_from(0, NOT_TAKEN, 0, DLSS, 0.5f32.to_bits(), 0, false, false)
                - (2.0 / 3.0))
                .abs()
                < 1e-6
        );
    }
}

/// `VICTORY_DLSS_FAST_RECORD=1` (or `XIAOHU_DLSS_FAST_RECORD=1`): opt-in steady-state
/// NGX parameter deduplication (skips redundant C++ parameter-map writes on
/// unchanged inputs/scalars while holding the NGX lock). Off by default.
fn fast_record() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        env_var("VICTORY_DLSS_FAST_RECORD", "XIAOHU_DLSS_FAST_RECORD")
            .is_some_and(|v| v.trim() == "1")
    })
}

/// `VICTORY_DLSS_AUTO_EXPOSURE=0|1` (or `XIAOHU_DLSS_AUTO_EXPOSURE`): opt-in override
/// for NGX auto-exposure (`Some(false)` for `"0"`, `Some(true)` for `"1"`, `None`
/// when unset for exact default behaviour).
fn auto_exposure_override() -> Option<bool> {
    static OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        parse_auto_exposure(env_var("VICTORY_DLSS_AUTO_EXPOSURE", "XIAOHU_DLSS_AUTO_EXPOSURE").as_deref())
    })
}

fn parse_auto_exposure(val: Option<&str>) -> Option<bool> {
    match val.map(str::trim) {
        Some("0") => Some(false),
        Some("1") => Some(true),
        _ => None,
    }
}

/// Whether the title's FidelityFX reactive mask (`0xD8`) is forwarded to NGX
/// as `DLSS.Input.Bias.Current.Color.Mask` (on by default; set
/// `XIAOHU_DLSS_REACTIVE=0`, `VICTORY_DLSS_REACTIVE=0`,
/// `XIAOHU_DLSS_BIAS_MASK=0`, or `VICTORY_DLSS_BIAS_MASK=0` to disable for
/// A/B testing).
fn reactive_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let val = env_var("VICTORY_DLSS_REACTIVE", "XIAOHU_DLSS_REACTIVE")
            .or_else(|| env_var("VICTORY_DLSS_BIAS_MASK", "XIAOHU_DLSS_BIAS_MASK"));
        let on = parse_reactive_enabled(val.as_deref());
        if !on {
            tracing::info!(
                "DLSS: the title's reactive mask is not given to super resolution (XIAOHU_DLSS_REACTIVE / XIAOHU_DLSS_BIAS_MASK)"
            );
        }
        on
    })
}

fn parse_reactive_enabled(val: Option<&str>) -> bool {
    !val.map(str::trim).is_some_and(|v| {
        v == "0"
            || v.eq_ignore_ascii_case("off")
            || v.eq_ignore_ascii_case("false")
            || v.eq_ignore_ascii_case("no")
    })
}

/// Returns the `ExposureTexture` pointer to pass to NGX: always null when the
/// feature was created with `DLSS_AUTO_EXPOSURE` so NGX does not receive
/// conflicting auto-exposure and title exposure inputs simultaneously.
fn effective_exposure(auto_exposure: bool, exposure: Option<*mut c_void>) -> *mut c_void {
    if auto_exposure {
        std::ptr::null_mut()
    } else {
        exposure.unwrap_or(std::ptr::null_mut())
    }
}

/// Translates an `FfxApiResourceState` bitmask into the legacy D3D12 state
/// bitmask expected by [`crate::barriers::title_transition`].
fn ffx_legacy_state(state: u32) -> u32 {
    const MAP: [(u32, u32); 9] = [
        (crate::ffx::STATE_UNORDERED_ACCESS, 0x8),
        (crate::ffx::STATE_COMPUTE_READ, 0x40),
        (1 << 3, 0x80),   // pixel read
        (1 << 4, 0x800),  // copy source
        (1 << 5, 0x400),  // copy destination
        (1 << 6, 0x200),  // indirect argument
        (1 << 8, 0x4),    // render target
        (1 << 9, 0x10),   // depth attachment
        (1 << 0, 0),      // common
    ];
    MAP.iter().filter(|(bit, _)| state & bit != 0).fold(0, |s, (_, legacy)| s | legacy)
}

/// `NVSDK_NGX_SUCCEED`.
pub(crate) fn succeeded(result: u32) -> bool {
    result & 0xFFF0_0000 != 0xBAD0_0000
}

/// What NGX's header says of a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResultName {
    /// The header's name for it, without the `NVSDK_NGX_Result_` or
    /// `NVSDK_NGX_Result_FAIL_` before it.
    pub name: &'static str,
    /// The header's comment on it, in short.
    pub meaning: &'static str,
}

/// The name and meaning NGX's header gives a failure (`NVSDK_NGX_Result`).
/// None: a success, or a failure the header has no name for.
///
/// From `include/nvsdk_ngx_defs.h` of NVIDIA/DLSS (commit 9981c63), lines
/// 96 to 178; each arm names the line of its value.
pub(crate) fn result_name(result: u32) -> Option<ResultName> {
    let (name, meaning) = match result {
        // Line 102.
        0xBAD0_0000 => ("Fail", "a failure of no named kind"),
        // Line 106.
        0xBAD0_0001 => (
            "FeatureNotSupported",
            "not supported by this system, card or graphics API",
        ),
        // Line 113.
        0xBAD0_0002 => (
            "PlatformError",
            "an error in the graphics API, the operating system or a library NGX uses, such as NvAPI",
        ),
        // Line 118.
        0xBAD0_0003 => (
            "FeatureAlreadyExists",
            "a feature with the same parameters exists already",
        ),
        // Line 121.
        0xBAD0_0004 => ("FeatureNotFound", "no feature of this handle was found"),
        // Line 125.
        0xBAD0_0005 => (
            "InvalidParameter",
            "a parameter had the wrong value or type, or a required one was missing",
        ),
        // Line 130.
        0xBAD0_0006 => (
            "ScratchBufferTooSmall",
            "a scratch buffer was needed, and none or too small a one was given",
        ),
        // Line 134.
        0xBAD0_0007 => ("NotInitialized", "NGX was not initialised"),
        // Line 138.
        0xBAD0_0008 => (
            "UnsupportedInputFormat",
            "an input buffer has a format that is not supported",
        ),
        // Line 143.
        0xBAD0_0009 => (
            "RWFlagMissing",
            "an output buffer does not allow unordered access",
        ),
        // Line 146.
        0xBAD0_000A => ("MissingInput", "a required input was not given"),
        // Line 150.
        0xBAD0_000B => (
            "UnableToInitializeFeature",
            "the feature could not be initialised, likely because its library was not found",
        ),
        // Line 154.
        0xBAD0_000C => ("OutOfDate", "a newer driver or feature library is needed"),
        // Line 158.
        0xBAD0_000D => ("OutOfGPUMemory", "not enough GPU memory"),
        // Line 161.
        0xBAD0_000E => (
            "UnsupportedFormat",
            "a buffer has a format that is not supported",
        ),
        // Line 165.
        0xBAD0_000F => (
            "UnableToWriteToAppDataPath",
            "NGX has no permission to write to its data folder",
        ),
        // Line 169.
        0xBAD0_0010 => (
            "UnsupportedParameter",
            "a parameter or its value is not supported by this version",
        ),
        // Line 173.
        0xBAD0_0011 => (
            "Denied",
            "NVIDIA has restricted the feature for this application",
        ),
        // Line 177.
        0xBAD0_0012 => (
            "NotImplemented",
            "not implemented in this version of NGX, the driver or the feature library",
        ),
        _ => return None,
    };
    Some(ResultName { name, meaning })
}

/// A result code as a message shows it: the number, and where the header
/// names it ([`result_name`]) the name and meaning, as in
/// `0xbad00005 (InvalidParameter: a parameter had the wrong value ...)`.
pub(crate) fn result_text(result: u32) -> String {
    match result_name(result) {
        Some(ResultName { name, meaning }) => format!("{result:#x} ({name}: {meaning})"),
        None => format!("{result:#x}"),
    }
}

/// A feature's `FeatureInitResult` capability parameter as a message shows
/// it: a result code ([`result_text`]) NGX gives as a signed integer, or
/// that NGX gave none.
pub(crate) fn init_result_text(init_result: Option<i32>) -> String {
    init_result.map_or("not given".to_owned(), |result| result_text(result as u32))
}

#[cfg(test)]
mod result_tests {
    use super::{init_result_text, result_name, result_text, succeeded};

    /// Every failure of the header's `NVSDK_NGX_Result`, in its order.
    const NAMES: [(u32, &str); 19] = [
        (0xBAD0_0000, "Fail"),
        (0xBAD0_0001, "FeatureNotSupported"),
        (0xBAD0_0002, "PlatformError"),
        (0xBAD0_0003, "FeatureAlreadyExists"),
        (0xBAD0_0004, "FeatureNotFound"),
        (0xBAD0_0005, "InvalidParameter"),
        (0xBAD0_0006, "ScratchBufferTooSmall"),
        (0xBAD0_0007, "NotInitialized"),
        (0xBAD0_0008, "UnsupportedInputFormat"),
        (0xBAD0_0009, "RWFlagMissing"),
        (0xBAD0_000A, "MissingInput"),
        (0xBAD0_000B, "UnableToInitializeFeature"),
        (0xBAD0_000C, "OutOfDate"),
        (0xBAD0_000D, "OutOfGPUMemory"),
        (0xBAD0_000E, "UnsupportedFormat"),
        (0xBAD0_000F, "UnableToWriteToAppDataPath"),
        (0xBAD0_0010, "UnsupportedParameter"),
        (0xBAD0_0011, "Denied"),
        (0xBAD0_0012, "NotImplemented"),
    ];

    #[test]
    fn every_failure_of_the_header_has_its_name() {
        for (at, (result, name)) in NAMES.into_iter().enumerate() {
            assert_eq!(result, 0xBAD0_0000 + at as u32, "{name}");
            assert!(!succeeded(result), "{name}");
            assert_eq!(
                result_name(result).map(|named| named.name),
                Some(name),
                "{result:#x}"
            );
        }
    }

    #[test]
    fn every_name_has_a_meaning_of_its_own() {
        let meanings: std::collections::BTreeSet<&str> = NAMES
            .iter()
            .filter_map(|&(result, _)| result_name(result))
            .map(|named| named.meaning)
            .collect();
        assert_eq!(meanings.len(), NAMES.len(), "{meanings:?}");
        assert!(meanings.iter().all(|meaning| !meaning.is_empty()));
    }

    #[test]
    fn a_result_the_header_names_is_shown_with_its_name_and_meaning() {
        assert_eq!(
            result_text(0xBAD0_0005),
            "0xbad00005 (InvalidParameter: a parameter had the wrong value or type, or a required one was missing)"
        );
        assert_eq!(
            result_text(0xBAD0_0000),
            "0xbad00000 (Fail: a failure of no named kind)"
        );
        assert!(result_text(0xBAD0_0012).starts_with("0xbad00012 (NotImplemented: "));
    }

    #[test]
    fn a_result_the_header_does_not_name_is_shown_as_its_number() {
        // One past the header's last, a success and a number of another library's.
        for (result, shown) in [
            (0xBAD0_0013, "0xbad00013"),
            (1, "0x1"),
            (0x8007_000E, "0x8007000e"),
        ] {
            assert_eq!(result_name(result), None, "{shown}");
            assert_eq!(result_text(result), shown);
        }
    }

    #[test]
    fn a_feature_init_result_is_shown_as_the_result_code_it_is() {
        // 0xBAD0000B as NGX gives it, in a signed integer.
        let shown = init_result_text(Some(0xBAD0_000B_u32 as i32));
        assert!(
            shown.starts_with("0xbad0000b (UnableToInitializeFeature: "),
            "{shown}"
        );
        assert_eq!(init_result_text(Some(1)), "0x1");
        assert_eq!(init_result_text(None), "not given");
    }
}

// The core's exports (`nvsdk_ngx.h`; `__cdecl`, the Win64 convention).
type InitProjectId = unsafe extern "C" fn(
    project: *const u8,
    engine: i32,
    engine_version: *const u8,
    data_path: *const u16,
    device: *mut c_void,
    version: u32,
    info: *const CommonInfo,
) -> u32;
pub(crate) type GetParams = unsafe extern "C" fn(out: *mut *mut Params) -> u32;
pub(crate) type DestroyParams = unsafe extern "C" fn(params: *mut Params) -> u32;
pub(crate) type CreateFeature =
    unsafe extern "C" fn(list: *mut c_void, feature: i32, params: *mut Params, handle: *mut *mut c_void) -> u32;
pub(crate) type EvaluateFeature =
    unsafe extern "C" fn(list: *mut c_void, handle: *const c_void, params: *const Params, progress: *const c_void) -> u32;
pub(crate) type ReleaseFeature = unsafe extern "C" fn(handle: *mut c_void) -> u32;
pub(crate) type GetScratchBufferSize =
    unsafe extern "C" fn(feature: i32, params: *const Params, out_size_in_bytes: *mut usize) -> u32;
type LogCallback = unsafe extern "C" fn(message: *const u8, level: u32, feature: i32);

/// `NVSDK_NGX_FeatureCommonInfo`.
#[repr(C)]
struct CommonInfo {
    paths: *const *const u16,
    path_count: u32,
    internal: *mut c_void,
    log: Option<LogCallback>,
    log_level: u32,
    other_sinks_off: bool,
}

/// `NVSDK_NGX_Parameter`: a C++ object, its virtual function table first.
#[repr(C)]
pub(crate) struct Params {
    vtable: *const usize,
}

/// Where each `Set` and `Get` overload of `NVSDK_NGX_Parameter` is in its
/// table. Declared: `Set` for u64, f32, f64, u32, i32, D3D11, D3D12,
/// pointer, the same eight `Get`, then `Reset`. MSVC places the overloads
/// of one name in reverse order of declaration; which layout the core has
/// is found at start ([`probe`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Layout {
    set_u32: usize,
    set_i32: usize,
    set_f32: usize,
    set_d3d12: usize,
    set_pointer: usize,
    get_u32: usize,
    get_i32: usize,
    get_f32: usize,
    name: &'static str,
}

const LAYOUTS: [Layout; 2] = [
    Layout {
        set_u32: 4,
        set_i32: 3,
        set_f32: 6,
        set_d3d12: 1,
        set_pointer: 0,
        get_u32: 12,
        get_i32: 11,
        get_f32: 14,
        name: "overloads in reverse order",
    },
    Layout {
        set_u32: 3,
        set_i32: 4,
        set_f32: 1,
        set_d3d12: 6,
        set_pointer: 7,
        get_u32: 11,
        get_i32: 12,
        get_f32: 9,
        name: "overloads in declared order",
    },
];

/// A parameter map of NGX's and the layout of its table.
#[derive(Clone, Copy)]
pub(crate) struct Map {
    pub(crate) params: *mut Params,
    pub(crate) layout: Layout,
}

impl Map {
    fn slot(&self, index: usize) -> usize {
        // SAFETY: a live map from the core; its table has 17 entries and
        // every index here is below that.
        unsafe { (*self.params).vtable.add(index).read() }
    }

    pub(crate) fn set_u32(&self, name: &std::ffi::CStr, value: u32) {
        // SAFETY: the table's entry for this overload ([`Layout`]).
        let f: unsafe extern "C" fn(*mut Params, *const u8, u32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_u32)) };
        // SAFETY: a live map and a terminated name.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_i32(&self, name: &std::ffi::CStr, value: i32) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, i32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_i32)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_f32(&self, name: &std::ffi::CStr, value: f32) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, f32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_f32)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_resource(&self, name: &std::ffi::CStr, value: *mut c_void) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, *mut c_void) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_d3d12)) };
        // SAFETY: as `set_u32`; NGX holds no reference to the resource.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    /// A pointer the feature reads at its evaluation (a matrix): it must stay
    /// valid until then.
    pub(crate) fn set_pointer(&self, name: &std::ffi::CStr, value: *const c_void) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, *const c_void) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_pointer)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    /// A `Get` overload into eight bytes (wider than any of the kinds read).
    fn get(&self, index: usize, name: &std::ffi::CStr) -> Option<u64> {
        let mut out = 0u64;
        // SAFETY: the table's entry; every overload takes a pointer to at
        // most eight bytes.
        let f: unsafe extern "C" fn(*const Params, *const u8, *mut u64) -> u32 =
            unsafe { std::mem::transmute(self.slot(index)) };
        // SAFETY: a live map, a terminated name and eight writable bytes.
        let result = unsafe { f(self.params, name.as_ptr().cast(), &mut out) };
        succeeded(result).then_some(out)
    }

    pub(crate) fn get_i32(&self, name: &std::ffi::CStr) -> Option<i32> {
        self.get(self.layout.get_i32, name).map(|v| v as u32 as i32)
    }

    pub(crate) fn get_u32(&self, name: &std::ffi::CStr) -> Option<u32> {
        self.get(self.layout.get_u32, name).map(|v| v as u32)
    }
}

/// The core's functions and what init gave.
pub(crate) struct Ngx {
    pub(crate) capability: GetParams,
    pub(crate) allocate: GetParams,
    pub(crate) destroy: DestroyParams,
    pub(crate) create: CreateFeature,
    pub(crate) evaluate: EvaluateFeature,
    pub(crate) release: ReleaseFeature,
    get_scratch: Option<GetScratchBufferSize>,
    pub(crate) layout: Layout,
    preset: u32,
    negate_jitter: bool,
}

/// Whether Windows takes `path` for a file signed by NVIDIA and not changed
/// since, without a window and without asking the network; `Err`: why not.
pub(crate) fn verify_nvidia_signed(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::Cryptography::{
        CERT_CONTEXT, CERT_NAME_SIMPLE_DISPLAY_TYPE, CertGetNameStringW,
    };
    use windows_sys::Win32::Security::WinTrust::*;

    #[repr(C)]
    struct CryptProviderCert {
        cb_struct: u32,
        p_cert: *const CERT_CONTEXT,
    }

    #[link(name = "wintrust")]
    unsafe extern "system" {
        fn WTHelperProvDataFromStateData(h_state_data: *mut c_void) -> *mut c_void;
        fn WTHelperGetProvSignerFromChain(
            p_prov_data: *mut c_void,
            idx_signer: u32,
            f_counter_signer: i32,
            idx_counter_signer: u32,
        ) -> *mut c_void;
        fn WTHelperGetProvCertFromChain(
            p_sgnr: *mut c_void,
            idx_cert: u32,
        ) -> *const CryptProviderCert;
    }

    let file: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: file.as_ptr(),
        hFile: std::ptr::null_mut(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: `info`, `file`, and `data` live through both WinVerifyTrust calls.
    let code = unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    let signer_check = if code == 0 {
        // SAFETY: `data.hWVTStateData` is valid between VERIFY and CLOSE.
        unsafe {
            let prov = WTHelperProvDataFromStateData(data.hWVTStateData);
            let signer = if prov.is_null() {
                std::ptr::null_mut()
            } else {
                WTHelperGetProvSignerFromChain(prov, 0, 0, 0)
            };
            let cert = if signer.is_null() {
                std::ptr::null()
            } else {
                WTHelperGetProvCertFromChain(signer, 0)
            };
            if cert.is_null() || (*cert).p_cert.is_null() {
                Err("the signature names no signer".to_owned())
            } else {
                let mut buf = [0u16; 256];
                let len = CertGetNameStringW(
                    (*cert).p_cert,
                    CERT_NAME_SIMPLE_DISPLAY_TYPE,
                    0,
                    std::ptr::null(),
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                );
                let name = if len > 1 {
                    String::from_utf16_lossy(&buf[..(len as usize - 1)])
                } else {
                    String::new()
                };
                if name == "NVIDIA Corporation" {
                    Ok(())
                } else {
                    Err(format!("signed by {name:?}"))
                }
            }
        }
    } else {
        Err(format!("Windows finds no valid signature, {:#x}", code as u32))
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: closes the trust state opened above.
    unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    signer_check
}

// SAFETY: function pointers into the core, and plain values.
unsafe impl Send for Ngx {}
// SAFETY: as above; calls into NGX go under [`LOCK`].
unsafe impl Sync for Ngx {}

static NGX: OnceLock<Ngx> = OnceLock::new();

/// NGX, once [`prepare`] made it ready.
pub(crate) fn ngx() -> Option<&'static Ngx> {
    NGX.get()
}

/// NGX's calls are not thread-safe: every one goes under this.
static LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A UTF-16 string, terminated.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// The folders the registry names for NGX's core, in the order NVIDIA's
/// own loader reads them (`nvsdk_ngx_loader.h`): the driver's keys (a
/// driver installed into the driver store), then the older location, which
/// is the one Wine and Proton set. The loader's first source, a query of
/// the adapter for the same path, is not made.
fn core_folders() -> Vec<String> {
    [
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\Parameters\NGXCore", "NGXPath"),
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\NGXCore", "NGXPath"),
        (r"SOFTWARE\NVIDIA Corporation\Global\NGXCore", "FullPath"),
    ]
    .into_iter()
    .filter_map(|(key, value)| registry_text(key, value))
    .collect()
}

/// A text value under `HKEY_LOCAL_MACHINE`.
fn registry_text(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(key);
    let value = wide(value);
    let mut buffer = vec![0u16; 1024];
    let mut bytes = (buffer.len() * 2) as u32;
    // SAFETY: terminated strings and a buffer of `bytes` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

/// Loads NGX's core: from the registry's folders, else by name.
fn load_core() -> Result<(usize, String), String> {
    if !crate::device::is_discrete_nvidia() {
        return Err("host adapter is not a discrete NVIDIA GPU; skipping NGX core load".to_owned());
    }
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let mut tried = Vec::new();
    let named = core_folders().into_iter().map(|folder| format!(r"{}\_nvngx.dll", folder.trim_end_matches('\\')));
    for path in named.chain(["_nvngx.dll".to_owned(), "nvngx.dll".to_owned()]) {
        let w = wide(&path);
        // SAFETY: a terminated path.
        let module = unsafe { LoadLibraryW(w.as_ptr()) };
        if !module.is_null() {
            return Ok((module as usize, path));
        }
        tried.push(path);
    }
    Err(format!("no NGX core ({})", tried.join(", ")))
}

fn export(module: usize, name: &std::ffi::CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: a loaded module and a terminated name.
    match unsafe { GetProcAddress(module as _, name.as_ptr().cast()) } {
        Some(f) => Ok(f as usize),
        None => Err(format!("the NGX core has no {}", name.to_string_lossy())),
    }
}

/// Repeated NGX/Streamline messages are logged on occurrence 1 and every this
/// many repeats thereafter (adapted from Darner contributors, GPL-3.0-or-later:
/// prevents 68k-line log storms).
const LOG_REPEAT_EVERY: u64 = 1000;

/// Returns `Some(count)` when `text` should be logged (1st, 1000th, 2000th, ...),
/// or `None` when suppressed. Leading `[...]` timestamp/thread prefixes are
/// stripped before deduplication.
pub(crate) fn log_repeat(text: &str) -> Option<u64> {
    static SEEN: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    log_repeat_in(seen.get_or_insert_with(HashMap::new), text)
}

fn log_repeat_in(seen: &mut HashMap<String, u64>, text: &str) -> Option<u64> {
    let key = message_key(text);
    // Bound distinct keys so unbounded unique lines cannot grow RAM.
    if seen.len() >= 4096 && !seen.contains_key(key) {
        return Some(1);
    }
    let times = seen.entry(key.to_owned()).or_insert(0);
    *times += 1;
    (*times == 1 || (*times).is_multiple_of(LOG_REPEAT_EVERY)).then_some(*times)
}

/// Strips leading `[...]` bracketed marks (timestamps, thread IDs) that change
/// on every log message.
fn message_key(text: &str) -> &str {
    let mut rest = text.trim_start();
    while let Some(after) = rest.strip_prefix('[') {
        match after.find(']') {
            Some(end) => rest = after[end + 1..].trim_start(),
            None => break,
        }
    }
    rest
}

/// The model folder (`VICTORY_DLSS_PATH` / `XIAOHU_DLSS_PATH`), or `dlss\`
/// beside `victory.exe` if present: NGX looks for its models there after the
/// program's own folder.
pub(crate) fn model_folder() -> Option<String> {
    folder_of(env_var("VICTORY_DLSS_PATH", "XIAOHU_DLSS_PATH")).or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join("dlss")))
            .filter(|d| d.is_dir())
            .map(|d| d.display().to_string())
    })
}

/// The folder a variable of the value `value` names: none where it is not
/// set, empty or blank.
fn folder_of(value: Option<String>) -> Option<String> {
    value.filter(|folder| !folder.trim().is_empty())
}

#[cfg(test)]
#[test]
fn a_variable_that_is_unset_empty_or_blank_names_no_folder() {
    for value in [None, Some(""), Some("  "), Some("\t")] {
        assert_eq!(folder_of(value.map(str::to_owned)), None, "{value:?}");
    }
    let named = Some(r"C:\Xiaohu\bin\dlss".to_owned());
    assert_eq!(folder_of(named.clone()), named);
}

/// NGX's own log lines (`VICTORY_DLSS_LOG=1` / `XIAOHU_DLSS_LOG=1`), throttled 1/1000.
unsafe extern "C" fn ngx_log(message: *const u8, _level: u32, _feature: i32) {
    if message.is_null() {
        return;
    }
    // SAFETY: NGX passes a terminated string, valid for the call.
    let text = unsafe { std::ffi::CStr::from_ptr(message.cast()) };
    let text = text.to_string_lossy();
    let text = text.trim_end();
    // This callback is registered only when VICTORY_DLSS_LOG=1 / XIAOHU_DLSS_LOG=1.
    // Keep it at INFO so an opt-in NGX capture is available in ordinary release
    // builds too; the release logging cap intentionally filters DEBUG events.
    if let Some(times) = log_repeat(text) {
        if times == 1 {
            tracing::info!("NGX: {text}");
        } else {
            tracing::info!("NGX: {text} (said {times} times so far; logged every {LOG_REPEAT_EVERY}th)");
        }
    }
}

/// Which layout the core's parameter maps have: an integer and a float set
/// and read back on a map of its own. None if neither layout reads them.
fn probe(allocate: GetParams, destroy: DestroyParams) -> Option<Layout> {
    for layout in LAYOUTS {
        let mut params = std::ptr::null_mut();
        // SAFETY: the core's export; it writes the map's pointer.
        if !succeeded(unsafe { allocate(&mut params) }) || params.is_null() {
            return None;
        }
        let map = Map { params, layout };
        map.set_u32(c"xiaohu.probe.u32", 0x1234_5678);
        map.set_f32(c"xiaohu.probe.f32", 2.5);
        let whole = map.get_u32(c"xiaohu.probe.u32") == Some(0x1234_5678)
            && map.get(layout.get_f32, c"xiaohu.probe.f32").map(|v| v as u32) == Some(2.5f32.to_bits());
        // SAFETY: a map from `allocate`.
        unsafe { destroy(params) };
        if whole {
            return Some(layout);
        }
    }
    None
}

/// Parses an optional DLSS render preset environment value (letter `A..=O` ->
/// `1..=15`, or numeric `0..=15` where `0` is NGX's default). Unset, blank and
/// `auto`/`default`, the menu's word for the card's default, return `Ok(None)`;
/// any unrecognised non-empty value returns `Err(trimmed)` so the caller can log
/// one warning and fall back to the card's default preset.
fn parse_preset_checked(value: Option<&str>) -> Result<Option<u32>, &str> {
    let v = value.unwrap_or("").trim();
    if v.is_empty() {
        return Ok(None);
    }
    if v.eq_ignore_ascii_case("auto") || v.eq_ignore_ascii_case("default") {
        return Ok(None);
    }
    match v.parse::<u32>() {
        Ok(n @ 0..=15) => Ok(Some(n)),
        Ok(_) => Err(v),
        Err(_) => match v.to_ascii_uppercase().as_bytes() {
            [c @ b'A'..=b'O'] => Ok(Some(u32::from(c - b'A') + 1)),
            _ => Err(v),
        },
    }
}

/// Parses a DLSS render preset string (`e`, `f`, `j`, `k`, `l`, `m`, any letter
/// `A..=O`, or numeric `0..=15`); `None` for `auto`/`default` and what is no preset.
fn parse_preset(raw: &str) -> Option<u32> {
    parse_preset_checked(Some(raw)).ok().flatten()
}

/// The preset asked (`VICTORY_DLSS_PRESET` or `XIAOHU_DLSS_PRESET`: `m`, `k`,
/// `e`, `f`, `j`, `l`, `auto`, letter `A..=O`, or `0..=15`), auto-defaulting to
/// CNN Preset E (5) on Turing RTX 20 and entry/laptop Ampere GPUs, Preset K (11)
/// on desktop Ampere RTX 30, and Preset M (13, Transformer Gen 2) on Ada/Blackwell.
/// An unrecognised non-empty value logs one warning and falls back to the card's default.
fn preset_with_reason() -> (u32, &'static str) {
    let env_raw = env_var("VICTORY_DLSS_PRESET", "XIAOHU_DLSS_PRESET");
    if let Err(bad) = parse_preset_checked(env_raw.as_deref()) {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            tracing::warn!(
                "XIAOHU_DLSS_PRESET / VICTORY_DLSS_PRESET=\"{bad}\" is no preset NGX has \
                 (A to O, 0 to 15, or auto/default): falling back to the card's default preset"
            );
        });
    }
    let (vendor_id, device_id) = crate::device::told_adapter_ids();
    let adapter_name = crate::device::active_adapter().map(|a| a.name.as_str());
    default_preset_for(env_raw.as_deref(), vendor_id, device_id, adapter_name)
}

fn preset() -> u32 {
    preset_with_reason().0
}

fn preset_name(preset: u32) -> String {
    match preset {
        PRESET_AUTO => "auto (default)".to_owned(),
        1..=15 => char::from(b'A' + (preset - 1) as u8).to_string(),
        n => n.to_string(),
    }
}

/// Discovers candidate folders containing NVIDIA NGX model DLLs (`nvngx_dlss.dll`,
/// `nvngx_dlssg.dll`) across explicit env vars (`VICTORY_DLSS_PATH`, `XIAOHU_DLSS_PATH`,
/// `VICTORY_STREAMLINE_DIR`, `XIAOHU_STREAMLINE_DIR`), Xiaohu's `nvidia-sdk\` layouts
/// beside the executable / repository / working directory, and `%LOCALAPPDATA%\{victory,xiaohu}\nvidia-sdk`.
fn discover_model_paths_from(
    explicit: &[PathBuf],
    exe_dir: Option<&Path>,
    cwd: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates: Vec<(PathBuf, bool)> = Vec::new();
    for p in explicit {
        if !p.as_os_str().is_empty() {
            candidates.push((p.clone(), true));
        }
    }
    let mut push_sdk_roots = |base: &Path| {
        candidates.push((base.join("nvidia-sdk").join("Streamline").join("bin").join("x64"), false));
        candidates.push((base.join("nvidia-sdk").join("DLSS").join("lib").join("Windows_x86_64").join("rel"), false));
        candidates.push((base.join("nvidia-sdk").join("DLSS"), false));
        candidates.push((base.join("nvidia-sdk"), false));
        candidates.push((base.join("dlss"), false));
    };
    if let Some(dir) = exe_dir {
        push_sdk_roots(dir);
        // Repository root relative to target/release or target/debug.
        if let Some(repo) = dir.parent().and_then(Path::parent) {
            push_sdk_roots(repo);
        }
    }
    if let Some(dir) = cwd {
        push_sdk_roots(dir);
    }
    if let Some(app_data) = local_app_data {
        for app in ["victory", "xiaohu"] {
            let sdk = app_data.join(app).join("nvidia-sdk");
            candidates.push((sdk.join("Streamline").join("bin").join("x64"), false));
            candidates.push((sdk.join("DLSS").join("lib").join("Windows_x86_64").join("rel"), false));
            candidates.push((sdk, false));
        }
    }

    let mut out: Vec<PathBuf> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (dir, keep_even_if_missing) in candidates {
        if !keep_even_if_missing && !dir.is_dir() {
            continue;
        }
        let key = dir.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase();
        if key.is_empty() || seen.iter().any(|s| s == &key) {
            continue;
        }
        seen.push(key);
        out.push(dir);
    }
    // Prefer folders that actually contain `nvngx_dlss.dll` or `nvngx_dlssg.dll`
    // (and `nvngx_dlssd.dll` when `XIAOHU_DLSS_RR_SHADOWS=1`) ahead of empty
    // folders (preserving relative priority within each group).
    let rr_wanted = crate::dlss_rr::switch_requested();
    out.sort_by_key(|dir| {
        let has_dll = dir.join("nvngx_dlss.dll").is_file()
            || dir.join("nvngx_dlssg.dll").is_file()
            || (rr_wanted && dir.join(crate::dlss_rr::DLSSD_MODEL_DLL).is_file());
        u8::from(!has_dll)
    });
    out
}

fn discover_model_paths() -> Vec<PathBuf> {
    let explicit: Vec<PathBuf> = [
        "XIAOHU_DLSS_PATH",
        "VICTORY_DLSS_PATH",
        "XIAOHU_STREAMLINE_DIR",
        "VICTORY_STREAMLINE_DIR",
    ]
    .into_iter()
    .filter_map(|k| std::env::var(k).ok())
    .map(|v| v.trim().to_owned())
    .filter(|v| !v.is_empty())
    .map(PathBuf::from)
    .collect();
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let cwd = std::env::current_dir().ok();
    let local_app_data = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(PathBuf::from);
    discover_model_paths_from(&explicit, exe_dir.as_deref(), cwd.as_deref(), local_app_data.as_deref())
}

/// [`prepare`]'s work under way on a thread of its own ([`prepare_ahead`]).
static AHEAD: Mutex<Option<std::thread::JoinHandle<Result<String, String>>>> = Mutex::new(None);

/// `XIAOHU_NGX_AHEAD=1` (default off): starts [`prepare`]'s work on a thread
/// of its own, while the start goes on with what does not need its answer.
/// NVIDIA's core takes 1.7 s or more for it, nearly all of it waiting (for
/// each model it starts NVIDIA's updater and its telemetry), and nothing else
/// of the start is as long. To be called once the settings are read and only
/// where [`prepare`] will be called, which waits for it.
pub fn prepare_ahead() {
    if !xiaohu_core::switch::on_either("XIAOHU_NGX_AHEAD", "VICTORY_NGX_AHEAD") {
        return;
    }
    // Made here, on the thread that would have made it, not on the new one.
    if crate::host::host().is_none() || !crate::device::is_discrete_nvidia() || card_without_dlss().is_some() {
        return;
    }
    let mut ahead = AHEAD.lock().unwrap_or_else(|e| e.into_inner());
    if ahead.is_some() || NGX.get().is_some() {
        return;
    }
    // Without the thread [`prepare`] does it as before.
    *ahead = std::thread::Builder::new()
        .name("xiaohu-ngx".into())
        .spawn(|| {
            let start = Instant::now();
            let made = prepare_now();
            tracing::info!(
                ms = start.elapsed().as_millis() as u64,
                ready = made.is_ok(),
                "DLSS: NGX started beside the rest of the start (XIAOHU_NGX_AHEAD)"
            );
            made
        })
        .ok();
}

/// Makes NGX ready on the host device, before the title runs: loads the
/// core, initialises it with a project identifier, asks whether DLSS is
/// there and checks the parameter maps' layout. Ok: the line to print;
/// Err: why DLSS is not used. Waits for [`prepare_ahead`]'s where that
/// began it.
pub fn prepare() -> Result<String, String> {
    let ahead = AHEAD.lock().unwrap_or_else(|e| e.into_inner()).take();
    match ahead {
        Some(thread) => thread.join().unwrap_or_else(|_| Err("NGX's start panicked".to_owned())),
        None => prepare_now(),
    }
}

/// The card's name where it is one of NVIDIA's without tensor cores (GeForce GTX): NGX has
/// nothing for it, and starting its core only to hear that starts NVIDIA's updater and telemetry
/// too (1.7 s on the cards measured, which have DLSS). By what DXGI names, as in
/// [`crate::device::is_discrete_nvidia`]: a player whose DLL names another card has it answer
/// for NGX. `XIAOHU_NGX_GTX_SKIP=0` asks NGX as before.
fn card_without_dlss() -> Option<&'static str> {
    let (vendor, device) = crate::device::told_adapter_ids();
    let name = crate::device::active_adapter().map(|a| a.name.as_str());
    (crate::gtx::no_tensor_cores(vendor, device, name)
        && xiaohu_core::switch::asked_either("XIAOHU_NGX_GTX_SKIP", "VICTORY_NGX_GTX_SKIP").unwrap_or(true))
    .then(|| name.unwrap_or("GeForce GTX"))
}

fn prepare_now() -> Result<String, String> {
    let _zone = xiaohu_tracy::zone!("upscaler: prepare");
    let host = crate::host::host().ok_or("no host D3D12 device")?;
    if !crate::device::is_discrete_nvidia() {
        let vendor = crate::device::adapter_vendor_id();
        let adapter = crate::device::active_adapter()
            .map(|a| a.name.as_str())
            .unwrap_or("non-NVIDIA adapter");
        crate::dlss_rr::note_non_nvidia_skip(adapter);
        tracing::info!(
            vendor_id = format_args!("{vendor:#06x}"),
            adapter,
            "DLSS: skipping NGX probe/init on non-NVIDIA adapter"
        );
        return Err(format!(
            "host adapter is not a discrete NVIDIA GPU ({adapter}, vendor {vendor:#06x}); skipping NGX"
        ));
    }
    if let Some(card) = card_without_dlss() {
        let why = format!("{card} has no tensor cores, which DLSS needs; NGX not started (XIAOHU_NGX_GTX_SKIP)");
        crate::dlss_rr::note_unavailable(&why);
        tracing::info!("DLSS: {why}");
        return Err(why);
    }
    let (module, core) = match load_core() {
        Ok(found) => found,
        Err(why) => {
            crate::dlss_rr::note_unavailable(&why);
            return Err(why);
        }
    };
    let init = export(module, c"NVSDK_NGX_D3D12_Init_ProjectID")?;
    let get_capability = export(module, c"NVSDK_NGX_D3D12_GetCapabilityParameters")?;
    let allocate = export(module, c"NVSDK_NGX_D3D12_AllocateParameters")?;
    let destroy = export(module, c"NVSDK_NGX_D3D12_DestroyParameters")?;
    let create = export(module, c"NVSDK_NGX_D3D12_CreateFeature")?;
    let evaluate = export(module, c"NVSDK_NGX_D3D12_EvaluateFeature")?;
    let release = export(module, c"NVSDK_NGX_D3D12_ReleaseFeature")?;
    let get_scratch = export(module, c"NVSDK_NGX_D3D12_GetScratchBufferSize").ok();
    // SAFETY: the core's exports, of these signatures (`nvsdk_ngx.h`).
    let (init, get_capability, allocate, destroy, create, evaluate, release, get_scratch): (
        InitProjectId,
        GetParams,
        GetParams,
        DestroyParams,
        CreateFeature,
        EvaluateFeature,
        ReleaseFeature,
        Option<GetScratchBufferSize>,
    ) = unsafe {
        (
            std::mem::transmute::<usize, InitProjectId>(init),
            std::mem::transmute::<usize, GetParams>(get_capability),
            std::mem::transmute::<usize, GetParams>(allocate),
            std::mem::transmute::<usize, DestroyParams>(destroy),
            std::mem::transmute::<usize, CreateFeature>(create),
            std::mem::transmute::<usize, EvaluateFeature>(evaluate),
            std::mem::transmute::<usize, ReleaseFeature>(release),
            get_scratch.map(|addr| std::mem::transmute::<usize, GetScratchBufferSize>(addr)),
        )
    };
    // The model folders: explicit env vars + Xiaohu `nvidia-sdk\` + Xiaohu defaults.
    let mut model_paths = discover_model_paths();
    crate::dlss_nr::before_ngx(&mut model_paths);
    let model_summary = if model_paths.is_empty() {
        None
    } else {
        Some(
            model_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("; "),
        )
    };
    // Kept for the run: NGX may look in the folders after init returns.
    let paths: &'static [*const u16] = Box::leak(
        model_paths
            .iter()
            .map(|p| Box::leak(wide(&p.to_string_lossy()).into_boxed_slice()).as_ptr())
            .collect(),
    );
    let log = xiaohu_core::switch::on_either("XIAOHU_DLSS_LOG", "VICTORY_DLSS_LOG");
    let info: &'static CommonInfo = Box::leak(Box::new(CommonInfo {
        paths: if paths.is_empty() { std::ptr::null() } else { paths.as_ptr() },
        path_count: paths.len() as u32,
        internal: std::ptr::null_mut(),
        log: log.then_some(ngx_log as LogCallback),
        log_level: u32::from(log),
        other_sinks_off: false,
    }));
    // NGX writes its own files (logs) under this folder.
    let data = wide(&std::env::temp_dir().to_string_lossy());
    // A project identifier of ours (GUID form), engine "custom".
    const PROJECT: &std::ffi::CStr = c"6e0c1f52-5b0a-4c1e-9d63-2f1a7c9b4d10";
    // SAFETY: the export, with terminated strings, the live host device and
    // an information block that outlives the call.
    let result = unsafe {
        init(
            PROJECT.as_ptr().cast(),
            NGX_ENGINE_CUSTOM,
            c"1.0".as_ptr().cast(),
            data.as_ptr(),
            host.device.as_raw(),
            NGX_VERSION_API,
            info,
        )
    };
    if !succeeded(result) {
        let why = format!(
            "NGX init refused ({}; core {core})",
            result_text(result)
        );
        crate::dlss_rr::note_unavailable(&why);
        return Err(why);
    }
    let Some(layout) = probe(allocate, destroy) else {
        let why = "NGX's parameter maps have neither known layout".to_owned();
        crate::dlss_rr::note_unavailable(&why);
        return Err(why);
    };
    let mut caps = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { get_capability(&mut caps) };
    if !succeeded(result) || caps.is_null() {
        let why = format!(
            "NGX gave no capability parameters ({})",
            result_text(result)
        );
        crate::dlss_rr::note_unavailable(&why);
        return Err(why);
    }
    let map = Map { params: caps, layout };
    let available = map.get_i32(c"SuperSampling.Available");
    let old_driver = map.get_i32(c"SuperSampling.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"SuperSampling.FeatureInitResult");
    let rr_note = crate::dlss_rr::probe_ngx(map, &model_paths);
    crate::dlss_nr::after_ngx(map);
    // SAFETY: a map from `get_capability`, which the caller destroys.
    unsafe { destroy(caps) };
    if old_driver.is_some_and(|v| v != 0) {
        return Err("DLSS needs a newer driver".to_owned());
    }
    if available != Some(1) {
        return Err(format!(
            "DLSS is not available (SuperSampling.Available {available:?}, FeatureInitResult {}; \
             model folders: {})",
            init_result_text(init_result),
            model_summary
                .as_deref()
                .unwrap_or("none: place DLLs in nvidia-sdk\\ or set VICTORY_STREAMLINE_DIR / XIAOHU_DLSS_PATH")
        ));
    }
    let (preset, preset_reason) = preset_with_reason();
    tracing::info!(
        preset = preset_name(preset),
        preset_id = preset,
        vendor_id = format_args!("{:#06x}", crate::device::adapter_vendor_id()),
        device_id = format_args!("{:#06x}", crate::device::adapter_device_id()),
        reason = preset_reason,
        "DLSS: render preset selected"
    );
    let negate_jitter = parse_negate_jitter(
        env_var("VICTORY_DLSS_JITTER", "XIAOHU_DLSS_JITTER").as_deref(),
    );
    let fast = fast_record();
    let auto_exp = auto_exposure_override();
    let reactive = reactive_enabled();
    let _ = NGX.set(Ngx {
        capability: get_capability,
        allocate,
        destroy,
        create,
        evaluate,
        release,
        get_scratch,
        layout,
        preset,
        negate_jitter,
    });
    Ok(format!(
        "NGX core {core}, model folders {}, preset {} ({preset_reason}), parameter maps with {}{}{}{}{}{}",
        model_summary.as_deref().unwrap_or("none (the program's own)"),
        preset_name(preset),
        layout.name,
        if negate_jitter { ", jitter negated" } else { "" },
        if fast { ", fast-record on (VICTORY_DLSS_FAST_RECORD=1)" } else { "" },
        if !reactive { ", reactive mask off (XIAOHU_DLSS_REACTIVE=0)" } else { "" },
        match auto_exp {
            Some(true) => ", auto-exposure forced on",
            Some(false) => ", auto-exposure forced off",
            None => "",
        },
        rr_note.map_or(String::new(), |n| format!("; {n}"))
    ))
}

/// `XIAOHU_DLSS_JITTER=negate`, as [`xiaohu_core::switch::word`] reads it.
fn parse_negate_jitter(value: Option<&str>) -> bool {
    let value = value.map(std::ffi::OsStr::new);
    xiaohu_core::switch::word_in("XIAOHU_DLSS_JITTER", value, &["negate"]).is_some()
}

/// The title's mode pick went through the detour: `picked` is what the
/// title's function gave, `answered` what the title is told.
pub fn mode_picked(picked: u32, answered: u32) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if picked != answered && !SAID.swap(true, Relaxed) {
        tracing::debug!(picked, answered, "upscaler: the title's mode pick answered with FidelityFX in place of its own, run by DLSS or FSR");
    }
    FORCED.fetch_add(u64::from(picked != answered), Relaxed);
}

/// Cached per-frame NGX evaluation parameters for `VICTORY_DLSS_FAST_RECORD=1`:
/// skips redundant C++ string-keyed `NVSDK_NGX_Parameter::Set` calls when a
/// parameter has not changed since the previous evaluation on the same feature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LastEvalParams {
    color: usize,
    out: usize,
    depth: usize,
    vectors: usize,
    exposure: usize,
    reactive: usize,
    jitter: [u32; 2],
    mv_scale: [u32; 2],
    reset: i32,
    render: [u32; 2],
    pre_exposure: u32,
    frame_ms: u32,
}

impl LastEvalParams {
    #[allow(clippy::too_many_arguments)]
    fn from_frame(
        color: usize,
        out: usize,
        depth: usize,
        vectors: usize,
        exposure: usize,
        reactive: usize,
        jitter: [f32; 2],
        mv_scale: [f32; 2],
        reset: i32,
        render: [u32; 2],
        pre_exposure: f32,
        frame_ms: f32,
    ) -> Self {
        Self {
            color,
            out,
            depth,
            vectors,
            exposure,
            reactive,
            jitter: [jitter[0].to_bits(), jitter[1].to_bits()],
            mv_scale: [mv_scale[0].to_bits(), mv_scale[1].to_bits()],
            reset,
            render,
            pre_exposure: pre_exposure.to_bits(),
            frame_ms: frame_ms.to_bits(),
        }
    }
}

/// Replaces non-finite jitter offsets with `0.0` before passing to NGX.
pub(crate) fn sanitize_jitter(jitter: [f32; 2]) -> [f32; 2] {
    jitter.map(|v| if v.is_finite() { v } else { 0.0 })
}

/// Guards zero / non-finite motion-vector scales (falling back to `1.0`).
fn safe_mv_scale(v: f32) -> f32 {
    if !v.is_finite() || v == 0.0 { 1.0 } else { v }
}

/// Replaces zero (`±0.0`) or non-finite motion-vector scale components with `1.0`
/// before passing to NGX, preserving valid negative scales.
fn sanitize_mv_scale(scale: [f32; 2]) -> [f32; 2] {
    scale.map(safe_mv_scale)
}

/// Guards non-positive / non-finite pre-exposure values (falling back to `1.0`).
fn safe_pre_exposure(v: f32) -> f32 {
    if !v.is_finite() || v <= 0.0 { 1.0 } else { v }
}

/// Guards non-positive / non-finite frame time deltas (falling back to `16.667` ms).
fn safe_frame_ms(v: f32) -> f32 {
    if !v.is_finite() || v <= 0.0 { 16.667 } else { v }
}

/// Replaces non-positive/non-finite pre-exposure and non-positive/non-finite frame deltas.
fn sanitize_scalars(pre_exposure: f32, frame_ms: f32) -> (f32, f32) {
    (safe_pre_exposure(pre_exposure), safe_frame_ms(frame_ms))
}

/// A DLSS feature and the parameter map it is evaluated with. Released
/// when the last share goes: the context's, and each host list's that
/// evaluated it ([`crate::host::HostList::hold`]), let go once it has run.
struct Feature {
    handle: usize,
    params: usize,
    history: History,
    /// Render and output size it was made for.
    render: [u32; 2],
    output: [u32; 2],
    /// Made to find the exposure itself (the context's flag, or a dispatch
    /// without an exposure texture).
    auto_exposure: bool,
    /// Render preset hint this feature was created with.
    preset: u32,
    /// For Ray Reconstruction: whether roughness is packed in `GBuffer.Normals.w`.
    roughness_packed: bool,
    /// Last written NGX parameters under `VICTORY_DLSS_FAST_RECORD=1`.
    last_eval: Mutex<Option<LastEvalParams>>,
    /// True until the first foreground dispatch reuses a feature pre-created
    /// ahead during loading (`XIAOHU_DLSS_PRECREATE`).
    precreated: AtomicBool,
}

/// Maximum wait for an obsolete NGX feature held by in-flight command lists to
/// retire before allowing a replacement to be allocated alongside it.
const REMAKE_MAX_WAIT: Duration = Duration::from_secs(3);

/// Settle delay before recreating an NGX feature after a resolution or quality
/// mode change while `XIAOHU_DLSS_RR_SHADOWS=1` is active (prevents VRAM pileups
/// during rapid menu changes; never applied when RR is off).
const REMAKE_SETTLE: Duration = Duration::from_millis(1000);

/// Pure decision step when replacing an existing NGX feature whose dimensions
/// or configuration changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemakeStep {
    /// Requested config has not stayed stable for `settle` yet.
    Settling,
    /// Waiting for an obsolete feature (or an earlier timeout survivor) to retire
    /// so at most two NGX features ever coexist in VRAM.
    Releasing,
    /// Safe to allocate the replacement feature now.
    Make,
}

fn remake_step(
    stable: Duration,
    settle: Duration,
    old_alive: bool,
    survivor_alive: bool,
    waited: Duration,
) -> RemakeStep {
    if stable < settle {
        RemakeStep::Settling
    } else if old_alive && (survivor_alive || waited < REMAKE_MAX_WAIT) {
        RemakeStep::Releasing
    } else {
        RemakeStep::Make
    }
}

/// Tracks retiring NGX features so rapid menu/resolution switches do not stack
/// more than two live features in VRAM simultaneously.
struct FeatureRemake<K: Copy + PartialEq> {
    old: Option<Weak<Feature>>,
    survivor: Option<Weak<Feature>>,
    asked: Option<(K, Instant)>,
    gave_up: Option<Instant>,
    last_log: Option<Instant>,
}

impl<K: Copy + PartialEq> Default for FeatureRemake<K> {
    fn default() -> Self {
        Self {
            old: None,
            survivor: None,
            asked: None,
            gave_up: None,
            last_log: None,
        }
    }
}

impl<K: Copy + PartialEq> FeatureRemake<K> {
    /// Checks whether a replacement feature for `key` may be created now.
    /// First creation (no prior feature released) always returns `true`.
    #[allow(clippy::too_many_arguments)]
    fn ready_to_make(
        &mut self,
        key: K,
        just_dropped: Option<&Arc<Feature>>,
        now: Instant,
        settle: Duration,
        label: &str,
        render: [u32; 2],
        upscale: [u32; 2],
    ) -> bool {
        if let Some(prev) = just_dropped {
            self.old = Some(Arc::downgrade(prev));
            self.gave_up = Some(now);
        }
        let Some(gave_up) = self.gave_up else {
            return true;
        };
        let since = match self.asked {
            Some((prev_key, t)) if prev_key == key => t,
            _ => {
                self.asked = Some((key, now));
                now
            }
        };
        let old_alive = match just_dropped {
            Some(arc) => Arc::strong_count(arc) > 1,
            None => self.old.as_ref().is_some_and(|w| w.strong_count() > 0),
        };
        let survivor_alive = self.survivor.as_ref().is_some_and(|w| w.strong_count() > 0);
        if !survivor_alive {
            self.survivor = None;
        }
        let waited = now.saturating_duration_since(gave_up);
        let step = remake_step(
            now.saturating_duration_since(since),
            settle,
            old_alive,
            survivor_alive,
            waited,
        );
        if step == RemakeStep::Make {
            if old_alive {
                self.survivor = self.old.clone();
                tracing::info!(
                    feature = label,
                    waited_ms = waited.as_millis() as u64,
                    "{label}: previous feature outlived release wait; keeping survivor guard (max 2 live)"
                );
            }
            self.old = None;
            self.asked = None;
            self.gave_up = None;
            return true;
        }
        if self.last_log.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(5)) {
            self.last_log = Some(now);
            tracing::info!(
                feature = label,
                render = format_args!("{}x{}", render[0], render[1]),
                upscale = format_args!("{}x{}", upscale[0], upscale[1]),
                waiting_for = if step == RemakeStep::Settling { "mode change to settle" } else { "old feature release" },
                "{label}: holding replacement feature creation"
            );
        }
        false
    }
}

/// Consecutive dispatches can straddle a pause even when the title reports
/// a normal frame time. Measure the gap on the host before reusing history.
const MAX_HISTORY_GAP_US: u64 = 1_000_000;

/// `XIAOHU_UPSCALER_HISTORY_GAP` (on): FSR starts its history anew after a
/// dispatch that did not reach it, and FSR and XeSS after a second without one,
/// as DLSS does ([`History`]).
pub(crate) fn history_gap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_alias(
        &ON,
        "XIAOHU_UPSCALER_HISTORY_GAP",
        "VICTORY_UPSCALER_HISTORY_GAP",
        "FSR and XeSS start their history anew after a pause, as DLSS does",
    )
}

/// Only the dispatch following a successful evaluation can reproject from
/// this feature's history. The title's motion vectors span one frame.
/// (FSR's and XeSS's contexts keep one too: [`history_gap`].)
#[derive(Default)]
pub(crate) struct History {
    /// Context dispatches start at one. Zero means the feature has no history.
    next_dispatch: AtomicU64,
    /// Start of this feature's last evaluation, under the same NGX lock as `next_dispatch`.
    last_evaluation_us: AtomicU64,
}

impl History {
    /// Called under the NGX lock, together with the evaluation.
    pub(crate) fn needs_reset_at(&self, dispatch: u64, title_reset: bool, now_us: u64) -> bool {
        title_reset
            || self.next_dispatch.load(Relaxed) != dispatch
            || now_us.saturating_sub(self.last_evaluation_us.load(Relaxed)) > MAX_HISTORY_GAP_US
    }

    #[cfg(test)]
    fn needs_reset(&self, dispatch: u64, title_reset: bool) -> bool {
        self.needs_reset_at(dispatch, title_reset, 0)
    }

    /// Whether the feature has a history that `dispatch` does not follow:
    /// one or more dispatches since its last evaluation never reached NGX.
    fn skipped(&self, dispatch: u64) -> bool {
        let next = self.next_dispatch.load(Relaxed);
        next != 0 && next != dispatch
    }

    fn evaluated_at(&self, dispatch: u64, result: u32, now_us: u64) {
        self.ran_at(dispatch, succeeded(result), now_us);
    }

    /// `dispatch` was recorded at `now_us` (`ok`), or the call failed.
    pub(crate) fn ran_at(&self, dispatch: u64, ok: bool, now_us: u64) {
        self.last_evaluation_us.store(now_us, Relaxed);
        self.next_dispatch.store(if ok { dispatch.wrapping_add(1) } else { 0 }, Relaxed);
    }

    #[cfg(test)]
    fn evaluated(&self, dispatch: u64, result: u32) {
        self.evaluated_at(dispatch, result, 0);
    }
}

impl Drop for Feature {
    fn drop(&mut self) {
        let Some(ngx) = NGX.get() else { return };
        let _held = lock();
        // SAFETY: a handle and a map from the core, used by nothing that is
        // still to run (every list that evaluated it held a share).
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = %result_text(result), "DLSS: a feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
        RELEASED.fetch_add(1, Relaxed);
    }
}

/// What a Super Resolution feature is made for, or a dispatch asks of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SrShape {
    /// Render size the feature takes (at least the dispatch's).
    render: [u32; 2],
    output: [u32; 2],
    /// Finds the exposure itself (the context's flag, or a dispatch without
    /// an exposure texture).
    auto_exposure: bool,
    /// Render preset hint this feature was made with.
    preset: u32,
}

/// Whether a render size is at most its output on both sides. NGX refuses a
/// feature made for a larger one, and a feature cannot be given more than it
/// was made for, so a dispatch of such a size is not passed to NGX.
fn fits_output(render: [u32; 2], output: [u32; 2]) -> bool {
    render[0] <= output[0] && render[1] <= output[1]
}

/// Whether a feature made for `made` evaluates a dispatch that asks `asked`:
/// the same output and preset, a render size it takes, and its own exposure
/// where the dispatch gives none.
fn sr_feature_fits(made: SrShape, asked: SrShape) -> bool {
    made.output == asked.output
        && asked.render[0] <= made.render[0]
        && asked.render[1] <= made.render[1]
        && made.preset == asked.preset
        && (made.auto_exposure || !asked.auto_exposure)
}

/// What a context has of NGX: the SR feature (an `F`) it evaluates.
enum Slot<F> {
    Empty,
    Made(SrShape, Arc<F>),
    /// The last feature asked for could not be made: while the title asks the
    /// same shape it is tried again a few times ([`Refusal`]).
    Refused(SrShape, Refusal),
}

/// How often NGX refused a shape in a row, and when it did last. Without a
/// feature the title's upscaled picture is not written: it stands still under
/// a live interface. A refusal is as a rule a moment without card memory (a
/// new mode's feature is made while the old one still runs, or a save loads
/// over the last world), so the same shape is asked for again after
/// [`REFUSED_AGAIN`], twice as long after each refusal, [`REFUSED_MOST`]
/// times in all: a creation takes the recording thread's time, and one that
/// always fails is no use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    times: u32,
    at: Instant,
}

const REFUSED_AGAIN: Duration = Duration::from_secs(1);
const REFUSED_MOST: u32 = 7;

impl Refusal {
    /// Refused once more at `now`, after `before` (none: for the first time).
    pub(crate) fn after(before: Option<Refusal>, now: Instant) -> Refusal {
        Refusal { times: before.map_or(0, |b| b.times) + 1, at: now }
    }

    /// Whether the shape is asked for again at `now`.
    pub(crate) fn over(self, now: Instant) -> bool {
        self.times < REFUSED_MOST
            && now.saturating_duration_since(self.at) >= REFUSED_AGAIN * (1 << (self.times.max(1) - 1))
    }
}

/// What a context's [`Slot`] has for a dispatch.
enum Found<F> {
    Fits(Arc<F>),
    Refused,
    /// A feature of this shape is to be made.
    Missing(SrShape),
}

/// Result of trying to create a replacement feature inside [`find_or_make`].
enum MakeOutcome<F> {
    Made(F),
    Refused,
    /// Creation was deferred (for example while `FeatureRemake` settles):
    /// clear any replaced feature without caching a refusal.
    Deferred,
}

impl<F> Slot<F> {
    fn find(&self, asked: SrShape, create: SrShape, now: impl Fn() -> Instant) -> Found<F> {
        match self {
            Slot::Made(made, feature) if sr_feature_fits(*made, asked) => Found::Fits(feature.clone()),
            Slot::Refused(refused, refusal) if *refused == create && !refusal.over(now()) => Found::Refused,
            Slot::Made(_, _) | Slot::Refused(_, _) | Slot::Empty => Found::Missing(create),
        }
    }
}

/// The feature in `slot` for a dispatch that asks `asked` (creating `create`
/// on a miss), made by `make` if there is none that fits, and whether NGX
/// creation ran. None: NGX refused it or creation was deferred.
///
/// `make` runs under `ngx` alone (NGX's calls are serialised), never under
/// the slot's lock. The order of the two is `ngx`, then `slot`, and the slot
/// is looked at again under `ngx`: of two lists that miss at once the second
/// finds what the first made. Any replaced feature is dropped only after both
/// locks are released, because [`Feature`]'s `Drop` takes `ngx`.
fn find_or_make<F>(
    slot: &Mutex<Slot<F>>,
    ngx: &Mutex<()>,
    asked: SrShape,
    create: SrShape,
    make: impl FnOnce(SrShape, Option<&Arc<F>>) -> MakeOutcome<F>,
) -> (Option<Arc<F>>, bool) {
    find_or_make_at(slot, ngx, asked, create, Instant::now, make)
}

/// [`find_or_make`] with the clock given ([`Refusal::over`]).
fn find_or_make_at<F>(
    slot: &Mutex<Slot<F>>,
    ngx: &Mutex<()>,
    asked: SrShape,
    create: SrShape,
    now: impl Fn() -> Instant,
    make: impl FnOnce(SrShape, Option<&Arc<F>>) -> MakeOutcome<F>,
) -> (Option<Arc<F>>, bool) {
    match slot.lock().unwrap_or_else(|e| e.into_inner()).find(asked, create, &now) {
        Found::Fits(feature) => return (Some(feature), false),
        Found::Refused => return (None, false),
        Found::Missing(_) => {}
    }
    let (feature, replaced, made_here) = {
        let _held = ngx.lock().unwrap_or_else(|e| e.into_inner());
        let (shape, prev, before) = {
            let s = slot.lock().unwrap_or_else(|e| e.into_inner());
            match s.find(asked, create, &now) {
                Found::Fits(feature) => return (Some(feature), false),
                Found::Refused => return (None, false),
                Found::Missing(shape) => {
                    let prev = match &*s {
                        Slot::Made(_, f) => Some(f.clone()),
                        _ => None,
                    };
                    let before = match &*s {
                        Slot::Refused(refused, refusal) if *refused == shape => refusal.times,
                        _ => 0,
                    };
                    (shape, prev, before)
                }
            }
        };
        let outcome = make(shape, prev.as_ref());
        let (feature, now, made_here) = match outcome {
            MakeOutcome::Made(f) => {
                if before > 0 {
                    tracing::info!(refused_before = before, "DLSS: the feature NGX refused was made at a later try");
                }
                let arc = Arc::new(f);
                (Some(arc.clone()), Slot::Made(shape, arc), true)
            }
            MakeOutcome::Refused => {
                let times = before + 1;
                if times == REFUSED_MOST {
                    tracing::warn!(
                        times,
                        render = format_args!("{}x{}", shape.render[0], shape.render[1]),
                        output = format_args!("{}x{}", shape.output[0], shape.output[1]),
                        "DLSS: NGX refused this feature every time; not asked again until the title asks for another size or mode"
                    );
                }
                (None, Slot::Refused(shape, Refusal { times, at: now() }), true)
            }
            MakeOutcome::Deferred => (None, Slot::Empty, false),
        };
        let replaced = std::mem::replace(&mut *slot.lock().unwrap_or_else(|e| e.into_inner()), now);
        (feature, (replaced, prev), made_here)
    };
    drop(replaced);
    (feature, made_here)
}

/// A context the title made.
struct Context {
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    /// Held for a look or a swap only, never across a call into NGX
    /// ([`find_or_make`]). Shared as an `Arc` so `XIAOHU_DLSS_PRECREATE` can
    /// hold a `Weak` on `alloc_bg` without ever dangling past `destroy_context`.
    feature: Arc<Mutex<Slot<Feature>>>,
    rr_feature: Mutex<Option<Arc<Feature>>>,
    /// Includes dispatches for which the title's list or inputs were unavailable.
    dispatches: AtomicU64,
    rr_refused: Mutex<Option<([u32; 2], [u32; 2], bool, bool, u32)>>,
    sr_remake: Mutex<FeatureRemake<([u32; 2], [u32; 2], bool, u32)>>,
    rr_remake: Mutex<FeatureRemake<([u32; 2], [u32; 2], bool, bool, u32)>>,
    /// Made for FSR: the runtime's side ([`crate::fsr`]); none, for DLSS or XeSS.
    fsr: Option<crate::fsr::Context>,
    /// Made for Intel XeSS-SR ([`crate::xess`]); none, for DLSS or FSR.
    xess: Option<crate::xess::Context>,
}

/// Since the start: features made and released, the detour's answers that
/// were not the title's, and `XIAOHU_DLSS_PRECREATE` completions / reuses.
static CREATED: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);
static FORCED: AtomicU64 = AtomicU64::new(0);
static PRECREATED: AtomicU64 = AtomicU64::new(0);
static PRECREATE_USED: AtomicU64 = AtomicU64::new(0);
/// Since the last report: evaluations, failed evaluations or creations,
/// resets asked, dispatches with nothing recorded (no host list or
/// resource), dispatches without an exposure texture, queries by type
/// (phase count, jitter, memory, other), and descriptions not known.
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static NO_EXPOSURE: AtomicU64 = AtomicU64::new(0);
static QUERIES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The last dispatch's render and output size.
static SIZES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// The jitter passed since the last report: x and y, least and most.
#[cfg(feature = "diagnostics")]
static JITTER: Mutex<Option<[f32; 4]>> = Mutex::new(None);
/// Diagnostics: the pre-exposure passed since the last report, least and
/// most, and how many were not finite.
#[cfg(feature = "diagnostics")]
static PRE_EXPOSURE: Mutex<Option<([f32; 2], u64)>> = Mutex::new(None);

/// Diagnostics: what a dispatch asks, as far as it stays the same from
/// frame to frame: the five resources (colour, depth, motion vectors,
/// exposure, output), the render and output sizes, a reset, and whether
/// the pre-exposure and the frame's time are finite and above 0.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Asked {
    resources: [usize; 5],
    sizes: [u32; 4],
    reset: bool,
    sound: [bool; 2],
}

/// Diagnostics: a line at each dispatch that asks something other than the
/// one before it ([`Asked`]), the first 200: the log then has the frame at
/// which the title changed a resource, asked a reset or passed a value no
/// evaluation can use (a picture that goes black and stays so after a
/// change of scene is one of these, or is not the upscaler's).
#[cfg(feature = "diagnostics")]
fn asked(now: Asked, pre_exposure: f32, frame_ms: f32) {
    static LAST: Mutex<Option<Asked>> = Mutex::new(None);
    static SAID: AtomicU64 = AtomicU64::new(0);
    {
        let mut p = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner());
        let p = p.get_or_insert(([f32::MAX, f32::MIN], 0));
        if pre_exposure.is_finite() {
            p.0 = [p.0[0].min(pre_exposure), p.0[1].max(pre_exposure)];
        } else {
            p.1 += 1;
        }
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last == Some(now) {
        return;
    }
    let first = last.is_none();
    *last = Some(now);
    drop(last);
    if first || SAID.fetch_add(1, Relaxed) >= 200 {
        return;
    }
    let [colour, depth, vectors, exposure, output] = now.resources;
    tracing::debug!(
        frame = crate::frame::current(),
        colour = format_args!("{colour:#x}"),
        depth = format_args!("{depth:#x}"),
        motion_vectors = format_args!("{vectors:#x}"),
        exposure = format_args!("{exposure:#x}"),
        output = format_args!("{output:#x}"),
        render = format_args!("{}x{}", now.sizes[0], now.sizes[1]),
        upscale = format_args!("{}x{}", now.sizes[2], now.sizes[3]),
        reset = now.reset,
        pre_exposure,
        frame_ms,
        "upscaler: a dispatch asks other than the one before it"
    );
}

fn header_type(desc: *const u8) -> u64 {
    // SAFETY: the title passes a description, its type first.
    unsafe { desc.cast::<u64>().read_unaligned() }
}

fn read<T: Copy>(desc: *const u8, offset: usize) -> T {
    // SAFETY: a field of the description the title passed, by the layout
    // of `ffx_upscale.h`.
    unsafe { desc.add(offset).cast::<T>().read_unaligned() }
}

/// `ffxCreateContext(context, description, allocator)`: a context for the
/// upscaler taken ([`upscaler_of`]), fixed for its life; with the title's
/// own taken (the title took the FidelityFX path itself), for the default.
/// A context is written whatever the runtime answered: the title does not
/// test the result (`gctx_ffx_fsr_create_context_q`).
pub extern "system" fn create_context(context: *mut *mut c_void, desc: *const u8, _alloc: *const c_void) -> u32 {
    let _zone = xiaohu_tracy::zone!("upscaler: create context");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != CREATE_UPSCALE {
        once_unknown("create", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    let mut upscaler = match upscaler_of(taken()) {
        OWN => default_order_for(active_vendor_id())
            .into_iter()
            .find(|&u| ready(u))
            .unwrap_or(DLSS),
        u => u,
    };
    let (fsr, xess, code) = match upscaler {
        FSR => {
            let (fsr, code) = crate::fsr::create(desc);
            (Some(fsr), None, code)
        }
        XESS => match crate::xess::create(desc) {
            Some(xess) => (None, Some(xess), FFX_OK),
            None => {
                let fallback = fallback_without_xess(ready);
                tracing::warn!(
                    fallback = name(fallback),
                    "XeSS: context creation failed; falling back to {}",
                    name(fallback)
                );
                upscaler = fallback;
                if crate::xess::tries_again() {
                    stand_in_taken(&TAKEN, fallback);
                }
                match fallback {
                    FSR => {
                        let (fsr, code) = crate::fsr::create(desc);
                        (Some(fsr), None, code)
                    }
                    _ => (None, None, FFX_OK),
                }
            }
        },
        _ => (None, None, FFX_OK),
    };
    let max_render = [read(desc, 0x14), read(desc, 0x18)];
    let max_upscale = [read(desc, 0x1C), read(desc, 0x20)];
    if max_render[0] > 0 && max_upscale[0] > 0 {
        LAST_RENDER_OUTPUT_W.store(
            u64::from(max_render[0]) << 32 | u64::from(max_upscale[0]),
            Relaxed,
        );
    }
    let feature_slot = Arc::new(Mutex::new(Slot::Empty));
    let ctx = Context {
        flags: read(desc, 0x10),
        max_render,
        max_upscale,
        feature: Arc::clone(&feature_slot),
        rr_feature: Mutex::new(None),
        dispatches: AtomicU64::new(0),
        rr_refused: Mutex::new(None),
        sr_remake: Mutex::new(FeatureRemake::default()),
        rr_remake: Mutex::new(FeatureRemake::default()),
        fsr,
        xess,
    };
    let precreate_job = if crate::perf_flags::dlss_precreate()
        && ctx.fsr.is_none()
        && ctx.xess.is_none()
        && !crate::dlss_rr::switch_requested()
        && NGX.get().is_some()
    {
        precreate_shape(
            ctx.max_render,
            ctx.max_upscale,
            ctx.flags,
            auto_exposure_override(),
            active_preset(),
        )
        .map(|shape| PrecreateJob {
            slot: Arc::downgrade(&feature_slot),
            flags: ctx.flags,
            shape,
        })
    } else {
        None
    };
    tracing::info!(
        upscaler = name(upscaler),
        flags = format_args!("{:#x}", ctx.flags),
        hdr = ctx.flags & FFX_HDR != 0,
        depth_inverted = ctx.flags & FFX_DEPTH_INVERTED != 0,
        auto_exposure = ctx.flags & FFX_AUTO_EXPOSURE != 0,
        max_render = format_args!("{}x{}", ctx.max_render[0], ctx.max_render[1]),
        max_upscale = format_args!("{}x{}", ctx.max_upscale[0], ctx.max_upscale[1]),
        "upscaler: the title made its FidelityFX context"
    );
    // SAFETY: the title's slot for the context.
    unsafe { context.write(Box::into_raw(Box::new(ctx)).cast()) };
    if let Some(job) = precreate_job {
        crate::alloc_bg::enqueue_dlss_precreate(job);
    }
    code
}

/// `ffxDestroyContext(context, allocator)`.
pub extern "system" fn destroy_context(context: *mut *mut c_void, _alloc: *const c_void) -> u32 {
    if context.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: made by `create_context`; the title destroys it once.
    drop(unsafe { Box::from_raw(ctx.cast::<Context>()) });
    // SAFETY: the title's slot.
    unsafe { context.write(std::ptr::null_mut()) };
    tracing::debug!("upscaler: the title destroyed its FidelityFX context");
    FFX_OK
}

/// FSR's Halton number (`ffx_fsr3upscaler.cpp` `halton`).
fn halton(index: i32, base: i32) -> f32 {
    let (mut f, mut result) = (1.0f32, 0.0f32);
    let mut current = index;
    while current > 0 {
        f /= base as f32;
        result += f * (current % base) as f32;
        current = (current as f32 / base as f32).floor() as i32;
    }
    result
}

/// `ffxQuery(context, description)`: on an FSR context the runtime's
/// answer ([`crate::fsr::query`]), else answered here.
pub extern "system" fn query(context: *mut *mut c_void, desc: *mut u8) -> u32 {
    if desc.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = if context.is_null() { std::ptr::null_mut() } else { unsafe { context.read() } };
    if !ctx.is_null() {
        // SAFETY: made by `create_context`, alive until the title destroys
        // it.
        let ctx = unsafe { &*ctx.cast::<Context>() };
        if let Some(fsr) = &ctx.fsr
            && let Some(code) = crate::fsr::query(fsr, desc)
        {
            let i = match header_type(desc) {
                QUERY_PHASE_COUNT => 0,
                QUERY_JITTER_OFFSET => 1,
                _ => 2,
            };
            QUERIES[i].fetch_add(1, Relaxed);
            return code;
        }
    }
    let desc = desc.cast_const();
    match header_type(desc) {
        QUERY_PHASE_COUNT => {
            QUERIES[0].fetch_add(1, Relaxed);
            let render: u32 = read(desc, 0x10);
            let display: u32 = read(desc, 0x14);
            let out: *mut i32 = read(desc, 0x18);
            if render == 0 || out.is_null() {
                return FFX_PARAMETER;
            }
            let count = jitter_phase_count(render, display);
            // SAFETY: the title's out pointer.
            unsafe { out.write(count) };
            FFX_OK
        }
        QUERY_JITTER_OFFSET => {
            QUERIES[1].fetch_add(1, Relaxed);
            let index: i32 = read(desc, 0x10);
            let count: i32 = read(desc, 0x14);
            let (x, y): (*mut f32, *mut f32) = (read(desc, 0x18), read(desc, 0x20));
            if count <= 0 || x.is_null() || y.is_null() {
                return FFX_PARAMETER;
            }
            let i = index.rem_euclid(count) + 1;
            // SAFETY: the title's out pointers.
            unsafe {
                x.write(halton(i, 2) - 0.5);
                y.write(halton(i, 3) - 0.5);
            }
            FFX_OK
        }
        QUERY_GPU_MEMORY => {
            QUERIES[2].fetch_add(1, Relaxed);
            let out: *mut u64 = read(desc, 0x10);
            if out.is_null() {
                return FFX_PARAMETER;
            }
            // SAFETY: `FfxApiEffectMemoryUsage`: total, aliasable.
            unsafe {
                out.write_unaligned(0);
                out.add(1).write_unaligned(0);
            }
            FFX_OK
        }
        other => {
            QUERIES[3].fetch_add(1, Relaxed);
            once_unknown("query", other);
            FFX_UNKNOWN_DESCTYPE
        }
    }
}

/// Halton jitter phase count for a render-to-display width ratio, matching
/// NVIDIA DLSS Programming Guide section 3.7.1 and FidelityFX FSR2/FSR3:
/// `ceil(8 * (display / render)^2)`, clamped to at least 1.
fn jitter_phase_count(render: u32, display: u32) -> i32 {
    if render == 0 || display == 0 {
        return 1;
    }
    let ratio = f64::from(display) / f64::from(render);
    (8.0 * ratio * ratio).ceil().clamp(1.0, f64::from(i32::MAX)) as i32
}

fn once_unknown(call: &str, kind: u64) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::warn!(call, kind = format_args!("{kind:#x}"), "DLSS: a FidelityFX description of a kind not answered (said once)");
    }
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result = %result_text(result),
            "DLSS: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// The perf-quality value for a render-to-output ratio. A size on the
/// title's grid ([`xiaohu_core::upscale::GRID`]) lies a little to either side
/// of its mode's ratio.
fn perf_quality(ratio: f32) -> i32 {
    match ratio {
        r if r >= 0.98 => 5,  // DLAA
        r if r >= 0.74 => 4,  // UltraQuality (0.77)
        r if r >= 0.65 => 2,  // MaxQuality (0.667)
        r if r >= 0.57 => 1,  // Balanced (0.58)
        r if r >= 0.49 => 0,  // MaxPerf (0.5)
        _ => 3,               // UltraPerformance (0.333)
    }
}

/// Some libraries refuse Ultra Quality. Keep the last result with its handle:
/// it decides whether a different request could work in this run.
fn create_sr(
    quality: i32,
    mut create: impl FnMut(i32) -> (u32, *mut c_void),
) -> (i32, u32, *mut c_void) {
    let (first, handle) = create(quality);
    if quality != 4 || (succeeded(first) && !handle.is_null()) {
        return (quality, first, handle);
    }
    let (retry, handle) = create(2);
    if succeeded(retry) && !handle.is_null() {
        tracing::info!("DLSS: PerfQualityValue=4 (UltraQuality) refused by DLL; fell back to MaxQuality (2) at Ultra Quality render size");
    } else {
        tracing::warn!(first = %result_text(first), retry = %result_text(retry), "DLSS: both quality requests failed");
    }
    (2, retry, handle)
}

/// Makes a feature on `list` for a render size up to `render` and an output
/// of `output`.
fn make_feature(
    ngx: &Ngx,
    ctx: &Context,
    list: *mut c_void,
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
    preset: u32,
) -> Option<Feature> {
    make_feature_with_flags(ngx, ctx.flags, list, render, output, auto_exposure, preset, false)
}

#[allow(clippy::too_many_arguments)]
fn make_feature_with_flags(
    ngx: &Ngx,
    ctx_flags: u32,
    list: *mut c_void,
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
    preset: u32,
    precreated: bool,
) -> Option<Feature> {
    let _zone = xiaohu_tracy::zone!("upscaler: make the feature");
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        once_failed("allocating a parameter map", result);
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    let quality = perf_quality(render[0] as f32 / output[0].max(1) as f32);
    let mut flags = 0;
    if ctx_flags & FFX_HDR != 0 {
        flags |= DLSS_IS_HDR;
    }
    if ctx_flags & FFX_DISPLAY_RESOLUTION_MV == 0 {
        flags |= DLSS_MV_LOW_RES;
    }
    if ctx_flags & FFX_MV_JITTERED != 0 {
        flags |= DLSS_MV_JITTERED;
    }
    if ctx_flags & FFX_DEPTH_INVERTED != 0 {
        flags |= DLSS_DEPTH_INVERTED;
    }
    if auto_exposure {
        flags |= DLSS_AUTO_EXPOSURE;
    }
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", render[0]);
    map.set_u32(c"Height", render[1]);
    map.set_u32(c"OutWidth", output[0]);
    map.set_u32(c"OutHeight", output[1]);
    map.set_i32(c"DLSS.Feature.Create.Flags", flags);
    map.set_i32(c"DLSS.Enable.Output.Subrects", 0);
    map.set_i32(c"FreeMemOnReleaseFeature", 1);
    crate::ngxmem::give(&map);
    for hint in [
        c"DLSS.Hint.Render.Preset.DLAA",
        c"DLSS.Hint.Render.Preset.Quality",
        c"DLSS.Hint.Render.Preset.Balanced",
        c"DLSS.Hint.Render.Preset.Performance",
        c"DLSS.Hint.Render.Preset.UltraPerformance",
        c"DLSS.Hint.Render.Preset.UltraQuality",
    ] {
        map.set_u32(hint, preset);
    }
    // (What the feature takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the DLSS feature is made");
    let (quality, result, handle) = create_sr(quality, |value| {
        map.set_i32(c"PerfQualityValue", value);
        let mut handle = std::ptr::null_mut();
        // SAFETY: an open host list, a map of the core's and its out pointer.
        let result = unsafe { (ngx.create)(list, NGX_FEATURE_SUPER_SAMPLING, params, &mut handle) };
        (result, handle)
    });
    memory("right after the DLSS feature is made");
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        once_failed("creating the feature", result);
        if refused_for_run(result, SR_MADE.load(Relaxed)) {
            dlss_refused(result);
        }
        return None;
    }
    CREATED.fetch_add(1, Relaxed);
    SR_MADE.store(true, Relaxed);
    tracing::info!(
        render = format_args!("{}x{}", render[0], render[1]),
        output = format_args!("{}x{}", output[0], output[1]),
        perf_quality = quality,
        preset = preset_name(preset),
        flags = format_args!("{flags:#x}"),
        precreated,
        "DLSS: feature made"
    );
    Some(Feature {
        handle: handle as usize,
        params: params as usize,
        history: History::default(),
        render,
        output,
        auto_exposure,
        preset,
        roughness_packed: false,
        last_eval: Mutex::new(None),
        precreated: AtomicBool::new(precreated),
    })
}

/// Background job queued on `alloc_bg` right after `create_context` when
/// `XIAOHU_DLSS_PRECREATE=1`.
pub(crate) struct PrecreateJob {
    slot: Weak<Mutex<Slot<Feature>>>,
    flags: u32,
    shape: SrShape,
}

/// Computes the initial DLSS Super Resolution feature shape known at
/// `create_context` time, or `None` when dimensions are missing.
fn precreate_shape(
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    flags: u32,
    auto_exposure_override: Option<bool>,
    preset: u32,
) -> Option<SrShape> {
    if max_render[0] == 0
        || max_render[1] == 0
        || max_upscale[0] == 0
        || max_upscale[1] == 0
    {
        return None;
    }
    let render = [
        max_render[0].min(max_upscale[0]),
        max_render[1].min(max_upscale[1]),
    ];
    let auto_exposure = auto_exposure_override.unwrap_or(flags & FFX_AUTO_EXPOSURE != 0);
    Some(SrShape {
        render,
        output: max_upscale,
        auto_exposure,
        preset,
    })
}

/// Installs a pre-created feature into `slot` only if the owning `Context` is
/// still alive and `slot` is still `Slot::Empty`. Returns `Err(feature)` so the
/// caller drops any unused feature outside locks (`Feature::drop` takes `LOCK`).
fn install_precreated<F>(
    slot: &Mutex<Slot<F>>,
    shape: SrShape,
    feature: F,
    context_alive: bool,
) -> Result<Arc<F>, F> {
    if !context_alive {
        return Err(feature);
    }
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if !matches!(*guard, Slot::Empty) {
        return Err(feature);
    }
    let arc = Arc::new(feature);
    *guard = Slot::Made(shape, Arc::clone(&arc));
    Ok(arc)
}

/// Runs a `XIAOHU_DLSS_PRECREATE` job on an `alloc_bg` worker: creates the
/// DLSS SR feature on a short-lived direct command list, executes and fences
/// its GPU initialization on the graphics queue, and installs the ready feature
/// into the context slot before the first 3D frame dispatches.
pub(crate) fn run_precreate(job: PrecreateJob) {
    if !crate::perf_flags::dlss_precreate() {
        return;
    }
    let Some(slot_arc) = job.slot.upgrade() else {
        return;
    };
    {
        let guard = slot_arc.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(*guard, Slot::Empty) {
            return;
        }
    }
    let Some(ngx) = NGX.get() else { return };
    let Some(host) = crate::host::host() else { return };

    let total_t0 = Instant::now();
    // SAFETY: plain short-lived direct allocator and open command list.
    let (allocator, cmd_list): (ID3D12CommandAllocator, ID3D12GraphicsCommandList) = unsafe {
        let alloc: ID3D12CommandAllocator = match host
            .device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
        {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(error = %e, "DLSS precreate: could not create direct command allocator");
                return;
            }
        };
        let list: ID3D12GraphicsCommandList = match host.device.CreateCommandList(
            0,
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            &alloc,
            None::<&ID3D12PipelineState>,
        ) {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(error = %e, "DLSS precreate: could not create direct command list");
                return;
            }
        };
        (alloc, list)
    };

    let create_t0 = Instant::now();
    let feature = {
        let _ngx_guard = lock();
        if Arc::strong_count(&slot_arc) <= 1
            || !matches!(
                *slot_arc.lock().unwrap_or_else(|e| e.into_inner()),
                Slot::Empty
            )
        {
            return;
        }
        make_feature_with_flags(
            ngx,
            job.flags,
            cmd_list.as_raw(),
            job.shape.render,
            job.shape.output,
            job.shape.auto_exposure,
            job.shape.preset,
            true,
        )
    };
    let create_ms = create_t0.elapsed().as_secs_f64() * 1000.0;
    let Some(feature) = feature else {
        return;
    };

    let gpu_t0 = Instant::now();
    // SAFETY: `cmd_list` was created open and recorded only by `ngx.create`.
    let closed = unsafe { cmd_list.Close() };
    if let Err(e) = closed {
        tracing::warn!(error = %e, "DLSS precreate: closing init command list failed; falling back to first-use creation");
        drop(feature);
        return;
    }
    if let Err(e) = host.execute_bg_direct_and_wait(&cmd_list) {
        tracing::warn!(error = %e, "DLSS precreate: executing init command list failed; falling back to first-use creation");
        drop(feature);
        return;
    }
    // Keep `cmd_list` and `allocator` alive until after GPU completion above.
    drop(cmd_list);
    drop(allocator);
    let gpu_init_ms = gpu_t0.elapsed().as_secs_f64() * 1000.0;

    let installed = {
        let _ngx_guard = lock();
        let context_alive = Arc::strong_count(&slot_arc) > 1;
        install_precreated(&slot_arc, job.shape, feature, context_alive)
    };
    match installed {
        Ok(_) => {
            PRECREATED.fetch_add(1, Relaxed);
            let total_ms = total_t0.elapsed().as_secs_f64() * 1000.0;
            tracing::info!(
                render = format_args!("{}x{}", job.shape.render[0], job.shape.render[1]),
                output = format_args!("{}x{}", job.shape.output[0], job.shape.output[1]),
                preset = preset_name(job.shape.preset),
                auto_exposure = job.shape.auto_exposure,
                create_ms = format_args!("{create_ms:.2}"),
                gpu_init_ms = format_args!("{gpu_init_ms:.2}"),
                total_ms = format_args!("{total_ms:.2}"),
                "DLSS: feature pre-created ahead during loading (XIAOHU_DLSS_PRECREATE)"
            );
        }
        Err(unused) => {
            // Dropped outside `_ngx_guard` because `Feature::drop` acquires `LOCK`.
            drop(unused);
            tracing::info!(
                render = format_args!("{}x{}", job.shape.render[0], job.shape.render[1]),
                output = format_args!("{}x{}", job.shape.output[0], job.shape.output[1]),
                "DLSS: pre-created feature discarded (context destroyed or foreground beat it)"
            );
        }
    }
}

/// Populates an NGX parameter map for shadows-only Ray Reconstruction feature
/// queries/creation and returns `(quality, flags)`.
fn fill_rr_create_params(
    map: Map,
    ctx: &Context,
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
    roughness_packed: bool,
    rr_preset: u32,
) -> (i32, i32) {
    let quality = perf_quality(render[0] as f32 / output[0].max(1) as f32);
    let mut flags = 0;
    if ctx.flags & FFX_HDR != 0 {
        flags |= DLSS_IS_HDR;
    }
    if ctx.flags & FFX_DISPLAY_RESOLUTION_MV == 0 {
        flags |= DLSS_MV_LOW_RES;
    }
    if ctx.flags & FFX_MV_JITTERED != 0 {
        flags |= DLSS_MV_JITTERED;
    }
    if ctx.flags & FFX_DEPTH_INVERTED != 0 {
        flags |= DLSS_DEPTH_INVERTED;
    }
    if auto_exposure {
        flags |= DLSS_AUTO_EXPOSURE;
    }
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", render[0]);
    map.set_u32(c"Height", render[1]);
    map.set_u32(c"OutWidth", output[0]);
    map.set_u32(c"OutHeight", output[1]);
    map.set_i32(c"PerfQualityValue", quality);
    map.set_i32(c"DLSS.Feature.Create.Flags", flags);
    map.set_i32(c"DLSS.Enable.Output.Subrects", 0);
    map.set_i32(c"FreeMemOnReleaseFeature", 1);
    // `NVSDK_NGX_DLSS_Denoise_Mode_DLUnified = 1`, `Roughness_Mode_Packed = 1`.
    map.set_i32(c"DLSS.Denoise.Mode", 1);
    map.set_u32(c"DLSS.Roughness.Mode", u32::from(roughness_packed));
    for hint in [
        c"RayReconstruction.Hint.Render.Preset.DLAA",
        c"RayReconstruction.Hint.Render.Preset.Quality",
        c"RayReconstruction.Hint.Render.Preset.Balanced",
        c"RayReconstruction.Hint.Render.Preset.Performance",
        c"RayReconstruction.Hint.Render.Preset.UltraPerformance",
        c"RayReconstruction.Hint.Render.Preset.UltraQuality",
    ] {
        map.set_u32(hint, rr_preset);
    }
    (quality, flags)
}

/// Optionally asks NGX `GetScratchBufferSize` for Ray Reconstruction's scratch
/// requirement before creating the feature (used by the hard VRAM turn-on guard).
/// Returns `None` if not exported or NGX reports 0 / failure.
fn query_rr_scratch_bytes(
    ngx: &Ngx,
    ctx: &Context,
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
    roughness_packed: bool,
    rr_preset: u32,
) -> Option<u64> {
    let get_scratch = ngx.get_scratch?;
    let _held = lock();
    let mut params = std::ptr::null_mut();
    // SAFETY: NGX parameter allocation under `LOCK`.
    let alloc = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(alloc) || params.is_null() {
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    let _ = fill_rr_create_params(map, ctx, render, output, auto_exposure, roughness_packed, rr_preset);
    let mut size: usize = 0;
    // SAFETY: live parameter map from `allocate` under `LOCK`.
    let res = unsafe { get_scratch(NGX_FEATURE_RAY_RECONSTRUCTION, params, &mut size) };
    // SAFETY: parameter map allocated above.
    unsafe { (ngx.destroy)(params) };
    (succeeded(res) && size > 0).then_some(size as u64)
}

/// Makes an NGX DLSS Ray Reconstruction feature (`NVSDK_NGX_Feature_RayReconstruction = 13`)
/// on `list` for shadows-only denoising up to `render` -> `output`.
#[allow(clippy::too_many_arguments)]
fn make_rr_feature(
    ngx: &Ngx,
    ctx: &Context,
    list: *mut c_void,
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
    roughness_packed: bool,
    rr_preset: u32,
) -> Option<Feature> {
    let _zone = xiaohu_tracy::zone!("upscaler: make the RR feature");
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        crate::dlss_rr::record_failure(&format!("allocating RR parameter map ({})", result_text(result)));
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    let (mut quality, flags) =
        fill_rr_create_params(map, ctx, render, output, auto_exposure, roughness_packed, rr_preset);
    crate::ngxmem::give(&map);
    let mut handle = std::ptr::null_mut();
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the DLSS Ray Reconstruction (shadows) feature is made");
    // SAFETY: an open host list, a map of the core's and its out pointer.
    let mut result = unsafe { (ngx.create)(list, NGX_FEATURE_RAY_RECONSTRUCTION, params, &mut handle) };
    if quality == 4 && (!succeeded(result) || handle.is_null()) {
        // Older or stricter nvngx_dlssd.dll builds can reject PerfQualityValue=4 (UltraQuality);
        // retry with MaxQuality (2) while keeping the 0.77 Ultra Quality render size.
        map.set_i32(c"PerfQualityValue", 2);
        handle = std::ptr::null_mut();
        // SAFETY: same open host list and allocated parameter map.
        let retry = unsafe { (ngx.create)(list, NGX_FEATURE_RAY_RECONSTRUCTION, params, &mut handle) };
        if succeeded(retry) && !handle.is_null() {
            quality = 2;
            result = retry;
            tracing::info!(
                "DLSS Ray Reconstruction (shadows): PerfQualityValue=4 (UltraQuality) refused by DLL; fell back to MaxQuality (2) at Ultra Quality render size"
            );
        }
    }
    memory("right after the DLSS Ray Reconstruction (shadows) feature is made");
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        crate::dlss_rr::record_failure(&format!("creating RR feature ({})", result_text(result)));
        return None;
    }
    CREATED.fetch_add(1, Relaxed);
    tracing::info!(
        render = format_args!("{}x{}", render[0], render[1]),
        output = format_args!("{}x{}", output[0], output[1]),
        perf_quality = quality,
        preset = %crate::dlss_rr::rr_preset_label(rr_preset),
        roughness_packed,
        model = %crate::dlss_rr::model_summary(),
        flags = format_args!("{flags:#x}"),
        "DLSS Ray Reconstruction (shadows): feature made"
    );
    Some(Feature {
        handle: handle as usize,
        params: params as usize,
        history: History::default(),
        render,
        output,
        auto_exposure,
        preset: rr_preset,
        roughness_packed,
        last_eval: Mutex::new(None),
        precreated: AtomicBool::new(false),
    })
}

/// A title resource's host copy, made readable as a draw's shader view is
/// (`draw.rs` `readable`): the title hands its upscaler inputs in a layout
/// shaders read them in.
fn input(list: &crate::host::HostList, resource: This) -> Option<*mut c_void> {
    input_resource(list, resource).map(ID3D12Resource::as_raw)
}

/// As [`input`], the host copy itself (for [`crate::fsr`]).
pub(crate) fn input_resource<'a>(list: &crate::host::HostList, resource: This) -> Option<&'a ID3D12Resource> {
    if resource.is_null() {
        return None;
    }
    let placed = place(list, resource);
    read_by_shaders(list, resource, placed);
    crate::resource::host_resource(resource)
}

/// Whether an input is a view the title placed in the memory of another
/// texture (`crate::resource::alias_of`). On the host it is a texture of its
/// own, which a copy brings up to date (`crate::texture::alias`). It rests in
/// the common layout, which holds both that copy's write and a shader's read,
/// and the title's barriers do not name it: it is never moved for an
/// evaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placed {
    No,
    /// Holds what the host wrote to the texture it is placed in.
    Current,
    /// The copy could not be made: it holds something older.
    Stale,
}

/// Brings input `resource` up to date if it is a placed view. The copy is
/// recorded here, in the layouts the title left, so this comes before any
/// input is moved.
fn place(list: &crate::host::HostList, resource: This) -> Placed {
    match crate::resource::alias_of(resource) {
        None => Placed::No,
        Some(source) if crate::texture::alias(list, resource, &source) => Placed::Current,
        Some(_) => Placed::Stale,
    }
}

/// Notes that compute shaders read input `resource` from here on, in the
/// layout it then is in.
fn read_by_shaders(list: &crate::host::HostList, resource: This, placed: Placed) {
    const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
    #[cfg(feature = "diagnostics")]
    if placed != Placed::Current
        && let Some(t) = crate::resource::host_resource(resource)
        && crate::texture::title_written(t)
    {
        crate::texture::used(resource);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = placed;
    crate::list::uses(list, resource, NON_PIXEL_SHADER_RESOURCE);
}

/// The output's host copy: the title hands its upscaler an output in the
/// unordered access layout.
fn output(list: &crate::host::HostList, resource: This) -> Option<*mut c_void> {
    output_resource(list, resource).map(ID3D12Resource::as_raw)
}

/// As [`output`], the host copy itself (for [`crate::fsr`]).
pub(crate) fn output_resource<'a>(list: &crate::host::HostList, resource: This) -> Option<&'a ID3D12Resource> {
    const UNORDERED_ACCESS: u32 = 0x8;
    if resource.is_null() {
        return None;
    }
    crate::list::uses(list, resource, UNORDERED_ACCESS);
    crate::resource::host_resource(resource)
}

/// Where the dispatch description (`ffx_upscale.h`) names the reactive mask:
/// an `FfxApiResource`, 0x30 bytes each starting from colour at 0x18.
const REACTIVE: usize = 0xD8;
const _: () = {
    assert!(std::mem::size_of::<crate::ffx::Resource>() == 0x30);
    assert!(REACTIVE + std::mem::offset_of!(crate::ffx::Resource, state) == 0x100);
};

/// How the title's reactive mask goes into an evaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MaskUse {
    /// Not given to NGX, which evaluates without one.
    Left,
    /// Given in the layout it is in.
    AsIs,
    /// Given, moved between these legacy D3D12 states for the evaluation and
    /// back after it.
    Moved { from: u32, to: u32 },
}

/// How the reactive mask `mask`, which the title states in
/// `FfxApiResourceState` `stated`, goes into an evaluation that also reads
/// `inputs` and writes `output`. Asked with what became of its copy
/// ([`place`]), so no move is decided before the copy stands.
///
/// Left out: none named, one with no host texture (`has_host`), one whose
/// copy failed (its old contents would mark the wrong pixels), and the output
/// itself, which is not read while it is written. Moved: only a texture the
/// title's barriers drive and no other place names, stated in no read of
/// compute shaders; another place's texture stays as that place needs it.
fn mask_use(mask: This, stated: u32, placed: Placed, has_host: bool, inputs: &[This], output: This) -> MaskUse {
    if mask.is_null() || !has_host || placed == Placed::Stale || mask == output {
        return MaskUse::Left;
    }
    if placed == Placed::Current || stated & crate::ffx::STATE_COMPUTE_READ != 0 || inputs.contains(&mask) {
        return MaskUse::AsIs;
    }
    MaskUse::Moved {
        from: ffx_legacy_state(stated),
        to: ffx_legacy_state(crate::ffx::STATE_COMPUTE_READ),
    }
}

/// Records a cross-queue layout bracket on `list` when DLSS temporarily moves
/// a read-only reactive mask around evaluation (`MaskUse::Moved`), so a
/// concurrent read on another host queue does not overlap with the transition.
fn note_moved_mask(
    list: &crate::host::HostList,
    mask: MaskUse,
    copy: Option<&std::sync::Arc<crate::resource::HostTexture>>,
) {
    if matches!(mask, MaskUse::Moved { .. })
        && let Some(copy) = copy
    {
        list.note_bracket(copy);
    }
}

/// `XIAOHU_UPSCALER_INPUT_ORDER` (on): what DLSS's reactive mask has held for
/// every texture FSR and XeSS move for their dispatch ([`Moves`]).
pub(crate) fn input_order() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_alias(
        &ON,
        "XIAOHU_UPSCALER_INPUT_ORDER",
        "VICTORY_UPSCALER_INPUT_ORDER",
        "inputs FSR and XeSS move are ordered against the other queue, placed ones stay",
    )
}

/// The places of an upscaler dispatch (`ffxDispatchDescUpscale`): colour,
/// depth, motion vectors, exposure, the reactive and the transparency mask,
/// and the output.
pub(crate) const PLACES: usize = 7;
const OUTPUT_PLACE: usize = PLACES - 1;

/// The `FfxApiResourceState` FSR and XeSS take the texture in `place` in.
fn needs(place: usize) -> u32 {
    if place == OUTPUT_PLACE { crate::ffx::STATE_UNORDERED_ACCESS } else { crate::ffx::STATE_COMPUTE_READ }
}

/// The textures of an FSR or XeSS dispatch the title states in no layout the
/// runtime takes: each is moved for the dispatch and back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Moves {
    /// Place, and the legacy D3D12 states before and after; `count` of them.
    moved: [(usize, u32, u32); PLACES],
    count: usize,
    /// Inputs that stay where they are though the title states them in no read
    /// of compute shaders: views placed in another texture's memory
    /// ([`Placed`]), whose copy rests in a layout that holds one.
    placed: [bool; PLACES],
}

impl Moves {
    /// Of the textures `named`, which the title states in `stated`. `hosted`:
    /// it has a host copy; `placed`: it is a placed view, asked only of an
    /// input that would be moved. With `order` ([`input_order`]) a placed view
    /// stays, and a texture two places name is moved once: a second barrier
    /// out of the same layout would find it in another. (The rules of
    /// [`mask_use`].)
    pub(crate) fn of(
        named: &[This; PLACES],
        stated: &[u32; PLACES],
        order: bool,
        hosted: impl Fn(This) -> bool,
        placed: impl Fn(This) -> bool,
    ) -> Moves {
        let mut moves = Moves::default();
        for (i, &texture) in named.iter().enumerate() {
            if texture.is_null() || stated[i] & needs(i) != 0 || !hosted(texture) {
                continue;
            }
            let (from, to) = (ffx_legacy_state(stated[i]), ffx_legacy_state(needs(i)));
            if from == to {
                continue;
            }
            if order && i != OUTPUT_PLACE {
                let elsewhere = (0..PLACES).any(|j| {
                    j != i && named[j] == texture && (j < i || j == OUTPUT_PLACE || stated[j] & needs(j) != 0)
                });
                if elsewhere {
                    continue;
                }
                if placed(texture) {
                    moves.placed[i] = true;
                    continue;
                }
            }
            moves.moved[moves.count] = (i, from, to);
            moves.count += 1;
        }
        moves
    }

    /// Place, state before and state after of each texture that is moved.
    pub(crate) fn list(&self) -> &[(usize, u32, u32)] {
        &self.moved[..self.count]
    }

    /// The `FfxApiResourceState` the texture in place `i` is in between
    /// [`Moves::go`] and the way back.
    pub(crate) fn stated(&self, i: usize, named: &[This; PLACES], stated: &[u32; PLACES]) -> u32 {
        // (The same texture in another input's place.)
        let same = |j: usize| j == i || (j != OUTPUT_PLACE && i != OUTPUT_PLACE && named[j] == named[i]);
        let stays = (0..PLACES).any(|j| self.placed[j] && same(j));
        // Not moved because the other place says it is ready to be read.
        let ready = !named[i].is_null() && (0..PLACES).any(|j| j != i && same(j) && stated[j] & needs(j) != 0);
        if stays || ready || self.list().iter().any(|m| same(m.0)) { needs(i) } else { stated[i] }
    }

    /// Notes on `list` that it takes the moved textures to another layout and
    /// back ([`note_moved_mask`] for DLSS). `copy`: the host copy of a place.
    fn note(
        &self,
        list: &crate::host::HostList,
        copy: impl Fn(usize) -> Option<std::sync::Arc<crate::resource::HostTexture>>,
    ) {
        for &(i, _, _) in self.list() {
            if let Some(copy) = copy(i) {
                list.note_bracket(&copy);
            }
        }
    }

    /// Records the way there.
    pub(crate) fn go(&self, list: &crate::host::HostList, named: &[This; PLACES], order: bool) {
        if order {
            self.note(list, |i| crate::resource::host_copy(named[i]));
        }
        for &(i, from, to) in self.list() {
            crate::barriers::title_transition(list, named[i] as usize, u32::MAX, from, to);
        }
    }
}

/// Runs `evaluate` with the reactive mask moved as `mask` says: `barrier` is
/// called with the states before and after right ahead of it, and the other
/// way round right behind it, so the title's own barriers find the mask where
/// the title left it.
fn with_mask_moved<R>(mask: MaskUse, barrier: impl Fn(u32, u32), evaluate: impl FnOnce() -> R) -> R {
    if let MaskUse::Moved { from, to } = mask {
        barrier(from, to);
    }
    let result = evaluate();
    if let MaskUse::Moved { from, to } = mask {
        barrier(to, from);
    }
    result
}

/// The context's SR feature for a dispatch that asks `asked` (creating
/// `create` on a miss), made on `list` if it has none that fits; none where
/// NGX refuses it or creation is deferred. The list holds the feature from
/// here: what its making and its evaluation record needs it until the list
/// has run.
fn ensure_feature(
    ngx: &Ngx,
    ctx: &Context,
    list: &crate::host::HostList,
    state: &mut crate::draw::State,
    asked: SrShape,
    create: SrShape,
) -> Option<Arc<Feature>> {
    let (feature, made_here) = find_or_make(&ctx.feature, &LOCK, asked, create, |shape, prev| {
        // Keep exact stock immediate-remake behaviour when XIAOHU_DLSS_RR_SHADOWS is off;
        // only apply FeatureRemake settling when RR shadows was requested.
        let may_make = if crate::dlss_rr::switch_requested() {
            let mut remake = ctx.sr_remake.lock().unwrap_or_else(|e| e.into_inner());
            remake.ready_to_make(
                (shape.render, shape.output, shape.auto_exposure, shape.preset),
                prev,
                Instant::now(),
                REMAKE_SETTLE,
                "DLSS",
                shape.render,
                shape.output,
            )
        } else {
            true
        };
        if !may_make {
            return MakeOutcome::Deferred;
        }
        crate::cardzones::own(list, CARD_UPSCALING);
        match make_feature(
            ngx,
            ctx,
            list.list.as_raw(),
            shape.render,
            shape.output,
            shape.auto_exposure,
            shape.preset,
        ) {
            Some(feature) => MakeOutcome::Made(feature),
            None => MakeOutcome::Refused,
        }
    });
    match &feature {
        Some(feature) => {
            if !made_here && feature.precreated.swap(false, Relaxed) {
                let reused = PRECREATE_USED.fetch_add(1, Relaxed).wrapping_add(1);
                tracing::info!(
                    render = format_args!("{}x{}", feature.render[0], feature.render[1]),
                    output = format_args!("{}x{}", feature.output[0], feature.output[1]),
                    preset = preset_name(feature.preset),
                    reused,
                    "DLSS: first dispatch reused pre-created feature (XIAOHU_DLSS_PRECREATE)"
                );
            }
            list.hold(Box::new(feature.clone()));
        }
        None if made_here => {
            // A failed creation may have set heaps, a root signature or
            // a pipeline of NGX's: the title's next draw sets its own.
            state.after_foreign(list);
            crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
        }
        None => {}
    }
    feature
}

/// What the card's time in the feature's making and evaluation goes under
/// (`crate::cardzones`).
pub(crate) const CARD_UPSCALING: &str = "layer: DLSS upscaling";

static EDITOR_CUT: AtomicU64 = AtomicU64::new(0);
// Last frame on which the opt-in title-camera path confirmed the title
// actually rendered with the editor's active camera (`title_pose_received`).
// Cleared to 0 as soon as the editor edit ends.
static EDITOR_TITLE_ACTIVE: AtomicU64 = AtomicU64::new(0);

pub fn editor_camera_cut(frame: u64) {
    EDITOR_CUT.fetch_max(frame, std::sync::atomic::Ordering::Release);
}

pub(crate) fn editor_title_active(frame: u64) {
    EDITOR_TITLE_ACTIVE.store(frame, std::sync::atomic::Ordering::Release);
}

pub(crate) fn clear_editor_title_active() {
    EDITOR_TITLE_ACTIVE.store(0, std::sync::atomic::Ordering::Release);
}

pub(crate) fn editor_cut_frame(frame: u64) -> bool {
    frame != 0 && EDITOR_CUT.load(std::sync::atomic::Ordering::Acquire) == frame
}

fn editor_title_reset_matches(title_camera: bool, active: u64, frame: u64) -> bool {
    title_camera
        && frame != 0
        && active != 0
        && (active == frame || active.checked_add(1) == Some(frame))
}

fn editor_title_reset_frame(frame: u64) -> bool {
    editor_title_reset_matches(
        xiaohu_core::mod_api::TITLE_CAMERA.load(std::sync::atomic::Ordering::Acquire),
        EDITOR_TITLE_ACTIVE.load(std::sync::atomic::Ordering::Acquire),
        frame,
    )
}

fn editor_upscaler_reset(frame: u64) -> bool {
    editor_cut_frame(frame) || editor_title_reset_frame(frame)
}

/// `ffxDispatch(context, description)`: on an FSR context the runtime's
/// dispatch ([`crate::fsr::dispatch`]), else DLSS evaluated where the
/// title's list stands.
pub extern "system" fn dispatch(context: *mut *mut c_void, desc: *const u8) -> u32 {
    let _zone = xiaohu_tracy::zone!("upscaler: evaluate");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != DISPATCH_UPSCALE {
        once_unknown("dispatch", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: made by `create_context`, alive until the title destroys it.
    let ctx = unsafe { &*ctx.cast::<Context>() };
    let title_list = read::<usize>(desc, 0x10) as This;
    // `FfxApiResource`: the resource first, 0x30 bytes each.
    let resource = |offset: usize| read::<usize>(desc, offset) as This;
    let (color, depth, vectors, exposure, reactive, out) = (
        resource(0x18),
        resource(0x48),
        resource(0x78),
        resource(0xA8),
        resource(REACTIVE),
        resource(0x138),
    );
    let reactive_state: u32 = read(desc, REACTIVE + std::mem::offset_of!(crate::ffx::Resource, state));
    let is_dlss = ctx.fsr.is_none() && ctx.xess.is_none();
    let mut jitter: [f32; 2] = [read(desc, 0x168), read(desc, 0x16C)];
    if is_dlss && NGX.get().is_some_and(|ngx| ngx.negate_jitter) {
        jitter = [-jitter[0], -jitter[1]];
    }
    let scale: [f32; 2] = [read(desc, 0x170), read(desc, 0x174)];
    let render: [u32; 2] = [read(desc, 0x178), read(desc, 0x17C)];
    let upscale: [u32; 2] = [read(desc, 0x180), read(desc, 0x184)];
    let frame_ms: f32 = read(desc, 0x190);
    let pre_exposure: f32 = read(desc, 0x194);
    let editor_reset =
        *xiaohu_core::mod_api::ENABLED && editor_upscaler_reset(crate::editor_view_frame());
    let pending_reset = take_pending_history_reset();
    let force_reset = editor_reset || pending_reset;
    let reset = read::<u8>(desc, 0x198) != 0 || force_reset;
    if reset {
        crate::turns::cut();
        crate::guard::note(crate::guard::sign::RESET);
    }
    let dispatch_flags: u32 = read(desc, 0x1AC);
    if dispatch_flags != 0 && is_dlss {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(flags = format_args!("{dispatch_flags:#x}"), "DLSS: a dispatch has FidelityFX flags DLSS has no input for (said once)");
        }
    }
    for (i, v) in render.iter().chain(&upscale).enumerate() {
        SIZES[i].store(*v, Relaxed);
    }
    crate::discard_zero::publish_sizes((render[0], render[1]), (upscale[0], upscale[1]));
    #[cfg(feature = "diagnostics")]
    {
        let mut j = JITTER.lock().unwrap_or_else(|e| e.into_inner());
        let j = j.get_or_insert([f32::MAX, f32::MIN, f32::MAX, f32::MIN]);
        *j = [j[0].min(jitter[0]), j[1].max(jitter[0]), j[2].min(jitter[1]), j[3].max(jitter[1])];
    }
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                render = format_args!("{}x{}", render[0], render[1]),
                upscale = format_args!("{}x{}", upscale[0], upscale[1]),
                jitter = format_args!("{} {}", jitter[0], jitter[1]),
                motion_scale = format_args!("{} {}", scale[0], scale[1]),
                frame_ms,
                pre_exposure,
                reset,
                exposure_given = !exposure.is_null(),
                reactive_given = !reactive.is_null(),
                reactive_used = reactive_enabled() && !reactive.is_null(),
                upscaler = if ctx.fsr.is_some() {
                    "FSR"
                } else if ctx.xess.is_some() {
                    "XeSS"
                } else {
                    "DLSS"
                },
                "upscaler: the title's first upscaler dispatch"
            );
        }
    }
    #[cfg(feature = "diagnostics")]
    asked(
        Asked {
            resources: [color, depth, vectors, exposure, out].map(|r| r as usize),
            sizes: [render[0], render[1], upscale[0], upscale[1]],
            reset,
            sound: [pre_exposure.is_finite() && pre_exposure > 0.0, frame_ms.is_finite() && frame_ms > 0.0],
        },
        pre_exposure,
        frame_ms,
    );
    if let Some(fsr) = &ctx.fsr {
        crate::dlss_rr::note_non_dlss_upscaler("FSR");
        let code = crate::fsr::dispatch(fsr, ctx.flags, desc, title_list, force_reset);
        if pending_reset && code != FFX_OK {
            rearm_pending_history_reset();
        }
        return code;
    }
    if let Some(xess) = &ctx.xess {
        crate::dlss_rr::note_non_dlss_upscaler("XeSS");
        let code = crate::xess::dispatch(xess, ctx.flags, desc, title_list, force_reset);
        if pending_reset && code != FFX_OK {
            rearm_pending_history_reset();
        }
        return code;
    }
    let Some(ngx) = NGX.get() else {
        if pending_reset {
            rearm_pending_history_reset();
        }
        return FFX_ERROR;
    };
    let dispatch = ctx.dispatches.fetch_add(1, Relaxed).wrapping_add(1);
    if !fits_output(render, upscale) {
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                render = format_args!("{}x{}", render[0], render[1]),
                output = format_args!("{}x{}", upscale[0], upscale[1]),
                "DLSS: a dispatch recorded nothing; its render size is larger than its output, which NGX does not \
                 take, and the output keeps what it had (said once; counted)"
            );
        }
        if pending_reset {
            rearm_pending_history_reset();
        }
        return FFX_ERROR;
    }
    let mut code = FFX_ERROR;
    let mut ran = false;
    let (title_depth, title_vectors, title_out) = (depth, vectors, out);
    let title_inputs = [color, depth, vectors, exposure];
    let planes: [f32; 2] = [read(desc, 0x19C), read(desc, 0x1A0)];
    let fov: f32 = read(desc, 0x1A4);
    let depth_inverted = ctx.flags & FFX_DEPTH_INVERTED != 0;
    crate::list::with_state_for_upscaler(title_list, |list, state| {
        ran = true;
        let found = (input_resource(list, color), input(list, depth), input(list, vectors), output(list, out));
        let (Some(color_res), Some(depth), Some(vectors), Some(out)) = found else {
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    colour = found.0.is_some(),
                    depth = found.1.is_some(),
                    motion_vectors = found.2.is_some(),
                    output = found.3.is_some(),
                    "DLSS: a dispatch recorded nothing; a resource the title named has no host copy (false), and the \
                     output keeps what it had (said once; counted)"
                );
            }
            return;
        };
        let exposure = input(list, exposure);
        if exposure.is_none() {
            NO_EXPOSURE.fetch_add(1, Relaxed);
        }
        list.leave_mesh();
        crate::barriers::drop_covered::opaque(list);
        crate::barriers::dirty_stages::mark_all(list);
        let raw = list.list.as_raw();
        let wanted_render = feature_render(ctx.max_render, render, upscale);
        // With no exposure texture the feature finds the exposure (unless
        // explicitly overridden via `VICTORY_DLSS_AUTO_EXPOSURE`).
        let auto_exposure =
            auto_exposure_override().unwrap_or(ctx.flags & FFX_AUTO_EXPOSURE != 0 || exposure.is_none());
        let safe_jitter = sanitize_jitter(jitter);
        let mv_scale = sanitize_mv_scale(scale);
        let (pre_exp, dt_ms) = sanitize_scalars(pre_exposure, frame_ms);
        let mut sanitized_color: Option<ID3D12Resource> = None;

        // Opt-in shadows-only NVIDIA DLSS Ray Reconstruction (`XIAOHU_DLSS_RR_SHADOWS=1`).
        // Off by default; skipped immediately when off or refused/turned off by the VRAM guard.
        if crate::dlss_rr::ready() {
            let rr_preset = crate::dlss_rr::active_rr_preset();
            let rr_fits_now = {
                let slot = ctx.rr_feature.lock().unwrap_or_else(|e| e.into_inner());
                slot.as_ref().is_some_and(|f| {
                    f.output == upscale
                        && render[0] <= f.render[0]
                        && render[1] <= f.render[1]
                        && f.preset == rr_preset
                        && f.roughness_packed
                        && (f.auto_exposure || !auto_exposure)
                })
            };
            let vram_ok = if rr_fits_now {
                crate::dlss_rr::check_play_vram()
            } else {
                let scratch = query_rr_scratch_bytes(
                    ngx,
                    ctx,
                    wanted_render,
                    upscale,
                    auto_exposure,
                    true,
                    rr_preset,
                );
                crate::dlss_rr::check_turn_on_vram(wanted_render, upscale, scratch)
            };
            if !vram_ok {
                let dropped = ctx.rr_feature.lock().unwrap_or_else(|e| e.into_inner()).take();
                drop(dropped);
            } else if let Some(guides) = crate::dlss_rr::prepare_guides(
                list,
                title_depth,
                render,
                planes,
                fov,
                depth_inverted,
            ) {
                let now = Instant::now();
                let (rr_feature, old_rr) = {
                    let mut slot = ctx.rr_feature.lock().unwrap_or_else(|e| e.into_inner());
                    let fits = slot.as_ref().is_some_and(|f| {
                        f.output == upscale
                            && render[0] <= f.render[0]
                            && render[1] <= f.render[1]
                            && f.preset == rr_preset
                            && f.roughness_packed == guides.roughness_packed
                            && (f.auto_exposure || !auto_exposure)
                    });
                    let asked = (wanted_render, upscale, auto_exposure, guides.roughness_packed, rr_preset);
                    let mut refused = ctx.rr_refused.lock().unwrap_or_else(|e| e.into_inner());
                    if fits {
                        (slot.clone(), None)
                    } else if *refused == Some(asked) {
                        (None, slot.take())
                    } else {
                        let old = slot.take();
                        let mut remake = ctx.rr_remake.lock().unwrap_or_else(|e| e.into_inner());
                        if remake.ready_to_make(
                            asked,
                            old.as_ref(),
                            now,
                            REMAKE_SETTLE,
                            "DLSS Ray Reconstruction (shadows)",
                            wanted_render,
                            upscale,
                        ) {
                            crate::cardzones::own(list, CARD_UPSCALING);
                            let made = {
                                let _held = lock();
                                make_rr_feature(
                                    ngx,
                                    ctx,
                                    raw,
                                    wanted_render,
                                    upscale,
                                    auto_exposure,
                                    guides.roughness_packed,
                                    rr_preset,
                                )
                            };
                            *refused = made.is_none().then_some(asked);
                            let feature = made.map(Arc::new);
                            *slot = feature.clone();
                            (feature, old)
                        } else {
                            (None, old)
                        }
                    }
                };
                drop(old_rr);
                if let Some(rr_feature) = rr_feature {
                    if sanitized_color.is_none() {
                        sanitized_color =
                            crate::upscale_sanitize::record(list, state, color_res, render, pre_exp, "DLSS");
                    }
                    let color_raw = sanitized_color.as_ref().map_or(color_res.as_raw(), Interface::as_raw);
                    crate::cardzones::own(list, CARD_UPSCALING);
                    let map = Map { params: rr_feature.params as *mut Params, layout: ngx.layout };
                    let exposure_raw = effective_exposure(rr_feature.auto_exposure, exposure);
                    let world_to_view = guides.world_to_view;
                    let view_to_clip = guides.view_to_clip;
                    let (result, rr_reset) = {
                        let _held = lock();
                        let now_us = crate::host::now_us();
                        let rr_reset = rr_feature
                            .history
                            .needs_reset_at(dispatch, reset || crate::dlss_rr::is_switching_path(true), now_us);
                        map.set_resource(c"Color", color_raw);
                        map.set_resource(c"Output", out);
                        map.set_resource(c"Depth", depth);
                        map.set_resource(c"MotionVectors", vectors);
                        map.set_resource(c"ExposureTexture", exposure_raw);
                        map.set_f32(c"Jitter.Offset.X", safe_jitter[0]);
                        map.set_f32(c"Jitter.Offset.Y", safe_jitter[1]);
                        map.set_f32(c"MV.Scale.X", mv_scale[0]);
                        map.set_f32(c"MV.Scale.Y", mv_scale[1]);
                        map.set_i32(c"Reset", i32::from(rr_reset));
                        map.set_f32(c"Sharpness", 0.0);
                        map.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", render[0]);
                        map.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", render[1]);
                        map.set_f32(c"DLSS.Pre.Exposure", pre_exp);
                        map.set_f32(c"DLSS.Exposure.Scale", 1.0);
                        map.set_f32(c"FrameTimeDeltaInMsec", dt_ms);
                        map.set_resource(c"DLSS.Input.DiffuseAlbedo", guides.diffuse_albedo.as_raw());
                        map.set_resource(c"DLSS.Input.SpecularAlbedo", guides.specular_albedo.as_raw());
                        map.set_resource(c"GBuffer.Normals", guides.normals_roughness.as_raw());
                        map.set_resource(c"GBuffer.Roughness", std::ptr::null_mut());
                        map.set_resource(c"DLSSD.SpecularHitDistance", std::ptr::null_mut());
                        map.set_resource(c"GBuffer.SpecularMvec", std::ptr::null_mut());
                        map.set_u32(c"DLSS.Input.DiffuseAlbedo.Subrect.Base.X", 0);
                        map.set_u32(c"DLSS.Input.DiffuseAlbedo.Subrect.Base.Y", 0);
                        map.set_u32(c"DLSS.Input.SpecularAlbedo.Subrect.Base.X", 0);
                        map.set_u32(c"DLSS.Input.SpecularAlbedo.Subrect.Base.Y", 0);
                        map.set_u32(c"DLSS.Input.Normals.Subrect.Base.X", 0);
                        map.set_u32(c"DLSS.Input.Normals.Subrect.Base.Y", 0);
                        map.set_u32(c"DLSS.Input.Roughness.Subrect.Base.X", 0);
                        map.set_u32(c"DLSS.Input.Roughness.Subrect.Base.Y", 0);
                        map.set_u32(c"DLSSD.SpecularHitDistance.Subrect.Base.X", 0);
                        map.set_u32(c"DLSSD.SpecularHitDistance.Subrect.Base.Y", 0);
                        map.set_pointer(c"WorldToViewMatrix", world_to_view.as_ptr().cast());
                        map.set_pointer(c"ViewToClipMatrix", view_to_clip.as_ptr().cast());
                        crate::dlss_rr::mark_eval_start(list, guides.timing_slot);
                        // SAFETY: open host list, live RR feature & map, stack matrices alive through call.
                        let result = unsafe {
                            (ngx.evaluate)(raw, rr_feature.handle as *const c_void, map.params, std::ptr::null())
                        };
                        crate::dlss_rr::end_eval_timing(list, guides.timing_slot);
                        rr_feature.history.evaluated_at(dispatch, result, now_us);
                        (result, rr_reset)
                    };
                    state.after_foreign(list);
                    list.hold(Box::new((rr_feature, guides._held)));
                    if succeeded(result) {
                        crate::dlss_rr::record_path_taken(true);
                        crate::dlss_rr::log_first_evaluation(rr_preset, render, upscale);
                        EVALUATED.fetch_add(1, Relaxed);
                        RESETS.fetch_add(u64::from(rr_reset), Relaxed);
                        code = FFX_OK;
                        crate::stabilise::skipped();
                        crate::sharpen::record(list, state, out, ctx.flags & FFX_HDR != 0);
                        crate::dlssfg::dispatched(
                            list,
                            title_list,
                            &crate::dlssfg::Dispatched {
                                depth: title_depth,
                                vectors: title_vectors,
                                render,
                                upscale,
                                vectors_scale: scale,
                                jitter,
                                reset: rr_reset,
                                planes,
                                fov,
                                depth_inverted,
                                vectors_jittered: ctx.flags & FFX_MV_JITTERED != 0,
                                vectors_at_output: ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                            },
                        );
                        crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
                        return;
                    }
                    crate::dlss_rr::record_failure(&format!("evaluating RR ({})", result_text(result)));
                } else {
                    // Guide conversion already bound our compute pipeline/heap on `list`;
                    // keep the pinned guide textures alive and reset host state before SR fallback.
                    state.after_foreign(list);
                    list.hold(Box::new(guides._held));
                }
            }
        }

        // Standard DLSS Super Resolution path (byte-identical when XIAOHU_DLSS_RR_SHADOWS is off).
        // Copy any placed-alias reactive mask before moving it around the evaluation.
        let (placed, host_mask, mask) = if reactive_enabled() {
            let placed = place(list, reactive);
            let host_mask = crate::resource::host_resource(reactive).map(ID3D12Resource::as_raw);
            let mask = mask_use(reactive, reactive_state, placed, host_mask.is_some(), &title_inputs, title_out);
            if mask == MaskUse::Left && !reactive.is_null() {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Relaxed) {
                    tracing::warn!(
                        host_copy = host_mask.is_some(),
                        out_of_date = placed == Placed::Stale,
                        is_the_output = reactive == title_out,
                        "DLSS: the reactive mask the title named cannot be read and is left out (said once)"
                    );
                }
            }
            (placed, host_mask, mask)
        } else {
            (Placed::No, None, MaskUse::Left)
        };
        let wanted_preset = active_preset();
        let asked = SrShape { render, output: upscale, auto_exposure, preset: wanted_preset };
        let create = SrShape { render: wanted_render, output: upscale, auto_exposure, preset: wanted_preset };
        let Some(feature) = ensure_feature(ngx, ctx, list, state, asked, create) else { return };
        if sanitized_color.is_none() {
            sanitized_color = crate::upscale_sanitize::record(list, state, color_res, render, pre_exp, "DLSS");
        }
        let color = sanitized_color.as_ref().map_or(color_res.as_raw(), Interface::as_raw);
        crate::cardzones::own(list, "layer: upscaler (DLSS)");
        let hdr = ctx.flags & FFX_HDR != 0;
        // (`XIAOHU_SHARPEN_DIRECT`: the sharpening pass's texture in place of the title's output.)
        let direct = crate::sharpen::prepare(list, out, upscale, hdr);
        let written = direct.as_ref().map_or(out, crate::sharpen::Direct::target);
        let map = Map { params: feature.params as *mut Params, layout: ngx.layout };
        let exposure_raw = effective_exposure(feature.auto_exposure, exposure);
        let fast = fast_record();
        crate::cardzones::own(list, CARD_UPSCALING);
        note_moved_mask(list, mask, crate::resource::host_copy(reactive).as_ref());
        let move_mask = |from, to| crate::barriers::title_transition(list, reactive as usize, u32::MAX, from, to);
        let (result, reset) = with_mask_moved(mask, move_mask, || {
            // Null where none is given, so the map (kept from frame to
            // frame) never holds an earlier frame's mask.
            let mut reactive_raw = std::ptr::null_mut();
            if mask != MaskUse::Left {
                read_by_shaders(list, reactive, placed);
                reactive_raw = host_mask.unwrap_or(std::ptr::null_mut());
            }
            let _held = lock();
            if feature.history.skipped(dispatch) && !reset {
                // Said for the first few: a release build counts resets nowhere else.
                static SAID: AtomicU64 = AtomicU64::new(0);
                if SAID.fetch_add(1, Relaxed) < 3 {
                    tracing::info!(
                        dispatch,
                        "DLSS: history restarted, the upscaler did not get the dispatch before this one (said 3 times at most)"
                    );
                }
            }
            let now_us = crate::host::now_us();
            let rr_switch_reset =
                crate::dlss_rr::switch_requested() && crate::dlss_rr::is_switching_path(false);
            let reset = feature.history.needs_reset_at(dispatch, reset || rr_switch_reset, now_us);
            let reset_i32 = i32::from(reset);
            if fast {
                let now_eval = LastEvalParams::from_frame(
                    color as usize,
                    written as usize,
                    depth as usize,
                    vectors as usize,
                    exposure_raw as usize,
                    reactive_raw as usize,
                    safe_jitter,
                    mv_scale,
                    reset_i32,
                    render,
                    pre_exp,
                    dt_ms,
                );
                let mut prev_slot = feature.last_eval.lock().unwrap_or_else(|e| e.into_inner());
                let prev = *prev_slot;
                if prev.is_none_or(|p| p.color != now_eval.color) {
                    map.set_resource(c"Color", color);
                }
                if prev.is_none_or(|p| p.out != now_eval.out) {
                    map.set_resource(c"Output", written);
                }
                if prev.is_none_or(|p| p.depth != now_eval.depth) {
                    map.set_resource(c"Depth", depth);
                }
                if prev.is_none_or(|p| p.vectors != now_eval.vectors) {
                    map.set_resource(c"MotionVectors", vectors);
                }
                if prev.is_none_or(|p| p.exposure != now_eval.exposure) {
                    map.set_resource(c"ExposureTexture", exposure_raw);
                }
                if prev.is_none_or(|p| p.reactive != now_eval.reactive) {
                    map.set_resource(c"DLSS.Input.Bias.Current.Color.Mask", reactive_raw);
                }
                if prev.is_none_or(|p| p.jitter[0] != now_eval.jitter[0]) {
                    map.set_f32(c"Jitter.Offset.X", safe_jitter[0]);
                }
                if prev.is_none_or(|p| p.jitter[1] != now_eval.jitter[1]) {
                    map.set_f32(c"Jitter.Offset.Y", safe_jitter[1]);
                }
                if prev.is_none_or(|p| p.mv_scale[0] != now_eval.mv_scale[0]) {
                    map.set_f32(c"MV.Scale.X", mv_scale[0]);
                }
                if prev.is_none_or(|p| p.mv_scale[1] != now_eval.mv_scale[1]) {
                    map.set_f32(c"MV.Scale.Y", mv_scale[1]);
                }
                if prev.is_none_or(|p| p.reset != now_eval.reset) {
                    map.set_i32(c"Reset", reset_i32);
                }
                if prev.is_none() {
                    map.set_u32(c"DLSS.Input.Bias.Current.Color.Subrect.Base.X", 0);
                    map.set_u32(c"DLSS.Input.Bias.Current.Color.Subrect.Base.Y", 0);
                    map.set_f32(c"Sharpness", 0.0);
                    map.set_f32(c"DLSS.Exposure.Scale", 1.0);
                }
                if prev.is_none_or(|p| p.render[0] != now_eval.render[0]) {
                    map.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", render[0]);
                }
                if prev.is_none_or(|p| p.render[1] != now_eval.render[1]) {
                    map.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", render[1]);
                }
                if prev.is_none_or(|p| p.pre_exposure != now_eval.pre_exposure) {
                    map.set_f32(c"DLSS.Pre.Exposure", pre_exp);
                }
                if prev.is_none_or(|p| p.frame_ms != now_eval.frame_ms) {
                    map.set_f32(c"FrameTimeDeltaInMsec", dt_ms);
                }
                *prev_slot = Some(now_eval);
            } else {
                map.set_resource(c"Color", color);
                map.set_resource(c"Output", written);
                map.set_resource(c"Depth", depth);
                map.set_resource(c"MotionVectors", vectors);
                map.set_resource(c"ExposureTexture", exposure_raw);
                map.set_resource(c"DLSS.Input.Bias.Current.Color.Mask", reactive_raw);
                map.set_u32(c"DLSS.Input.Bias.Current.Color.Subrect.Base.X", 0);
                map.set_u32(c"DLSS.Input.Bias.Current.Color.Subrect.Base.Y", 0);
                map.set_f32(c"Jitter.Offset.X", safe_jitter[0]);
                map.set_f32(c"Jitter.Offset.Y", safe_jitter[1]);
                map.set_f32(c"MV.Scale.X", mv_scale[0]);
                map.set_f32(c"MV.Scale.Y", mv_scale[1]);
                map.set_i32(c"Reset", reset_i32);
                map.set_f32(c"Sharpness", 0.0);
                map.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", render[0]);
                map.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", render[1]);
                map.set_f32(c"DLSS.Pre.Exposure", pre_exp);
                map.set_f32(c"DLSS.Exposure.Scale", 1.0);
                map.set_f32(c"FrameTimeDeltaInMsec", dt_ms);
            }
            // SAFETY: an open host list, a live feature and its map.
            let result = unsafe { (ngx.evaluate)(raw, feature.handle as *const c_void, map.params, std::ptr::null()) };
            feature.history.evaluated_at(dispatch, result, now_us);
            (result, reset)
        });
        // NGX left the list in a state of its own.
        state.after_foreign(list);
        if succeeded(result) {
            if crate::dlss_rr::switch_requested() {
                crate::dlss_rr::record_path_taken(false);
            }
            EVALUATED.fetch_add(1, Relaxed);
            RESETS.fetch_add(u64::from(reset), Relaxed);
            code = FFX_OK;
            // (Either of these two turned on since `direct` was made begins with the next frame.)
            if direct.is_none() && crate::refl_record::wants() {
                crate::refl_record::upscaled(
                    list,
                    state,
                    &crate::refl_record::Upscaled {
                        input: color,
                        output: out,
                        exposure: exposure_raw,
                        render,
                        jitter: safe_jitter,
                        vectors_scale: mv_scale,
                        pre_exposure: pre_exp,
                        frame_ms: dt_ms,
                        reset,
                    },
                );
            }
            if direct.is_none() {
                crate::stabilise::record(
                    list,
                    state,
                    &crate::stabilise::Frame {
                        output: out,
                        vectors,
                        render,
                        upscale,
                        vectors_scale: mv_scale,
                        vectors_at_output: ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                        vectors_jittered: ctx.flags & FFX_MV_JITTERED != 0,
                        hdr,
                        reset,
                    },
                );
            }
            match direct {
                Some(direct) => direct.record(list, state, out, hdr),
                None => crate::sharpen::record(list, state, out, hdr),
            }
            // The frame's depth, motion vectors and camera, for the frame
            // generated at its present.
            crate::dlssfg::dispatched(
                list,
                title_list,
                &crate::dlssfg::Dispatched {
                    depth: title_depth,
                    vectors: title_vectors,
                    render,
                    upscale,
                    vectors_scale: scale,
                    jitter,
                    reset,
                    planes,
                    fov,
                    depth_inverted,
                    vectors_jittered: ctx.flags & FFX_MV_JITTERED != 0,
                    vectors_at_output: ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                },
            );
        } else {
            if let Some(direct) = direct {
                direct.leave(list);
            }
            once_failed("evaluating", result);
        }
        crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
    });
    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                list = format_args!("{:#x}", title_list as usize),
                "DLSS: a dispatch recorded nothing; the list the title named has no host list, and the output keeps \
                 what it had (said once; counted)"
            );
        }
    }
    if pending_reset && code != FFX_OK {
        rearm_pending_history_reset();
    }
    code
}

#[cfg(test)]
mod history_tests {
    use super::{History, parse_negate_jitter};

    const NGX_SUCCESS: u32 = 1;
    const NGX_FAIL: u32 = 0xBAD0_0000;

    #[test]
    fn negate_jitter_flag_trims_environment_whitespace() {
        assert!(parse_negate_jitter(Some("negate")));
        assert!(parse_negate_jitter(Some(" negate \r\n")));
        assert!(!parse_negate_jitter(None));
        assert!(!parse_negate_jitter(Some("")));
        assert!(!parse_negate_jitter(Some("on")));
        assert!(!parse_negate_jitter(Some("negated")));
    }

    #[test]
    fn negate_jitter_word_ignores_case() {
        assert!(parse_negate_jitter(Some("NEGATE")));
        assert!(parse_negate_jitter(Some(" Negate\r")));
    }

    #[test]
    fn a_missed_dispatch_resets_history_once() {
        let history = History::default();
        assert!(history.needs_reset(1, false));
        history.evaluated(1, NGX_SUCCESS);
        assert!(!history.needs_reset(2, false));
        // Dispatch 2 has no host list or input, so NGX never sees it.
        assert!(history.needs_reset(3, false));
        history.evaluated(3, NGX_SUCCESS);
        assert!(!history.needs_reset(4, false));
    }

    #[test]
    fn a_failed_camera_cut_is_retried_on_the_next_evaluation() {
        let history = History::default();
        history.evaluated(1, NGX_SUCCESS);
        assert!(history.needs_reset(2, true));
        history.evaluated(2, NGX_FAIL);
        assert!(history.needs_reset(3, false));
        history.evaluated(3, NGX_FAIL);
        assert!(history.needs_reset(4, false));
        history.evaluated(4, NGX_SUCCESS);
        assert!(!history.needs_reset(5, false));
        assert!(History::default().needs_reset(5, false));
    }

    #[test]
    fn a_gap_over_one_second_resets_only_the_next_dlss_evaluation() {
        let history = History::default();
        let other = History::default();
        let check = |h: &History, dispatch, now_us, expected| {
            let reset = h.needs_reset_at(dispatch, false, now_us);
            assert_eq!(reset, expected, "dispatch {dispatch} at {now_us}us");
            h.evaluated_at(dispatch, NGX_SUCCESS, now_us);
        };
        check(&history, 1, 0, true);
        check(&history, 2, 16_000, false);
        check(&history, 3, 1_016_000, false); // Exactly one second.
        check(&other, 1, 1_900_000, true); // Cannot keep the first context's history alive.
        check(&history, 4, 2_016_001, true);
        check(&history, 5, 2_032_001, false);
        check(&other, 2, 2_048_001, false);
    }

    #[test]
    fn only_a_history_a_dispatch_does_not_follow_counts_as_skipped() {
        let history = History::default();
        // A new feature and one whose evaluation failed have no history to skip from.
        assert!(!history.skipped(1));
        history.evaluated(1, NGX_SUCCESS);
        assert!(!history.skipped(2));
        assert!(history.skipped(3));
        history.evaluated(3, NGX_FAIL);
        assert!(!history.skipped(4));
    }
}

/// The report's line (diagnostics builds): what was counted since the last.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if NGX.get().is_none() && !crate::fsr::ready() && !crate::xess::ready() {
        return;
    }
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    let jitter = JITTER.lock().unwrap_or_else(|e| e.into_inner()).take();
    let jitter = jitter.map_or("none".to_owned(), |j| format!("x {:.3}..{:.3}, y {:.3}..{:.3}", j[0], j[1], j[2], j[3]));
    let s: Vec<u32> = SIZES.iter().map(|v| v.load(Relaxed)).collect();
    let pre = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let pre = pre.map_or("none".to_owned(), |(p, bad)| format!("{}..{}, {bad} not finite", p[0], p[1]));
    let fsr = crate::fsr::report(frames);
    let xess = crate::xess::report(frames);
    let rr = crate::dlss_rr::report_summary(frames);
    tracing::debug!(
        "  upscaler (XIAOHU_UPSCALER) per frame: DLSS {:.2} evaluated, {:.2} failed, {:.2} resets, {:.2} dispatches \
         with nothing recorded (no host list or resource), {:.2} without an exposure texture; {rr}; {fsr}; {xess}; queries {:.2} \
         phase counts, {:.2} jitters, {:.2} memory, {:.2} other; jitter passed {jitter}; pre-exposure passed {pre}; \
         last render {}x{}, output {}x{}; since the start {} DLSS features made, {} released, {} mode picks answered \
         with FidelityFX",
        per(&EVALUATED),
        per(&FAILED),
        per(&RESETS),
        per(&SKIPPED),
        per(&NO_EXPOSURE),
        per(&QUERIES[0]),
        per(&QUERIES[1]),
        per(&QUERIES[2]),
        per(&QUERIES[3]),
        s[0],
        s[1],
        s[2],
        s[3],
        CREATED.load(Relaxed),
        RELEASED.load(Relaxed),
        FORCED.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_parser_supports_k_e_f_auto_and_letters() {
        assert_eq!(parse_preset("k"), Some(PRESET_K));
        assert_eq!(parse_preset("K"), Some(PRESET_K));
        assert_eq!(parse_preset("e"), Some(PRESET_E));
        assert_eq!(parse_preset("f"), Some(PRESET_F));
        assert_eq!(parse_preset("j"), Some(PRESET_J));
        assert_eq!(parse_preset("l"), Some(PRESET_L));
        assert_eq!(parse_preset("m"), Some(PRESET_M));
        assert_eq!(parse_preset("auto"), None);
        assert_eq!(parse_preset("default"), None);
        assert_eq!(parse_preset("0"), Some(PRESET_AUTO));
        assert_eq!(parse_preset("11"), Some(PRESET_K));
        assert_eq!(parse_preset("16"), None);
        assert_eq!(parse_preset("bogus"), None);
        assert_eq!(preset_name(PRESET_AUTO), "auto (default)");
        assert_eq!(preset_name(PRESET_K), "K");
        assert_eq!(preset_name(PRESET_E), "E");
        assert_eq!(preset_name(PRESET_F), "F");
    }

    #[test]
    fn the_dlss_preset_is_a_letter_or_a_number_ngx_knows_else_refused() {
        // Unset or blank: Ok(None) (card default, no warning).
        for value in [None, Some(""), Some("  "), Some("\t")] {
            assert_eq!(parse_preset_checked(value), Ok(None), "{value:?}");
        }
        assert_eq!(parse_preset_checked(Some("L")), Ok(Some(12)));
        assert_eq!(parse_preset_checked(Some(" k ")), Ok(Some(11)));
        assert_eq!(parse_preset_checked(Some("13")), Ok(Some(13)));
        assert_eq!(parse_preset_checked(Some("0")), Ok(Some(0)));
        assert_eq!(parse_preset_checked(Some("15")), Ok(Some(15)));
        // The menu's word for the card's default, as if nothing were set.
        assert_eq!(parse_preset_checked(Some("auto")), Ok(None));
        assert_eq!(parse_preset_checked(Some(" Default ")), Ok(None));
        // Refused, returning the trimmed value for the warning.
        assert_eq!(parse_preset_checked(Some("Z")), Err("Z"));
        assert_eq!(parse_preset_checked(Some(" z ")), Err("z"));
        assert_eq!(parse_preset_checked(Some("KL")), Err("KL"));
        assert_eq!(parse_preset_checked(Some("16")), Err("16"));
        assert_eq!(parse_preset_checked(Some("99")), Err("99"));
        assert_eq!(parse_preset_checked(Some("-1")), Err("-1"));
        assert_eq!(parse_preset_checked(Some("1.5")), Err("1.5"));
    }

    #[test]
    fn auto_exposure_and_value_guards_behave_safely() {
        assert_eq!(parse_auto_exposure(None), None);
        assert_eq!(parse_auto_exposure(Some("0")), Some(false));
        assert_eq!(parse_auto_exposure(Some(" 1 ")), Some(true));
        assert_eq!(parse_auto_exposure(Some("auto")), None);

        assert_eq!(safe_mv_scale(0.0), 1.0);
        assert_eq!(safe_mv_scale(f32::NAN), 1.0);
        assert_eq!(safe_mv_scale(f32::INFINITY), 1.0);
        assert_eq!(safe_mv_scale(-1.0), -1.0);

        assert_eq!(safe_pre_exposure(0.0), 1.0);
        assert_eq!(safe_pre_exposure(-2.0), 1.0);
        assert_eq!(safe_pre_exposure(f32::NAN), 1.0);
        assert_eq!(safe_pre_exposure(0.5), 0.5);

        assert_eq!(safe_frame_ms(0.0), 16.667);
        assert_eq!(safe_frame_ms(f32::INFINITY), 16.667);
        assert_eq!(safe_frame_ms(8.33), 8.33);
    }

    #[test]
    fn sanitizes_nonfinite_and_out_of_range_dlss_scalars() {
        assert_eq!(sanitize_jitter([0.25, -0.5]), [0.25, -0.5]);
        assert_eq!(sanitize_jitter([f32::NAN, f32::INFINITY]), [0.0, 0.0]);
        assert_eq!(sanitize_jitter([f32::NEG_INFINITY, 0.125]), [0.0, 0.125]);

        assert_eq!(sanitize_mv_scale([1.0, 2.0]), [1.0, 2.0]);
        assert_eq!(sanitize_mv_scale([-1.0, -0.5]), [-1.0, -0.5]);
        assert_eq!(sanitize_mv_scale([0.0, -0.0]), [1.0, 1.0]);
        assert_eq!(sanitize_mv_scale([f32::NAN, f32::INFINITY]), [1.0, 1.0]);
        assert_eq!(sanitize_mv_scale([f32::NEG_INFINITY, -0.25]), [1.0, -0.25]);

        assert_eq!(sanitize_scalars(2.5, 8.3), (2.5, 8.3));
        assert_eq!(sanitize_scalars(1.0, 0.0), (1.0, 16.667));
        assert_eq!(sanitize_scalars(0.0, -1.0), (1.0, 16.667));
        assert_eq!(sanitize_scalars(-0.5, f32::NAN), (1.0, 16.667));
        assert_eq!(sanitize_scalars(f32::NAN, f32::INFINITY), (1.0, 16.667));
        assert_eq!(sanitize_scalars(f32::INFINITY, f32::NEG_INFINITY), (1.0, 16.667));

        let sanitized = LastEvalParams::from_frame(
            1,
            2,
            3,
            4,
            5,
            6,
            sanitize_jitter([f32::NAN, f32::INFINITY]),
            sanitize_mv_scale([0.0, f32::NAN]),
            0,
            [1280, 720],
            sanitize_scalars(f32::NAN, -1.0).0,
            sanitize_scalars(f32::NAN, -1.0).1,
        );
        let expected = LastEvalParams::from_frame(
            1, 2, 3, 4, 5, 6, [0.0, 0.0], [1.0, 1.0], 0, [1280, 720], 1.0, 16.667,
        );
        assert_eq!(sanitized, expected);
    }

    #[test]
    fn log_repeat_throttles_one_in_thousand_and_strips_brackets() {
        assert_eq!(message_key("[12:34:56][tid 7] repeated msg"), "repeated msg");
        assert_eq!(message_key("plain line"), "plain line");
        assert_eq!(message_key("[unclosed"), "[unclosed");

        let mut seen = HashMap::new();
        let logged: Vec<u64> = (0..2500)
            .filter_map(|i| log_repeat_in(&mut seen, &format!("[00:00:{i:04}][tid 1] NGX warning")))
            .collect();
        assert_eq!(logged, [1, 1000, 2000]);

        let mut capped = HashMap::new();
        for i in 0..4096 {
            assert_eq!(log_repeat_in(&mut capped, &format!("unique-{i}")), Some(1));
        }
        assert_eq!(log_repeat_in(&mut capped, "beyond-cap"), Some(1));
        assert_eq!(log_repeat_in(&mut capped, "beyond-cap"), Some(1));
    }

    #[test]
    fn fast_record_last_eval_key_tracks_every_field() {
        let base = LastEvalParams::from_frame(
            1, 2, 3, 4, 5, 6, [0.25, -0.25], [1.0, 1.0], 0, [1280, 720], 1.0, 16.667,
        );
        let same = LastEvalParams::from_frame(
            1, 2, 3, 4, 5, 6, [0.25, -0.25], [1.0, 1.0], 0, [1280, 720], 1.0, 16.667,
        );
        assert_eq!(base, same);
        let diff_reactive = LastEvalParams::from_frame(
            1, 2, 3, 4, 5, 7, [0.25, -0.25], [1.0, 1.0], 0, [1280, 720], 1.0, 16.667,
        );
        assert_ne!(base, diff_reactive);
        let diff_jitter = LastEvalParams::from_frame(
            1, 2, 3, 4, 5, 6, [-0.25, -0.25], [1.0, 1.0], 0, [1280, 720], 1.0, 16.667,
        );
        assert_ne!(base, diff_jitter);
    }

    #[test]
    fn default_preset_is_m_and_reactive_and_exposure_helpers_behave_safely() {
        assert_eq!(DEFAULT_PRESET, PRESET_M);
        assert_eq!(PRESET_M, 13);
        assert_eq!(preset_name(DEFAULT_PRESET), "M");

        assert!(parse_reactive_enabled(None));
        assert!(parse_reactive_enabled(Some("1")));
        assert!(!parse_reactive_enabled(Some("0")));
        assert!(!parse_reactive_enabled(Some(" off ")));
        assert!(!parse_reactive_enabled(Some("false")));
        assert!(!parse_reactive_enabled(Some("no")));
        assert!(!parse_reactive_enabled(Some(" NO ")));

        let dummy = 0x1234usize as *mut c_void;
        assert!(effective_exposure(true, Some(dummy)).is_null());
        assert!(effective_exposure(true, None).is_null());
        assert_eq!(effective_exposure(false, Some(dummy)), dummy);
        assert!(effective_exposure(false, None).is_null());

        assert_eq!(ffx_legacy_state(crate::ffx::STATE_UNORDERED_ACCESS), 0x8);
        assert_eq!(ffx_legacy_state(crate::ffx::STATE_COMPUTE_READ), 0x40);
    }

    #[test]
    fn default_preset_for_turing_rtx20_uses_cnn_preset_e_while_other_rtx_and_overrides_work() {
        // PCI ID detection for Turing RTX 20 / Quadro RTX / GTX 16.
        assert!(is_turing_rtx20(PCI_VENDOR_NVIDIA, 0x1F08)); // RTX 2060
        assert!(is_turing_rtx20(PCI_VENDOR_NVIDIA, 0x1E07)); // RTX 2080 Ti
        assert!(is_turing_rtx20(PCI_VENDOR_NVIDIA, 0x2184)); // GTX 1660
        assert!(!is_turing_rtx20(0x1002, 0x1F08)); // non-NVIDIA vendor
        assert!(!is_turing_rtx20(0x8086, 0x1F08)); // Intel vendor
        assert!(!is_turing_rtx20(PCI_VENDOR_NVIDIA, 0x2484)); // RTX 3070 (Ampere)
        assert!(!is_turing_rtx20(PCI_VENDOR_NVIDIA, 0x2786)); // RTX 4070 (Ada)
        assert!(!is_turing_rtx20(PCI_VENDOR_NVIDIA, 0x2F04)); // RTX 5070 (Blackwell)

        // RTX 2060 (0x1F08) defaults to CNN PRESET_E when env is unset.
        let (p_2060, reason_2060) = default_preset_for(
            None,
            PCI_VENDOR_NVIDIA,
            0x1F08,
            Some("NVIDIA GeForce RTX 2060"),
        );
        assert_eq!(p_2060, PRESET_E);
        assert!(reason_2060.contains("Turing"));

        // PCI ID alone is sufficient even without adapter name.
        assert_eq!(default_preset_for(None, PCI_VENDOR_NVIDIA, 0x1F08, None).0, PRESET_E);

        // Adapter name fallback catches Turing even if device_id is 0, while excluding RTX 2000 Ada.
        assert_eq!(
            default_preset_for(None, PCI_VENDOR_NVIDIA, 0, Some("NVIDIA GeForce RTX 2070 SUPER")).0,
            PRESET_E
        );
        assert_eq!(
            default_preset_for(None, PCI_VENDOR_NVIDIA, 0x28B8, Some("NVIDIA RTX 2000 Ada Generation")).0,
            PRESET_M
        );

        // Ampere RTX 30 lacks FP8 Tensor Cores: desktop defaults to Transformer Gen 1 (K),
        // laptop/entry 3050/3060 defaults to CNN (E), while RTX 3000 Ada / RTX 40 / RTX 50 keep M.
        assert!(is_ampere_rtx30(PCI_VENDOR_NVIDIA, 0x2484)); // RTX 3070
        assert!(is_ampere_rtx30(PCI_VENDOR_NVIDIA, 0x249D)); // RTX 3070 Laptop
        assert!(is_ampere_rtx30(PCI_VENDOR_NVIDIA, 0x2504)); // RTX 3060
        assert!(!is_ampere_rtx30(PCI_VENDOR_NVIDIA, 0x2330)); // Hopper H100
        assert!(!is_ampere_rtx30(PCI_VENDOR_NVIDIA, 0x2786)); // Ada RTX 4070
        assert!(!is_ampere_rtx30(PCI_VENDOR_NVIDIA, 0x2F04)); // Blackwell RTX 5070

        assert_eq!(
            default_preset_for(None, PCI_VENDOR_NVIDIA, 0x2484, Some("NVIDIA GeForce RTX 3070")).0,
            PRESET_K
        );
        assert_eq!(
            default_preset_for(None, PCI_VENDOR_NVIDIA, 0x249D, Some("NVIDIA GeForce RTX 3070 Laptop GPU")).0,
            PRESET_E
        );
        assert_eq!(
            default_preset_for(None, PCI_VENDOR_NVIDIA, 0x2582, Some("NVIDIA GeForce RTX 3050")).0,
            PRESET_E
        );
        assert_eq!(
            default_preset_for(None, PCI_VENDOR_NVIDIA, 0x27B0, Some("NVIDIA RTX 3000 Ada Generation Laptop GPU")).0,
            PRESET_M
        );
        assert_eq!(
            default_preset_for(None, PCI_VENDOR_NVIDIA, 0x2786, Some("NVIDIA GeForce RTX 4070")).0,
            PRESET_M
        );
        assert_eq!(
            default_preset_for(None, PCI_VENDOR_NVIDIA, 0x2F04, Some("NVIDIA GeForce RTX 5070 Laptop GPU")).0,
            PRESET_M
        );

        // Explicit env overrides always win on any GPU.
        assert_eq!(
            default_preset_for(Some("m"), PCI_VENDOR_NVIDIA, 0x1F08, Some("NVIDIA GeForce RTX 2060")).0,
            PRESET_M
        );
        assert_eq!(
            default_preset_for(Some("k"), PCI_VENDOR_NVIDIA, 0x1F08, Some("NVIDIA GeForce RTX 2060")).0,
            PRESET_K
        );
        assert_eq!(
            default_preset_for(Some("e"), PCI_VENDOR_NVIDIA, 0x2786, Some("NVIDIA GeForce RTX 4070")).0,
            PRESET_E
        );
        assert_eq!(
            default_preset_for(Some("0"), PCI_VENDOR_NVIDIA, 0x2F04, Some("NVIDIA GeForce RTX 5070")).0,
            PRESET_AUTO
        );
    }

    #[test]
    fn the_word_auto_is_the_cards_own_preset() {
        for (device, name) in [
            (0x1F08, "NVIDIA GeForce RTX 2060"),
            (0x2484, "NVIDIA GeForce RTX 3070"),
            (0x2786, "NVIDIA GeForce RTX 4070"),
            (0x2F04, "NVIDIA GeForce RTX 5070"),
        ] {
            for word in ["auto", "AUTO", "default"] {
                assert_eq!(
                    default_preset_for(Some(word), PCI_VENDOR_NVIDIA, device, Some(name)),
                    default_preset_for(None, PCI_VENDOR_NVIDIA, device, Some(name)),
                    "{name} {word}"
                );
            }
        }
    }

    #[test]
    fn model_path_discovery_deduplicates_explicit_paths() {
        let explicit = vec![
            PathBuf::from(r"C:\NonExistent\nvidia-sdk\Streamline\bin\x64"),
            PathBuf::from(r"c:\nonexistent\nvidia-sdk\streamline\bin\x64\"),
        ];
        let found = discover_model_paths_from(&explicit, None, None, None);
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn upscaler_default_prefers_xess_on_intel_and_falls_back_cleanly() {
        const INTEL: u32 = crate::xess::PCI_VENDOR_INTEL;
        const AMD: u32 = 0x1002;
        const NVIDIA: u32 = PCI_VENDOR_NVIDIA;

        // Intel card: XeSS is default when ready, else FSR.
        assert_eq!(resolve_upscaler(DEFAULT, INTEL, |u| matches!(u, XESS | FSR)), XESS);
        assert_eq!(resolve_upscaler(DEFAULT, INTEL, |u| u == FSR), FSR);
        assert_eq!(resolve_upscaler(DEFAULT, INTEL, |_| false), OWN);

        // NVIDIA and AMD cards: default order is unchanged even when XeSS is ready.
        assert_eq!(resolve_upscaler(DEFAULT, NVIDIA, |u| matches!(u, DLSS | FSR | XESS)), DLSS);
        assert_eq!(resolve_upscaler(DEFAULT, AMD, |u| matches!(u, FSR | XESS)), FSR);

        // Explicit XeSS uses XeSS when ready on any card.
        assert_eq!(resolve_upscaler(XESS, NVIDIA, |u| matches!(u, DLSS | FSR | XESS)), XESS);
        assert_eq!(resolve_upscaler(XESS, AMD, |u| matches!(u, FSR | XESS)), XESS);

        // Explicit XeSS when missing/refused falls back to the upscaler the card would have had.
        assert_eq!(resolve_upscaler(XESS, INTEL, |u| u == FSR), FSR);
        assert_eq!(resolve_upscaler(XESS, AMD, |u| u == FSR), FSR);
        assert_eq!(resolve_upscaler(XESS, NVIDIA, |u| matches!(u, DLSS | FSR)), DLSS);
        assert_eq!(resolve_upscaler(XESS, NVIDIA, |u| u == FSR), FSR);
        assert_eq!(resolve_upscaler(XESS, INTEL, |_| false), OWN);
    }

    #[test]
    fn an_upscaler_that_is_not_there_leaves_the_cards_own_in_place() {
        const INTEL: u32 = crate::xess::PCI_VENDOR_INTEL;
        const AMD: u32 = 0x1002;
        const NVIDIA: u32 = PCI_VENDOR_NVIDIA;

        // A step onto one that is not there asks for what the card runs by default: no frame reset, and
        // frame generation keeps its upscaler.
        let cards: [(u32, &[u32]); 5] =
            [(AMD, &[FSR]), (AMD, &[FSR, XESS]), (INTEL, &[XESS, FSR]), (INTEL, &[FSR]), (NVIDIA, &[FSR])];
        for (vendor, there) in cards {
            let by_default = resolve_upscaler(DEFAULT, vendor, |u| there.contains(&u));
            assert_ne!(by_default, OWN, "{vendor:#x} {there:?}");
            assert_eq!(resolve_upscaler(DLSS, vendor, |u| there.contains(&u)), by_default, "{vendor:#x} {there:?}");
        }
        assert_eq!(resolve_upscaler(FSR, NVIDIA, |u| u == DLSS), DLSS);
        assert_eq!(resolve_upscaler(FSR, INTEL, |u| u == XESS), XESS);
        // XeSS alone is there: better than none, though no other maker's card has it by default.
        assert_eq!(resolve_upscaler(DLSS, AMD, |u| u == XESS), XESS);

        // What is there is taken, off stays off, and with none of ours the title's own answers.
        for asked in [DLSS, FSR, XESS] {
            assert_eq!(resolve_upscaler(asked, NVIDIA, |_| true), asked);
            assert_eq!(resolve_upscaler(asked, NVIDIA, |_| false), OWN);
        }
        for vendor in [INTEL, AMD, NVIDIA] {
            assert_eq!(resolve_upscaler(OWN, vendor, |_| true), OWN);
        }
    }

    #[test]
    fn the_max_quality_retry_decides_whether_to_give_up() {
        for (first, retry, lasting) in [(0xBAD0_0005, 0xBAD0_000C, true), (0xBAD0_0001, 0xBAD0_000D, false)] {
            let (quality, result, handle) = create_sr(4, |q| (if q == 4 { first } else { retry }, std::ptr::null_mut()));
            assert_eq!((quality, result), (2, retry));
            assert!(handle.is_null());
            assert_eq!(refused_for_run(result, false), lasting);
        }
        let mut byte = 0u8;
        let handle = std::ptr::addr_of_mut!(byte).cast();
        assert_eq!(create_sr(4, |q| if q == 4 { (0xBAD0_0001, std::ptr::null_mut()) } else { (1, handle) }), (2, 1, handle));
    }

    #[test]
    fn only_a_refusal_no_other_request_changes_ends_dlss_for_the_run() {
        let lasting = ["FeatureNotSupported", "OutOfDate", "Denied", "NotImplemented"];
        for code in 0xBAD0_0000..=0xBAD0_0012 {
            let name = result_name(code).expect("a named failure").name;
            let ends = lasting.contains(&name);
            assert_eq!(refused_for_run(code, true), ends, "{name}, made before");
            let first = ends || name == "UnableToInitializeFeature";
            assert_eq!(refused_for_run(code, false), first, "{name}, never made");
        }
        assert!(!refused_for_run(1, false), "Success with no handle");
    }

    #[test]
    fn a_refused_dlss_is_not_ready_and_hands_over_to_fsr_or_own() {
        const NVIDIA: u32 = PCI_VENDOR_NVIDIA;
        assert!(dlss_ready(true, false));
        assert!(!dlss_ready(true, true));
        assert!(!dlss_ready(false, false));
        let ready = |refused: bool, has_fsr: bool| {
            move |u: u32| match u {
                DLSS => dlss_ready(true, refused),
                FSR => has_fsr,
                _ => false,
            }
        };
        assert_eq!(resolve_upscaler(DEFAULT, NVIDIA, ready(false, true)), DLSS);
        assert_eq!(resolve_upscaler(DEFAULT, NVIDIA, ready(true, true)), FSR);
        assert_eq!(resolve_upscaler(DEFAULT, NVIDIA, ready(true, false)), OWN);
    }

    #[test]
    fn dlss_feature_remake_settles_and_caps_live_survivors() {
        let settle = Duration::from_secs(1);
        assert_eq!(
            remake_step(Duration::from_millis(500), settle, false, false, Duration::from_millis(500)),
            RemakeStep::Settling
        );
        assert_eq!(
            remake_step(Duration::from_secs(1), settle, true, false, Duration::from_secs(1)),
            RemakeStep::Releasing
        );
        assert_eq!(
            remake_step(Duration::from_secs(1), settle, false, false, Duration::from_secs(1)),
            RemakeStep::Make
        );
        assert_eq!(
            remake_step(Duration::from_secs(1), settle, true, false, REMAKE_MAX_WAIT),
            RemakeStep::Make
        );
        assert_eq!(
            remake_step(Duration::from_secs(1), settle, true, true, REMAKE_MAX_WAIT + Duration::from_secs(10)),
            RemakeStep::Releasing
        );
    }

    #[test]
    fn editor_title_upscaler_reset_requires_title_camera_and_covers_pipelined_next_frame() {
        // Off path / constants fallback (title_camera = false): never resets.
        assert!(!editor_title_reset_matches(false, 7500, 7500));
        assert!(!editor_title_reset_matches(false, 7500, 7501));
        // Cleared / frame 0: never resets.
        assert!(!editor_title_reset_matches(true, 0, 7500));
        assert!(!editor_title_reset_matches(true, 7500, 0));
        // Active on title-camera path: resets on the recorded frame and the
        // pipelined +1 frame if Present ticked before upscaler dispatch.
        assert!(editor_title_reset_matches(true, 7500, 7500));
        assert!(editor_title_reset_matches(true, 7500, 7501));
        // Stale or future frames do not match.
        assert!(!editor_title_reset_matches(true, 7500, 7499));
        assert!(!editor_title_reset_matches(true, 7500, 7502));
    }

    #[test]
    fn perf_quality_maps_every_upscaler_mode_including_ultra_quality_and_dlaa() {
        assert_eq!(perf_quality(1.0), 5); // DLAA
        assert_eq!(perf_quality(0.98), 5); // DLAA
        assert_eq!(perf_quality(0.77), 4); // UltraQuality
        assert_eq!(perf_quality(1472.0 / 1920.0), 4); // 1080p grid-rounded 0.77
        assert_eq!(perf_quality(1968.0 / 2560.0), 4); // 1440p grid-rounded 0.77
        assert_eq!(perf_quality(2960.0 / 3840.0), 4); // 4K grid-rounded 0.77
        assert_eq!(perf_quality(2.0 / 3.0), 2); // MaxQuality
        assert_eq!(perf_quality(0.58), 1); // Balanced
        assert_eq!(perf_quality(0.5), 0); // MaxPerf
        assert_eq!(perf_quality(1.0 / 3.0), 3); // UltraPerformance
    }
}

#[cfg(test)]
mod upscaler_reset_tests {
    use std::cell::Cell;
    use std::ffi::OsStr;

    use super::{
        DLSS, FSR, LiveResetState, NOT_TAKEN, OWN, UPSCALER_SHIFT, XESS, frame_reset_changed,
        pack_render_size, parse_upscaler_reset, stand_in_taken, unpack_render_size,
    };

    fn packed(upscaler: u32, scale: f32) -> u64 {
        u64::from(scale.to_bits()) | (u64::from(upscaler) << UPSCALER_SHIFT)
    }

    #[test]
    fn switch_defaults_on_and_respects_primary_over_alias() {
        assert!(parse_upscaler_reset(None, None));
        assert!(parse_upscaler_reset(Some(OsStr::new("   ")), None));
        for off in ["0", " 0 ", "\"0\"", "off", "OFF", "false", "no", "\"off\""] {
            assert!(!parse_upscaler_reset(Some(OsStr::new(off)), None), "{off:?}");
            assert!(!parse_upscaler_reset(None, Some(OsStr::new(off))), "alias {off:?}");
        }
        for on in ["1", " 1 ", "\"1\"", "on", "ON", "true", "yes", "bogus"] {
            assert!(parse_upscaler_reset(Some(OsStr::new(on)), None), "{on:?}");
        }
        // Primary XIAOHU_UPSCALER_RESET wins over VICTORY_UPSCALER_RESET when non-empty.
        assert!(!parse_upscaler_reset(Some(OsStr::new("0")), Some(OsStr::new("1"))));
        assert!(parse_upscaler_reset(Some(OsStr::new("1")), Some(OsStr::new("0"))));
        // Whitespace-only primary falls back to alias.
        assert!(!parse_upscaler_reset(Some(OsStr::new("  ")), Some(OsStr::new("0"))));
    }

    #[test]
    fn an_upscaler_that_stands_in_for_xess_asks_for_no_second_frame_reset() {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        let slot = AtomicU64::new(packed(XESS, 0.667));
        stand_in_taken(&slot, FSR);
        // What is asked while XeSS stands refused.
        assert!(!frame_reset_changed(slot.load(Relaxed), packed(FSR, 0.667), 0, 0));
        // Nothing stands in: the title must take its own upscaler at a reset.
        let slot = AtomicU64::new(packed(XESS, 0.667));
        stand_in_taken(&slot, OWN);
        assert!(frame_reset_changed(slot.load(Relaxed), packed(OWN, 0.667), 0, 0));
        // The title took another one, or asked for none yet.
        for other in [packed(DLSS, 0.5), NOT_TAKEN] {
            let slot = AtomicU64::new(other);
            stand_in_taken(&slot, FSR);
            assert_eq!(slot.load(Relaxed), other);
        }
    }

    #[test]
    fn render_size_packing_rejects_non_positive_and_round_trips() {
        assert_eq!(pack_render_size(0, 720), None);
        assert_eq!(pack_render_size(1280, 0), None);
        assert_eq!(pack_render_size(-1280, 720), None);
        assert_eq!(pack_render_size(1280, -720), None);
        let p = pack_render_size(2560, 1440).unwrap();
        assert_eq!(unpack_render_size(p), (2560, 1440));
    }

    #[test]
    fn frame_reset_change_detection_covers_upscaler_mode_and_own_scale() {
        // Initial boot (NOT_TAKEN) is never treated as a live mid-run change.
        assert!(!frame_reset_changed(NOT_TAKEN, packed(DLSS, 0.5), 0, 0));
        // Unchanged upscaler and scale.
        assert!(!frame_reset_changed(packed(DLSS, 0.5), packed(DLSS, 0.5), 0, 0));
        // Live quality/scale change on the same upscaler.
        assert!(frame_reset_changed(packed(DLSS, 0.5), packed(DLSS, 0.667), 0, 0));
        // Live upscaler backend switch at the same scale.
        assert!(frame_reset_changed(packed(DLSS, 0.667), packed(FSR, 0.667), 0, 0));
        assert!(frame_reset_changed(packed(FSR, 0.667), packed(XESS, 0.667), 0, 0));
        assert!(frame_reset_changed(packed(DLSS, 0.667), packed(OWN, 0.667), 0, 0));
        // Own-upscaler scale change counts only when OWN is active.
        assert!(frame_reset_changed(packed(OWN, 0.5), packed(OWN, 0.5), 0, (1u64 << 32) | 1));
        assert!(!frame_reset_changed(packed(DLSS, 0.5), packed(DLSS, 0.5), 0, (1u64 << 32) | 1));
    }

    #[test]
    fn live_render_size_change_settles_once_and_arms_one_shot_history_reset() {
        let state = LiveResetState::new();
        let scope = Cell::new(0u8);
        let mut resets = 0u32;

        // First boot size query records the size without settling or resetting history.
        assert_eq!(
            state.on_render_size(&state.last_fsr_size, true, 1280, 720, &scope, || resets += 1),
            None
        );
        assert_eq!(resets, 0);
        assert!(!state.take_history_reset(true));

        // Repeated steady-state queries do nothing.
        assert_eq!(
            state.on_render_size(&state.last_fsr_size, true, 1280, 720, &scope, || resets += 1),
            None
        );
        assert_eq!(resets, 0);
        assert!(!state.take_history_reset(true));

        // Live increase (e.g., Performance -> Quality) settles once and arms history reset.
        assert_eq!(
            state.on_render_size(&state.last_fsr_size, true, 1712, 960, &scope, || resets += 1),
            Some(((1280, 720), (1712, 960)))
        );
        assert_eq!(resets, 1);
        assert!(state.take_history_reset(true));
        // One-shot: subsequent frame does not force reset.
        assert!(!state.take_history_reset(true));

        // Rearming after a skipped/failed dispatch preserves the reset for the next frame.
        state.rearm_history_reset(true);
        assert!(state.take_history_reset(true));
        assert!(!state.take_history_reset(true));
    }

    #[test]
    fn reset_scope_coalesces_frame_reset_and_render_size_into_one_settle() {
        let state = LiveResetState::new();
        let scope = Cell::new(0u8);
        let mut resets = 0u32;

        // Establish initial render size at boot.
        state.on_render_size(&state.last_fsr_size, true, 1280, 720, &scope, || resets += 1);
        assert_eq!(resets, 0);

        // Live DLSS Performance -> Quality inside reset_sizes(): both upscaler
        // scale and render size change, yet renderer_resetting() fires once.
        scope.set(1);
        assert!(state.on_frame_reset(true, true, &scope, || resets += 1));
        assert_eq!(scope.get(), 2);
        assert_eq!(
            state.on_render_size(&state.last_fsr_size, true, 1712, 960, &scope, || resets += 1),
            None
        );
        scope.set(0);
        assert_eq!(resets, 1);
        assert!(state.take_history_reset(true));

        // Live resolution change (1440p -> 4K) with same upscaler/scale:
        // on_frame_reset sees no upscaler/scale change, so on_render_size settles once.
        scope.set(1);
        assert!(!state.on_frame_reset(true, false, &scope, || resets += 1));
        assert_eq!(scope.get(), 1);
        assert_eq!(
            state.on_render_size(&state.last_fsr_size, true, 2560, 1440, &scope, || resets += 1),
            Some(((1712, 960), (2560, 1440)))
        );
        assert_eq!(scope.get(), 2);
        // A second query inside the same reset callback does not settle again.
        assert_eq!(
            state.on_render_size(&state.last_fsr_size, true, 2560, 1440, &scope, || resets += 1),
            None
        );
        scope.set(0);
        assert_eq!(resets, 2);
        assert!(state.take_history_reset(true));
    }

    #[test]
    fn fsr_and_own_size_trackers_do_not_cross_trigger_on_boot() {
        let state = LiveResetState::new();
        let scope = Cell::new(0u8);
        let mut resets = 0u32;

        assert_eq!(
            state.on_render_size(&state.last_own_size, true, 1706, 960, &scope, || resets += 1),
            None
        );
        assert_eq!(
            state.on_render_size(&state.last_fsr_size, true, 1280, 720, &scope, || resets += 1),
            None
        );
        assert_eq!(resets, 0);
        assert!(!state.take_history_reset(true));
    }

    #[test]
    fn disabled_switch_restores_exact_old_behaviour() {
        let state = LiveResetState::new();
        let scope = Cell::new(1u8);
        let mut resets = 0u32;

        assert!(!state.on_frame_reset(false, true, &scope, || resets += 1));
        assert_eq!(
            state.on_render_size(&state.last_fsr_size, false, 1280, 720, &scope, || resets += 1),
            None
        );
        assert_eq!(
            state.on_render_size(&state.last_fsr_size, false, 2560, 1440, &scope, || resets += 1),
            None
        );
        state.rearm_history_reset(false);
        assert_eq!(resets, 0);
        assert!(!state.take_history_reset(false));
    }

    #[test]
    fn startup_switch_reads_and_logs_once_with_alias() {
        const CHILD: &str = "XIAOHU_TEST_UPSCALER_RESET_CHILD";
        const EXPECT: &str = "XIAOHU_TEST_UPSCALER_RESET_EXPECT";
        if std::env::var(CHILD).as_deref() != Ok("1") {
            let test = std::thread::current().name().unwrap().to_owned();
            for (primary, alias, expect) in [
                (None, None, true),
                (Some("0"), None, false),
                (None, Some("0"), false),
                (Some("1"), Some("0"), true),
            ] {
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child
                    .args(["--exact", &test])
                    .env(CHILD, "1")
                    .env(EXPECT, if expect { "1" } else { "0" })
                    .env_remove("XIAOHU_UPSCALER_RESET")
                    .env_remove("VICTORY_UPSCALER_RESET");
                if let Some(v) = primary {
                    child.env("XIAOHU_UPSCALER_RESET", v);
                }
                if let Some(v) = alias {
                    child.env("VICTORY_UPSCALER_RESET", v);
                }
                assert!(
                    child.status().unwrap().success(),
                    "startup child failed for primary={primary:?} alias={alias:?}"
                );
            }
            return;
        }

        let expect = std::env::var(EXPECT).as_deref() == Ok("1");
        let writes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = writes.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || {
                count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                std::io::sink()
            })
            .finish();
        tracing::subscriber::set_global_default(subscriber).unwrap();

        assert_eq!(super::init_upscaler_reset(), expect);
        assert_eq!(super::upscaler_reset_enabled(), expect);
        assert_eq!(super::init_upscaler_reset(), expect);
        assert_eq!(writes.load(std::sync::atomic::Ordering::Relaxed), 1);
    }
}

/// The render size a DLSS feature is made for: the context's largest
/// render size, held to the output (an upscaler never renders more than it
/// shows, and NGX refuses a feature whose render size is larger than its
/// output), and never smaller than this dispatch's render size.
fn feature_render(max_render: [u32; 2], render: [u32; 2], output: [u32; 2]) -> [u32; 2] {
    std::array::from_fn(|i| max_render[i].min(output[i]).max(render[i]))
}

#[cfg(test)]
#[test]
fn only_a_finite_positive_pre_exposure_reaches_dlss() {
    assert_eq!(safe_pre_exposure(0.25), 0.25);
    assert_eq!(safe_pre_exposure(4.0), 4.0);
    for bad in [0.0, -0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(safe_pre_exposure(bad), 1.0, "{bad}");
    }
}

#[cfg(test)]
#[test]
fn a_feature_renders_at_most_the_output_and_at_least_the_dispatch() {
    // The usual case: the context's largest render size, under the output.
    assert_eq!(feature_render([1707, 960], [1280, 720], [2560, 1440]), [1707, 960]);
    // A context declared larger than its output: held to the output.
    assert_eq!(feature_render([3840, 2160], [1707, 960], [2560, 1440]), [2560, 1440]);
    // A dispatch past the context's largest: the dispatch's size.
    assert_eq!(feature_render([1280, 720], [1707, 960], [2560, 1440]), [1707, 960]);
    // Native: the output.
    assert_eq!(feature_render([2560, 1440], [2560, 1440], [2560, 1440]), [2560, 1440]);
}

#[cfg(test)]
mod reactive_and_lock_tests {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    use std::sync::{Arc, Barrier, Mutex};

    use super::{
        MakeOutcome, MaskUse, Moves, OUTPUT_PLACE, PLACES, PRESET_K, PRESET_M, Placed, Slot, SrShape, find_or_make,
        fits_output, mask_use, note_moved_mask, with_mask_moved,
    };
    use crate::object::This;

    fn shape(render: [u32; 2], preset: u32, auto_exposure: bool) -> SrShape {
        SrShape { render, output: [2560, 1440], auto_exposure, preset }
    }

    #[test]
    fn a_render_size_past_the_output_on_either_side_does_not_fit_it() {
        assert!(fits_output([2560, 1440], [2560, 1440]));
        assert!(!fits_output([2561, 1440], [2560, 1440]));
        assert!(!fits_output([2560, 1441], [2560, 1440]));
        // Fewer pixels on one side do not make up for more on the other.
        assert!(!fits_output([1440, 2560], [2560, 1440]));
    }

    /// Stands for a feature: its number, and the locks it looks at when it is
    /// dropped (a feature's release takes the NGX lock).
    struct Probe {
        number: u32,
        locks: &'static Locks,
    }

    struct Locks {
        ngx: Mutex<()>,
        slot: Mutex<Slot<Probe>>,
        /// Each feature dropped: its number, and whether both locks were free.
        dropped: Mutex<Vec<(u32, bool)>>,
    }

    impl Locks {
        fn new() -> &'static Self {
            Box::leak(Box::new(Self {
                ngx: Mutex::new(()),
                slot: Mutex::new(Slot::Empty),
                dropped: Mutex::default(),
            }))
        }

        fn ask(
            &'static self,
            asked: SrShape,
            make: impl FnOnce(SrShape) -> MakeOutcome<u32>,
        ) -> (Option<u32>, bool) {
            let (feature, made) = find_or_make(&self.slot, &self.ngx, asked, asked, |s, _| match make(s) {
                MakeOutcome::Made(number) => MakeOutcome::Made(Probe { number, locks: self }),
                MakeOutcome::Refused => MakeOutcome::Refused,
                MakeOutcome::Deferred => MakeOutcome::Deferred,
            });
            (feature.map(|f| f.number), made)
        }
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            let free = self.locks.ngx.try_lock().is_ok() && self.locks.slot.try_lock().is_ok();
            self.locks.dropped.lock().unwrap().push((self.number, free));
        }
    }

    #[test]
    fn a_feature_is_made_under_ngxs_lock_alone_and_kept() {
        let locks = Locks::new();
        let asked = shape([1280, 720], PRESET_M, false);
        let made = locks.ask(asked, |s| {
            assert_eq!(s, asked);
            assert!(locks.ngx.try_lock().is_err(), "NGX's calls are serialised");
            assert!(locks.slot.try_lock().is_ok(), "the context's slot is locked across the call into NGX");
            MakeOutcome::Made(1)
        });
        assert_eq!(made, (Some(1), true));
        assert_eq!(locks.ask(asked, |_| panic!("made twice")), (Some(1), false));
        // Smaller render size reuses the existing feature.
        assert_eq!(locks.ask(shape([1200, 700], PRESET_M, false), |_| panic!("made twice")), (Some(1), false));
        // Larger render size replaces it, dropping the old one with no lock held.
        let taller = locks.ask(shape([1280, 736], PRESET_M, false), |s| {
            assert_eq!(s.render, [1280, 736]);
            MakeOutcome::Made(2)
        });
        assert_eq!(taller, (Some(2), true));
        assert_eq!(*locks.dropped.lock().unwrap(), [(1, true)]);
    }

    #[test]
    fn a_refused_feature_is_asked_again_later_and_not_for_ever() {
        use std::time::Instant;
        use super::{REFUSED_AGAIN, REFUSED_MOST, find_or_make_at};
        let (slot, ngx) = (Mutex::new(Slot::<u32>::Empty), Mutex::new(()));
        let mode = shape([1280, 720], PRESET_M, false);
        let start = Instant::now();
        let ask = |now: Instant, outcome: Option<MakeOutcome<u32>>| {
            find_or_make_at(&slot, &ngx, mode, mode, || now, |_, _| outcome.expect("not asked now"))
        };
        // A mode change with no card memory left for a moment.
        assert_eq!(ask(start, Some(MakeOutcome::Refused)), (None, true));
        assert_eq!(ask(start, None), (None, false), "not every frame");
        assert_eq!(ask(start + REFUSED_AGAIN / 2, None), (None, false));
        let second = start + REFUSED_AGAIN;
        assert_eq!(ask(second, Some(MakeOutcome::Refused)), (None, true));
        assert_eq!(ask(second + REFUSED_AGAIN, None), (None, false), "twice as long after the second");
        let third = second + REFUSED_AGAIN * 2;
        assert_eq!(ask(third, Some(MakeOutcome::Made(5))), (Some(Arc::new(5)), true), "there is room again");
        assert_eq!(ask(third, None), (Some(Arc::new(5)), false));

        // One NGX never makes: the tries end.
        *slot.lock().unwrap() = Slot::Empty;
        let (mut now, mut tries) = (start, 0);
        for _ in 0..1000 {
            let (feature, asked) = find_or_make_at(&slot, &ngx, mode, mode, || now, |_, _| MakeOutcome::Refused);
            assert!(feature.is_none());
            tries += u32::from(asked);
            now += REFUSED_AGAIN;
        }
        assert_eq!(tries, REFUSED_MOST);
        // Another shape is asked for at once, and counts from the start.
        let other = shape([1707, 960], PRESET_M, false);
        assert!(find_or_make_at(&slot, &ngx, other, other, || now, |_, _| MakeOutcome::Refused).1);
        assert!(find_or_make_at(&slot, &ngx, other, other, || now + REFUSED_AGAIN, |_, _| MakeOutcome::Made(1)).1);
    }

    #[test]
    fn a_refused_feature_is_asked_again_at_once_after_another_shape() {
        let locks = Locks::new();
        let (quality, perf) = (shape([1707, 960], PRESET_K, false), shape([1280, 720], PRESET_M, false));
        assert_eq!(locks.ask(perf, |_| MakeOutcome::Made(1)), (Some(1), true));
        assert_eq!(locks.ask(quality, |_| MakeOutcome::Refused), (None, true));
        // The one before it does not stay on the card, and goes with no lock held.
        assert_eq!(*locks.dropped.lock().unwrap(), [(1, true)]);
        assert_eq!(locks.ask(quality, |_| panic!("asked again")), (None, false));
        assert_eq!(locks.ask(perf, |_| MakeOutcome::Made(2)), (Some(2), true));
        assert_eq!(locks.ask(quality, |_| MakeOutcome::Made(3)), (Some(3), true));
    }

    #[test]
    fn a_deferred_feature_clears_slot_without_caching_refusal() {
        let locks = Locks::new();
        let (quality, perf) = (shape([1707, 960], PRESET_M, false), shape([1280, 720], PRESET_M, false));
        assert_eq!(locks.ask(perf, |_| MakeOutcome::Made(1)), (Some(1), true));
        assert_eq!(locks.ask(quality, |_| MakeOutcome::Deferred), (None, false));
        assert_eq!(*locks.dropped.lock().unwrap(), [(1, true)]);
        // Asking the same shape again is allowed once settling finishes.
        assert_eq!(locks.ask(quality, |_| MakeOutcome::Made(2)), (Some(2), true));
    }

    #[test]
    fn lists_that_miss_at_once_share_one_feature() {
        const LISTS: usize = 8;
        let locks = Locks::new();
        let (start, made) = (Barrier::new(LISTS), AtomicU32::new(0));
        let asked = shape([1280, 720], PRESET_M, false);
        let ask = || {
            start.wait();
            locks.ask(asked, |_| {
                // Room for the others to miss and wait for NGX.
                (0..1000).for_each(|_| std::thread::yield_now());
                MakeOutcome::Made(made.fetch_add(1, Relaxed) + 1)
            })
        };
        let got: Vec<_> = std::thread::scope(|s| {
            let lists: Vec<_> = (0..LISTS).map(|_| s.spawn(ask)).collect();
            lists.into_iter().map(|list| list.join().unwrap()).collect()
        });
        assert!(got.iter().all(|(feature, _)| *feature == Some(1)), "{got:?}");
        assert_eq!(got.iter().filter(|(_, made_here)| *made_here).count(), 1, "{got:?}");
        assert!(locks.dropped.lock().unwrap().is_empty());
    }

    #[test]
    fn a_replaced_feature_lives_while_a_list_holds_it() {
        let locks = Locks::new();
        let (held, _) = find_or_make(
            &locks.slot,
            &locks.ngx,
            shape([1280, 720], PRESET_M, false),
            shape([1280, 720], PRESET_M, false),
            |_, _| MakeOutcome::Made(Probe { number: 1, locks }),
        );
        locks.ask(shape([1707, 960], PRESET_M, false), |_| MakeOutcome::Made(2));
        assert!(locks.dropped.lock().unwrap().is_empty());
        assert_eq!(held.as_ref().map(Arc::strong_count), Some(1), "the list's share is the last");
        drop(held);
        assert_eq!(*locks.dropped.lock().unwrap(), [(1, true)]);
    }

    #[test]
    fn jitter_phase_count_rounds_up_per_dlss_spec() {
        assert_eq!(super::jitter_phase_count(2560, 2560), 8);
        // Quality 2560/1707 => 8 * 1.4997^2 = 17.993 -> 18 (not truncated to 17).
        assert_eq!(super::jitter_phase_count(1707, 2560), 18);
        // Ultra Quality 2560/1972 => 8 * 1.2982^2 = 13.482 -> 14 (not 13).
        assert_eq!(super::jitter_phase_count(1972, 2560), 14);
        // Balanced 2560/1484 => 8 * 1.725^2 = 23.80 -> 24 (not 23).
        assert_eq!(super::jitter_phase_count(1484, 2560), 24);
        // Performance 2560/1280 => 32.
        assert_eq!(super::jitter_phase_count(1280, 2560), 32);
        // Supersampling / zero guards clamp to >= 1.
        assert_eq!(super::jitter_phase_count(8192, 1080), 1);
        assert_eq!(super::jitter_phase_count(0, 2560), 1);
    }

    /// The names and values are those of NVIDIA's public headers.
    #[test]
    fn frame_generation_is_told_all_that_nvidias_own_call_tells() {
        use std::cell::RefCell;
        use std::collections::HashMap;
        use std::ffi::CStr;

        thread_local! {
            static RECORDED: RefCell<HashMap<String, u32>> = RefCell::new(HashMap::new());
        }
        unsafe extern "C" fn set_u32(_this: *mut super::Params, name: *const u8, value: u32) {
            // SAFETY: null-terminated ASCII parameter name from `Map::set_u32`.
            let key = unsafe { CStr::from_ptr(name.cast()) }.to_string_lossy().into_owned();
            RECORDED.with_borrow_mut(|m| {
                m.insert(key, value);
            });
        }
        unsafe extern "C" fn set_f32(_this: *mut super::Params, name: *const u8, value: f32) {
            // SAFETY: null-terminated ASCII parameter name from `Map::set_f32`.
            let key = unsafe { CStr::from_ptr(name.cast()) }.to_string_lossy().into_owned();
            RECORDED.with_borrow_mut(|m| {
                m.insert(key, value.to_bits());
            });
        }
        RECORDED.with_borrow_mut(HashMap::clear);
        let mut vtable = [0usize; 17];
        vtable[super::LAYOUTS[0].set_u32] = set_u32 as *const () as usize;
        vtable[super::LAYOUTS[0].set_f32] = set_f32 as *const () as usize;
        let mut params = super::Params { vtable: vtable.as_ptr() };
        let map = super::Map { params: &mut params, layout: super::LAYOUTS[0] };
        crate::dlssfg::same_for_all_frames(&map);
        let given = |name: &str| RECORDED.with_borrow(|m| m.get(name).copied());
        let number = |name: &str| given(name).map(f32::from_bits);
        assert_eq!(number("DLSSG.MinRelativeLinearDepthObjectSeparation"), Some(40.0));
        // No vector counts as missing, a pixel that stands still least of all.
        assert_eq!(number("DLSSG.MvecInvalidValue"), Some(f32::MAX));
        for (name, value) in [
            ("DLSSG.AutomodeOverrideReset", 0),
            ("DLSSG.CameraMotionIncluded", 1),
            ("DLSSG.NotRenderingGameFrames", 0),
            ("DLSSG.OrthoProjection", 0),
            ("DLSSG.MvecDilated", 0),
            ("DLSSG.MenuDetectionEnabled", 0),
        ] {
            assert_eq!(given(name), Some(value), "{name}");
        }
    }

    /// A title resource numbered `n`, never read.
    fn title(n: usize) -> This {
        std::ptr::without_provenance(n * 0x100)
    }

    // `FfxApiResourceState`s; the legacy D3D12 states they stand for are
    // unordered access 0x8, non-pixel read 0x40, pixel read 0x80 and render
    // target 0x4.
    const COMMON: u32 = 1 << 0;
    const WRITTEN: u32 = 1 << 1;
    const COMPUTE_READ: u32 = 1 << 2;
    const PIXEL_READ: u32 = 1 << 3;
    const RENDER_TARGET: u32 = 1 << 8;

    /// [`mask_use`] beside colour 1, depth 2, motion vectors 3, exposure 4 and
    /// output 6.
    fn mask(resource: This, stated: u32, placed: Placed, has_host: bool) -> MaskUse {
        mask_use(resource, stated, placed, has_host, &[1, 2, 3, 4].map(title), title(6))
    }

    #[test]
    fn a_mask_not_readable_by_compute_is_moved_to_a_shader_resource() {
        for (stated, from) in [(WRITTEN, 0x8), (RENDER_TARGET, 0x4), (PIXEL_READ, 0x80), (COMMON, 0), (0, 0)] {
            assert_eq!(mask(title(5), stated, Placed::No, true), MaskUse::Moved { from, to: 0x40 }, "stated {stated:#x}");
        }
        for stated in [COMPUTE_READ, PIXEL_READ | COMPUTE_READ] {
            assert_eq!(mask(title(5), stated, Placed::No, true), MaskUse::AsIs, "stated {stated:#x}");
        }
    }

    #[test]
    fn a_placed_mask_stays_where_its_copy_left_it_and_is_left_out_when_the_copy_failed() {
        for stated in [WRITTEN, RENDER_TARGET, COMPUTE_READ] {
            assert_eq!(mask(title(5), stated, Placed::Current, true), MaskUse::AsIs, "stated {stated:#x}");
            assert_eq!(mask(title(5), stated, Placed::Stale, true), MaskUse::Left, "stated {stated:#x}");
        }
    }

    #[test]
    fn a_mask_another_place_names_is_not_moved() {
        for (n, what) in [(1, "colour"), (2, "depth"), (3, "motion vectors"), (4, "exposure")] {
            assert_eq!(mask(title(n), WRITTEN, Placed::No, true), MaskUse::AsIs, "{what}");
        }
        for stated in [WRITTEN, COMPUTE_READ] {
            assert_eq!(mask(title(6), stated, Placed::No, true), MaskUse::Left, "stated {stated:#x}");
        }
    }

    #[test]
    fn no_mask_or_one_without_a_host_texture_is_left_out() {
        assert_eq!(mask(title(5), WRITTEN, Placed::No, false), MaskUse::Left);
        let inputs = [title(1), title(2), title(3), std::ptr::null()];
        assert_eq!(mask_use(std::ptr::null(), 0, Placed::No, false, &inputs, title(6)), MaskUse::Left);
    }

    #[test]
    fn a_moved_mask_goes_there_right_before_the_evaluation_and_back_right_after() {
        #[derive(Debug, PartialEq)]
        enum Did {
            Barrier(u32, u32),
            Evaluate,
        }
        let run = |mask| {
            let did = RefCell::new(Vec::new());
            let barrier = |from, to| did.borrow_mut().push(Did::Barrier(from, to));
            let result = with_mask_moved(mask, barrier, || {
                did.borrow_mut().push(Did::Evaluate);
                7
            });
            assert_eq!(result, 7, "the evaluation's result is given back");
            did.into_inner()
        };
        let moved = [Did::Barrier(0x8, 0x40), Did::Evaluate, Did::Barrier(0x40, 0x8)];
        assert_eq!(run(MaskUse::Moved { from: 0x8, to: 0x40 }), moved);
        assert_eq!(run(MaskUse::AsIs), [Did::Evaluate]);
        assert_eq!(run(MaskUse::Left), [Did::Evaluate]);
    }

    fn moves(named: &[This; PLACES], stated: &[u32; PLACES], order: bool, placed: &[This]) -> Moves {
        Moves::of(named, stated, order, |_| true, |t| placed.contains(&t))
    }

    #[test]
    fn fsr_and_xess_move_only_what_no_compute_shader_reads_where_it_is() {
        let named = [1, 2, 3, 4, 5, 6, 7].map(title);
        let read = PIXEL_READ | COMPUTE_READ;
        // As the title states them in play: nothing is moved.
        let stated = [read, read, read, read, read, read, WRITTEN];
        assert!(moves(&named, &stated, true, &[]).list().is_empty());
        let stated = [read, PIXEL_READ, read, read, WRITTEN, 0, RENDER_TARGET];
        let all = moves(&named, &stated, true, &[]);
        assert_eq!(all.list(), [(1, 0x80, 0x40), (4, 0x8, 0x40), (5, 0, 0x40), (6, 0x4, 0x8)]);
        let during: [u32; PLACES] = std::array::from_fn(|i| all.stated(i, &named, &stated));
        assert_eq!(during, [read, COMPUTE_READ, read, read, COMPUTE_READ, COMPUTE_READ, WRITTEN]);
        // None named, or without a host copy: left alone.
        let mut fewer = named;
        fewer[4] = std::ptr::null();
        let some = Moves::of(&fewer, &stated, true, |t| t != title(2), |_| false);
        assert_eq!(some.list(), [(5, 0, 0x40), (6, 0x4, 0x8)]);
    }

    #[test]
    fn a_placed_input_of_fsr_and_xess_stays_and_is_stated_as_read() {
        let named = [1, 2, 3, 4, 5, 6, 7].map(title);
        let read = PIXEL_READ | COMPUTE_READ;
        let stated = [read, PIXEL_READ, read, read, WRITTEN, read, WRITTEN];
        let ordered = moves(&named, &stated, true, &[title(2)]);
        assert_eq!(ordered.list(), [(4, 0x8, 0x40)]);
        assert_eq!(ordered.stated(1, &named, &stated), COMPUTE_READ);
        // The switch off: moved with the rest, as before.
        assert_eq!(moves(&named, &stated, false, &[title(2)]).list(), [(1, 0x80, 0x40), (4, 0x8, 0x40)]);
    }

    #[test]
    fn a_texture_two_places_name_is_moved_once() {
        let read = PIXEL_READ | COMPUTE_READ;
        // One mask in both of the masks' places.
        let named = [1, 2, 3, 4, 5, 5, 7].map(title);
        let stated = [read, read, read, read, WRITTEN, WRITTEN, WRITTEN];
        let ordered = moves(&named, &stated, true, &[]);
        assert_eq!(ordered.list(), [(4, 0x8, 0x40)]);
        assert_eq!(ordered.stated(5, &named, &stated), COMPUTE_READ);
        assert_eq!(moves(&named, &stated, false, &[]).list().len(), 2);
        // Another input's texture, read there, and the output's.
        for other in [1, 7] {
            let named = [1, 2, 3, 4, other, 6, 7].map(title);
            assert!(moves(&named, &[read, read, read, read, WRITTEN, read, WRITTEN], true, &[]).list().is_empty());
        }
    }

    #[test]
    fn inputs_fsr_and_xess_move_are_ordered_against_another_queues_read() {
        let texture = crate::resource::copyback_tests::host_texture();
        let [(upscaler, _a), (other_queue, _b)] =
            std::array::from_fn(|_| crate::host::pix_test_support::mock_host_list());
        for list in [&upscaler, &other_queue] {
            list.uses(std::ptr::null(), &texture, 0x40);
        }
        let named = [1, 2, 3, 4, 5, 6, 7].map(title);
        let mut stated = [COMPUTE_READ; PLACES];
        stated[OUTPUT_PLACE] = WRITTEN;
        moves(&named, &stated, true, &[]).note(&upscaler, |_| Some(texture.clone()));
        assert!(!crate::host::touch_orders_lists(&upscaler, &other_queue), "nothing moved: the queues overlap");
        stated[0] = PIXEL_READ;
        moves(&named, &stated, true, &[]).note(&upscaler, |i| (i == 0).then(|| texture.clone()));
        assert!(crate::host::touch_orders_lists(&upscaler, &other_queue));
        assert!(crate::host::touch_orders_lists(&other_queue, &upscaler));
    }

    #[test]
    fn a_moved_read_only_reactive_mask_orders_against_another_queues_read() {
        const COMPUTE_READ_STATE: u32 = 0x40;
        const COPY_SRC: u32 = 1 << 4;
        let texture = crate::resource::copyback_tests::host_texture();
        let [(dlss_list, _a), (other_queue, _b)] =
            std::array::from_fn(|_| crate::host::pix_test_support::mock_host_list());
        other_queue.uses(std::ptr::null(), &texture, COMPUTE_READ_STATE);
        dlss_list.uses(std::ptr::null(), &texture, COMPUTE_READ_STATE);

        let as_is = mask(title(5), COMPUTE_READ, Placed::No, true);
        assert_eq!(as_is, MaskUse::AsIs);
        note_moved_mask(&dlss_list, as_is, Some(&texture));
        assert!(!crate::host::touch_orders_lists(&dlss_list, &other_queue));

        for (stated, from) in [(0, 0), (COMMON, 0), (COPY_SRC, 0x800), (PIXEL_READ, 0x80)] {
            let (moved_list, _c) = crate::host::pix_test_support::mock_host_list();
            moved_list.uses(std::ptr::null(), &texture, COMPUTE_READ_STATE);
            let m = mask(title(5), stated, Placed::No, true);
            assert_eq!(m, MaskUse::Moved { from, to: COMPUTE_READ_STATE }, "stated {stated:#x}");
            note_moved_mask(&moved_list, m, Some(&texture));
            assert!(
                crate::host::touch_orders_lists(&moved_list, &other_queue),
                "stated {stated:#x}"
            );
            assert!(
                crate::host::touch_orders_lists(&other_queue, &moved_list),
                "stated {stated:#x}"
            );
        }
    }
}

#[cfg(test)]
mod dlss_precreate_tests {
    use super::*;

    #[test]
    fn dlss_precreate_shape_matches_first_dispatch_and_clamps_to_output() {
        let shape = precreate_shape(
            [1120, 624],
            [1920, 1080],
            FFX_HDR | FFX_DEPTH_INVERTED | FFX_AUTO_EXPOSURE,
            None,
            13,
        )
        .expect("valid context sizes");
        assert_eq!(shape.render, [1120, 624]);
        assert_eq!(shape.output, [1920, 1080]);
        assert!(shape.auto_exposure);
        assert_eq!(shape.preset, 13);
        let first_dispatch = SrShape {
            render: [1120, 624],
            output: [1920, 1080],
            auto_exposure: true,
            preset: 13,
        };
        assert!(sr_feature_fits(shape, first_dispatch));

        // Clamp render above output and honour explicit auto_exposure override.
        let clamped = precreate_shape([3840, 2160], [1920, 1080], FFX_AUTO_EXPOSURE, Some(false), 11)
            .expect("clamped sizes");
        assert_eq!(clamped.render, [1920, 1080]);
        assert!(!clamped.auto_exposure);

        // Zero dimensions are skipped.
        assert!(precreate_shape([0, 624], [1920, 1080], 0, None, 13).is_none());
        assert!(precreate_shape([1120, 624], [1920, 0], 0, None, 13).is_none());
    }

    #[test]
    fn dlss_precreate_install_respects_empty_slot_and_context_lifetime() {
        let shape = SrShape {
            render: [1120, 624],
            output: [1920, 1080],
            auto_exposure: true,
            preset: 13,
        };
        let slot: Mutex<Slot<u32>> = Mutex::new(Slot::Empty);
        let ngx = Mutex::new(());

        // Destroyed context refuses installation and returns feature for unlocked drop.
        assert_eq!(install_precreated(&slot, shape, 11, false), Err(11));
        assert!(matches!(*slot.lock().unwrap(), Slot::Empty));

        // Live context with empty slot installs pre-created feature; first find_or_make hits without creating.
        let installed = install_precreated(&slot, shape, 42, true).expect("installed");
        assert_eq!(*installed, 42);
        let mut made = false;
        let (found, made_here) = find_or_make(&slot, &ngx, shape, shape, |_, _| {
            made = true;
            MakeOutcome::Made(99)
        });
        assert!(!made && !made_here);
        assert_eq!(found.as_deref(), Some(&42));

        // Second precreate attempt does not overwrite an existing feature.
        assert_eq!(install_precreated(&slot, shape, 77, true), Err(77));
    }
}
