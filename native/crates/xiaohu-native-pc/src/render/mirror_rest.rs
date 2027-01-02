//! A frame in which the rays of the reflections on solid things rest (`engine/mirror_rest.rs` says which).
//!
//! * The program that lists the tiles that mirror ([`LISTS`]) runs for one group: a corner. What follows goes by that list, and finds next to nothing.
//! * In the place of the mixing with the frames before ([`SHOWS`]) a program of ours runs over the whole picture
//!   (`shaders/programs/71883e40620a567a.rested.compute.hlsl`): it shows what the last frame mirrored, where it is now.
//! * For that it has to know how far off the mirrored things are ([`HITS`]). The title keeps that for a frame alone, so it is copied aside behind each traced
//!   frame's mixing, and back in front of ours.
//!
//! Before anything rests a traced frame has to have shown that both can be done ([`ready`]). If one cannot later on, nothing rests any more in this run.
//!
//! Which passes these are and what they keep is taken over from another project (`native/NOTICE.md`).
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Arc, Mutex, Once, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

use super::engine::Pipe;
use super::gather_rest::Misses;
use super::passes;
use super::pipelines::Made;
use super::rays;
use super::recorder::Recorder;
use super::stand_in::{Place, StandIn, Wants};
use super::textures::Tex;
use crate::engine::parts::CALM_REFLECTIONS;

/// One of the two programs that are something else in a frame at rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mirror {
    Lists,
    Shows,
}

/// CS_Tiling_Generate_Opaque.
const LISTS: u64 = 0x2cc4_c197_ee29_e291;
/// CS_TemporalResolve2_Opaque.
const SHOWS: u64 = 0x7188_3e40_620a_567a;

/// In the tables of [`SHOWS`]: how far off what is mirrored is, and a picture as large as the scene that it writes in every frame.
const HITS: Place = (1, 2);
const NOTES: Place = (1, 17);

/// One source, made twice: `TABLED` for packs whose programs look views up in the title's tables (`XIAOHU_NATIVE_PACK_TABLES`, as ours do). Those take three of the
/// inputs at other registers, and one of two outputs from the heap, for only one of them is there in a frame.
const PROGRAM: &[u8] = include_bytes!("../../shaders/programs/71883e40620a567a.rested.dxil");
const TABLED: &[u8] = include_bytes!("../../shaders/programs/71883e40620a567a.rested.tabled.dxil");
/// As the translations have them. (The first: as a frame of 30 Dec 2026 had them with NVIDIA's pack number 9.)
static FORMS: [StandIn; 3] = [
    StandIn::new(
        "the reflections",
        TABLED,
        Wants {
            constants: &[(0, 129), (1, 19)],
            raw: &[(0, 22), (1, 1), (0, 34)],
            read: &[(1, 13), (0, 94), (1, 6), (1, 9), (1, 10), (0, 56), (0, 66), (0, 86), (1, 0), (1, 2), (1, 5), (1, 7), (1, 8), (1, 11)],
            written: &[(1, 14), (1, 15), (1, 17)],
            shifts: 11,
            table_1: Some(5),
        },
    ),
    StandIn::new(
        "the reflections",
        PROGRAM,
        Wants {
            constants: &[(0, 129), (1, 19)],
            raw: &[(0, 22), (1, 1), (0, 34)],
            read: &[(1, 13), (0, 94), (1, 6), (1, 9), (1, 10), (1, 7), (0, 66), (0, 86), (1, 0), (1, 2), (0, 56), (1, 5), (1, 8), (1, 11)],
            written: &[(1, 14), (1, 15), (1, 17), (1, 18), (1, 16)],
            shifts: 11,
            table_1: None,
        },
    ),
    // (As the first, beside the quick program of an RX 9000's pack (`shaders/radeon`), which has both outputs at registers too. They stay in the tables' lists.)
    StandIn::new(
        "the reflections",
        TABLED,
        Wants {
            constants: &[(0, 129), (1, 19)],
            raw: &[(0, 22), (1, 1), (0, 34)],
            read: &[(1, 13), (0, 94), (1, 6), (1, 9), (1, 10), (0, 56), (0, 66), (0, 86), (1, 0), (1, 2), (1, 5), (1, 7), (1, 8), (1, 11)],
            written: &[(1, 14), (1, 15), (1, 17), (1, 18), (1, 16)],
            shifts: 11,
            table_1: Some(5),
        },
    ),
];
/// The one of them this run's pack asks for.
static FORM: OnceLock<&'static StandIn> = OnceLock::new();

/// Ours for the pipeline `made`, if it is there. (Where neither was written for it, the first says in the log what differs.)
fn again(device: &ID3D12Device, made: &Made) -> Option<ID3D12PipelineState> {
    FORM.get_or_init(|| FORMS.iter().find(|form| form.takes(&made.plan)).unwrap_or(&FORMS[0])).of(device, made)
}

static ASKED: AtomicBool = AtomicBool::new(false);
static RESTS: AtomicBool = AtomicBool::new(false);
/// Whether the next traced frame should copy hit distances aside (false while the turn settling window guarantees the next two frames cannot rest).
static KEEP: AtomicBool = AtomicBool::new(true);
/// The last traced frame's distances were kept; something went wrong in a frame at rest.
static KEEPS: AtomicBool = AtomicBool::new(false);
static MISSED: Misses = Misses::new();

struct Aside {
    size: [u32; 2],
    format: u32,
    texture: ID3D12Resource,
}

struct Kept {
    now: Option<Aside>,
    /// Those of another size, that lists on their way may still use.
    left: Vec<(Instant, Aside)>,
}
// SAFETY: D3D12's objects are free-threaded.
unsafe impl Send for Kept {}

static KEPT: Mutex<Kept> = Mutex::new(Kept { now: None, left: Vec::new() });

/// Somebody will want frames to rest.
pub(crate) fn asks() {
    ASKED.store(true, Release);
}

/// The frame that is recorded next rests or not. (Said by the title's update before it has the frame recorded.)
pub(crate) fn frame(rests: bool) {
    RESTS.store(rests, Release);
}

/// Whether the next traced frame needs to copy hit distances aside for a possible following rested frame.
pub(crate) fn keep(want: bool) {
    KEEP.store(want, Release);
}

/// Whether a frame could rest. (Ray Reconstruction makes its picture from the rays of every frame, and [`CALM_REFLECTIONS`] its history from every mixing.)
pub(crate) fn ready() -> bool {
    KEEPS.load(Acquire) && FORM.get().is_some_and(|form| form.is_there()) && !MISSED.are_too_many() && !super::rr::makes() && !CALM_REFLECTIONS.on()
}

pub(super) fn rests() -> bool {
    RESTS.load(Acquire)
}

/// Which of the two programs this sum is. (Neither, while nobody asks.)
pub(super) fn of(hash: u64) -> Option<Mirror> {
    if ASKED.load(Relaxed) { known(hash) } else { None }
}

fn known(hash: u64) -> Option<Mirror> {
    match hash {
        LISTS => Some(Mirror::Lists),
        SHOWS => Some(Mirror::Shows),
        _ => None,
    }
}

fn stops(why: &str) {
    KEEPS.store(false, Release);
    MISSED.one("the reflections", why);
}

/// The size and the format of a texture that can be kept: one plain picture.
fn plain(t: &Tex) -> Option<([u32; 2], u32)> {
    let of = &t.title;
    (of.mips == 1 && of.depth == 1 && of.samples <= 1 && t.planes == 1).then_some(([of.width as u32, of.height], t.format))
}

impl Recorder {
    /// # Safety
    /// As [`Recorder::says`].
    unsafe fn picture_at(&mut self, pipe: Pipe, place: Place) -> Option<Arc<Tex>> {
        // SAFETY: the caller's.
        unsafe { self.picture_said(pipe, place) }
    }

    /// Before the mixing of a traced frame: our program is asked for, so that it is there when a frame rests.
    pub(super) fn asks_for_mirrors(&self, made: &Made) {
        let _ = again(&self.shared().device, made);
    }

    /// Behind the mixing of a traced frame: the distances are copied aside.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], right behind it, with nothing more to come into its list.
    pub(super) unsafe fn keeps_mirrors(&mut self, pipe: Pipe) {
        if super::rr::makes() || MISSED.are_too_many() {
            return KEEPS.store(false, Release);
        }
        if KEEPS.load(Acquire) && !KEEP.load(Acquire) {
            return;
        }
        // SAFETY: the caller's.
        let done = unsafe { self.keeps_hits(pipe) };
        KEEPS.store(done.is_ok(), Release);
        if let Err(why) = done {
            static SAID: Once = Once::new();
            SAID.call_once(|| tracing::warn!("the reflections do not rest for now: {why}"));
        }
    }

    /// # Safety
    /// As [`Self::keeps_mirrors`].
    unsafe fn keeps_hits(&mut self, pipe: Pipe) -> Result<(), String> {
        if pipe != Pipe::Compute {
            return Err("they are recorded for the second queue".into());
        }
        // SAFETY: the caller's.
        let hits = unsafe { self.picture_at(pipe, HITS) }.ok_or("how far off the mirrored things are is not found")?;
        let (size, format) = plain(&hits).ok_or_else(|| format!("how far off the mirrored things are is {:?}", hits.title))?;
        let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
        let kept = &mut *kept;
        kept.left.retain(|(since, _)| since.elapsed() < Duration::from_secs(5));
        if kept.now.as_ref().is_some_and(|aside| (aside.size, aside.format) != (size, format)) {
            kept.left.extend(kept.now.take().map(|aside| (Instant::now(), aside)));
        }
        let to = match &kept.now {
            Some(aside) => aside.texture.clone(),
            None => {
                let texture = passes::texture(&self.shared().device, size, DXGI_FORMAT(format as i32))?;
                kept.now = Some(Aside { size, format, texture: texture.clone() });
                texture
            }
        };
        // SAFETY: the caller's; two pictures of one size and format, both at home.
        unsafe { self.copies_aside(&hits, |list| list.CopyResource(&to, &hits.resource)) }
    }

    /// A copy from or to `hits` in a list by itself, behind and before everything else.
    ///
    /// # Safety
    /// As [`Self::keeps_mirrors`].
    unsafe fn copies_aside(&mut self, hits: &Arc<Tex>, copy: impl FnOnce(&ID3D12GraphicsCommandList7)) -> Result<(), String> {
        // SAFETY: the caller's.
        let there = unsafe {
            self.aside(std::slice::from_ref(hits), |list| {
                rays::barrier(list);
                copy(list);
                rays::barrier(list);
            })
        };
        there.then_some(()).ok_or_else(|| "there was no list for a copy".into())
    }

    /// The mixing of a frame at rest, put together but not recorded: the last distances are put back, in a list by themselves. The program that runs, and how
    /// many groups of it; `None`: nothing was done, and the title's runs.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`]; the list has to be begun and everything put together again behind this.
    pub(super) unsafe fn mirrors_back(&mut self, pipe: Pipe, made: &Made) -> Option<([u32; 2], ID3D12PipelineState)> {
        // SAFETY: the caller's.
        match unsafe { self.puts_hits_back(pipe, made) } {
            Ok(shown) => Some(shown),
            Err(why) => {
                stops(&why);
                None
            }
        }
    }

    /// # Safety
    /// As [`Self::mirrors_back`].
    unsafe fn puts_hits_back(&mut self, pipe: Pipe, made: &Made) -> Result<([u32; 2], ID3D12PipelineState), String> {
        let ours = again(&self.shared().device, made).ok_or("our program belongs to another pipeline")?;
        // SAFETY: the caller's.
        let (hits, notes) = unsafe { (self.picture_at(pipe, HITS), self.picture_at(pipe, NOTES)) };
        let (hits, notes) = hits.zip(notes).ok_or("a picture is not found")?;
        let from = {
            let kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
            let same = kept.now.as_ref().filter(|aside| plain(&hits) == Some((aside.size, aside.format)));
            same.map(|aside| aside.texture.clone()).ok_or("the distances have another size than those that were kept")?
        };
        // SAFETY: the caller's; two pictures of one size and format, both at home.
        unsafe { self.copies_aside(&hits, |list| list.CopyResource(&hits.resource, &from)) }?;
        // (The program itself stops at the edge of what is drawn.)
        Ok(([notes.title.width as u32, notes.title.height].map(|side| side.div_ceil(8)), ours))
    }

    /// Right before the dispatch: our program in the place of the title's, with everything that was put together for that.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] for the pipeline `ours` stands in for.
    pub(super) unsafe fn mirrors_again(&mut self, list: &ID3D12GraphicsCommandList7, ours: &ID3D12PipelineState) {
        // SAFETY: a list of ours with this signature set; the state lives as long as the renderer, for `FORMS` holds it.
        unsafe { list.SetPipelineState(ours) };
        self.forget_pipeline();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_programs_are_known_and_nothing_is_while_nobody_asks() {
        assert_eq!([LISTS, SHOWS].map(known), [Some(Mirror::Lists), Some(Mirror::Shows)]);
        // Glass' and water's own mixing.
        assert_eq!([0x3499_2f2b_65a7_89a5, 0].map(known), [None; 2]);
        assert_eq!((of(LISTS), of(SHOWS)), (None, None));
        assert!(!ready());
    }

    #[test]
    fn our_programs_are_two() {
        for (program, name) in [(PROGRAM, "rested"), (TABLED, "rested.tabled")] {
            let is_one = program.starts_with(b"DXBC") && u32::from_le_bytes(program[24..28].try_into().unwrap()) as usize == program.len();
            assert!(is_one, "71883e40620a567a.{name}.dxil has to be made from its source");
        }
    }

    /// Each input is read where the list of the form has it: what the refusal of 30 Dec 2026 was about.
    #[test]
    fn the_source_takes_each_input_where_its_list_has_it() {
        const SOURCE: &str = include_str!("../../shaders/programs/71883e40620a567a.rested.compute.hlsl");
        let number = |text: &str| text.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<usize>().ok();
        let forms = SOURCE.split_once("#if TABLED").and_then(|(_, rest)| rest.split_once("#endif")).and_then(|(both, _)| both.split_once("#else"));
        let (tabled, plain) = forms.expect("the registers of the two forms");
        for (form, text) in FORMS.iter().zip([tabled, plain, tabled]) {
            for (name, place) in [("FLAG", (1, 7)), ("CLASS", (0, 56)), ("PAST_NOTE", (1, 5))] {
                let register = text.split_once(&format!("#define {name} t")).and_then(|(_, rest)| number(rest));
                assert_eq!(register.and_then(|n| form.reads(n)), Some(place), "{name}");
            }
            // (These are at one register in both.)
            for (name, place) in [
                ("depthTex", (0, 94)),
                ("pastDepthTex", (1, 9)),
                ("pastNormalTex", (1, 10)),
                ("moveTex", (0, 66)),
                ("hitTex", HITS),
                ("pastColourTex", (1, 8)),
                ("normalTex", (1, 11)),
            ] {
                let register = SOURCE.split_once(&format!(" {name} : register(t")).and_then(|(_, rest)| number(rest));
                assert_eq!(register.and_then(|n| form.reads(n)), Some(place), "{name}");
            }
        }
    }
}