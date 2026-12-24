//! Hands the redrawn icon movie to the title.
//!
//! The UI runtime asks one title function, through a pointer, for the address
//! of every movie it loads. [`install`] puts [`movie_address`] in that
//! pointer. The streaming store hands a movie over as an address in memory;
//! when that movie is the icon movie, a redrawn copy is kept. A movie that
//! later loads the icon movie by name is answered with the copy's address;
//! one that asks while the copy is still being drawn gets the original.
//! Nothing else about a request changes.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::ffi::{CString, c_char, c_void};
use std::mem::offset_of;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};

use xiaohu_formats::gfx;
use xiaohu_loader::{DetourError, LoadedImage, SlotError};

use super::keyboard::{active_layout, printed_key};
use super::{HookOffsets, PromptLook, Refusal, Style, font::Fonts};

/// The size of the buffer a string's text is read into: text of 511 bytes
/// and its NUL at most.
const TEXT_BUFFER_BYTES: usize = 512;
/// The largest movie copied: the icon movie is 28 KB (Series 1.0.2.1), and
/// a larger one costs a copy and a parse on the loading thread for nothing.
const LARGEST_MOVIE_BYTES: usize = 256 << 10;
/// The most distinct icon movies redrawn in one run; the title has one.
const MOST_DRAWN: usize = 8;
/// The most places in the store remembered at once; the oldest go first.
const MOST_STORED: usize = 64;
/// A UI runtime string is a pointer to a block, with flags in these bits
/// (seen in the strings the title passes, Series 1.0.2.1).
const STRING_FLAG_MASK: usize = 3;
/// Where the text starts in a string's block, after a size and a count
/// (seen there too).
const STRING_TEXT_OFFSET_BYTES: usize = 12;

/// A UI runtime string: a pointer to a block, with flags in its low bits.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
struct UiString(usize);

/// The start of what the UI runtime passes to describe the movie it wants:
/// the kind of request and the movie's name. The parent's path follows, and
/// is not read.
#[repr(C)]
struct Location {
    kind: u32,
    name: UiString,
}

const _: () = assert!(offset_of!(Location, kind) == 0 && offset_of!(Location, name) == 8);

/// The requests the hook acts on, by the kind the record names (seen in the
/// title's requests while its first screen loads, Series 1.0.2.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    /// Kind 0: the streaming store has just read the movie into memory.
    HandedOver,
    /// Kind 3: a movie loads another movie by name.
    LoadedByAMovie,
}

impl TryFrom<u32> for Request {
    type Error = u32;

    fn try_from(kind: u32) -> Result<Self, u32> {
        match kind {
            0 => Ok(Self::HandedOver),
            3 => Ok(Self::LoadedByAMovie),
            other => Err(other),
        }
    }
}

type BuildAddress = unsafe extern "system" fn(*mut c_void, *mut UiString, *const Location);
type AssignString = unsafe extern "system" fn(*mut UiString, *const c_char);
/// Scaleform `ApplicationDomain.getDefinition` helper (`0x58f_2b90`):
/// `(vm, domain, result, name_utf8, name_len)`.
type ClassLookup =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *const u8, u32);

/// Offset of `VObj` inside Scaleform `AS3::Value` (0 on `SetNull`, non-zero on `Assign`).
const AS3_VALUE_OBJECT_OFFSET: usize = 0x10;

/// The title's own functions, set once before the pointer is replaced.
struct Title {
    build_address: BuildAddress,
    assign_string: AssignString,
}

static TITLE: OnceLock<Title> = OnceLock::new();

/// What the icon movie is redrawn as, set once with the hook; key caps
/// until then.
static STYLE: OnceLock<Style> = OnceLock::new();

/// Trampoline to the original `ApplicationDomain.getDefinition` helper when
/// `XIAOHU_LIVE_PROMPTS=1` detours it.
static CLASS_LOOKUP_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// Fast guard avoiding the `LIVE_CLASSES` read lock before any live movie is built.
static HAS_LIVE_CLASSES: AtomicBool = AtomicBool::new(false);

/// Map from original icon class name bytes (e.g. `b"icon_30"`) to its live
/// wrapper class name (e.g. `"xh_live_30"`). Never held across calls into title code.
static LIVE_CLASSES: OnceLock<RwLock<HashMap<Box<[u8]>, Box<str>>>> = OnceLock::new();

fn live_classes() -> &'static RwLock<HashMap<Box<[u8]>, Box<str>>> {
    LIVE_CLASSES.get_or_init(|| RwLock::new(HashMap::new()))
}

fn register_live_redirects(redirects: &[(String, String)]) {
    if redirects.is_empty() {
        return;
    }
    let mut map = live_classes()
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    for (orig, live) in redirects {
        map.insert(
            orig.as_bytes().to_vec().into_boxed_slice(),
            live.clone().into_boxed_str(),
        );
    }
    HAS_LIVE_CLASSES.store(true, Ordering::Release);
}

fn lookup_live_class(name: &[u8], out: &mut [u8; 64]) -> Option<usize> {
    if !HAS_LIVE_CLASSES.load(Ordering::Acquire) || super::icon_number(name).is_none() {
        return None;
    }
    let map = live_classes()
        .read()
        .unwrap_or_else(PoisonError::into_inner);
    let target = map.get(name)?;
    let bytes = target.as_bytes();
    if bytes.is_empty() || bytes.len() > out.len() {
        return None;
    }
    out[..bytes.len()].copy_from_slice(bytes);
    Some(bytes.len())
}

/// Whether a movie has been answered with a copy yet, so that the first
/// answer is logged.
static SERVED: AtomicBool = AtomicBool::new(false);
/// Whether a live icon class lookup has been redirected yet.
static LIVE_CLASS_SERVED: AtomicBool = AtomicBool::new(false);

/// Warnings logged once each, however often their cause comes back.
#[derive(Clone, Copy, Debug)]
enum Warning {
    Unreadable,
    NothingDrawn,
    TooManyMovies,
}

static WARNED: AtomicU8 = AtomicU8::new(0);

fn warn_once(warning: Warning) {
    let bit = 1 << warning as u8;
    if WARNED.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        tracing::warn!(
            ?warning,
            "prompts: the icon movie keeps its gamepad pictures"
        );
    }
}

/// Originals stay owned even after the streaming store recycles its buffer.
struct IconMovie {
    original: Box<[u8]>,
    caps: Mutex<MovieCache>,
}

#[derive(Default)]
struct MovieCache {
    last: Option<((u64, usize), Option<&'static [u8]>)>,
    // The title may still read any previously served address.
    variants: Vec<(Vec<(super::PadControl, String)>, &'static [u8])>,
    live_last: Option<((u64, usize), Option<&'static [u8]>)>,
    live_variants: Vec<(Vec<(super::PadControl, String)>, &'static [u8])>,
}

struct Stored {
    tag: String,
    address: usize,
    len: usize,
    movie: Arc<IconMovie>,
}

/// The redrawn movies, one per distinct original; icon movies that could
/// not be redrawn; and where the store keeps each original. A redrawn movie
/// is never freed: the title may read it for as long as it runs.
struct Kept {
    drawn: Vec<Arc<IconMovie>>,
    refused: Vec<Box<[u8]>>,
    stored: Vec<Stored>,
}

/// Held only to look up or change an entry: never across a call into the
/// title, a redraw or a log line.
static KEPT: Mutex<Kept> = Mutex::new(Kept {
    drawn: Vec::new(),
    refused: Vec::new(),
    stored: Vec::new(),
});

fn kept() -> MutexGuard<'static, Kept> {
    KEPT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why the hook was not placed.
#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("the pointer does not lead to code of the image")]
    NotATitlePointer,
    #[error("the hook is already placed")]
    AlreadyPlaced,
    #[error(transparent)]
    Slot(#[from] SlotError),
    #[error("class lookup detour refused: {0}")]
    Detour(#[from] DetourError),
}

/// Replaces the title's movie address pointer with [`movie_address`], which
/// answers with the icon movie redrawn in `style`. The pointer is read and
/// checked, and the title's functions kept, before it is written.
///
/// # Safety
///
/// `image` is the mapped and bound image of the build `offsets` belong to,
/// and no title thread runs yet.
pub unsafe fn install(
    image: &LoadedImage,
    offsets: HookOffsets,
    style: Style,
) -> Result<(), Refused> {
    let assign_string = image.code_address(offsets.string_assign.0)?;
    let slot = offsets.movie_address_builder.0;
    // SAFETY: no title thread runs, per the caller.
    let build_address = unsafe { image.read_pointer(slot) }?;
    let builder_offset = build_address
        .checked_sub(image.base())
        .and_then(|offset| u32::try_from(offset).ok())
        .ok_or(Refused::NotATitlePointer)?;
    if image.code_address(builder_offset).is_err() {
        return Err(Refused::NotATitlePointer);
    }
    // SAFETY: both addresses are code of the build the offsets belong to,
    // checked to lie in its code sections, and the types are those
    // functions' arguments.
    let title = unsafe {
        Title {
            build_address: std::mem::transmute::<usize, BuildAddress>(build_address),
            assign_string: std::mem::transmute::<usize, AssignString>(assign_string),
        }
    };
    TITLE.set(title).map_err(|_| Refused::AlreadyPlaced)?;
    STYLE.set(style).map_err(|_| Refused::AlreadyPlaced)?;
    let hook: BuildAddress = movie_address;
    // SAFETY: no title thread runs, per the caller.
    unsafe { image.write_pointer(slot, hook as usize) }?;
    Ok(())
}

/// Installs the live-switching icon movie hook and the Scaleform
/// `ApplicationDomain.getDefinition` detour (`XIAOHU_LIVE_PROMPTS=1`).
///
/// # Safety
///
/// `image` is the mapped and bound image of the build `offsets` belong to,
/// and no title thread runs yet.
pub unsafe fn install_live(
    image: &LoadedImage,
    offsets: HookOffsets,
    initial: PromptLook,
) -> Result<(), Refused> {
    if TITLE.get().is_some() {
        return Err(Refused::AlreadyPlaced);
    }
    let assign_string = image.code_address(offsets.string_assign.0)?;
    let lookup_target = image.code_address(offsets.class_lookup.0)?;
    let slot = offsets.movie_address_builder.0;
    // SAFETY: no title thread runs, per the caller.
    let build_address = unsafe { image.read_pointer(slot) }?;
    let builder_offset = build_address
        .checked_sub(image.base())
        .and_then(|offset| u32::try_from(offset).ok())
        .ok_or(Refused::NotATitlePointer)?;
    if image.code_address(builder_offset).is_err() {
        return Err(Refused::NotATitlePointer);
    }
    // Place the class-lookup detour before modifying TITLE or the movie slot so
    // a mismatched prologue fails cleanly and leaves static mode usable.
    let lookup_hook: ClassLookup = class_lookup_hook;
    // SAFETY: no title thread runs yet; `offsets.class_lookup_entry` is verified
    // byte-for-byte by `detour` before any code is modified.
    unsafe {
        xiaohu_loader::detour(
            lookup_target,
            offsets.class_lookup_entry,
            &[],
            lookup_hook as usize,
            &CLASS_LOOKUP_ORIGINAL,
        )?;
    }
    // SAFETY: both addresses were validated against code sections of `image`.
    let title = unsafe {
        Title {
            build_address: std::mem::transmute::<usize, BuildAddress>(build_address),
            assign_string: std::mem::transmute::<usize, AssignString>(assign_string),
        }
    };
    TITLE.set(title).map_err(|_| Refused::AlreadyPlaced)?;
    let _ = STYLE.set(Style::KeyCaps);
    super::set_live_look(initial);
    super::set_live_mode(true);
    let hook: BuildAddress = movie_address;
    // SAFETY: no title thread runs, per the caller.
    if let Err(err) = unsafe { image.write_pointer(slot, hook as usize) } {
        super::set_live_mode(false);
        return Err(err.into());
    }
    Ok(())
}

/// A movie in memory, as the title's address text names it:
/// `memory:$<address, hex>,<length>,<number>:<tag>`.
#[derive(Debug, PartialEq, Eq)]
struct InMemory<'a> {
    address: usize,
    len: usize,
    tag: &'a str,
}

impl<'a> InMemory<'a> {
    /// `None` when the text names no movie, or one shorter than a movie's
    /// header or larger than this module copies.
    fn parse(text: &'a str) -> Option<Self> {
        let (fields, tag) = text.strip_prefix("memory:$")?.split_once(':')?;
        let mut fields = fields.split(',');
        let address = usize::from_str_radix(fields.next()?, 16).ok()?;
        let len: usize = fields.next()?.parse().ok()?;
        (address != 0 && (gfx::HEADER_BYTES..=LARGEST_MOVIE_BYTES).contains(&len)).then_some(Self {
            address,
            len,
            tag,
        })
    }
}

/// The address text for one of our movies, tagged with the name the movie
/// was asked for by. With the store's own tag in the text instead, the
/// title's screen stayed black (Series 1.0.2.1, measured).
fn address_text(movie: &[u8], name: &str) -> Option<CString> {
    CString::new(format!(
        "memory:${:016X},{},0:darner:{name}",
        movie.as_ptr().addr(),
        movie.len()
    ))
    .ok()
}

/// The text of a UI runtime string, read into a buffer of our own.
struct UiText {
    bytes: [u8; TEXT_BUFFER_BYTES],
    len: usize,
}

impl UiText {
    fn as_str(&self) -> &str {
        self.bytes
            .get(..self.len)
            .and_then(|text| std::str::from_utf8(text).ok())
            .unwrap_or_default()
    }

    /// The text of `string`. `None` when it is empty, does not fit the
    /// buffer with its NUL, or is not UTF-8.
    ///
    /// # Safety
    ///
    /// `string` is a live UI runtime string that no other thread changes.
    unsafe fn read(string: UiString) -> Option<Self> {
        let block = string.0 & !STRING_FLAG_MASK;
        if block == 0 {
            return None;
        }
        let from = block.checked_add(STRING_TEXT_OFFSET_BYTES)? as *const u8;
        let mut text = Self {
            bytes: [0; TEXT_BUFFER_BYTES],
            len: 0,
        };
        for at in 0..TEXT_BUFFER_BYTES {
            // SAFETY: the text ends in a NUL, and the read stops at it.
            let byte = unsafe { from.add(at).read() };
            if byte == 0 {
                text.len = at;
                let valid = std::str::from_utf8(text.bytes.get(..at)?).is_ok();
                return (valid && at > 0).then_some(text);
            }
            *text.bytes.get_mut(at)? = byte;
        }
        None
    }
}

/// A copy of the movie at `memory`; `None` when its header does not name
/// an uncompressed movie of that length.
///
/// # Safety
///
/// `memory` names bytes the title holds readable for this call.
unsafe fn copy_of(memory: &InMemory) -> Option<Box<[u8]>> {
    let from = memory.address as *const u8;
    // SAFETY: the first bytes of the ones the title names; `InMemory`
    // names at least a header's worth.
    let header = unsafe { from.cast::<[u8; gfx::HEADER_BYTES]>().read_unaligned() };
    if !gfx::names_movie(&header, memory.len) {
        return None;
    }
    let mut copy = Vec::with_capacity(memory.len);
    // SAFETY: the title names these bytes, and the copy has room for them;
    // they are copied, since the store reuses its buffer.
    unsafe {
        from.copy_to_nonoverlapping(copy.as_mut_ptr(), memory.len);
        copy.set_len(memory.len);
    }
    Some(copy.into_boxed_slice())
}

fn icon_movie(original: Box<[u8]>) -> Option<Arc<IconMovie>> {
    let existing = |cache: &Kept| cache.drawn.iter().find(|m| m.original == original).cloned();
    {
        let kept = kept();
        if let Some(movie) = existing(&kept) {
            return Some(movie);
        }
        if kept.refused.contains(&original) {
            return None;
        }
    }
    match super::read_icons(&original) {
        Ok(_) => {}
        Err(Refusal::NotIconMovie) => return None,
        Err(_) => {
            let mut kept = kept();
            if kept.refused.len() < MOST_DRAWN {
                kept.refused.push(original);
            }
            drop(kept);
            warn_once(Warning::Unreadable);
            return None;
        }
    }
    let mut kept = kept();
    if let Some(movie) = existing(&kept) {
        return Some(movie);
    }
    if kept.drawn.len() >= MOST_DRAWN {
        drop(kept);
        warn_once(Warning::TooManyMovies);
        return None;
    }
    let movie = Arc::new(IconMovie {
        original,
        caps: Mutex::default(),
    });
    kept.drawn.push(movie.clone());
    Some(movie)
}

fn prompt_labels(revision: u64, layout: usize) -> Vec<(super::PadControl, String)> {
    use super::PromptKey;
    // The fonts are opened for a layout with letters past ASCII only.
    let fonts = OnceCell::new();
    let draws = |text: &str| {
        text.bytes().all(|b| b.is_ascii_graphic()) || fonts.get_or_init(Fonts::open).draws(text)
    };
    let Some(source) = super::BOUND_KEYS.get() else {
        return super::PadControl::ALL
            .iter()
            .filter_map(|&c| Some((c, printed_key(super::fallback_key(c), layout, &draws)?)))
            .collect();
    };
    (source.keys)(revision)
        .into_iter()
        .filter_map(|(control, keys)| {
            let label = keys.into_iter().find_map(|key| match key {
                PromptKey::Virtual(vk) => printed_key(vk, layout, &draws),
                PromptKey::WheelUp => Some("Wheel↑".to_owned()),
                PromptKey::WheelDown => Some("Wheel↓".to_owned()),
            })?;
            Some((control, label))
        })
        .collect()
}

impl IconMovie {
    fn current(&self) -> Option<&'static [u8]> {
        if super::live_mode_active() {
            let stamp = (
                super::BOUND_KEYS.get().map_or(0, |s| (s.revision)()),
                active_layout(),
            );
            return self.for_live_bindings(stamp, || prompt_labels(stamp.0, stamp.1));
        }
        let style = STYLE.get().copied().unwrap_or(Style::KeyCaps);
        let stamp = match style {
            Style::KeyCaps => (
                super::BOUND_KEYS.get().map_or(0, |s| (s.revision)()),
                active_layout(),
            ),
            Style::PlayStation => (0, 0),
        };
        self.for_bindings(style, stamp, || {
            if style == Style::KeyCaps {
                prompt_labels(stamp.0, stamp.1)
            } else {
                Vec::new()
            }
        })
    }

    fn for_live_bindings(
        &self,
        stamp: (u64, usize),
        labels: impl FnOnce() -> Vec<(super::PadControl, String)>,
    ) -> Option<&'static [u8]> {
        let mut cache = self.caps.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((last, movie)) = cache.live_last
            && last == stamp
        {
            return movie;
        }
        let labels = labels();
        let movie = if let Some((_, bytes)) = cache
            .live_variants
            .iter()
            .find(|(old, _)| old == &labels)
        {
            Some(*bytes)
        } else {
            let fonts = OnceCell::new();
            let glyph = |ch| fonts.get_or_init(Fonts::open).glyph(ch);
            match super::build_live_movie(
                &self.original,
                &|c| {
                    labels
                        .iter()
                        .find(|(control, _)| *control == c)
                        .map(|(_, s)| s.as_str())
                },
                &glyph,
            ) {
                Ok(live) => {
                    register_live_redirects(&live.redirects);
                    let bytes: &'static [u8] = Box::leak(live.bytes.into_boxed_slice());
                    cache.live_variants.push((labels, bytes));
                    Some(bytes)
                }
                Err(_) => {
                    warn_once(Warning::NothingDrawn);
                    None
                }
            }
        };
        cache.live_last = Some((stamp, movie));
        movie
    }

    fn for_bindings(
        &self,
        style: Style,
        stamp: (u64, usize),
        labels: impl FnOnce() -> Vec<(super::PadControl, String)>,
    ) -> Option<&'static [u8]> {
        let mut cache = self.caps.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((last, movie)) = cache.last
            && last == stamp
        {
            return movie;
        }
        let labels = labels();
        let movie = if let Some((_, bytes)) = cache.variants.iter().find(|(old, _)| old == &labels)
        {
            Some(*bytes)
        } else {
            let fonts = OnceCell::new();
            let glyph = |ch| fonts.get_or_init(Fonts::open).glyph(ch);
            let result = match style {
                Style::KeyCaps => super::draw_caps(
                    &self.original,
                    &|c| {
                        labels
                            .iter()
                            .find(|(control, _)| *control == c)
                            .map(|(_, s)| s.as_str())
                    },
                    &glyph,
                ),
                Style::PlayStation => super::playstation::playstation(&self.original, &glyph),
            };
            match result {
                Ok(bytes) => {
                    let bytes: &'static [u8] = Box::leak(bytes.into_boxed_slice());
                    cache.variants.push((labels, bytes));
                    Some(bytes)
                }
                Err(_) => {
                    warn_once(Warning::NothingDrawn);
                    None
                }
            }
        };
        cache.last = Some((stamp, movie));
        movie
    }
}

/// Keeps a redrawn copy of the movie at `memory` when it is the icon movie,
/// and forgets what the store kept under its tag before.
///
/// # Safety
///
/// `memory` names bytes the title holds readable for this call.
unsafe fn keep(memory: &InMemory) {
    // SAFETY: forwarded from the caller.
    let movie = unsafe { copy_of(memory) }.and_then(icon_movie);
    let mut kept = kept();
    kept.stored.retain(|stored| stored.tag != memory.tag);
    let Some(movie) = movie else {
        return;
    };
    if kept.stored.len() >= MOST_STORED {
        kept.stored.remove(0);
    }
    kept.stored.push(Stored {
        tag: memory.tag.to_owned(),
        address: memory.address,
        len: memory.len,
        movie,
    });
}

/// The redrawn copy of the movie the store keeps at `memory`.
fn served(memory: &InMemory) -> Option<&'static [u8]> {
    let movie = kept()
        .stored
        .iter()
        .find(|stored| {
            stored.tag == memory.tag && stored.address == memory.address && stored.len == memory.len
        })
        .map(|stored| stored.movie.clone())?;
    movie.current()
}

/// Answers a movie that loads the icon movie by name with our copy.
fn serve(title: &Title, out: *mut UiString, name: UiString, memory: &InMemory) {
    let Some(movie) = served(memory) else {
        return;
    };
    // SAFETY: the name in the caller's record, owned by the caller.
    let Some(text) =
        unsafe { UiText::read(name) }.and_then(|name| address_text(movie, name.as_str()))
    else {
        return;
    };
    // SAFETY: the title's own string assignment on the answer string, the
    // way the title's function has just assigned it; the text is copied.
    unsafe { (title.assign_string)(out, text.as_ptr()) };
    if !SERVED.swap(true, Ordering::Relaxed) {
        if super::live_mode_active() {
            tracing::info!(
                "prompts: the title loads the live-switching icon movie (Xbox / PlayStation / KeyCaps)"
            );
        } else {
            match STYLE.get().copied().unwrap_or(Style::KeyCaps) {
                Style::KeyCaps => {
                    tracing::info!("prompts: the title loads the icon movie with key caps");
                }
                Style::PlayStation => {
                    tracing::info!(
                        "prompts: the title loads the icon movie with PlayStation symbols"
                    );
                }
            }
        }
    }
}

/// Detour on Scaleform's `ApplicationDomain.getDefinition` helper (`0x58f_2b90`).
///
/// 1. Answers the AS3 probe (`LOOK_PROBE`) with the marker class for the
///    currently active input device (`xh_look_xbox` / `xh_look_ps` / `xh_look_keys`).
/// 2. Redirects lookups of original icon class names to their `xh_live_<n>`
///    wrapper class, falling back to the original name if the queried domain
///    does not define that wrapper.
extern "system" fn class_lookup_hook(
    vm: *mut c_void,
    domain: *mut c_void,
    result: *mut c_void,
    name: *const u8,
    len: u32,
) {
    let orig_addr = CLASS_LOOKUP_ORIGINAL.load(Ordering::Acquire);
    if orig_addr == 0 {
        return;
    }
    // SAFETY: stored by `xiaohu_loader::detour` with `ClassLookup`'s exact ABI.
    let orig = unsafe { std::mem::transmute::<usize, ClassLookup>(orig_addr) };

    if name.is_null() || len == 0 || (len as usize) > TEXT_BUFFER_BYTES {
        // SAFETY: forwarding caller's untouched arguments.
        unsafe { orig(vm, domain, result, name, len) };
        return;
    }
    // SAFETY: Scaleform passes a valid UTF-8 byte slice of `len` bytes.
    let slice = unsafe { std::slice::from_raw_parts(name, len as usize) };

    if slice == super::LOOK_PROBE.as_bytes() {
        let marker = super::live_look().marker_name();
        // SAFETY: `marker` is a static ASCII slice; `len` fits in `u32`.
        unsafe { orig(vm, domain, result, marker.as_ptr(), marker.len() as u32) };
        return;
    }

    let mut buf = [0u8; 64];
    if let Some(live_len) = lookup_live_class(slice, &mut buf) {
        // SAFETY: `buf[..live_len]` is valid UTF-8 on our stack; no lock is held.
        unsafe { orig(vm, domain, result, buf.as_ptr(), live_len as u32) };
        let found = !result.is_null()
            // SAFETY: `result` points to Scaleform's `AS3::Value`, whose `VObj`
            // slot at +0x10 is non-null iff `GetClassTrait` succeeded.
            && unsafe {
                result
                    .cast::<u8>()
                    .add(AS3_VALUE_OBJECT_OFFSET)
                    .cast::<usize>()
                    .read_unaligned()
            } != 0;
        if found {
            if !LIVE_CLASS_SERVED.swap(true, Ordering::Relaxed) {
                tracing::info!("prompts: live icon wrapper class resolved via getDefinition");
            }
            return;
        }
    }

    // SAFETY: forwarding caller's untouched arguments.
    unsafe { orig(vm, domain, result, name, len) };
}

/// The title's movie address function, with the icon movie's address
/// replaced by our copy's.
///
/// The UI runtime calls it from any thread that loads a movie. It takes the
/// [`KEPT`] lock to look up or change an entry, and redraws a movie the
/// store hands over outside it.
extern "system" fn movie_address(this: *mut c_void, out: *mut UiString, location: *const Location) {
    let Some(title) = TITLE.get() else {
        return;
    };
    // SAFETY: the title's own function with the title's own arguments.
    unsafe { (title.build_address)(this, out, location) };
    if out.is_null() || location.is_null() {
        return;
    }
    // SAFETY: the caller's record and its answer string, which the caller
    // owns for this call.
    let (Location { kind, name }, answer) =
        unsafe { (location.read_unaligned(), out.read_unaligned()) };
    let Ok(request) = Request::try_from(kind) else {
        return;
    };
    // SAFETY: the answer the title has just assigned, owned by the caller.
    let Some(answer) = (unsafe { UiText::read(answer) }) else {
        return;
    };
    let Some(memory) = InMemory::parse(answer.as_str()) else {
        return;
    };
    match request {
        // SAFETY: the store has just read the movie into the bytes it names.
        Request::HandedOver => unsafe { keep(&memory) },
        Request::LoadedByAMovie => serve(title, out, name, &memory),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::{CStr, c_char, c_void};
    use std::sync::Mutex;

    use super::super::fixtures::{icon_movie, known_icons};
    use super::{
        InMemory, LARGEST_MOVIE_BYTES, Location, Request, TEXT_BUFFER_BYTES, TITLE, Title,
        UiString, UiText, address_text, movie_address,
    };

    #[test]
    fn rebinding_changes_the_served_cap_and_restoring_reuses_the_original_copy() {
        use super::{IconMovie, Style};
        use crate::prompts::PadControl;
        let movie = IconMovie {
            original: icon_movie(&known_icons()).into_boxed_slice(),
            caps: Mutex::default(),
        };
        let draw = |rev, key: &str| {
            movie
                .for_bindings(Style::KeyCaps, (rev, 0), || {
                    vec![(PadControl::B, key.to_owned())]
                })
                .unwrap()
        };
        let ctrl = draw(1, "Ctrl");
        let e = draw(2, "E");
        let mouse = draw(3, super::printed_key(0x05, 0, &|_| true).as_deref().unwrap());
        assert_ne!(ctrl, e);
        assert_ne!(mouse, e);
        assert!(std::ptr::eq(ctrl, draw(4, "Ctrl")));
    }

    #[test]
    fn a_key_with_a_thai_letter_still_becomes_a_cap() {
        use super::{Fonts, IconMovie, Style};
        use crate::prompts::PadControl;
        let movie = IconMovie {
            original: icon_movie(&known_icons()).into_boxed_slice(),
            caps: Mutex::default(),
        };
        let fonts = Fonts::open();
        // Beside a key that is always drawn, or nothing would be.
        let draw = |rev, key: &str| {
            movie
                .for_bindings(Style::KeyCaps, (rev, 0), || {
                    vec![
                        (PadControl::A, "Space".to_owned()),
                        (PadControl::B, key.to_owned()),
                    ]
                })
                .unwrap()
        };
        let thai = "\u{0E1F}";
        let label = super::super::keyboard::key_with_layout(
            b'F',
            |_| Some(thai.to_owned()),
            &|text| fonts.draws(text),
            || None,
        )
        .unwrap();
        // A PC whose fonts have the letter shows it.
        assert_eq!(label, if fonts.draws(thai) { thai } else { "F" });
        if !fonts.draws(thai) {
            // The letter itself would leave the icon as the title drew it.
            assert_ne!(draw(1, &label), draw(2, thai));
        }
    }

    /// A UI runtime string block: twelve bytes of header, then the text and
    /// its NUL, in words so that it is aligned like the title's.
    fn block(text: &[u8]) -> Vec<u64> {
        let mut bytes = vec![0u8; 12];
        bytes.extend(text);
        bytes.push(0);
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        let (words, _) = bytes.as_chunks::<8>();
        words.iter().map(|word| u64::from_le_bytes(*word)).collect()
    }

    fn string(block: &[u64]) -> UiString {
        UiString(block.as_ptr().addr())
    }

    #[test]
    fn an_address_in_memory_gives_its_address_length_and_tag() {
        assert_eq!(
            InMemory::parse("memory:$00000000DEADBEEF,300,0:tag-one"),
            Some(InMemory {
                address: 0xDEAD_BEEF,
                len: 300,
                tag: "tag-one",
            })
        );
    }

    #[test]
    fn other_addresses_are_not_in_memory() {
        for text in [
            "disk:/our/movie",
            "memory:$0000000000000000,10,0:tag",
            "memory:$00000000DEADBEEF,0,0:tag",
            "memory:$00000000DEADBEEF,7,0:tag",
            "memory:$00000000DEADBEEF,ten,0:tag",
            "memory:$00000000DEADBEEF,10,0",
            "memory:$XYZ,10,0:tag",
        ] {
            assert_eq!(InMemory::parse(text), None, "{text}");
        }
        let too_large = format!("memory:$00000000DEADBEEF,{},0:tag", LARGEST_MOVIE_BYTES + 1);
        assert_eq!(InMemory::parse(&too_large), None);
        assert!(InMemory::parse("memory:$00000000DEADBEEF,8,0:tag").is_some());
    }

    #[test]
    fn our_address_text_parses_back_to_our_movie() {
        let movie = [1u8; 9];

        let text = address_text(&movie, "our.movie").unwrap();

        assert_eq!(
            InMemory::parse(text.to_str().unwrap()),
            Some(InMemory {
                address: movie.as_ptr().addr(),
                len: 9,
                tag: "darner:our.movie",
            })
        );
    }

    #[test]
    fn a_string_gives_its_text_whatever_its_flag_bits() {
        let block = block(b"memory:$1,2,0:tag");

        // SAFETY: the block is ours and ends in a NUL.
        let read = unsafe { UiText::read(UiString(block.as_ptr().addr() | 2)) };

        assert_eq!(read.as_ref().map(UiText::as_str), Some("memory:$1,2,0:tag"));
    }

    #[test]
    fn a_null_an_empty_an_overlong_or_a_wrapping_string_gives_nothing() {
        let empty = block(b"");
        let longest = block(&[b'a'; TEXT_BUFFER_BYTES - 1]);
        let overlong = block(&[b'a'; TEXT_BUFFER_BYTES]);

        // SAFETY: a null string and one whose text would start past the end
        // of the address space are not read; the blocks are ours, end in a
        // NUL and are read no further than it.
        let read = unsafe {
            [
                UiText::read(UiString(1)).is_some(),
                UiText::read(UiString(usize::MAX)).is_some(),
                UiText::read(string(&empty)).is_some(),
                UiText::read(string(&longest)).is_some(),
                UiText::read(string(&overlong)).is_some(),
            ]
        };

        assert_eq!(read, [false, false, false, true, false]);
    }

    #[test]
    fn only_two_kinds_of_request_are_acted_on() {
        assert_eq!(Request::try_from(0), Ok(Request::HandedOver));
        assert_eq!(Request::try_from(3), Ok(Request::LoadedByAMovie));
        for kind in [1, 2, 4, u32::MAX] {
            assert_eq!(Request::try_from(kind), Err(kind));
        }
    }

    /// A stand-in for the title's function: the answer is the string its
    /// first argument names.
    unsafe extern "system" fn build_address(
        this: *mut c_void,
        out: *mut UiString,
        _: *const Location,
    ) {
        // SAFETY: the test passes a live answer slot.
        unsafe { out.write(UiString(this.addr())) };
    }

    static ASSIGNED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// A stand-in for the title's string assignment: it records the text.
    unsafe extern "system" fn assign_string(_: *mut UiString, text: *const c_char) {
        // SAFETY: the hook passes NUL-terminated text.
        let text = unsafe { CStr::from_ptr(text) }.to_str().unwrap().to_owned();
        ASSIGNED.lock().unwrap().push(text);
    }

    /// Asks the hook as the UI runtime would: `kind` of request, the name
    /// `name` names, and the store's answer `answer` names. Returns the
    /// texts the hook assigned.
    fn ask(kind: u32, name: &[u64], answer: &[u64]) -> Vec<String> {
        let location = Location {
            kind,
            name: string(name),
        };
        let mut out = UiString(0);
        movie_address(
            answer.as_ptr().cast_mut().cast(),
            &raw mut out,
            &raw const location,
        );
        assert_eq!(out.0, answer.as_ptr().addr());
        std::mem::take(&mut *ASSIGNED.lock().unwrap())
    }

    fn in_memory(movie: &[u8], tag: &str) -> Vec<u64> {
        block(
            format!(
                "memory:${:016X},{},0:{tag}",
                movie.as_ptr().addr(),
                movie.len()
            )
            .as_bytes(),
        )
    }

    #[test]
    fn a_movie_loaded_by_name_is_answered_with_the_redrawn_copy_of_what_the_store_holds() {
        let _guard = super::super::LIVE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        super::super::set_live_mode(false);
        assert!(
            TITLE
                .set(Title {
                    build_address,
                    assign_string,
                })
                .is_ok()
        );
        let name = block(b"our.movie");
        let icons = icon_movie(&known_icons());
        let again = icons.clone();
        let other = [&b"GFX\x0b"[..], &13u32.to_le_bytes(), &[0; 5]].concat();
        let (one, two) = (in_memory(&icons, "tag-one"), in_memory(&again, "tag-two"));

        // Nothing is kept yet: the title's answer stands.
        assert_eq!(ask(3, &name, &one), [""; 0]);

        assert_eq!(ask(0, &name, &one), [""; 0]);
        let served = ask(3, &name, &one);
        assert_eq!(served.len(), 1);
        let ours = InMemory::parse(&served[0]).unwrap();
        assert_eq!(ours.tag, "darner:our.movie");
        assert_ne!(ours.address, icons.as_ptr().addr());
        // Only a movie loaded by a movie is answered with the copy.
        assert_eq!(ask(2, &name, &one), [""; 0]);

        // The same movie under another tag shares the copy.
        assert_eq!(ask(0, &name, &two), [""; 0]);
        assert_eq!(ask(3, &name, &two), served);

        // The tag at another address is not the movie the copy was made of.
        let moved = in_memory(&again, "tag-one");
        assert_eq!(ask(3, &name, &moved), [""; 0]);

        // Another movie handed over under the tag ends the copy's use there.
        let replaced = in_memory(&other, "tag-one");
        assert_eq!(ask(0, &name, &replaced), [""; 0]);
        assert_eq!(ask(3, &name, &one), [""; 0]);
        assert_eq!(ask(3, &name, &two), served);
    }

    #[test]
    fn class_lookup_hook_answers_probe_and_redirects_icons_with_null_fallback() {
        use std::sync::atomic::Ordering;

        use super::super::{LIVE_TEST_LOCK, LOOK_PROBE, PromptLook, set_live_look};
        use super::{
            CLASS_LOOKUP_ORIGINAL, ClassLookup, class_lookup_hook, register_live_redirects,
        };

        static QUERIED: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static DOMAIN_HAS_LIVE: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(true);

        unsafe extern "system" fn fake_lookup(
            _vm: *mut c_void,
            _domain: *mut c_void,
            result: *mut c_void,
            name: *const u8,
            len: u32,
        ) {
            let slice = unsafe { std::slice::from_raw_parts(name, len as usize) };
            let text = std::str::from_utf8(slice).unwrap().to_owned();
            let has_live = DOMAIN_HAS_LIVE.load(Ordering::Relaxed);
            let found = !text.starts_with("xh_live_") || has_live;
            QUERIED.lock().unwrap().push(text);
            let slot = unsafe { result.cast::<usize>().add(2) }; // +0x10
            unsafe { slot.write(if found { 0xCAFE_BABE } else { 0 }) };
        }

        let _guard = LIVE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev_orig =
            CLASS_LOOKUP_ORIGINAL.swap(fake_lookup as ClassLookup as usize, Ordering::AcqRel);
        register_live_redirects(&[("icon_30".to_owned(), "xh_live_30".to_owned())]);

        let call = |name: &str| -> (usize, Vec<String>) {
            QUERIED.lock().unwrap().clear();
            let mut val = [0usize; 3];
            class_lookup_hook(
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                val.as_mut_ptr().cast(),
                name.as_ptr(),
                u32::try_from(name.len()).unwrap(),
            );
            let seen = std::mem::take(&mut *QUERIED.lock().unwrap());
            (val[2], seen)
        };

        // 1. Probe switches marker class with `set_live_look`.
        set_live_look(PromptLook::Xbox);
        assert_eq!(call(LOOK_PROBE), (0xCAFE_BABE, vec!["xh_look_xbox".to_owned()]));
        set_live_look(PromptLook::PlayStation);
        assert_eq!(call(LOOK_PROBE), (0xCAFE_BABE, vec!["xh_look_ps".to_owned()]));
        set_live_look(PromptLook::KeyCaps);
        assert_eq!(call(LOOK_PROBE), (0xCAFE_BABE, vec!["xh_look_keys".to_owned()]));

        // 2. Registered icon redirects to `xh_live_30` when present in domain.
        DOMAIN_HAS_LIVE.store(true, Ordering::Relaxed);
        assert_eq!(call("icon_30"), (0xCAFE_BABE, vec!["xh_live_30".to_owned()]));

        // 3. If queried in another domain lacking `xh_live_30`, falls back to original name.
        DOMAIN_HAS_LIVE.store(false, Ordering::Relaxed);
        assert_eq!(
            call("icon_30"),
            (0xCAFE_BABE, vec!["xh_live_30".to_owned(), "icon_30".to_owned()])
        );

        // 4. Unrelated classes bypass the redirect map completely.
        assert_eq!(call("HUD_Main"), (0xCAFE_BABE, vec!["HUD_Main".to_owned()]));

        CLASS_LOOKUP_ORIGINAL.store(prev_orig, Ordering::Release);
    }

    #[test]
    fn live_movie_cache_rebuilds_on_rebind_and_reuses_restored_bindings() {
        use super::IconMovie;
        use crate::prompts::PadControl;

        let movie = IconMovie {
            original: icon_movie(&known_icons()).into_boxed_slice(),
            caps: Mutex::default(),
        };
        let draw = |rev, key: &str| {
            movie
                .for_live_bindings((rev, 0), || vec![(PadControl::B, key.to_owned())])
                .unwrap()
        };
        let e = draw(1, "E");
        let q = draw(2, "Q");
        assert_ne!(e, q);
        assert!(std::ptr::eq(e, draw(3, "E")));
    }
}
