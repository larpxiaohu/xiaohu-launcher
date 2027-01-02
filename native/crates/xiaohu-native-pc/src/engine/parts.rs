//! What is done to give a frame less of the processor's work, part by part, and how one run tells what each is worth.
//!
//! Every part has a switch of its own (`1`, `0`). Without a word it goes by itself where it says so: everywhere, where the game has few processors
//! ([`few`]), or nowhere until somebody has measured it.
//!
//! Most of them can be held off and let go again while the game runs: whoever does such a thing asks [`Part::works`] first, and is right in either form.
//! `XIAOHU_NATIVE_PC_PARTS=<part>[,<part>...][:<frames>]` has up to eleven of them do so in one run, for so many frames at a time (60). That puts them in
//! place too, whatever they do by themselves. No two go together: the turns are the rows of a Plackett-Burman table for twelve runs, each followed by its
//! opposite, so every part is on for half of the frames, and what the game does meanwhile falls on both halves alike. The log says how much shorter the frames
//! are with each, and how sure that is. `nothing` is a part that does nothing: what comes out for it is what the run cannot tell.
//!
//! Frames differ by more than most parts are worth to the card. With `XIAOHU_NATIVE_PC_PARTS_CARD=1` beside the card's clock for all frames
//! (`XIAOHU_NATIVE_PC_RENDER_TIMES=3`) the log has the card's own time of every turn, kind of work by kind (`render/clock.rs`, `turn`): whoever reads it
//! holds the turns with a part against those without.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

/// When a part is there without a word of the player's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum When {
    Always,
    /// Where this process may use twelve processors or fewer (slow ones counted), and not on Wine (`xiaohu_native_core::few::twelve_or_fewer`).
    WithFew,
    /// Under Wine with four threads or fewer (`few::four_threads`), where the workers do not sleep at once by themselves.
    FourOnWine,
    /// With `XIAOHU_NATIVE_FEW_CORES_SET=1` where there are few cores, all of one kind (`few::set`), else nowhere.
    InTheSet,
    Never,
}

/// So many processors or fewer are few: six cores with two threads each.
const FEW: usize = 12;

/// Whether the game has few fast processors, by the PC or by what it is held to. (Beside slow cores the frame's threads are as short of the fast ones. How many
/// threads there are goes by all of them.)
pub(crate) fn few() -> bool {
    few_state().0
}

/// Whether this PC qualified for the second queue solely through the six-core rule ([`SIX_CORES`]), and would otherwise have been treated as few
/// (i.e. NOT `fast > 12` and NOT `by_cores` with `>= 8` fast cores beside slow ones). Binds [`super::threads_async`]'s default CPU-limit guard so
/// PCs that already had the second queue before are completely untouched.
pub(crate) fn by_six_cores() -> bool {
    few_state().1
}

fn few_state() -> (bool, bool) {
    static STATE: OnceLock<(bool, bool)> = OnceLock::new();
    *STATE.get_or_init(|| {
        use xiaohu_native_core::processors::{fast, fast_cores, usable};
        let (fast, cores, usable) = (fast(), fast_cores(), usable());
        let by_cores = xiaohu_native_core::switch::default_on(BY_CORES);
        let six = SixCores::parse(std::env::var(SIX_CORES).ok().as_deref());
        let few = are_few_with(fast, cores, usable, by_cores, six);
        let only_by_six = admitted_by_six_cores(fast, cores, usable, by_cores, six);
        if fast <= FEW && cores >= MANY_CORES && usable > FEW {
            tracing::info!(
                "processors: {usable} usable, {fast} fast on {cores} cores: {} for the second queue ({BY_CORES}=0: treat as few)",
                if few { "treated as few" } else { "not few" }
            );
        } else if fast <= FEW && cores >= SIX_FAST_CORES && usable >= FEW {
            tracing::info!(
                "processors: {usable} usable, {fast} fast on {cores} cores: {} for the second queue ({SIX_CORES}=0: treat as few; =hybrid: with slow cores only)",
                if few { "treated as few" } else { "not few" }
            );
        }
        (few, only_by_six)
    })
}

/// `XIAOHU_NATIVE_SECOND_QUEUE_BY_CORES=0`: whether fast processors are few goes by logical fast threads alone, not by fast cores beside slow ones.
/// On by itself: eight fast cores with one thread each beside slow ones (Intel Core Ultra 7 and 9 of the 200 series: 265K, 270K Plus, 285K, 255HX, 275HX, 285HX)
/// count as eight fast logical processors, as many as four cores with two threads, and would otherwise go without the second queue.
/// A player's log of such a PC (8 fast, 12 slow) had a frame's recording done after 7.5 ms, with a card that took 23 to 25: the card is
/// the limit there, as on the PC the queue was measured on. Only the second queue asks [`few`].
const BY_CORES: &str = "XIAOHU_NATIVE_SECOND_QUEUE_BY_CORES";

/// `XIAOHU_NATIVE_SECOND_QUEUE_SIX_CORES` (`0`: off, `hybrid`: 6+ fast cores with slow cores beside alone, unset/`1`/`all`: any 6+ fast cores with 12+ usable threads).
/// On by itself, paired with [`super::threads_async`]'s live CPU-limit guard (`XIAOHU_NATIVE_SECOND_QUEUE_CPU_GUARD`, bound strictly to this rule)
/// which steps compute back to graphics whenever recording is late.
const SIX_CORES: &str = "XIAOHU_NATIVE_SECOND_QUEUE_SIX_CORES";

/// As many fast cores as the PC has that the second queue was measured on.
const MANY_CORES: usize = 8;
/// Minimum fast physical cores for [`SIX_CORES`].
const SIX_FAST_CORES: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SixCores {
    Off,
    /// Six or more fast cores with slow cores beside (`usable > 12`).
    Hybrid,
    /// Six or more fast cores with at least twelve usable threads (`usable >= 12`).
    All,
}

impl SixCores {
    fn parse(said: Option<&str>) -> SixCores {
        match said.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("0" | "off" | "false" | "no") => SixCores::Off,
            Some("hybrid") => SixCores::Hybrid,
            _ => SixCores::All,
        }
    }
}

/// Whether `fast` processors on `cores` cores, of `usable` in all, are few for the second queue.
fn are_few_with(fast: usize, cores: usize, usable: usize, by_cores: bool, six: SixCores) -> bool {
    if fast > FEW {
        return false;
    }
    if by_cores && cores >= MANY_CORES && usable > FEW {
        return false;
    }
    match six {
        SixCores::Off => true,
        SixCores::Hybrid => !(cores >= SIX_FAST_CORES && usable > FEW),
        SixCores::All => !(cores >= SIX_FAST_CORES && usable >= FEW),
    }
}

/// True iff this PC was `few` under the prior rule (`SixCores::Off`) and admitted only by `six`.
fn admitted_by_six_cores(fast: usize, cores: usize, usable: usize, by_cores: bool, six: SixCores) -> bool {
    are_few(fast, cores, usable, by_cores) && !are_few_with(fast, cores, usable, by_cores, six)
}

/// Whether `fast` processors on `cores` cores, of `usable` in all, are few under `by_cores` alone (`SixCores::Off`).
fn are_few(fast: usize, cores: usize, usable: usize, by_cores: bool) -> bool {
    are_few_with(fast, cores, usable, by_cores, SixCores::Off)
}

pub(crate) struct Part {
    word: &'static str,
    pub(crate) switch: &'static str,
    when: When,
    there: AtomicBool,
    held: AtomicBool,
    asked: OnceLock<bool>,
}

impl Part {
    const fn new(word: &'static str, switch: &'static str, when: When) -> Part {
        Part { word, switch, when, there: AtomicBool::new(false), held: AtomicBool::new(false), asked: OnceLock::new() }
    }

    /// Whether it is to be put in place: asked once, by whoever does that.
    pub(crate) fn wanted(&self) -> bool {
        let by_itself = || match self.when {
            When::Always => true,
            When::WithFew => xiaohu_native_core::few::twelve_or_fewer(),
            When::FourOnWine => xiaohu_native_core::few::on_wine() && xiaohu_native_core::few::four_threads(),
            When::InTheSet => xiaohu_native_core::few::set(),
            When::Never => false,
        };
        let said = std::env::var_os(self.switch).is_some().then(|| xiaohu_native_core::switch::on(self.switch));
        said.unwrap_or_else(|| {
            takes_turns(self.word)
                || rt_faster(self.switch)
                || rt_off_look(self.switch)
                || rayless_light(self.switch)
                || rayless_lean(self.switch)
                || savings(self.switch)
                || after_picture(self.switch)
                || tiny_sooner(self.switch)
                || history_rest_by_itself(self.switch)
                || estimate_quick_by_itself(self.switch)
                || xiaohu_native_core::switch::less_work(self.switch)
                || crate::render::faster_rays::asks(self.switch)
                || by_itself()
        })
    }

    /// It is in place, and says so.
    pub(crate) fn is_there(&self, what: &str) {
        self.there.store(true, Relaxed);
        tracing::info!("the engine: {what} ({}=0: not)", self.switch);
    }

    /// It is left out: the engine's code is not what it should be, or something else is missing.
    pub(crate) fn is_not(&self, why: &str) {
        tracing::warn!("the engine: without what {} stands for: {why}", self.switch);
    }

    /// Whether it does what it is for just now. (Only for one that is in place.)
    #[inline]
    pub(crate) fn works(&self) -> bool {
        !self.held.load(Relaxed)
    }

    /// Whether it is on just now, for one that is no more than a question in code of our own: with nothing to put in place it is there when somebody asks.
    #[inline]
    pub(crate) fn on(&self) -> bool {
        *self.asked.get_or_init(|| {
            let wanted = self.wanted();
            self.there.store(wanted, Relaxed);
            tracing::info!("the engine: {}: {} ({})", self.word, if wanted { "on" } else { "off" }, self.switch);
            wanted
        }) && self.works()
    }

    /// Whether one of that kind ([`Self::on`]) is there at all, held off just now or not.
    #[inline]
    pub(crate) fn is_asked_for(&self) -> bool {
        self.on() || self.is_in_place()
    }

    /// Whether it is held off now and then in this run.
    pub(crate) fn turns(&self) -> bool {
        takes_turns(self.word)
    }

    /// Whether it was put in place.
    #[inline]
    pub(crate) fn is_in_place(&self) -> bool {
        self.there.load(Relaxed)
    }
}

/// Without ray tracing the scene for the rays rests ([`super::ray_scene`]).
pub(crate) static RAY_REST: Part = Part::new("ray_rest", "XIAOHU_NATIVE_PC_RAY_REST", When::Always);
/// Without it, what shades the hits of rays is not recorded, for there are none (`render/light.rs`, `HITS`). Not by itself until a run has shown the same
/// pictures.
pub(crate) static HITS_REST: Part = Part::new("hits_rest", "XIAOHU_NATIVE_PC_HITS_REST", When::Never);
/// With [`HITS_REST`] beside it: what sorts the hits of the light caches' rays for those programs is not recorded either (`render/light.rs`, `SORTS`). Not by
/// itself until a run has shown the same pictures.
pub(crate) static SORTS_REST: Part = Part::new("sorts_rest", "XIAOHU_NATIVE_PC_SORTS_REST", When::Never);
/// Without ray tracing, the far lights' five ray-traced shadow passes are replaced by filling their mask with 255 (`render/far_lit.rs`). Not by itself until a
/// run has shown the same pictures.
pub(crate) static FAR_LIT: Part = Part::new("far_lit", "XIAOHU_NATIVE_PC_FAR_LIT", When::Never);
/// Without ray tracing the chain of reflections behind glass that nobody reads, ray passes that have nothing to do and bins that nobody asks for are left out (render/rayless_refl.rs). Off by itself.
pub(crate) static RAYLESS_REFL: Part = Part::new("rayless_refl", "XIAOHU_NATIVE_PC_RAYLESS_REFL", When::Never);
/// Without ray tracing, what [`ROOM_SHINE`] has to know of the whole picture is worked out once and not in each of its groups (`render/estimate.rs`, `LEAN`). The
/// same picture; not by itself until its two programs have run.
pub(crate) static SHINE_ONCE: Part = Part::new("shine_once", "XIAOHU_NATIVE_SHINE_ONCE", When::Never);
/// Without ray tracing, half of the points our own light around is gathered at are gathered anew in a frame, the other half in the next (`render/estimate.rs`).
/// Not by itself until somebody has compared the pictures.
pub(crate) static ESTIMATE_HALF: Part = Part::new("estimate_half", "XIAOHU_NATIVE_ESTIMATE_HALF", When::Never);
/// Without ray tracing, our own light around is gathered by four threads for each point and not by one (`render/estimate_quick.rs`): the same light, at all or
/// at half of the points. By itself on NVIDIA's cards ([`is_estimate_quick_by_itself`]): 0.064 ms less a frame on an RTX 4070, give or take 0.014, with
/// half of the points gathered in a frame (parking, 1 January 2027). On other makers' cards only if asked for, for none has been measured.
pub(crate) static ESTIMATE_QUICK: Part = Part::new("estimate_quick", "XIAOHU_NATIVE_ESTIMATE_QUICK", When::Never);
/// Without ray tracing, each point of our own light around goes by 16x9 coarse cells and by the fine ones only near it (`render/estimate_hier.rs`): a tenth of
/// the sums, and light that is not quite the same. Not by itself until a run has shown what it is worth and somebody has compared the pictures.
pub(crate) static ESTIMATE_HIER: Part = Part::new("estimate_hier", "XIAOHU_NATIVE_ESTIMATE_HIER", When::Never);
/// With [`ESTIMATE_SHARED`]: that program reads each depth once and leaves the sky's pixels out (`shaders/estimate_raise_fast.hlsl`). The same picture; not by
/// itself until a run has shown what it is worth.
pub(crate) static ESTIMATE_RAISE_FAST: Part = Part::new("estimate_raise_fast", "XIAOHU_NATIVE_ESTIMATE_RAISE_FAST", When::Never);
/// Without it, our own light around is worked out once for four pixels at one depth (`render/estimate.rs`). Not by itself until somebody has compared the
/// pictures.
pub(crate) static ESTIMATE_SHARED: Part = Part::new("estimate_shared", "XIAOHU_NATIVE_ESTIMATE_SHARED", When::Never);
/// Without it, the probes' light is worked out for every other point as `XIAOHU_NATIVE_GI_HALF_GATHER` does with it, and for every point in one frame of
/// eight (`render/half_gather.rs`). Not by itself until a run has shown the same shine on doors and people in rooms.
pub(crate) static HALF_GATHER_RAYLESS: Part = Part::new("half_gather_rayless", "XIAOHU_NATIVE_GI_HALF_GATHER_RAYLESS", When::Never);
/// Without it, what the screen does not show is reflected as the light around, where it else is black (`render/estimate.rs`, `over_misses`). Not by itself
/// until somebody has compared the pictures.
pub(crate) static REFLECT_ROOM: Part = Part::new("reflect_room", "XIAOHU_NATIVE_REFLECT_ROOM", When::Never);
/// Without it and without ray tracing, windows reflect nothing at all, for the program that writes their reflections is not recorded (`render/light.rs`,
/// `GLASS`). Not by itself until somebody has compared the pictures.
pub(crate) static GLASS_SEES: Part = Part::new("glass_sees", "XIAOHU_NATIVE_GLASS_SEES", When::Never);
/// With it and without ray tracing, the light around a surface goes by what is near it, less by the mean of the whole picture, and creases have no shade of ours
/// (`render/estimate.rs`, `contrasts`). Not by itself until somebody has compared the pictures.
pub(crate) static ROOM_CONTRAST: Part = Part::new("room_contrast", "XIAOHU_NATIVE_ROOM_CONTRAST", When::Never);
/// With it and without ray tracing, paint, floors and windows reflect the sky where it reaches them and the light around in rooms, where they else reflect
/// nothing (`render/estimate.rs`, `tells_the_sky`); it brings [`SKY_LIGHT`] with it. With [`REFLECT_ROOM`] beside it no opaque surface reflects less than half of the light
/// around where the sky does not reach. Not by itself until somebody has compared the pictures.
pub(crate) static REFLECT_SKY: Part = Part::new("reflect_sky", "XIAOHU_NATIVE_REFLECT_SKY", When::Never);
/// With it and without ray tracing, shade under the open sky keeps the sky's light, which our own light around does not know, and rooms are lit as with
/// [`ROOM_CONTRAST`] (`render/estimate.rs`, `keeps_the_sky`). Not by itself until somebody has compared the pictures.
pub(crate) static SKY_LIGHT: Part = Part::new("sky_light", "XIAOHU_NATIVE_SKY_LIGHT", When::Never);
/// With it, where [`SKY_LIGHT`] or [`REFLECT_SKY`] runs: under a roof, a bridge or a house on stilts the sky's light and its reflection are held down, by how
/// much of the sky above a place the picture shows to be covered (`render/estimate.rs`, `guards_the_sky`; `sky_cover` in `shaders/estimate_open.hlsl`). Not by
/// itself until somebody has compared the pictures.
pub(crate) static SKY_GUARD: Part = Part::new("sky_guard", "XIAOHU_NATIVE_SKY_GUARD", When::Never);
/// With it and without ray tracing, shade under the open sky keeps a cover-guarded, hemisphere-weighted share of the engine's sky light
/// (`XIAOHU_NATIVE_SKY_SHADE_STRENGTH`, default `0.35`), dropping to zero under a roof, overhang or ceiling (`render/estimate.rs`, `shades_the_sky`).
/// Leaves `REFLECT_SKY` and `GLASS_SEES` off. Not by itself until somebody has compared the pictures.
pub(crate) static SKY_SHADE: Part = Part::new("sky_shade", "XIAOHU_NATIVE_SKY_SHADE", When::Never);
/// With it, without ray tracing: screen-probe gathering ([`GATHER_REST_RAYLESS`]) and opaque reflections ([`MIRROR_REST_RAYLESS`]) may rest while
/// [`SKY_LIGHT`] or [`REFLECT_SKY`] is in place (`engine/gather_rest.rs`, `engine/mirror_rest.rs`, `render/estimate.rs`). On rested reflection frames
/// `sky_meter` is skipped so `points[SKY_SAID].x` keeps the last traced frame's sky ratio instead of reading an empty corner; on rested gather frames
/// `raise_open` omits the per-traced-frame [`SKY_GUARD`] blend attenuation so sky brightness does not drift with the rest rate. Off by itself.
pub(crate) static SKY_WITH_REST: Part = Part::new("sky_with_rest", "XIAOHU_NATIVE_SKY_WITH_REST", When::Never);
/// Without ray tracing, doors and people in rooms do not reflect a sky that is not there (`render/estimate.rs`, `hold_shine`): the engine's probes have its light
/// at some places in a house, and those glowed. By itself, for it mends a fault; under the open sky it changes nothing.
pub(crate) static ROOM_SHINE: Part = Part::new("room_shine", "XIAOHU_NATIVE_ROOM_SHINE", When::Always);
/// With it, [`ROOM_SHINE`] knows a room by what the picture shows too (a ceiling, nothing far away), not by the engine's probes alone: some rooms the engine takes
/// for outdoors as a whole, and there plaster, doors, floors and eyes shone white by day (`render/estimate.rs`, `knows_by_sight`). Not by itself until somebody
/// has compared the pictures.
pub(crate) static ROOM_BY_SIGHT: Part = Part::new("room_by_sight", "XIAOHU_NATIVE_ROOM_BY_SIGHT", When::Never);
/// With it, [`ROOM_SHINE`] holds the sky by night too, and single bright points of it that stand alone (`render/estimate.rs`, `holds_grains`): without it nothing
/// under 0.02 is looked at, and the sky by night is darker than that. In rooms alone. Not by itself until somebody has compared the pictures.
pub(crate) static ROOM_GRAINS: Part = Part::new("room_grains", "XIAOHU_NATIVE_ROOM_GRAINS", When::Never);
/// With it, without ray tracing and beside [`ROOM_SHINE`]: what rough things reflect of the sky goes by what lies over each of them (`render/cover.rs`), and
/// [`ROOM_BY_SIGHT`] is not asked. Not by itself until somebody has compared the pictures.
pub(crate) static LOCAL_COVER: Part = Part::new("local_cover", "XIAOHU_NATIVE_LOCAL_COVER", When::Never);
/// Without it, what the air scatters is held to the light around before the lamps' light is added, so that light stays whole (`render/estimate.rs`,
/// `hold_air`). Not by itself until somebody has compared the pictures.
pub(crate) static AIR_LAMPS: Part = Part::new("air_lamps", "XIAOHU_NATIVE_AIR_LAMPS", When::Never);
/// With it, what rays can hit is fetched before the engine goes through it ([`super::ray_ahead`]).
pub(crate) static RAY_AHEAD: Part = Part::new("ray_ahead", "XIAOHU_NATIVE_PC_RAY_AHEAD", When::InTheSet);
/// With it, a walk of our own gathers what rays can hit, ahead of itself and with a helper ([`super::ray_gather`]). By itself:
/// 25 million calls gathered the same, and the job took 3.3 ms in place of 4.2.
pub(crate) static RAY_GATHER: Part = Part::new("ray_gather", "XIAOHU_NATIVE_PC_RAY_GATHER", When::Always);
/// A worker that is not asleep yet is woken without the system ([`super::bedside`]). Meant for few processors; not by itself until a run has shown it.
pub(crate) static WAKES: Part = Part::new("wakes", "XIAOHU_NATIVE_PC_WAKES", When::Never);
/// Fewer workers look on for a job before they sleep, by how many fast processors there are ([`super::jobs`]). By itself under Wine with four threads or fewer
/// alone, where all thirteen that look on keep the engine's own loader of the world waiting: elsewhere workers sleep at once with twelve usable processors or
/// fewer (`XIAOHU_NATIVE_PC_JOB_SLEEP_SMALL=0` restores looking on).
pub(crate) static FEW_LOOK: Part = Part::new("few_look", "XIAOHU_NATIVE_PC_FEW_LOOK", When::FourOnWine);
/// With twelve processors or fewer, no more of the engine's workers are awake at once than have room beside the other threads (`engine/jobs/few_awake.rs`).
/// Not by itself until a run has shown it.
pub(crate) static FEW_AWAKE: Part = Part::new("few_awake", "XIAOHU_NATIVE_PC_FEW_AWAKE", When::Never);
/// Above twelve processors the engine's workers look on for a job only while processors are free, and sleep at once while they are full
/// (`engine/jobs/look_free.rs`). Not by itself until a run has shown it.
pub(crate) static LOOK_FREE: Part = Part::new("look_free", "XIAOHU_NATIVE_PC_LOOK_FREE", When::Never);
/// A worker that looks for a job rests between two looks and leaves its core to the other thread on it ([`super::jobs`]). Not by itself until a run has shown it.
pub(crate) static LOOK_RESTS: Part = Part::new("look_rests", "XIAOHU_NATIVE_PC_LOOK_RESTS", When::Never);
/// Beside slow cores, whoever records a long job does so on a fast one ([`super::order`], `system/cores.rs`). Not by itself until a run on such a processor
/// has shown it.
pub(crate) static FAST_CORES: Part = Part::new("fast_cores", "XIAOHU_NATIVE_PC_FAST_CORES", When::Never);
/// While other programs leave no processor free, whoever records a short job goes before them too ([`super::order`], `render/meanwhile.rs`): else its thread stands ready
/// for as long as Windows lets them go on, and the frame takes twice as long. Only where short jobs do not go first all the time. Not by itself until a run
/// beside such a program has shown it.
pub(crate) static FULL_PC: Part = Part::new("full_pc", "XIAOHU_NATIVE_PC_FULL_PC", When::Never);
/// The same whoever fills the processors, also where the game's own threads do, as while it streams ([`super::order`]): on PCs with more than twelve, for with
/// fewer it is so all the time. Not by itself until turns in the city have shown that fewer frames come late.
pub(crate) static SHORT_FIRST: Part = Part::new("short_first", "XIAOHU_NATIVE_PC_SHORT_FIRST", When::Never);
/// Background streaming reads, file-texture upload/tidy work, and Opus packet decoding yield the processors to active frame recording and run in the gap between frames (`engine/order.rs`, `system/reads.rs`, `render/files.rs`, `xiaohu-native-sound/src/crew.rs`). Synchronous waits and backlogs wake them at once so nothing stalls and textures do not arrive late. Off by itself.
pub(crate) static STREAM_YIELD: Part = Part::new("stream_yield", "XIAOHU_NATIVE_PC_STREAM_YIELD", When::Never);
/// With twelve threads or fewer a thread that records short jobs one after the other keeps its rank between them, in place of asking Windows for it and giving it back each time (engine/order.rs). Off by itself.
pub(crate) static RANK_CACHE: Part = Part::new("rank_cache", "XIAOHU_NATIVE_PC_RANK_CACHE", When::Never);
/// Whoever records the lighting has a core for itself where that is a frame's last job ([`super::own_core`]). Not by itself until a run on a full processor has
/// shown it.
pub(crate) static OWN_CORE: Part = Part::new("own_core", "XIAOHU_NATIVE_PC_OWN_CORE", When::Never);
/// The world's own jobs (things, people, cars and what is to be loaded for them) come to the same end in fewer steps ([`super::fast_sim`], without what makes
/// anything move less often). Not by itself until a run with few processors has shown it. How such work is cut into pieces stays ours while it is held off.
pub(crate) static WORLD_JOBS: Part = Part::new("world_jobs", "XIAOHU_NATIVE_PC_WORLD_JOBS", When::InTheSet);
/// People and cars that are far away or out of sight move less often than the title would have them ([`super::fast_sim`], its gentle rates;
/// `XIAOHU_NATIVE_FAR_RATES=2` goes further). A player's choice, never by itself: one can see it. Held off, everything moves at the title's own rate, as in a
/// mission, and at once at the lower one behind that; people fall asleep only 24 frames later, so its turns should be long
/// (`XIAOHU_NATIVE_PC_PARTS=far_rates,nothing:300`). Not this part where `XIAOHU_NATIVE_FAST_SIM=1` has brought the rates.
pub(crate) static FAR_RATES: Part = Part::new("far_rates", "XIAOHU_NATIVE_FAR_RATES", When::Never);
/// Two threads the frame waits for keep their processor ([`super::one_shot`]). On by itself with twelve usable processors or fewer, not on Wine.
pub(crate) static KEEP_YIELD: Part = Part::new("keep_yield", "XIAOHU_NATIVE_PC_KEEP_YIELD", When::WithFew);
/// Who waits for his turn in a queue lets the others run ([`super::queue_turn`]). Not by itself: measured 28 Dec 2026 together with [`LOCK_LOOP`] on 16
/// threads, the two cost 10 of 71 frames a second in the city, and brought frames over 40 ms.
pub(crate) static QUEUE_TURN: Part = Part::new("queue_turn", "XIAOHU_NATIVE_PC_QUEUE_TURN", When::Never);

/// A barrier of the engine's for a texture that no change of layout of ours waits for is waited for as well, by everything, where [`EXACT_WAITS`] is off
/// (`render/recorder.rs`, `at_the_same_place`): what is copied into while an earlier program may still read it, and targets and depth that stay ones.
/// Without it such a program can read half of the old and half of the new. Not by itself until a run has shown what it costs.
pub(crate) static TEXTURE_WAITS: Part = Part::new("texture_waits", "XIAOHU_NATIVE_PC_TEXTURE_WAITS", When::Never);
/// A whole set of a file's texture that begins at a coarser level than one the card still has of the same picture is copied from that one by the card, and
/// nobody reads or unpacks it (`render/files.rs`, `Files::open`). The same texels. Not by itself until a run has shown what it saves.
pub(crate) static COARSER_FROM_CARD: Part = Part::new("coarser_from_card", "XIAOHU_NATIVE_COARSER_FROM_CARD", When::Never);
/// Between two commands of the engine's it is waited for what the engine says, not for everything (`render/waits.rs`). Not by itself until a run on each
/// kind of card has shown the same pictures: the engine is known to forget waits, and one for everything hides whatever else it forgets.
pub(crate) static EXACT_WAITS: Part = Part::new("exact_waits", "XIAOHU_NATIVE_PC_EXACT_WAITS", When::Never);
/// Compute-touching barriers on the graphics queue wait for what the engine says instead of draining the whole card (`render/waits.rs`, `render/recorder.rs`),
/// a texture that leaves `UNORDERED_ACCESS` for shader/copy reading with a layout barrier of our own skips its redundant global wait, and on NVIDIA remaining
/// waits and textures at home leave out render targets and depth (`render/layouts.rs`). Not by itself until a run has shown the same pictures and what it saves.
pub(crate) static COMPUTE_WAITS: Part = Part::new("compute_waits", "XIAOHU_NATIVE_PC_COMPUTE_WAITS", When::Never);
/// Ray-structure builds use narrow waits (`Waits::Beside`, or `Waits::Own` on RX 6000) and leave out targets and depth on entry on NVIDIA, unpack shared
/// buffers once per batch sorted by pipeline, cache prebuild sizes, and cache dynamic BLAS refit scratch and unpacked 16-bit index buffers (`render/rays.rs`,
/// `render/structures.rs`). Not by itself until a run has shown the same pictures and what it saves.
pub(crate) static RAY_BUILDS_FAST: Part = Part::new("ray_builds_fast", "XIAOHU_NATIVE_PC_RAY_BUILDS_FAST", When::Never);
/// How long a packed list of triangles is, is looked up at the first update of the ray structure built of it and kept for the next ones
/// (`render/structures.rs`, `Lengths`). Not by itself until a run has shown the same pictures and what it saves.
pub(crate) static RAY_LENGTHS_KEPT: Part = Part::new("ray_lengths_kept", "XIAOHU_NATIVE_PC_RAY_LENGTHS_KEPT", When::Never);
/// The ray structures of people and cars 15 m away or more are brought up to date in every second or third frame (`render/rays_beat.rs`). Not by itself
/// until a run in a crowd has shown what it saves, and somebody has looked at mirrors.
pub(crate) static RAY_FAR_BEAT: Part = Part::new("ray_far_beat", "XIAOHU_NATIVE_PC_RAY_FAR_BEAT", When::Never);
/// Extends dynamic BLAS refit throttling with behind-camera awareness (`camera_place::stance_now`), small angular-size tiers, and 256-instance TLAS scans (`render/rays_beat.rs`, `RefitCull`). Keeps everything within 15 m in front of the camera at full rate, throttles behind-camera BLASes from 6 m on (every 3rd/4th frame), stays active at 33-45 fps, and pauses in Photo Mode. Off by itself until measured.
pub(crate) static RAY_REFIT_CULL: Part = Part::new("ray_refit_cull", "XIAOHU_NATIVE_PC_RAY_REFIT_CULL", When::Never);
/// Long-lived static ray structures are built for fast tracing without `MINIMIZE_MEMORY`: file BLASes drop `MINIMIZE_MEMORY` while the card has room (`ROOMY`),
/// and static compactable engine BLASes (`ALLOW_COMPACTION | FAST_BUILD`, no `ALLOW_UPDATE`) are promoted to `FAST_TRACE` (`render/rays.rs`, `render/structures.rs`).
/// Same ray-triangle intersections; off by itself until measured.
pub(crate) static RAY_STILL_TRACE: Part = Part::new("ray_still_trace", "XIAOHU_NATIVE_PC_RAY_STILL_TRACE", When::Never);
/// Between two lists on the graphics queue there is one wait, at the end of the first (`render/recorder.rs`, `begin`).
pub(crate) static ONE_WAIT: Part = Part::new("one_wait", "XIAOHU_NATIVE_PC_ONE_WAIT", When::Always);
/// What changes a texture's layout several times before a command is one barrier for each part (`render/layouts.rs`).
pub(crate) static FEWER_CHANGES: Part = Part::new("fewer_changes", "XIAOHU_NATIVE_PC_FEWER_CHANGES", When::Always);
/// In a list for the graphics queue, what shaders write leaves home at the first command that may write some of it, all of it in one call, and not at the
/// list's beginning (`render/layouts.rs`, `Tracker::writes_late`): a list of draws, clears, passes of our own and dispatches that write buffers alone leaves
/// it where it is, and is spared a change of layout there and one back for each such texture. No list has more calls with barriers than before. Not by itself
/// until a run has shown the same pictures and what it saves.
pub(crate) static WRITTEN_LATE: Part = Part::new("written_late", "XIAOHU_NATIVE_PC_WRITTEN_LATE", When::Never);
/// [`WRITTEN_LATE`], which it brings with it, with a sharper question of what a command may write: a draw is asked by the views its programs have, as a dispatch is,
/// and a view of memory without an object that a program takes for reading alone, or that is of a buffer, writes no texture (`render/recorder.rs`, `may_write`). By
/// `written_late` alone each of these takes all that shaders write out of home, and nearly every draw and dispatch with the title's files has one. Not by itself
/// until a run has shown the same pictures and what it saves.
pub(crate) static WRITTEN_NAMED: Part = Part::new("written_named", "XIAOHU_NATIVE_PC_WRITTEN_NAMED", When::Never);
/// With Reflex on and no generated pictures, a tick waits by our own reckoning of what lies in front of the card and not by NVIDIA's (`render/reflex.rs`,
/// `own_lead`; `render/lead_depth.rs`). By itself: "More fps" of the row "Reflex timing". Held off, the driver holds the ticks; what our reckoning
/// has learned stays meanwhile. Its turns should be long (`XIAOHU_NATIVE_PC_PARTS=own_lead,nothing:300`), for frames under way at a change are of neither kind.
pub(crate) static OWN_LEAD: Part = Part::new("own_lead", "XIAOHU_NATIVE_REFLEX_OWN_LEAD", When::Always);
/// With Reflex on and the ticks held by NVIDIA's driver, it is told to look at all that is handed to the card, within a frame too, and not only at how one frame
/// follows the other (`render/reflex.rs`, `WITHIN`). Not by itself until a run has shown what it does. Its turns should be long
/// (`XIAOHU_NATIVE_PC_PARTS=min_queue,nothing:300`): the driver goes by the frames before.
pub(crate) static MIN_QUEUE: Part = Part::new("min_queue", "XIAOHU_NATIVE_REFLEX_MIN_QUEUE", When::Never);
/// With Reflex on and the ticks held by NVIDIA's driver, it is told not to go by our markers, as in the example of NVIDIA's own guide (`render/reflex.rs`, `PLAIN`).
/// Not by itself until a run has shown what it does. If nothing comes out for it, no marker of ours makes the sleep too long. Long turns, as above.
pub(crate) static UNMARKED: Part = Part::new("unmarked", "XIAOHU_NATIVE_REFLEX_UNMARKED", When::Never);
/// What the engine says is not needed any more of a depth texture is not copied to where shaders write it anew (`render/layouts.rs`, `Tracker::anew`).
/// (Not by itself until a run has shown the same pictures: a copy too few is a hole in the depth.)
pub(crate) static DISCARDS: Part = Part::new("discards", "XIAOHU_NATIVE_PC_DISCARDS", When::Never);
/// The log's regular line on how long the card worked looks at 60 frames of its 300 and not at three seconds, which at 60 frames a second are 180 of them and
/// below that nearly all: each list of a frame that is looked at takes the card's time twice and has both copied (`render/work.rs`). Who shows the card's load
/// (F2, F9, a round of the tuning) has every frame as ever. Not by itself until it is measured.
pub(crate) static FEWER_CLOCKS: Part = Part::new("fewer_clocks", "XIAOHU_NATIVE_PC_FEWER_CLOCKS", When::Never);
/// Of a depth texture, which shaders write beside it, only what differs is copied: nothing goes there where both sides are the same still, and only the
/// plane a program may have written comes back (`render/layouts.rs`, `Twin`). Not by itself until a run has shown the same pictures.
pub(crate) static TWIN_PLANES: Part = Part::new("twin_planes", "XIAOHU_NATIVE_PC_TWIN_PLANES", When::Never);
/// [`TWIN_PLANES`], which it brings with it; and where the engine says that what was in both planes is not needed any more, neither goes there ([`DISCARDS`]
/// copies depth with a stencil there all the same). Not by itself until a run has shown the same pictures: it takes the engine at its word.
pub(crate) static TWIN_ANEW: Part = Part::new("twin_anew", "XIAOHU_NATIVE_PC_TWIN_ANEW", When::Never);
/// Both planes of the material-masks depth+stencil texture are not copied to their twins before `CS_GenerateMaterialMasks`, which unconditionally writes
/// every pixel of both planes (`render/layouts.rs`, `Tracker::made_whole_planes`; `render/recorder.rs`). Off by itself until measured.
pub(crate) static MASKS_WHOLE: Part = Part::new("masks_whole", "XIAOHU_NATIVE_PC_MASKS_WHOLE", When::Never);
/// Single-mip, single-slice two-plane depth textures stay at home until a command actually writes a plane through a UAV, moving only the plane(s) that
/// command writes (`render/layouts.rs`, `Tracker::writes_planes_late`). Off by itself until measured.
pub(crate) static TWIN_PLANES_LATE: Part = Part::new("twin_planes_late", "XIAOHU_NATIVE_PC_TWIN_PLANES_LATE", When::Never);
/// Rows go back to the title's memory only for textures whose address it has (`render/asked.rs`). On by itself (`=0` turns it off).
pub(crate) static ROWS_ASKED: Part = Part::new("rows_asked", "XIAOHU_NATIVE_PC_ROWS_ASKED", When::Always);
/// The title's own compute runs beside its draws ([`super::threads_async`]).
pub(crate) static SECOND_QUEUE: Part = Part::new("second_queue", "XIAOHU_NATIVE_SECOND_QUEUE", When::Never);
/// The sun's tiled shadow rasterization (`CS_ShadowRenderTiled*`) runs on a sixth compute queue beside GI/probes (`render/sun_tiled_queue.rs`).
/// RTX 30/40/50 (>= 10 GB) with rays on alone; on by itself via `SAVINGS`.
pub(crate) static SUN_TILED_QUEUE: Part = Part::new("sun_tiled_queue", "XIAOHU_NATIVE_PC_SUN_TILED_QUEUE", When::Never);
/// Under `SECOND_QUEUE` with `XIAOHU_NATIVE_SECOND_QUEUE_LISTS_GO_ON=3` (default, holding signals), keep graphics lists open across
/// CPU-only 32-bit progress notes (`label_word` / `Order::Note`, which never flush or signal a GPU fence) just as single-queue runs already do.
/// Bit-exact; off by itself until measured in turns (`render/hooks.rs`, `ends_there_with`).
pub(crate) static LISTS_OVER_NOTES: Part = Part::new("lists_over_notes", "XIAOHU_NATIVE_PC_LISTS_OVER_NOTES", When::Never);
/// A queue is not told to wait for a word whose value it is behind already (`render/submit.rs`, `Signals::is_behind`): each spared wait avoids a
/// `Wait` call and keeps neighbouring command lists in one `ExecuteCommandLists` call. Off by itself until measured alone.
pub(crate) static WAITS_SPARED: Part = Part::new("waits_spared", "XIAOHU_NATIVE_PC_WAITS_SPARED", When::Never);
/// With [`SECOND_QUEUE`]: one more kind of the title's passes goes to the queues of its own, of those that stay beside the draws by themselves
/// ([`super::threads_async`], `MORE`; the number is the kind's bit in the title's own word of what may go there). The title lets each of them go there
/// itself, as on the console, so what they read and write is in order there; whether frames get shorter with any of them nobody has measured here kind by
/// kind. `200` is the water's simulation. `400` is the light of the water, in which a Radeon hung in another engine. All of them on NVIDIA's cards alone
/// until somebody says otherwise. Off by themselves until a run has shown each.
pub(crate) static QUEUE_MORE_4: Part = Part::new("queue_more_4", "XIAOHU_NATIVE_SECOND_QUEUE_MORE_4", When::Never);
pub(crate) static QUEUE_MORE_8: Part = Part::new("queue_more_8", "XIAOHU_NATIVE_SECOND_QUEUE_MORE_8", When::Never);
pub(crate) static QUEUE_MORE_200: Part = Part::new("queue_more_200", "XIAOHU_NATIVE_SECOND_QUEUE_MORE_200", When::Never);
pub(crate) static QUEUE_MORE_8000: Part = Part::new("queue_more_8000", "XIAOHU_NATIVE_SECOND_QUEUE_MORE_8000", When::Never);
pub(crate) static QUEUE_MORE_400: Part = Part::new("queue_more_400", "XIAOHU_NATIVE_SECOND_QUEUE_MORE_400", When::Never);
/// A second thread makes the driver's calls of long recording jobs (`render/scribe.rs`).
pub(crate) static SCRIBE: Part = Part::new("scribe", "XIAOHU_NATIVE_PC_SCRIBE", When::Never);
/// Big buffers go to the card beside the engine's threads (`render/porter.rs`).
pub(crate) static PORTER: Part = Part::new("porter", "XIAOHU_NATIVE_PC_PORTER", When::Never);
/// Of a buffer that the engine fills again and again only the bytes that changed go to the card (`render/changed.rs`).
pub(crate) static CHANGED_BYTES: Part = Part::new("changed_bytes", "XIAOHU_NATIVE_PC_CHANGED_BYTES", When::Never);
/// Of the bones' and the vehicles' buffers, of which the engine fills a few entries each frame, only these go to the card (`render/noted.rs`). Not by itself
/// until a run has shown what it is worth.
pub(crate) static NOTED_SLOTS: Part = Part::new("noted_slots", "XIAOHU_NATIVE_PC_NOTED_SLOTS", When::Never);
/// Of the lasting data only the pages somebody wrote to since the frame before go to the card, as Windows names them (`render/cached.rs`). Each of them costs
/// the thread that writes it first a fault. Not by itself until a run has shown what it is worth.
pub(crate) static LASTING_WATCH: Part = Part::new("lasting_watch", "XIAOHU_NATIVE_CACHED_LASTING_WATCH", When::Never);
/// Each thread that writes small stretches of the frames' data for the card notes it in a place of its own, in place of two counters that all threads share (render/cached.rs). Off by itself.
pub(crate) static CACHED_SLOTS: Part = Part::new("cached_slots", "XIAOHU_NATIVE_PC_CACHED_SLOTS", When::Never);
/// Eight places of the engine's write their buffers straight to the card, without a copy in its own memory (`render/through.rs`).
pub(crate) static WRITES_THROUGH: Part = Part::new("writes_through", "XIAOHU_NATIVE_PC_WRITES_THROUGH", When::Always);
/// For measuring alone: held off, the library makes no pictures between and what was in them before is shown (`render/screen_generated.rs`); and pictures are
/// made and none is shown. So one run says what each costs a frame, with all it does to the engine's own work.
pub(crate) static FG_PASS: Part = Part::new("fg_pass", "XIAOHU_NATIVE_FG_PASS", When::Always);
pub(crate) static FG_SHOW: Part = Part::new("fg_show", "XIAOHU_NATIVE_FG_SHOW", When::Always);
/// The thread that shows generated pictures sleeps nearly to the end of a wait and is woken by the card, where it else yields before each picture, at a
/// priority above the engine's threads, and asks the card again and again.
pub(crate) static FG_SLEEPS: Part = Part::new("fg_sleeps", "XIAOHU_NATIVE_FG_SLEEPS", When::Never);
/// With twelve threads or fewer the thread that shows generated pictures sleeps to the last 150 us before each by a fine timer and is woken by the card, in place of looking on all the time (render/screen_generated.rs). Off by itself.
pub(crate) static FG_FINE_SLEEP: Part = Part::new("fg_fine_sleep", "XIAOHU_NATIVE_FG_FINE_SLEEP", When::Never);
/// Before new pictures are made the engine's queue waits for the window's only as far as that reads the ones that are written now.
pub(crate) static FG_OWN_WAITS: Part = Part::new("fg_own_waits", "XIAOHU_NATIVE_FG_OWN_WAITS", When::Never);
/// With generated pictures too the window's last draw sharpens, each of them and the engine's own, in place of a pass behind DLSS
/// ([`crate::render::sharpen::last`]). Who makes them gets the picture as it was before that.
pub(crate) static FG_SHARPEN_LAST: Part = Part::new("fg_sharpen_last", "XIAOHU_NATIVE_FG_SHARPEN_LAST", When::Never);
/// People a few steps away have fewer joints and a simpler look ([`super::body_detail`]). It is seen, so never by itself.
pub(crate) static BODY_DETAIL: Part = Part::new("body_detail", "XIAOHU_NATIVE_BODY_DETAIL", When::Never);
/// The same by the screen's lines, only the distances; and each third of it alone, to measure. Not by themselves until a run has shown what they are worth.
pub(crate) static BODY_BY_SCREEN: Part = Part::new("body_by_screen", "XIAOHU_NATIVE_BODY_BY_SCREEN", When::Never);
pub(crate) static BODY_JOINTS: Part = Part::new("body_joints", "XIAOHU_NATIVE_BODY_JOINTS", When::Never);
pub(crate) static BODY_LOOKS: Part = Part::new("body_looks", "XIAOHU_NATIVE_BODY_LOOKS", When::Never);
pub(crate) static BODY_COUNTS: Part = Part::new("body_counts", "XIAOHU_NATIVE_BODY_COUNTS", When::Never);
/// Only where many people are about: no more than so many behind the nearest have more than the simplest joints and look. It is seen, so never by itself.
pub(crate) static BODY_CROWD: Part = Part::new("body_crowd", "XIAOHU_NATIVE_BODY_CROWD", When::Never);
/// The same as the first, but only while a frame has the dispatches of a crowd. It is seen, so never by itself.
pub(crate) static CROWD_BODIES: Part = Part::new("crowd_bodies", "XIAOHU_NATIVE_CROWD_BODIES", When::Never);
/// The same, ramping in four steps while the camera moves fast (10 to 22 m/s), keeping people within 6 m at full detail and restoring on slow-down, cutscenes, aiming or Photo Mode (`engine/body_detail.rs`). Off by itself.
pub(crate) static BODY_AT_SPEED: Part = Part::new("body_at_speed", "XIAOHU_NATIVE_BODY_AT_SPEED", When::Never);
/// Who is far away moves as often a second as the title's own numbers say, not more often with shorter frames ([`super::far_beat`]). It changes what the game
/// works out. Not by itself until a run has shown what it is worth, and somebody has looked.
pub(crate) static FAR_BEAT: Part = Part::new("far_beat", "XIAOHU_NATIVE_PC_FAR_BEAT", When::Never);
/// At driving speed (`>= 9 m/s` via V04's shared speed measure), off-screen and `> 6 m` (`look_lod >= 1`) people skip face and cloth GPU networks while the player and `< 6 m` stay full (`engine/face_reach.rs`). Off by default.
pub(crate) static FACES_AT_SPEED: Part = Part::new("faces_at_speed", "XIAOHU_NATIVE_PC_FACES_AT_SPEED", When::Never);
/// At driving speed (`>= 12 m/s` on, `<= 8 m/s` off via V04's shared speed measure, eased softly), primary trees move to the title's own simpler LOD levels sooner while keeping roadside trees (`>= 14 m` floor) and imposter handoffs untouched (`engine/trees_at_speed.rs`). Off by default.
pub(crate) static TREES_AT_SPEED: Part = Part::new("trees_at_speed", "XIAOHU_NATIVE_TREES_AT_SPEED", When::Never);
/// The networks that fold faces and cloth run for who is in the picture and near enough for a fold to be seen, not for people behind the camera or far away (engine/face_reach.rs); always for the player, in staged scenes and in Photo Mode. Off by itself.
pub(crate) static FACE_REACH: Part = Part::new("face_reach", "XIAOHU_NATIVE_PC_FACE_REACH", When::Never);
/// Off-screen people alone (`(vis & 0x0B) == 0`) skip face and cloth GPU networks while every on-screen person and planar mirror stays full (`engine/face_reach.rs`). Off by itself.
pub(crate) static FACES_OFFSCREEN: Part = Part::new("faces_offscreen", "XIAOHU_NATIVE_PC_FACES_OFFSCREEN", When::Never);
/// While no water is in the picture the title works it out 30 times a second, not in every frame ([`super::water_rest`]). Not by itself until a run has shown
/// what it is worth, and that nothing floats otherwise.
pub(crate) static WATER_REST: Part = Part::new("water_rest", "XIAOHU_NATIVE_PC_WATER_REST", When::Never);
/// While what is seen of the water stands behind buildings in the title's own depth picture its waves are worked out 30 times a second; all water is drawn as before (engine/water_rest.rs, engine/water_hidden.rs). Off by itself.
pub(crate) static WATER_CALM: Part = Part::new("water_calm", "XIAOHU_NATIVE_PC_WATER_CALM", When::Never);
/// While no water is in the picture and nobody and nothing is near any, the title does not work water out at all; it is there again in the very frame it comes into view or somebody needs it (engine/water_rest.rs). Off by itself.
pub(crate) static WATER_FAR: Part = Part::new("water_far", "XIAOHU_NATIVE_PC_WATER_FAR", When::Never);
/// Water whose surface stands behind buildings in the title's own depth picture of this frame does not count as in the picture; it is there again in the very frame it comes into view (engine/water_hidden.rs). Off by itself.
pub(crate) static WATER_HIDDEN: Part = Part::new("water_hidden", "XIAOHU_NATIVE_PC_WATER_HIDDEN", When::Never);
/// The map that tells feet and wheels of puddles is made where something new can come of it, not in every frame ([`super::puddle_rest`]). Nothing of it is in
/// the picture. Not by itself until a run has shown what it is worth, and that steps in puddles splash as before.
pub(crate) static PUDDLE_REST: Part = Part::new("puddle_rest", "XIAOHU_NATIVE_PC_PUDDLE_REST", When::Never);
/// At driving speed (>= 10 m/s), caps the CPU-readback puddle map to 20 Hz on wet roads and a 3 m step on dry roads ([`super::puddle_rest`]); nothing on the GPU reads it, and standing/walking is unchanged. Off by itself.
pub(crate) static PUDDLE_AT_SPEED: Part = Part::new("puddle_at_speed", "XIAOHU_NATIVE_PC_PUDDLE_AT_SPEED", When::Never);
/// The light caches have their turns in the frames in which the gathering of the light around (and the fog, where it rests) has none, whenever each of them
/// last had to run ([`super::beats`]). No less work, but more even frames. Not by itself until a run has shown that.
pub(crate) static BEATS_APART: Part = Part::new("beats_apart", "XIAOHU_NATIVE_PC_BEATS_APART", When::Never);
/// What rests has a place of its own in the common period: the caches, our own light, the probes and the reflections one after the other, so that no frame bears two of them and the frames are even. The same work, spread. Off by itself.
pub(crate) static BEATS_EVEN: Part = Part::new("beats_even", "XIAOHU_NATIVE_PC_BEATS_EVEN", When::Never);
/// With [`BEATS_EVEN`]: balances the 4 resting passes by GPU weight (`Caches=0`, `Gather=1/3`, `Mirrors=2/3`, `Fog=1/3` at 30 Hz) and gates deferral on heavy passes (`Caches`, `Gather`) by frame time so `Fog` never pushes `Mirrors` into `Caches` and 3-way spikes drop out (`engine/beats.rs`). Same work, evener frames and 1 % lows; off by itself until measured.
pub(crate) static BEATS_BALANCE: Part = Part::new("beats_balance", "XIAOHU_NATIVE_PC_BEATS_BALANCE", When::Never);
/// What rests goes on resting along houses: the title's number of how far indoors the camera is slides there, outdoors, and counted as another room ([`super::probe_rest`],
/// `Rooms`). For the light caches and for the fog. Not by itself until a run has shown what it is worth, and films that the light is there at a tunnel's mouth.
pub(crate) static REST_BY_ROOMS: Part = Part::new("rest_by_rooms", "XIAOHU_NATIVE_PC_REST_BY_ROOMS", When::Never);
/// The sun's shadows near the eye have sharper edges ([`super::shadow_sharpness`]). It is seen, so never by itself.
pub(crate) static SHADOW_SHARPNESS: Part = Part::new("shadow_sharpness", "XIAOHU_NATIVE_SHADOW_SHARPNESS", When::Never);
/// Sun maps wider than High's 2048 points keep High's depth bias, against rings of shadow in low sun ([`super::sun_bias`]). It is seen, so never by itself.
/// (Not among those that take turns: the title works the bias out when settings are applied, not in every frame.)
pub(crate) static SUN_BIAS_HIGH: Part = Part::new("sun_bias_high", "XIAOHU_NATIVE_SUN_BIAS_HIGH", When::Never);
/// Strands of hair are one drawn pixel wide with DLSS, and not blurred close by (`render/hair.rs`; NVIDIA alone). On by itself (`XIAOHU_NATIVE_FINE_HAIR=0`
/// off).
pub(crate) static FINE_HAIR: Part = Part::new("fine_hair", "XIAOHU_NATIVE_FINE_HAIR", When::Always);
/// With ray tracing, what floors, paint and windows mirror goes into a longer history of ours, so that it does not crawl and sparkle (`render/smooth/mirrored.rs`).
/// Not by itself until somebody has compared the pictures.
pub(crate) static CALM_REFLECTIONS: Part = Part::new("calm_reflections", "XIAOHU_NATIVE_CALM_REFLECTIONS", When::Never);
/// Without ray tracing, what faces the eye gets some of the light from behind it, which the picture does not show: a face with a lamp behind it is not as dark
/// (`render/estimate.rs`, `makes_up_behind`). Rooms are lit as with [`ROOM_CONTRAST`] then. Not by itself until somebody has compared the pictures.
pub(crate) static LIGHT_BEHIND: Part = Part::new("light_behind", "XIAOHU_NATIVE_LIGHT_BEHIND", When::Never);
/// With ray tracing the two caches of bounced light are made anew 30 times a second, not in every frame ([`super::probe_rest`]). Not by itself until a run has
/// shown what it is worth and that lamps, doors and headlights look the same.
pub(crate) static PROBE_REST: Part = Part::new("probe_rest", "XIAOHU_NATIVE_PC_PROBE_REST", When::Never);
/// With ray tracing, paces the two light caches' indirect `ShadeVerify` change checks (`CS_IrradianceCache_ShadeVerify`, `CS_Primary_ShadeVerify`)
/// to 10 Hz in anti-phase even alongside [`PROBE_REST`] (`render/gi_pace.rs`); scheduled cell renewals (`BUDGET = 256`) continue unchanged, and every
/// cache wake (lamps, cuts, loads, indoors changes, cutscenes, close views, Photo Mode) runs full checks immediately. Off by itself.
pub(crate) static GI_CHECK_REST: Part = Part::new("gi_check_rest", "XIAOHU_NATIVE_PC_GI_CHECK_REST", When::Never);
/// With ray tracing on, caps steady world-space light-cache runs to at most 1-in-2 frames (preventing back-to-back runs and cache+gather collisions below 60 fps) and spreads each 256-cell scheduled renewal across two active runs (`128` cells/run via `XIAOHU_NATIVE_GI_SPREAD_CELLS`; `engine/probe_rest.rs`, `render/gi_pace.rs`). All wakes run at full 256 on frame 0; off by itself.
pub(crate) static GI_CACHE_SPREAD: Part = Part::new("gi_cache_spread", "XIAOHU_NATIVE_PC_GI_CACHE_SPREAD", When::Never);
/// With ray tracing on at high internal widths (`> 1704 px`, e.g. 2560x1440 DLAA), scales driving `near` by `width/1704` while keeping the strict `31/width` fill bound on edge turns, and leaves out unread `CS_ScreenProbes_PrefilterRadianceMips` (`17e736204a05a105`) on rested RT frames (`engine/gather_rest.rs`, `render/gather_rest.rs`). Off by itself.
pub(crate) static GATHER_1440_REST: Part = Part::new("gather_1440_rest", "XIAOHU_NATIVE_PC_GATHER_1440_REST", When::Never);
/// With ray tracing the rays of the light around are traced 30 times a second, not in every frame, while the view does not turn ([`super::gather_rest`]). Not by
/// itself until a run has shown what it is worth, and films that nothing trails.
pub(crate) static GATHER_REST: Part = Part::new("gather_rest", "XIAOHU_NATIVE_PC_GATHER_REST", When::Never);
/// With [`GATHER_REST`] and ray tracing on alone: allows screen-probe gathering (whose title `CS_ScreenProbes_TemporalResolve` stays on under Ray Reconstruction)
/// to rest at 30 Hz (and 1-in-3 via `rest_slow_even` below 39 fps) under `STRICT` turn guards while Ray Reconstruction is active, standing down whenever raw reflections
/// (`rr::raw`) are enabled (`render/gather_rest.rs`, `engine/gather_rest.rs`). Reflections (`mirror_rest`) and all RR guides stay fresh every frame. Off by itself.
pub(crate) static GATHER_REST_RR: Part = Part::new("gather_rest_rr", "XIAOHU_NATIVE_PC_GATHER_REST_RR", When::Never);
/// With [`GATHER_REST`], without ray tracing: the same passes rest there too, where they find nothing but the sky and `raise` of ours writes over their
/// light in every frame ([`super::gather_rest`], `may_rest_without_rays`). A trial: nobody has seen a frame of it.
pub(crate) static GATHER_REST_RAYLESS: Part = Part::new("gather_rest_rayless", "XIAOHU_NATIVE_PC_GATHER_REST_RAYLESS", When::Never);
/// With [`GATHER_REST`] and ray tracing on alone (rayless driving is handled by [`MOTION_REST`]): at driving speed (`>= 6 m/s` via
/// `render/samplers.rs::camera_speed_mps()`), raises the edge-test near plane from 5 m to 15 m and uses `DRIVE_RAYS` while waking on indoor/outdoor or room
/// crossings. Standing, walking, Photo Mode, cutscenes and aiming keep `STRICT` unchanged. Off by itself until measured.
pub(crate) static GATHER_DRIVE: Part = Part::new("gather_drive", "XIAOHU_NATIVE_PC_GATHER_DRIVE", When::Never);
/// With [`GATHER_REST`] and ray tracing on alone: softens driving-speed gathering toward 20 Hz (`FAST_PERIOD_US`) above 9 m/s (back at 6 m/s) with a
/// 32-pixel-bounded cumulative edge limit (`PACE_DRIVE_RAYS`, 1.85 % at 15 m), and below 6 m/s lets standing pans and walking rest by `TURN` (1.5 % at 5 m,
/// 30 Hz, diffuse GI alone; reflections keep `STRICT`). Resets immediately on cuts, room crossings, Photo Mode, cutscenes, aiming and Ray Reconstruction. Off by itself until measured.
pub(crate) static GATHER_PACE: Part = Part::new("gather_pace", "XIAOHU_NATIVE_PC_GATHER_PACE", When::Never);
/// Without ray tracing the bounced light that smoke and glass take is worked out in the frames in which the probes' light is, 30 times a second, and kept between them; not at cuts, fast turns or in staged scenes. Off by itself.
pub(crate) static ALPHA_GI_REST: Part = Part::new("alpha_gi_rest", "XIAOHU_NATIVE_PC_ALPHA_GI_REST", When::Never);
/// With ray tracing the bounced light volume for smoke, glass and particles rests in phase with `probe_rest` (30 Hz, or `gather_rest` if `probe_rest` is off) instead of tracing rays every frame (`render/alpha_gi_rest.rs`); also avoids zero-constant sky-poisoned alpha traces on `probe_rest` rested frames. Off by itself.
pub(crate) static ALPHA_GI_RAYS: Part = Part::new("alpha_gi_rays", "XIAOHU_NATIVE_PC_ALPHA_GI_RAYS", When::Never);
/// With ray tracing on, leaves out dead hit-shading (`CS_RaytracingResolve`, `CS_DummyResolve`) and shader-bin sorting dispatches for rested screen probes, rested Alpha GI, and rested opaque reflections (`render/rested_hit_bins.rs`). Bit-exact; off by itself.
pub(crate) static RESTED_HIT_BINS: Part = Part::new("rested_hit_bins", "XIAOHU_NATIVE_PC_RESTED_HIT_BINS", When::Never);
/// With ray tracing, trims the live reflection running globals (`0x6b4_df70`/`0x6b4_df80` roughness fadeout to `[0.35, 0.70]` on Medium / `[0.45, 0.75]` on High so matte surfaces already covered by Screen Probes stop tracing rays, and `0x6b4_dff8` per-layer ray budget shares to `[0.70, 0.55, 0.60]` so full-screen layers halve dense cells while small mirrors keep 100%; `engine/refl_rays.rs`). Restores exact baseline values live when off, in cutscenes, on close look, or in Photo Mode. Off by itself.
pub(crate) static REFL_RAYS: Part = Part::new("refl_rays", "XIAOHU_NATIVE_PC_REFL_RAYS", When::Never);
/// With both of those and without ray tracing: our own light around rests in the same frames (`render/estimate.rs`, `our_light_rests`), 30 times a second it is
/// worked out. Between two such frames it is shown where it is now, and a car takes its own along. Not by itself until somebody has looked at a film.
pub(crate) static ESTIMATE_REST: Part = Part::new("estimate_rest", "XIAOHU_NATIVE_ESTIMATE_REST", When::Never);
/// With both of those and without ray tracing: the same passes run 15 times a second and not 30, and go on resting while the view turns and under 40 frames a
/// second. Our own light is written in every frame; what may trail is what rough things reflect. Not by itself until somebody has looked at a film.
pub(crate) static PROBES_SLOW: Part = Part::new("probes_slow", "XIAOHU_NATIVE_PC_PROBES_SLOW", When::Never);
/// The same for the reflections on solid things ([`super::mirror_rest`]).
pub(crate) static MIRROR_REST: Part = Part::new("mirror_rest", "XIAOHU_NATIVE_PC_MIRROR_REST", When::Never);
/// With [`MIRROR_REST`], without ray tracing: the same passes rest there too. What solid things mirror is then what the screen shows alone, and in a frame at
/// rest that of the last traced one, where it is now. A trial: nobody has seen a frame of it.
pub(crate) static MIRROR_REST_RAYLESS: Part = Part::new("mirror_rest_rayless", "XIAOHU_NATIVE_PC_MIRROR_REST_RAYLESS", When::Never);
/// With [`MIRROR_REST`] (both ray tracing on and rayless): at driving speed (`>= 6 m/s` via `render/samplers.rs::camera_speed_mps()`), raises the edge-test
/// near plane from 5 m to 12 m (rays) or 15 m (rayless) and uses `MIRROR_DRIVE_RAYS` / `MIRROR_DRIVE_RAYLESS` while waking on indoor/outdoor or room crossings.
/// Standing, walking, Photo Mode, cutscenes and aiming keep `STRICT` unchanged. Off by itself until measured.
pub(crate) static MIRROR_DRIVE: Part = Part::new("mirror_drive", "XIAOHU_NATIVE_PC_MIRROR_DRIVE", When::Never);
/// With [`MIRROR_REST`] and ray tracing on alone: widens opaque reflection rest limits strictly inside the 32-pixel 5-ring fill of
/// `71883e40620a567a.rested.compute.hlsl` — `1.0 %` cumulative (`5 m` near, jolt guard, 4-frame settle) standing/walking and `1.4 %` cumulative
/// (`15 m` near, 3-frame settle) driving (`>= 6 m/s`), waking on room/doorway crossings. Off by itself until measured.
pub(crate) static MIRROR_TURN: Part = Part::new("mirror_turn", "XIAOHU_NATIVE_PC_MIRROR_TURN", When::Never);
/// With [`MIRROR_REST`] and ray tracing on alone: binds the 6-ring wave32 zero-LDS rested reflection shader (`71883e40620a567a.rested.wide`, 64 px
/// border fill with whole-wave early exit on non-reflective pixels) and widens high-resolution edge limits inside 63 px (`1.4 %` standing/walking,
/// `1.9 %` driving at `15 m` near) so native 2560x1440 driving does not lock out on the 32-pixel 5-ring clamp. Off by itself until measured.
pub(crate) static MIRROR_WIDE: Part = Part::new("mirror_wide", "XIAOHU_NATIVE_PC_MIRROR_WIDE", When::Never);
/// Bit-exact faster traced opaque reflection resolve (`71883e40620a567a.fast`, `render/mirror_rest.rs`): hardware SM 6.6 `float16_t` RNE, 128-bit LDS cells,
/// 2 barriers (0 LDS atomics), and deduplicated/cached reprojection candidates. Runs on every traced frame including with `mirror_rest` off or Ray Reconstruction on.
/// Same picture to the bit; off by itself until compiled and measured.
pub(crate) static MIRROR_RESOLVE_FAST: Part = Part::new("mirror_resolve_fast", "XIAOHU_NATIVE_PC_MIRROR_RESOLVE_FAST", When::Never);
/// With [`MIRROR_REST`] and ray tracing on: skips the dead opaque reflection pre-resolve chain (`CS_Tiling_Generate_Opaque`, `CS_RayPrePass_Opaque*`,
/// same-list ray-budget/binning passes behind `CS_ClearRayBins`, `CS_RaytraceVBuffer*`, `CS_GenerateShaderBins_Tiled`, `CS_ResolveScreenSpace`, opaque `CS_RayMiss`,
/// and rested `REFL_BINS` shader-bin offsets) whose outputs `71883e40.rested` never reads, and records `mirror_rest`'s `hits` texture copies inline without
/// splitting the graphics command list (`render/mirror_rest.rs`, `render/rested_hit_bins.rs`). Bit-exact; on by itself in `SAVINGS`.
pub(crate) static MIRROR_REST_DEAD: Part = Part::new("mirror_rest_dead", "XIAOHU_NATIVE_PC_MIRROR_REST_DEAD", When::Never);
/// With [`GATHER_REST`]: the rays of the light around (not those of the reflections) go on resting while the view turns a little, up to some 45 degrees a
/// second ([`super::gather_rest`], `TURN`). Not by itself until a run has shown what it is worth and a film that nobody sees it.
pub(crate) static REST_TURN: Part = Part::new("rest_turn", "XIAOHU_NATIVE_PC_REST_TURN", When::Never);
/// **Can be seen.** With [`PROBE_REST`], [`GATHER_REST`] and [`MIRROR_REST`]: between 31 and 40 frames a second, where they stop by themselves, each of them
/// rests in every second frame ([`super::beats`], `Slow`). Their light is then made 16 to 20 times a second, under the console's 30. Never by itself
/// before a film has shown what one sees of that.
pub(crate) static REST_SLOW: Part = Part::new("rest_slow", "XIAOHU_NATIVE_PC_REST_SLOW", When::Never);
/// The way between that and nothing: each rests in every third to sixth frame, never two of them in the same, and its light is made 25 times a second or more.
pub(crate) static REST_SLOW_LESS: Part = Part::new("rest_slow_less", "XIAOHU_NATIVE_PC_REST_SLOW_LESS", When::Never);
/// Unified slow-frame resting across 24 to 45 frames a second (`engine/beats.rs`, `EvenSlow`): light caches, gathering, reflections, fog and sky keep
/// resting below 39 fps so no two of the four main passes rest in the same frame, none rests twice on end, each refreshes at least 15 to 18 times a second
/// (20 to 31 Hz at 27 to 33 ms with all four active; 2-slot caches/fog under Ray Reconstruction), and cuts, lamps, rooms, flashes and turns wake at once.
/// Off by itself until measured (`SAVINGS` one-line flip: `Cards::Rtx`, `States::Always`).
pub(crate) static REST_SLOW_EVEN: Part = Part::new("rest_slow_even", "XIAOHU_NATIVE_PC_REST_SLOW_EVEN", When::Never);
/// In the frames in which the two caches rest ([`PROBE_REST`]) the rays of the bounced light on glass, smoke and particles have their constants too, which the
/// caches' passes else leave bound for them (`render/smoke_light.rs`). Without them those rays are of no length and find nothing. A mend, which costs a
/// little; by itself once a run has shown the pictures and the cost.
pub(crate) static SMOKE_LIGHT: Part = Part::new("smoke_light", "XIAOHU_NATIVE_PC_SMOKE_LIGHT", When::Never);
/// **Is seen.** With [`GATHER_REST`] or [`MIRROR_REST`]: they go on resting while the camera moves slowly and evenly, a walk or a slow look around, where
/// by themselves they rest only while the view all but stands ([`super::gather_rest`], `walk`). The light around and the reflections are then one frame old
/// in every other frame while one moves. Fewer rays, so never by itself: a player's choice once somebody has seen pictures.
pub(crate) static REST_WALK: Part = Part::new("rest_walk", "XIAOHU_NATIVE_PC_REST_WALK", When::Never);
/// With [`GATHER_REST`] (with ray tracing or without): frames at rest run the lean form of `34fb51b8` (`render/gather_rest.rs`, `AGAIN_LEAN`) with the same
/// bindings and outputs. Not by itself until runs and films have shown it.
pub(crate) static REST_LEAN: Part = Part::new("rest_lean", "XIAOHU_NATIVE_PC_REST_LEAN", When::Never);
/// At `>= 2048` drawn width with ray tracing on: `CS_FinalGather_0/1` shade `(even, even)` quarter-rate (921,600 px/f at 2560x1440) and `34fb51b8`
/// reconstructs 8x8 with depth+normal bilateral wave shuffles and 6-ring (`+-64 px`) rested edge fill (`render/gather_quarter.rs`; NVIDIA alone). Standalone; off by itself.
pub(crate) static GATHER_QUARTER: Part = Part::new("gather_quarter", "XIAOHU_NATIVE_PC_GATHER_QUARTER", When::Never);
/// With [`GATHER_REST`] and ray tracing on: rested frames also leave out `CS_ScreenProbes_PrefilterRadianceMips` (`17e73620`) and
/// `CS_ScreenSpaceBentCones_DisocclusionDilate` (`3811b073`), which have zero rested readers (`render/gather_rest.rs`; bit-exact). Off by itself.
pub(crate) static GATHER_REST_DEAD: Part = Part::new("gather_rest_dead", "XIAOHU_NATIVE_PC_GATHER_REST_DEAD", When::Never);
/// With [`GATHER_REST`] and ray tracing on: runs the 8x8 2-wave rested resolve (`34fb51b8.quarter.rested`) at all drawn widths, keeping stock
/// 5-ring (`<= 32 px`) `AlikeNote` inside and strict same-surface outer rings (`+-48 px`, `+-64 px`: depth <=10%, normal dot >=0.94, same class,
/// unobstructed 3D-planar midpoint `1/z` within 6%). Widens cumulative border headroom to 57.9 px (clamped <=63 px at 2560w/4K) ONLY while
/// moving >=9 m/s (`gather_pace`) or turning smoothly fast (>=0.009/f); stays strictly 31 px everywhere else and snaps back on stop
/// (`render/gather_quarter.rs`, `engine/gather_rest.rs`). Off by itself until verified in blind pairs.
pub(crate) static GATHER_WIDE_REST: Part = Part::new("gather_wide_rest", "XIAOHU_NATIVE_PC_GATHER_WIDE_REST", When::Never);
/// At all drawn widths with ray tracing on: replaces the lean NVIDIA pack's translated `CS_FinalGather_0/1` (`2dc364df`, `940c2635`) and active
/// `CS_ScreenProbes_TemporalResolve` (`34fb51b8`) with stock-resolution `[WaveSize(32)]` stand-ins (early idle-group exit for
/// `XIAOHU_NATIVE_GI_HALF_GATHER`, 8x8 `groupshared` LDS neighbor sharing, `WaveReadLaneFirst`, rsqrt-free normals, interior bilinear fast path;
/// `render/gather_fast.rs`; NVIDIA alone). Bit-exact / stock resolution; yields to `GATHER_QUARTER` when active at `>= 2048w`.
pub(crate) static GATHER_ACTIVE_FAST: Part = Part::new("gather_active_fast", "XIAOHU_NATIVE_PC_GATHER_ACTIVE_FAST", When::Never);
/// Without ray tracing, while our own light writes over what the probes say of the light around, they work out only their shine, which is read (render/probes_shine.rs). The same picture. Off by itself.
pub(crate) static PROBES_SHINE: Part = Part::new("probes_shine", "XIAOHU_NATIVE_PC_PROBES_SHINE", When::Never);
/// F1 says how full the card's memory is, and what a choice takes of it before it is made (`panels/f1/card_line.rs`). It does nothing while the menu is closed.
/// Not by itself until somebody has looked at it.
pub(crate) static MENU_CARD_LINE: Part = Part::new("menu_card_line", "XIAOHU_NATIVE_MENU_CARD_LINE", When::Never);
/// The waves of the shallow water are worked out once for each of their own steps, not in every frame ([`super::wave_rest`]). Not by itself until a run at the
/// shore has shown what it is worth, and that nothing in the water jumps.
pub(crate) static WAVE_REST: Part = Part::new("wave_rest", "XIAOHU_NATIVE_PC_WAVE_REST", When::Never);
/// With ray tracing the fog is made 30 times a second and carried over in the frames between ([`super::fog_rest`]), but not where it would trail: beside lamps
/// that move, and while the view goes on fast ([`super::fog_trails`]). Not by itself until a run has shown what it is worth, and pictures that smoke and light
/// cones are as without it.
pub(crate) static FOG_REST: Part = Part::new("fog_rest", "XIAOHU_NATIVE_PC_FOG_REST", When::Never);
/// The same without ray tracing, where the console makes its fog 60 times a second ([`super::fog_rest`]): for those who play without rays, as nearly everybody
/// with a Radeon does. Not by itself: no card has run it so, and its three programs of ours have run on no Radeon.
pub(crate) static FOG_REST_RAYLESS: Part = Part::new("fog_rest_rayless", "XIAOHU_NATIVE_PC_FOG_REST_RAYLESS", When::Never);
/// With ray tracing on alone: rests volumetric fog at 30 Hz standing/walking and smoothly stretches to 20 Hz (`50 ms`) above 12 m/s (back below 8 m/s),
/// widening view-shift limits (`(20 m, 0.035)`), tolerating outdoor doorway slides, and skipping ordinary daytime outdoor moving headlights while keeping
/// night, rain, heavy fog, tunnels and long-reach searchlights awake ([`super::fog_rest`], [`super::fog_trails`]). Off by itself until measured.
pub(crate) static FOG_DRIVE: Part = Part::new("fog_drive", "XIAOHU_NATIVE_PC_FOG_DRIVE", When::Never);
/// With [`FOG_DRIVE`] and ray tracing on: uses the title's `INDOORS` share (`< 0.25`) and forced-weather precedence (`OVERRIDE > FORCE > OVER`) for
/// daytime outdoor moving-headlight suppression at driving speed (`>= 12 m/s`), so non-zero exterior `ROOM` values and stale rainy cycle slots behind
/// forced clear weather do not lock `fog_drive` at 0 % while keeping walking, standing, night, rain, tunnels and `>= 80 m` searchlights untouched
/// (`engine/fog_rest.rs`, `engine/fog_trails.rs`). Off by itself until measured.
pub(crate) static FOG_DRIVE_OUTDOORS: Part = Part::new("fog_drive_outdoors", "XIAOHU_NATIVE_PC_FOG_DRIVE_OUTDOORS", When::Never);
/// With ray tracing on alone: rests volumetric fog at 20 Hz (`50 ms`) down to 28 fps (`36 ms`), tolerates outdoor doorway slides, and skips ordinary
/// daytime outdoor moving headlights at walking, fighting and driving speeds using the title's `INDOORS` share and forced-weather precedence while keeping
/// night, rain, heavy fog, tunnels, long-reach searchlights, new lamps/shots, fast turns, aiming and close views awake ([`super::fog_rest`],
/// [`super::fog_trails`]). Off by itself until measured.
pub(crate) static FOG_DAY_REST: Part = Part::new("fog_day_rest", "XIAOHU_NATIVE_PC_FOG_DAY_REST", When::Never);
/// Bit-identical faster carry/keep shaders and batched compute-only barriers for volumetric fog rest (`shaders/fog_rest_fast.hlsl`,
/// `render/fog_rest.rs`): interleaved `uint4`/`uint2` kept buffers, single-pass non-glass fusion, `groupshared` uniform setup, and `RINGS`-aware
/// disocclusion search. Off by itself until compiled and measured.
pub(crate) static FOG_CARRY_FAST: Part = Part::new("fog_carry_fast", "XIAOHU_NATIVE_PC_FOG_CARRY_FAST", When::Never);
/// Above DLSS Quality 1440p drawn pixel count (`> 1,800,000`, e.g. native `2560x1440` or 4K), holds `volumetrics_raymarch_quality` (`+0x5e4`,
/// `When::Reset`) at `medium` instead of `high` where unchosen (`settings/fog_cap.rs`), keeping the title's matched bilateral fog reconstruction
/// without beam or smoke edges. Off by itself until measured.
pub(crate) static FOG_NATIVE_CAP: Part = Part::new("fog_native_cap", "XIAOHU_NATIVE_PC_FOG_NATIVE_CAP", When::Never);
/// With fog resting active (`engine/fog_rest.rs`): puts aside the fog made on a lamp-wake (`Step::Lamp`) or single-frame slow-dip (`Step::Calm` outside
/// a cut/load settle window) frame so the very next calm frame can rest at once instead of marching a second full fog frame ("none was put aside").
/// Off by itself until measured.
pub(crate) static FOG_KEEP_WAKE: Part = Part::new("fog_keep_wake", "XIAOHU_NATIVE_PC_FOG_KEEP_WAKE", When::Never);
/// The two far maps of the sun's shadows are drawn in turns ([`super::cascade_rest`]), the nearer of them only while the camera is slow. In no choice and
/// nowhere by itself: cars that drive away from the sun blink (filmed on 1 January 2027).
pub(crate) static CASCADE_REST: Part = Part::new("cascade_rest", "XIAOHU_NATIVE_PC_CASCADE_REST", When::Never);
/// Small things that the title sends into all four of the sun's shadow maps unlooked at go through its own stricter program, which leaves out what throws no shadow into the picture (render/sun_prop_cull.rs). Off by itself.
pub(crate) static SUN_PROP_CULL: Part = Part::new("sun_prop_cull", "XIAOHU_NATIVE_SUN_PROP_CULL", When::Never);
/// The same with both of them at speed too, where a long shadow of the player's own car may tremble. To find out what the slow one gives away.
pub(crate) static CASCADE_REST_FAST: Part = Part::new("cascade_rest_fast", "XIAOHU_NATIVE_PC_CASCADE_REST_FAST", When::Never);
/// The two far maps of the sun's shadows take turns at driving speed too, except when a visible moving vehicle over the pixel floor lies inside that map (`engine/cascade_rest.rs`, `XIAOHU_NATIVE_PC_CASCADE_REST_STILL_PX`). Off by itself.
pub(crate) static CASCADE_REST_STILL: Part = Part::new("cascade_rest_still", "XIAOHU_NATIVE_PC_CASCADE_REST_STILL", When::Never);
/// Above 12 m/s (returning below 8 m/s softly), the sun's last shadow map (from 40 m) rests in every other frame while cascade 2 stays protected against moving-car blinking (`engine/cascade_rest.rs`, `XIAOHU_NATIVE_PC_CASCADE_SPEED_PX`). Off by itself.
pub(crate) static CASCADE_SPEED: Part = Part::new("cascade_speed", "XIAOHU_NATIVE_PC_CASCADE_SPEED", When::Never);
/// With ray tracing on (where the main screen uses 3 cascades + distant RT shadows and leaves cascade 3 to ray hits and far volumetric fog), rests cascade 3 for 3 of 4 frames (`engine/cascade_rest.rs`). Off by itself.
pub(crate) static CASCADE_RAYS_REST: Part = Part::new("cascade_rays_rest", "XIAOHU_NATIVE_PC_CASCADE_RAYS_REST", When::Never);
/// With ray tracing, at medium and high: the probes the light around is gathered with are 16 pixels apart, one at a place, not 32 and up to four
/// (`engine/small.rs`, `probes`). Not by itself until pictures beside medium and ultra and the card's clock have shown what it is worth.
pub(crate) static PROBES_16: Part = Part::new("probes_16", "XIAOHU_NATIVE_GI_PROBES_16", When::Never);
/// The sun's shadow in tiles for every other pixel runs with programs by hand in the place of the translations (`render/sun_chequered.rs`). Not by itself until a
/// run has shown what it is worth, and that they say what the title's own say.
pub(crate) static SUN_CHEQUERED: Part = Part::new("sun_chequered", "XIAOHU_NATIVE_FAST_SUN_CHEQUERED", When::Never);
/// The grid of brightness for the picture's local exposure by a program of ours with the same result (`render/bilateral_grid.rs`). On by itself on NVIDIA via `SAVINGS`.
pub(crate) static BILATERAL_GRID_FAST: Part = Part::new("bilateral_grid_fast", "XIAOHU_NATIVE_FAST_BILATERAL_GRID", When::Never);
/// The sun's shadow is filtered for every other pixel once [`SUN_CHEQUERED`]'s hand-written programs are ready (`engine/sun_every_other.rs`). Keeps full shadow
/// map resolution and skips cutscenes, close-ups, and Photo Mode. Off by itself until turns and blind pairs decide.
pub(crate) static SUN_EVERY_OTHER: Part = Part::new("sun_every_other", "XIAOHU_NATIVE_PC_SUN_EVERY_OTHER", When::Never);
/// `CS_GenerateShaderBinOffsets` (`8dd8d739047fe557`) by a wave-size-agnostic native stand-in using `TypedBuffer<4xF32>` views, unconditional empty-bin clears, and `AHEAD` prewarming (`render/shader_bins.rs`). Bit-exact; on by itself on NVIDIA via `SAVINGS`.
pub(crate) static SHADER_BINS_FAST: Part = Part::new("shader_bins_fast", "XIAOHU_NATIVE_FAST_SHADER_BINS", When::Never);
/// Clean native compute stand-in for `CS_ScreenProbes_RadianceSpatialFilter` (`8cb27ccf2d50c606`, `render/spatial_filter.rs`): groupshared 8x8 probe radiance cache (0 global loads in Loop 3), thread-`(0,0)`-only mean accumulators offloaded to groupshared, hoisted raw loads, and Wave32 reduction. Bit-exact; off by itself until compiled and measured.
pub(crate) static SPATIAL_FILTER_FAST: Part = Part::new("spatial_filter_fast", "XIAOHU_NATIVE_FAST_SPATIAL_FILTER", When::Never);
/// Clean native compute stand-in for `CS_ScreenSpaceBentConesCheckerboard` (`117143a278e9a631`, `render/bent_cones.rs`): native `sincos()`, fast `rcp()`, Wave32 `WaveActiveSum` replacing 64-way LDS atomics, and skipping the unread `u1` disocclusion pass on rested RT frames when `GATHER_REST_DEAD` is on while keeping `u0` bit-exact for tiled lighting. Off by itself until compiled and measured.
pub(crate) static BENT_CONES_FAST: Part = Part::new("bent_cones_fast", "XIAOHU_NATIVE_FAST_BENT_CONES", When::Never);
/// Clean native compute stand-in for `CS_ScreenProbes_EvaluateRayRequests_RayBinning` (`cb6adcc6da2613ff`, `render/eval_rays.rs`): Wave32 `WaveActiveSum` / `WaveMatch` atomic coalescing on `u1` and `u0`, wave-uniform probe loads, native `sincos()`, and fast `rcp()`. Bit-exact; off by itself until compiled and measured.
pub(crate) static EVAL_RAYS_FAST: Part = Part::new("eval_rays_fast", "XIAOHU_NATIVE_FAST_EVAL_RAYS", When::Never);
/// Scopes barriers inside `gi/probes` to compute waits and defers `Said::Memory` across 8 audited 1-hop pairwise-disjoint GI dispatch pairs (led by `TraceRays` -> `BentCones` and `FinalGather_1` -> `DisocclusionDilate`), flushing unconditionally before any dependent command or inline `aside` (`render/gi_barriers.rs`). Bit-exact; on by itself in `SAVINGS` on RTX.
pub(crate) static GI_BARRIERS: Part = Part::new("gi_barriers", "XIAOHU_NATIVE_PC_GI_BARRIERS", When::Never);
/// Bit-exact leaner form of [`SUN_CHEQUERED`] (`shaders/programs/sun_chequered.hlsli`, `SUN_LEAN 1`): early sky skip, deferred backface/zero-material G-buffer loads,
/// early `apart` + dead `second_look` skip, contact-shadow `acc==0` early-out, and group-uniform `work==1` skip on flat tiles (`render/sun_chequered.rs`). Off by itself.
pub(crate) static SUN_CHEQUERED_LEAN: Part = Part::new("sun_chequered_lean", "XIAOHU_NATIVE_PC_SUN_CHEQUERED_LEAN", When::Never);
/// Bit-exact leaner form of `CS_GenerateMaterialMasks` (`f0c91b4d2578f5bf.compute.hlsl`, `XIAOHU_MATERIAL_MASKS_LEAN`): gates `altDepth`, `gbExt`, `gbAux`, `gbSpec`,
/// `Nwet` oct decode, and duplicate `encode_oct24(diffN)` (`render/material_masks.rs`). Off by itself.
pub(crate) static MATERIAL_MASKS_LEAN: Part = Part::new("material_masks_lean", "XIAOHU_NATIVE_PC_MATERIAL_MASKS_LEAN", When::Never);
/// Bit-exact fast form of `CS_ProjDecalClassify` (`0e90505eff274aa4.fast.compute.hlsl`, `render/proj_decal.rs`): skips `objects` UAV reads
/// when a pixel has no decal list, deduplicates `instances`/`list_of` per wave, and replaces the init barrier and LDS atomics with wave
/// min/max (0 barriers on Wave64, 1 barrier and 0 atomics on Wave32/16). Off by itself.
pub(crate) static PROJ_DECAL_FAST: Part = Part::new("proj_decal_fast", "XIAOHU_NATIVE_PC_PROJ_DECAL_FAST", When::Never);
/// Phase-14 alpha transmission prefilter mip (`2da4beb386509b77`) and separable Gaussian blur X/Y (`3d002bca51069e01`, `f753697c1c03772b`) run native compute stand-ins with exact Karis/depth math and fewer barriers (`render/alpha_blur.rs`). Same picture to the bit; works with rays on/off and Ray Reconstruction on. Off by itself until measured.
pub(crate) static ALPHA_BLUR_FAST: Part = Part::new("alpha_blur_fast", "XIAOHU_NATIVE_FAST_ALPHA_BLUR", When::Never);
/// The closer culling of mesh groups asks for its reads of the depth pyramid in sixteens and not place by place (`shaders/nvidia/hidden_groups.hlsli`,
/// `render/renewed.rs`; NVIDIA alone). The same answer; not by itself until a run has shown what it is worth.
pub(crate) static CULL_READS: Part = Part::new("cull_reads", "XIAOHU_NATIVE_CULL_READS", When::Never);
/// Groups of grass that stand behind something are left out by the title's own depth picture, which it does not ask for grass (render/grass_depth.rs). Off by itself.
pub(crate) static GRASS_DEPTH: Part = Part::new("grass_depth", "XIAOHU_NATIVE_GRASS_DEPTH", When::Never);
/// Mesh groups whose bounding sphere spans less than half a drawn pixel on both axes of the main picture are left out before the depth pyramid is read
/// (`shaders/nvidia/hidden_groups.hlsli`, `render/nvidia.rs`; NVIDIA alone). Off by itself until measured and looked at.
pub(crate) static SMALL_MESHLETS: Part = Part::new("small_meshlets", "XIAOHU_NATIVE_SMALL_MESHLETS", When::Never);
/// Single-object mesh groups (cars, street props, houses; `HIDDEN[0]`) whose bounding sphere spans less than 2.0 drawn pixels on both axes of the main
/// picture are left out at driving speed before the depth pyramid is read (`shaders/nvidia/hidden_groups.hlsli`, `render/nvidia.rs`, `render/samplers.rs`;
/// NVIDIA alone). Leaves trees/foliage (`HIDDEN[1]`), shadows, reflections, standing, walking, Photo Mode, and cutscenes untouched. Off by itself until measured.
pub(crate) static SMALL_PARTS_AT_SPEED: Part = Part::new("small_parts_at_speed", "XIAOHU_NATIVE_SMALL_PARTS_AT_SPEED", When::Never);
/// Decal draws inside the mirror reflection pass (phase 43, `MirrorReflection*Decal*`) are left out at driving speed while opaque mirror geometry stays whole
/// (`render/mirror_decals.rs`, `render/samplers.rs`; every card). Standing, walking, Photo Mode, and cutscenes stay whole. Off by itself until measured.
pub(crate) static MIRROR_DECALS_AT_SPEED: Part = Part::new("mirror_decals_at_speed", "XIAOHU_NATIVE_MIRROR_DECALS_AT_SPEED", When::Never);
/// Above 12 m/s (restored below 8 m/s softly via V04's shared speed measure), phase-15 bloom compute and radar-backdrop blur soften toward 20 Hz
/// (non-aliased targets only) and DoF/haze disocclusion rests under DLSS/FSR without creating any GPU pipeline mid-play (`render/post_at_speed.rs`). Off by default.
pub(crate) static POST_AT_SPEED: Part = Part::new("post_at_speed", "XIAOHU_NATIVE_PC_POST_AT_SPEED", When::Never);
/// On dry roads above 12 m/s (restored below 8 m/s softly, and at once in rain, tunnels, Photo Mode, aiming or cutscenes), opaque reflections
/// (`engine/mirror_rest.rs`) stretch smoothly from 30 Hz to 20 Hz using the existing rested reprojection shader. Off by default.
pub(crate) static MIRROR_DRY_AT_SPEED: Part = Part::new("mirror_dry_at_speed", "XIAOHU_NATIVE_PC_MIRROR_DRY_AT_SPEED", When::Never);
/// The title's two programs for the lamps' shadow masks start no more groups than reach the last square with work (`render/lamp_squares.rs`). The same picture;
/// not by itself until a run has shown what it is worth.
pub(crate) static LAMP_SQUARES: Part = Part::new("lamp_squares", "XIAOHU_NATIVE_PC_LAMP_SQUARES", When::Never);
/// Bit-exact 0-lamp form of `PS_PBR_MATERIAL_STANDARD` (`1cd9bc634417a981`) chosen on the GPU when `tex295` slice 0 has no local lamps
/// (`render/tiled_nolamp.rs`; NVIDIA only). On by itself via `SAVINGS`.
pub(crate) static TILED_NOLAMP: Part = Part::new("tiled_nolamp", "XIAOHU_NATIVE_PC_TILED_NOLAMP", When::Never);
/// Single-pass 16x16 fused lamp shadow-mask reach scan (`shaders/lamp_squares_fast.hlsl`, `render/lamp_squares.rs`): one dispatch and one narrow buffer barrier
/// compute both `HairOnly` and `NoHair` indirect bounds and cache the sibling reach across the back-to-back pair without a second scan, global barrier or state rebuild.
/// Same picture to the bit; off by itself until compiled and measured.
pub(crate) static LAMP_SQUARES_FAST: Part = Part::new("lamp_squares_fast", "XIAOHU_NATIVE_PC_LAMP_SQUARES_FAST", When::Never);
/// At night fewer lamps draw their shadow maps anew in a frame than the title's 16, down to the 12 of its own Low, as long as every lamp near by, every one that
/// moves and every one without a kept map has its own ([`super::lamp_budget`]). Not by itself until a run has shown what it is worth, and pictures that no
/// shadow is missing.
pub(crate) static FEWER_LAMP_MAPS: Part = Part::new("fewer_lamp_maps", "XIAOHU_NATIVE_PC_FEWER_LAMP_MAPS", When::Never);
/// Lamps whose light reaches nothing but what stands behind buildings get no shadow map in that frame, and have it back in the very frame they come into view (engine/lamps_hidden.rs). Off by itself.
pub(crate) static LAMPS_HIDDEN: Part = Part::new("lamps_hidden", "XIAOHU_NATIVE_PC_LAMPS_HIDDEN", When::Never);
/// Outdoors in bright dry daylight (`08:00..16:30`, not raining, `INDOORS < 0.25`) at driving speed (`>= 9 m/s` via V04's shared speed measure), moving lamps skip their dynamic shadow maps and restore on frame 0 when slowing or entering a tunnel (`engine/lamps_hidden.rs`). Off by default.
pub(crate) static DAY_LAMPS_AT_SPEED: Part = Part::new("day_lamps_at_speed", "XIAOHU_NATIVE_PC_DAY_LAMPS_AT_SPEED", When::Never);
/// What the title draws on the processor to know what is hidden is drawn with wider registers ([`super::hidden_wide`]). Not by itself until a run has shown what
/// it is worth.
pub(crate) static HIDDEN_WIDE: Part = Part::new("hidden_wide", "XIAOHU_NATIVE_PC_HIDDEN_WIDE", When::Never);
/// While no effect has solid pieces of its own in the picture, the card does not look for any ([`super::empty_effects`]). Not by itself until a run has shown what it is worth,
/// and that effects look the same.
pub(crate) static EMPTY_EFFECTS: Part = Part::new("empty_effects", "XIAOHU_NATIVE_PC_EMPTY_EFFECTS", When::Never);
/// The title culls a second list of mesh groups in every phase in case the first overflows, which nine in ten never do: that is done only once it does (engine/meshlet_cull_lazy.rs). The same picture. Off by itself.
pub(crate) static MESHLET_CULL_LAZY: Part = Part::new("meshlet_cull_lazy", "XIAOHU_NATIVE_PC_MESHLET_CULL_LAZY", When::Never);
static NOTHING: Part = Part::new("nothing", "XIAOHU_NATIVE_PC_NOTHING", When::Never);

/// Who waits for a lock looks before it reaches ([`super::lock_loop`]). (Bytes that a thread may stand in cannot change while the game runs.) Not by itself,
/// for what [`QUEUE_TURN`] says.
pub(crate) static LOCK_LOOP: Part = Part::new("lock_loop", "XIAOHU_NATIVE_PC_LOCK_LOOP", When::Never);

/// Draws of a frame that are shown the same buffer share one slot of the views' ring (`render/recorder.rs`, `slot_of_cell`). Not by itself until a run has
/// shown the same pictures.
pub(crate) static SAME_VIEWS: Part = Part::new("same_views", "XIAOHU_NATIVE_PC_SAME_VIEWS", When::Never);

/// A draw or a dispatch takes its list without counting that it has it, and looks whether the engine said something before it takes that
/// (`render/recorder.rs`, `lent` and `Inbox::take`): fewer locked instructions, each of which may wait for what was written for the card. Not by itself until
/// a run has shown what it is worth.
pub(crate) static FEWER_LOCKS: Part = Part::new("fewer_locks", "XIAOHU_NATIVE_PC_FEWER_LOCKS", When::Never);

/// Reuses tables across programs with identical table layouts, resolves persistent table words in one load from `Views::told`, hoists table-line kind
/// dispatch, and deduplicates identical built table word rows in the frame (`render/recorder.rs`, `render/views.rs`). Not by itself until a run has shown
/// what it is worth.
pub(crate) static FAST_TABLES: Part = Part::new("fast_tables", "XIAOHU_NATIVE_PC_FAST_TABLES", When::Never);

/// Caches ray-structure lookups per list with a single-lock fallback, skips unchanged vertex/index backing walks and depth-state indirections, avoids
/// duplicate transient constant reads, and skips no-op atomic swaps after write-combined stores (`render/recorder.rs`, `render/structures.rs`, `render/rays.rs`,
/// `render/views.rs`). Not by itself until a run has shown what it is worth.
pub(crate) static FAST_STAGE: Part = Part::new("fast_stage", "XIAOHU_NATIVE_PC_FAST_STAGE", When::Never);

#[cfg(test)]
thread_local! {
    /// Per-thread override for [`FAST_TABLES`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_FAST_TABLES: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Per-thread override for [`FAST_STAGE`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_FAST_STAGE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[inline]
pub(crate) fn fast_tables_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_FAST_TABLES.get() {
        return on;
    }
    FAST_TABLES.on()
}

#[inline]
pub(crate) fn fast_stage_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_FAST_STAGE.get() {
        return on;
    }
    FAST_STAGE.on()
}

/// A mesh draw whose numbers the card reads takes the number of its groups for the number of its commands as well (`render/recorder.rs`, `counts_itself`). By
/// itself; the picture is the same.
pub(crate) static EMPTY_MESH: Part = Part::new("empty_mesh", "XIAOHU_NATIVE_PC_EMPTY_MESH", When::Always);

/// A dispatch whose numbers the card reads does the same with its groups in x (`render/recorder.rs`, `counts_itself`). With rays the title runs a program over
/// each kind of surface they may have hit, and two in three of a frame's some 1,300 such dispatches have nothing to do. Not by itself until a run has shown
/// what it is worth.
pub(crate) static EMPTY_DISPATCH: Part = Part::new("empty_dispatch", "XIAOHU_NATIVE_PC_EMPTY_DISPATCH", When::Never);

/// An indirect draw (`DrawInstanced` or `DrawIndexedInstanced`) whose arguments the card reads (when 4-byte aligned) takes its own
/// `InstanceCount` at byte `+4` (or `VertexCountPerInstance` at `+0` for `VS_Decal`, `5d81780e36bf1a03`) as `ExecuteIndirect`'s command count
/// (`render/empty_draw.rs`, `render/recorder.rs`). Skips ~55 of 64 empty `TiledWeathering` draws, ~145 of 192 empty `TiledLighting` draws, and
/// empty `Octa` imposter draws in the command processor with the same picture to the bit. Off by itself until measured.
pub(crate) static EMPTY_DRAW: Part = Part::new("empty_draw", "XIAOHU_NATIVE_PC_EMPTY_DRAW", When::Never);

/// In a fight cars keep their full detail less far ([`super::car_detail`]). Not by itself: one can see it.
pub(crate) static FIGHT_CARS: Part = Part::new("fight_cars", "XIAOHU_NATIVE_FIGHT_CARS", When::Never);

/// Above 12 metres a second cars keep their full detail less far, where an optimised set shortened the distance already ([`super::car_detail`]): as far as all
/// had it until 4.3.1. By itself.
pub(crate) static CARS_AT_SPEED: Part = Part::new("cars_at_speed", "XIAOHU_NATIVE_CARS_AT_SPEED", When::Always);

/// Above 12 m/s (back below 8 m/s via `render/samplers.rs`; softly eased over 1.5 s; never in Photo Mode, cutscenes or aiming), raises
/// `small_cull_threshold` from the active baseline (default 2) toward `XIAOHU_NATIVE_SMALL_CULL_SPEED_TO` (default 3.5, up to 4.0) via live
/// `When::Now` settings updates (`settings/world_at_speed.rs`). Off by itself until measured.
pub(crate) static SMALL_CULL_AT_SPEED: Part = Part::new("small_cull_at_speed", "XIAOHU_NATIVE_SMALL_CULL_AT_SPEED", When::Never);

/// Above 12 m/s (back below 8 m/s via `render/samplers.rs`; softly eased over 1.5 s; never in Photo Mode, cutscenes or aiming), eases
/// `object_detail_distance` from the active baseline (e.g. 70%) down toward `XIAOHU_NATIVE_DETAIL_SPEED_TO` (default 0.55) via live `When::Now`
/// settings updates (`settings/world_at_speed.rs`). Off by itself until measured.
pub(crate) static DETAIL_AT_SPEED: Part = Part::new("detail_at_speed", "XIAOHU_NATIVE_DETAIL_AT_SPEED", When::Never);

/// Cars drop to simpler models by the lines that are drawn, relative to Series X's 1440 drawn lines ([`super::car_detail`]). Off until measured.
pub(crate) static CARS_BY_DRAWN: Part = Part::new("cars_by_drawn", "XIAOHU_NATIVE_CARS_BY_DRAWN", When::Never);

/// Models step to their next simpler level sooner once their triangles shrink below a drawn pixel ([`super::models_by_pixels`]). Off until measured.
pub(crate) static MODELS_BY_PIXELS: Part = Part::new("models_by_pixels", "XIAOHU_NATIVE_MODELS_BY_PIXELS", When::Never);

/// Models and cars keep full detail in the main picture, but step to simpler levels sooner inside the sun's and lamps' shadow maps ([`super::shadow_simpler`]). Off until measured.
pub(crate) static SHADOW_SIMPLER: Part = Part::new("shadow_simpler", "XIAOHU_NATIVE_SHADOW_SIMPLER", When::Never);

/// Ray-tracing structures use the next simpler model level from a configurable distance on while keeping full detail in the picture ([`super::ray_gather`]). Off until measured.
pub(crate) static RAY_SIMPLER: Part = Part::new("ray_simpler", "XIAOHU_NATIVE_PC_RAY_SIMPLER", When::Never);

/// Groups of plants on bones that cannot come into the picture, however the wind blows, are not drawn (`render/nvidia.rs`, `votes`; NVIDIA alone). Not by
/// itself until a run among many plants has shown what it saves.
pub(crate) static GROUP_VOTE: Part = Part::new("group_vote", "XIAOHU_NATIVE_GROUP_VOTE", When::Never);

/// The ground's plants thin out and end at a distance (`render/nvidia.rs`, `plants_near`; NVIDIA alone). It is seen, so never by itself.
pub(crate) static GRASS_NEAR: Part = Part::new("grass_near", "XIAOHU_NATIVE_GRASS_NEAR", When::Never);

/// Far trees and bushes go without a share of their leaves, and the others grow (`render/nvidia.rs`, `far_leaves`; NVIDIA alone). It is seen, so never by
/// itself.
pub(crate) static FAR_LEAVES: Part = Part::new("far_leaves", "XIAOHU_NATIVE_FAR_LEAVES", When::Never);

/// Rigid (`64ea0f3428db6a24`) and skinned (`6539386abadf88c7`) foliage G-buffer pixel shaders move exact IGN alpha-dither before `pair_halves`,
/// normal/material 16x-AF fetches, TBN, and SpecAA with pre-voxel wave early-out and SM 6.6 2x2-quad early-out (`render/renewed.rs`, `render/recorder.rs`;
/// NVIDIA alone, bit-exact, live-toggleable via `ud[4].y` bit 0). Off by itself until measured.
pub(crate) static LEAF_PIXELS_FAST: Part = Part::new("leaf_pixels_fast", "XIAOHU_NATIVE_PC_LEAF_PIXELS_FAST", When::Never);

/// Rigid (`47ec43235084505f`) and skinned (`b0e293b1b8fa5a77`) trunk G-buffer pixel shaders skip wetness-map and rain-shadow texture fetches on draws
/// where uniform dry parameters guarantee `wet == 0.0f` bit-for-bit (`render/renewed.rs`, `render/recorder.rs`; NVIDIA alone, live-toggleable via
/// `ud[4].y` bit 0). Off by itself until measured.
pub(crate) static TRUNK_DRY_FAST: Part = Part::new("trunk_dry_fast", "XIAOHU_NATIVE_PC_TRUNK_DRY_FAST", When::Never);

/// Rigid (`903776ba469c8bac`) and skinned (`fe660f2d6d57de76`) trunk G-buffer mesh shaders skip
/// branch-hierarchy wind work when `fade == 0.0`, reuse Pass 0 root-trunk sway on static far
/// instances, and broadcast wave-uniform wind-field evaluations (`render/renewed.rs`, `render/recorder.rs`;
/// NVIDIA alone, bit-exact for finite wind, live-toggleable via `ud[4].y` bit 0). Off by itself until built and measured.
pub(crate) static TRUNK_FAR_WIND_FAST: Part = Part::new("trunk_far_wind_fast", "XIAOHU_NATIVE_PC_TRUNK_FAR_WIND_FAST", When::Never);

/// Skinned foliage G-buffer mesh shader (`89a622617919c92a`, 128-thread `OWN`/`OWN_PAIR`) skips skinning
/// and wind for hidden instances (`visBit != 0`), reuses Pass 0 skin matrices when `pBoneBase == cBoneBase`,
/// skips branch-hierarchy wind when `fade == 0.0`, reuses Pass 0 root-trunk sway on static far instances,
/// skips zero-amplitude leaf micro-flutter, and broadcasts wave-uniform wind-field evaluations
/// (`render/renewed.rs`, `render/recorder.rs`; NVIDIA alone, bit-exact for finite wind, live-toggleable
/// via `ud[4].y` bit 0). Off by itself until built and measured.
pub(crate) static LEAF_FAR_WIND_FAST: Part = Part::new("leaf_far_wind_fast", "XIAOHU_NATIVE_PC_LEAF_FAR_WIND_FAST", When::Never);

/// Leaves, fences and nets throw no sun shadow far away (`render/purpose.rs`, `is_far_cutout`; every card). It is seen, so never by itself.
pub(crate) static CUTOUT_SHADOWS_NEAR: Part = Part::new("cutout_shadows_near", "XIAOHU_NATIVE_CUTOUT_SHADOWS_NEAR", When::Never);

/// The far pictures of trees throw no sun shadow into the two far maps of the sun's four, or into none (`render/shadow_rests.rs`; every card). Both are
/// seen, so never by themselves.
pub(crate) static IMPOSTER_SHADOWS_NEAR: Part = Part::new("imposter_shadows_near", "XIAOHU_NATIVE_IMPOSTER_SHADOWS_NEAR", When::Never);
pub(crate) static NO_IMPOSTER_SHADOWS: Part = Part::new("no_imposter_shadows", "XIAOHU_NATIVE_NO_IMPOSTER_SHADOWS", When::Never);

/// The sun's shadows go to maps of half the width only when the title has asked for them for five seconds ([`super::sun_form`]). Not by itself until a run
/// has shown that they jump without it.
pub(crate) static STEADY_SUN_SHADOWS: Part = Part::new("steady_sun_shadows", "XIAOHU_NATIVE_PC_STEADY_SUN_SHADOWS", When::Never);

/// Groups of triangles that this frame's own first depth hides are left out by a closer test behind the title's (`render/nvidia.rs`, `closer`; NVIDIA alone):
/// those of single objects, cars among them, and those of trees, plants and the distant city. Neither by itself until a run has shown what it saves; the second
/// can also miss a leaf the wind takes out of its group's sphere.
pub(crate) static CLOSER_THINGS: Part = Part::new("closer_things", "XIAOHU_NATIVE_SKIP_HIDDEN", When::Never);
pub(crate) static CLOSER_PLANTS: Part = Part::new("closer_plants", "XIAOHU_NATIVE_SKIP_HIDDEN_PLANTS", When::Never);

/// The bounds of the particles' emitters lie in the card's memory and come back (`render/rings.rs`). (Chosen when a buffer is made.)
pub(crate) static RINGS: Part = Part::new("rings", "XIAOHU_NATIVE_PC_RINGS", When::Never);

/// Targets and depth textures are made for the value the engine says it clears them to (`render/textures.rs`). (Most are made once.)
pub(crate) static CLEAR_VALUES: Part = Part::new("clear_values", "XIAOHU_NATIVE_PC_CLEAR_VALUES", When::Always);

/// Anisotropic texture filtering of the engine's dynamic samplers is capped (`render/samplers.rs`; default 4 samples, `XIAOHU_NATIVE_ANISO_CAP_MAX=<0 to 16>`).
/// Off until measured; takes turns in one run without a new pack or pipelines.
pub(crate) static ANISO_CAP: Part = Part::new("aniso_cap", "XIAOHU_NATIVE_ANISO_CAP", When::Never);

/// Material textures with an upscaler are read less fine (`render/samplers.rs`; default +0.5 of a level, `XIAOHU_NATIVE_CALM_MIP_BY=<0 to 1>`), also with ray
/// tracing on. Off until measured; takes turns in one run without a new pack or pipelines.
pub(crate) static CALM_MIP: Part = Part::new("calm_mip", "XIAOHU_NATIVE_CALM_MIP", When::Never);

/// The many samples for surfaces at a slant go only to samplers that read surfaces, all others are as the title asks (`render/samplers.rs`). Off until measured.
pub(crate) static ANISO_SEEN: Part = Part::new("aniso_seen", "XIAOHU_NATIVE_ANISO_SEEN", When::Never);

/// Dynamic samplers keep full anisotropy while standing or moving slowly and drop to `XIAOHU_NATIVE_ANISO_SPEED_MAX` (default 4) at driving speed (`render/samplers.rs`). Off until measured; takes turns live without stalls or a new pack.
pub(crate) static ANISO_AT_SPEED: Part = Part::new("aniso_at_speed", "XIAOHU_NATIVE_ANISO_AT_SPEED", When::Never);

/// Standalone speed-adaptive anisotropy (`render/samplers.rs`): keeps full 16x while standing or walking, and at driving speed (`>= 13 m/s`, back `<= 8 m/s`,
/// guarded in Photo Mode/cutscenes/aiming) caps dynamic surface samplers at `XIAOHU_NATIVE_ANISO_SPEED_FREE_MAX` (default 8) and reverts non-surface samplers
/// to engine-own filtering even when `ANISO_CAP` is off (unless the player set `XIAOHU_NATIVE_ANISO`). On by itself via `SAVINGS` on RTX cards like `ANISO_AT_SPEED`; takes turns live without a new pack.
pub(crate) static ANISO_SPEED_FREE: Part = Part::new("aniso_speed_free", "XIAOHU_NATIVE_ANISO_SPEED_FREE", When::Never);

/// At high or native drawn size (`render/samplers.rs`), keeps non-surface dynamic samplers at the title's own filtering, caps surface anisotropy
/// (`XIAOHU_NATIVE_SAMPLERS_ANISO`, default 8), and at native scale (`>= 95%`, DLAA) softens the engine's `-1.0` upscaler mip bias
/// (`XIAOHU_NATIVE_SAMPLERS_CALM`, default 0.5, keeping `-0.5` so ray-traced glass stays clear). Off by itself; takes turns live without a new pack.
pub(crate) static NATIVE_SAMPLERS: Part = Part::new("native_samplers", "XIAOHU_NATIVE_SAMPLERS", When::Never);

/// While moving fast without ray tracing (camera speed > 12 m/s, off < 8 m/s via V04's speed measure; never in Photo Mode, cutscenes, aiming or standing):
/// runs light caches at 1/3 of frames with `REST_BY_ROOMS`, relaxes rayless probe gathering, volumetric fog and sky prepass (`engine/motion_rest.rs`). Off by default.
pub(crate) static MOTION_REST: Part = Part::new("motion_rest", "XIAOHU_NATIVE_PC_MOTION_REST", When::Never);
/// With ray tracing on alone, while standing completely still (camera move <= 0.015 m/frame, turn <= 0.15 deg/frame, FOV <= 0.05 deg for >= 0.5 s;
/// never in Photo Mode, cutscenes or aiming, and waking on the first frame the camera moves or turns): relaxes light caches (`probe_rest`) to 15 Hz
/// with `REST_BY_ROOMS` doorway-slide tolerance, diffuse GI gathering (`gather_rest`) and volumetric fog (`fog_rest`) to 20 Hz, and sky prepass
/// (`sky_rest`) to 5 of 6 frames while leaving reflections (`mirror_rest`) at 30 Hz and all lamp/room/cut wakeups intact (`engine/motion_rest.rs`). Off by default.
pub(crate) static STILL_REST: Part = Part::new("still_rest", "XIAOHU_NATIVE_PC_STILL_REST", When::Never);

/// Short addresses nobody asks for any more go to others when less than a quarter is left (`render/space.rs`). Without it they are all given out after an hour
/// or so of driving, and from then on views fill the ring: slow, and things are missing. (Above a quarter it does nothing.)
pub(crate) static SECONDS_BACK: Part = Part::new("seconds_back", "XIAOHU_NATIVE_PC_SECONDS_BACK", When::Always);

/// What the processor does not know of the console's is done without an exception ([`super::console_only`]).
pub(crate) static CONSOLE_ONLY: Part = Part::new("console_only", "XIAOHU_NATIVE_PC_CONSOLE_ONLY", When::Always);

/// In phase 15 (`scene, post effects`), leaves out `CS_DepthUpscale` (`render/light.rs`) and runs bloom and the luminance pyramid on alternating
/// two-frame windows (`render/purpose.rs`, `render/recorder.rs`). Off by itself until a run has shown what it saves and how it looks.
pub(crate) static POST_REST: Part = Part::new("post_rest", "XIAOHU_NATIVE_PC_POST_REST", When::Never);
/// How bright the picture is, as a whole and place by place, is measured in two frames of four while the view is steady; what is shown goes on following it in every frame. It wakes at cuts, jumps, fast turns and below 40 frames a second. Off by itself.
pub(crate) static EXPOSURE_REST: Part = Part::new("exposure_rest", "XIAOHU_NATIVE_PC_EXPOSURE_REST", When::Never);
/// Exposure's luminance downsample reads the full-resolution scene directly, skipping the pre-optical-mask `CS_BloomDownsampleKaris` pass that bloom overwrites (`render/exposure_direct.rs`). Off by itself.
pub(crate) static EXPOSURE_DIRECT: Part = Part::new("exposure_direct", "XIAOHU_NATIVE_PC_EXPOSURE_DIRECT", When::Never);

/// In phases 36 (`sky and environment prepass`) and 18 (`reflection map`), the steady programs of the sky rest in two of three frames ([`super::sky_rest`]).
/// Off by itself until jumps of the clock and the weather have shown no fault, and a run what it saves.
pub(crate) static SKY_REST: Part = Part::new("sky_rest", "XIAOHU_NATIVE_PC_SKY_REST", When::Never);
/// With [`SKY_REST`]: lets the steady programs of the sky keep resting on slow frames between 25.5 ms and 40 ms (down to 25 fps) instead of running all
/// twelve passes right on slow or 1%-low frames, keeping every camera, weather, clock, cut and cutscene guard intact ([`super::sky_rest`]). Off by itself
/// until measured.
pub(crate) static SKY_SLOW: Part = Part::new("sky_slow", "XIAOHU_NATIVE_PC_SKY_SLOW", When::Never);

/// The depth is not made as large as the output (`CS_DepthUpscale`, one dispatch over every point of the output; `render/light.rs`, `ENLARGED`): the half of
/// [`POST_REST`] that nobody can see, alone. No program read that depth in 23 whole frames that were written down, with depth of field and blur on. Off by
/// itself until somebody has looked through a scope, at the phone and in photo mode with it.
pub(crate) static ENLARGED_REST: Part = Part::new("enlarged_rest", "XIAOHU_NATIVE_PC_ENLARGED_REST", When::Never);
/// The same where the title copies a lamp's kept map of shadows into the one of this frame (`CS_DepthCopy`): it writes all of it, so what was in there does not
/// have to go to the twin it writes. And each goes there for its own writer, not all of them in front of a list's first command (`render/layouts.rs`,
/// `twins_late`), for only then it is known who writes it. Off by itself until it is measured.
pub(crate) static LAMP_MAPS_WHOLE: Part = Part::new("lamp_maps_whole", "XIAOHU_NATIVE_PC_LAMP_MAPS_WHOLE", When::Never);
/// Where the title copies a whole lamp map of depth with a program (CS_DepthCopy), the card copies it itself, and nothing goes to the twin and back for it (render/layouts.rs, render/recorder.rs). The same picture. Off by itself.
pub(crate) static DEPTH_COPY_DIRECT: Part = Part::new("depth_copy_direct", "XIAOHU_NATIVE_PC_DEPTH_COPY_DIRECT", When::Never);
/// What the depth as large as the output held is not copied to where its program writes it (`CS_DepthUpscale`, `render/layouts.rs`, `made_whole`): that program
/// writes every point, and nobody else ever writes there. Off by itself until it is measured.
pub(crate) static ENLARGED_WHOLE: Part = Part::new("enlarged_whole", "XIAOHU_NATIVE_PC_ENLARGED_WHOLE", When::Never);
/// Where DLSS or FSR makes the picture, the engine does not look for what was hidden a frame ago (`render/history_rest.rs`): only its small smoothed picture for
/// haze and blur asks for that. Off by itself until it is measured and somebody has looked at haze and blur behind what moves.
pub(crate) static HISTORY_REST: Part = Part::new("history_rest", "XIAOHU_NATIVE_PC_HISTORY_REST", When::Never);

/// The blurred picture the interface shows behind the radar is made only where the radar is (`render/backdrop.rs`). Off by itself until it is measured and
/// somebody has looked at the radar's edge and at hints that come up.
pub(crate) static BACKDROP_NEAR: Part = Part::new("backdrop_near", "XIAOHU_NATIVE_PC_BACKDROP_NEAR", When::Never);

/// The engine's colour tables that change nothing are not made anew while they still hold what was written into them (`render/tables_rest.rs`). Off by itself
/// until it is measured and a run has shown the same pictures.
pub(crate) static TABLES_REST: Part = Part::new("tables_rest", "XIAOHU_NATIVE_PC_TABLES_REST", When::Never);

/// Direct O(1) bitmask lookup for `Plan::entries_of` and `StagePlan::halves_of` instead of binary search (`render/plan.rs`). Off by itself until
/// measured.
pub(crate) static SLOT_INDEX: Part = Part::new("slot_index", "XIAOHU_NATIVE_PC_SLOT_INDEX", When::Never);
/// Each thread that records draws remembers which pipeline belongs to which state, in place of asking the title's shared table at every change (render/book.rs, render/engine.rs); forgotten whenever a pipeline is described anew. Off by itself.
pub(crate) static PIPELINE_KEYS: Part = Part::new("pipeline_keys", "XIAOHU_NATIVE_PC_PIPELINE_KEYS", When::Never);

/// Shards `Textures::by_object` across 32 cache-line-padded read-write locks to cut reader-count cache-line bouncing across recording threads
/// (`render/textures.rs`). Off by itself until measured.
pub(crate) static TEX_SHARDS: Part = Part::new("tex_shards", "XIAOHU_NATIVE_PC_TEX_SHARD", When::Never);

/// Preloads creation-order sibling graphics pipelines from disk cache when play draws with a never-before-seen pipeline (`render/kin.rs`). Off by
/// itself until measured.
pub(crate) static SHADER_KIN: Part = Part::new("shader_kin", "XIAOHU_NATIVE_SHADER_KIN", When::Never);

/// What draws came to want at a place of the map is asked for from disk before the camera is there the next time, so that no draw stands for it
/// (`render/by_place.rs`, [`super::camera_place`]). Held off, it asks for nothing and learns on; what it brought stays, so a drive with it and one
/// without tell more than its turns. Off by itself until such drives have shown it.
pub(crate) static PIPELINES_BY_PLACE: Part = Part::new("pipelines_by_place", "XIAOHU_NATIVE_PC_PIPELINES_BY_PLACE", When::Never);

/// While a draw stands for its pipeline, no other is begun ahead, and while somebody plays those are made one at a time (`render/pipelines.rs`, `yielding`):
/// at the driver's lock and Windows' file they hold up the one that is waited for. Off by itself until measured.
pub(crate) static BESIDE_YIELDS: Part = Part::new("beside_yields", "XIAOHU_NATIVE_PC_BESIDE_YIELDS", When::Never);
/// Programs for the card that the game draws with are not put out for mere guesses: what must be there stays, no more than 16 neighbours are asked for around one, and what has a stand-in does not push before the others (render/pipelines.rs, render/programs.rs). Off by itself.
pub(crate) static CALM_PIPELINES: Part = Part::new("calm_pipelines", "XIAOHU_NATIVE_PC_CALM_PIPELINES", When::Never);
/// Keeps what was drawn lately among the programs made ready at the start, notes what is drawn every half minute, and makes ready more of what stands beside a program that was missing, while one thread alone does so in play. Off by itself.
pub(crate) static DRAWN_WARM: Part = Part::new("drawn_warm", "XIAOHU_NATIVE_PC_DRAWN_WARM", When::Never);
/// On PCs with 20 GiB or more of memory where NVIDIA's default 512 MiB shader heap caps live pipelines to 4,096, raises the live cap to 5,632 while
/// bounding startup preload to +512 (under 1 s extra), keeps mid-play neighbour prefetch narrow (`CALM_REACH`), and pauses background pipeline workers
/// for 1.5 s after any foreground miss so clustered draws do not contend on Windows' shader cache lock (`render/pipelines.rs`, `render/programs.rs`). Off by itself.
pub(crate) static PIPELINES_ROOM: Part = Part::new("pipelines_room", "XIAOHU_NATIVE_PC_PIPELINES_ROOM", When::Never);
/// Caps `lead_depth`'s tick lead to `1.85` frame periods and its lean floor to `4.0 ms` so transient CPU or driver bursts cannot ratchet ticks past two
/// frames in flight into the period-3 `Word::wait` (`asleep until the card was so far`) sawtooth (`render/lead_depth.rs`). Off by itself.
pub(crate) static LEAD_EVEN: Part = Part::new("lead_even", "XIAOHU_NATIVE_PC_LEAD_EVEN", When::Never);
/// Tightens `lead_depth` when the card is the limit: phase-smoothes the cadence anchor against alternating GPU frames, trims the pre-arrival cushion
/// (`1.5 -> 0.6 ms`), scales the lean stand target mildly with frame period (up to `0.30 ms`), caps `floor` at `2.5 ms` and `lead` at
/// `min(1.80 * period, period + first_way + 3.5 ms)`, and shrinks the high-res waitable-timer spin tail (`500 -> 150 us`) (`render/lead_depth.rs`).
/// Same picture. Off by itself.
pub(crate) static LEAD_SHORT: Part = Part::new("lead_short", "XIAOHU_NATIVE_PC_LEAD_SHORT", When::Never);
/// Above twelve processors, switches job workers from `30 us` busy-looking to sleeping at once while the card holds ticks back (`>= 4.5 ms` pre-tick wait,
/// resuming immediately below `2.0 ms`), cutting GPU-bound CPU use and heat without losing fps (`engine/jobs.rs`). Same picture. Off by itself.
pub(crate) static GPU_BOUND_REST: Part = Part::new("gpu_bound_rest", "XIAOHU_NATIVE_PC_GPU_BOUND_REST", When::Never);

/// Uses AVX-512F (with AVX2 fallback) for shadow-buffer comparison in `render/changed.rs`. Off by itself until measured.
pub(crate) static CHANGED_AVX512: Part = Part::new("changed_avx512", "XIAOHU_NATIVE_PC_AVX512", When::Never);

/// Moves periodic renderer reports (`State::say` and `State::limits`) off `frame_ends` onto the `pc-report` thread (`render/hooks.rs`). Off by itself until
/// measured.
pub(crate) static REPORT_APART: Part = Part::new("report_apart", "XIAOHU_NATIVE_PC_REPORT_APART", When::Never);

/// Allocates contiguous tiles within one heap for multi-granule buffers and coalesces contiguous `Space::write` copies (`render/space.rs`). Off by itself
/// until measured.
pub(crate) static CONTIGUOUS_TILES: Part = Part::new("contiguous_tiles", "XIAOHU_NATIVE_PC_CONTIGUOUS_TILES", When::Never);

/// Writes transient ring views to the shader-visible descriptor heap alone, backfilling the plain heap lazily only if a run copies from the slot
/// (`render/views.rs`, `render/recorder.rs`). Off by itself until measured.
pub(crate) static RING_SEEN_ONLY: Part = Part::new("ring_seen_only", "XIAOHU_NATIVE_PC_RING_SEEN_ONLY", When::Never);

/// Coalesces back-to-back `ExecuteCommandLists` submissions on each queue until a wait, write, signal, present, idle drain, or batch cap
/// (`render/submit.rs`, `render/objects.rs`). Off by itself until measured.
pub(crate) static SUBMIT_BATCH: Part = Part::new("submit_batch", "XIAOHU_NATIVE_PC_SUBMIT_BATCH", When::Never);

/// Records [`crate::render::recorder::Recorder::aside`] passes (DLSS/FSR/XeSS and our own compute passes) inside the already-open
/// graphics command list instead of closing before and after, eliminating 2 list boundaries per aside call (`render/recorder.rs`,
/// `render/layouts.rs`). Same picture. Off by itself until measured.
pub(crate) static ASIDE_INLINE: Part = Part::new("aside_inline", "XIAOHU_NATIVE_PC_ASIDE_INLINE", When::Never);

/// Keeps what the archives give most often unpacked in memory (`system/hot_rpf.rs`), and lets what is asked for seldom go first. Held off, nothing is given
/// out of it, but it is filled all the same. Off by itself until measured.
pub(crate) static RPF_OFTEN: Part = Part::new("rpf_often", "XIAOHU_NATIVE_PC_RPF_OFTEN", When::Never);

/// A texture the title writes again and again takes over the card's object of one like it that is over with, instead of a new one each time
/// (`render/files_card.rs`, `Spare`). Off by itself until measured.
pub(crate) static TEXTURES_AGAIN: Part = Part::new("textures_again", "XIAOHU_NATIVE_PC_TEXTURES_AGAIN", When::Never);
/// A texture that the card has already is shown at once, without an empty list for the copy queue, another thread's wake-up and a second look under the books' lock (render/files_card.rs, render/files.rs). Off by itself.
pub(crate) static FOUND_DIRECT: Part = Part::new("found_direct", "XIAOHU_NATIVE_PC_FOUND_DIRECT", When::Never);

/// The shift and the stride of a view go to the card's two lists only where the slot had others before (`render/views.rs`, `list`). Each such word is a
/// write into the card's memory, past the processor's cache, that the next locked instruction waits for; and most slots are given what they had. Off by
/// itself until measured, by the processor's time and not the frame's.
pub(crate) static LISTS_ONCE: Part = Part::new("lists_once", "XIAOHU_NATIVE_PC_LISTS_ONCE", When::Never);

/// Buffer views that draws describe themselves keep a slot from frame to frame, found again by what they show (`render/kept_views.rs`), in place of a
/// slot of the ring that is written for each draw. Not by itself until a run has shown the same pictures and what it is worth.
pub(crate) static KEPT_VIEWS: Part = Part::new("kept_views", "XIAOHU_NATIVE_PC_KEPT_VIEWS", When::Never);

/// Multi-view descriptor runs of persistent slots keep their copied run from frame to frame across all recorders, validated by per-slot
/// descriptor revisions (`render/kept_runs.rs`, `render/views.rs`, `render/recorder.rs`). Off by itself until a driving run shows what it saves.
pub(crate) static KEPT_RUNS: Part = Part::new("kept_runs", "XIAOHU_NATIVE_PC_KEPT_RUNS", When::Never);

/// Within one open list, when a non-ready descriptor table is rebuilt, unchanged non-persistent buffer and constant entries keep their resolved
/// `Cell` and ring slot after verifying the 32-byte record and live GPU VA (`render/recorder.rs`). Off by itself until a driving run shows what it saves.
pub(crate) static KEEP_TABLE_CELLS: Part = Part::new("keep_table_cells", "XIAOHU_NATIVE_PC_KEEP_TABLE_CELLS", When::Never);

/// While the PC is short of memory, what is streamed for the card and has a copy there leaves the game's working set: each chunk once, and none that came in
/// the last minute and a half (`system/doubles.rs`). Off by itself until measured.
pub(crate) static COLD_DOUBLES: Part = Part::new("cold_doubles", "XIAOHU_NATIVE_PC_COLD_DOUBLES", When::Never);

/// Of a frame's last recording jobs, those that would end it behind the lighting go ahead of their turn too, as soon as they need not stand in their middle
/// ([`super::order`]). Off by itself until measured: one that goes ahead takes spare blocks of the engine's memory, which the lighting may want.
pub(crate) static TAIL_FIRST: Part = Part::new("tail_first", "XIAOHU_NATIVE_PC_TAIL_FIRST", When::Never);

/// Recording jobs of 1 ms and more across the whole frame go ahead of their turn once they can run without standing, with up to `threads - 2` threads ahead,
/// a wider balance gate, skipping an unready head of the ring, and a spare-block floor ([`super::order`]). Same picture. Off by itself until measured.
pub(crate) static EARLY_LONG: Part = Part::new("early_long", "XIAOHU_NATIVE_PC_EARLY_LONG", When::Never);

/// Half of the blocks for commands that the places behind a frame's first job have are spare ones, for whichever recording job asks first
/// ([`super::wide_spare`]): here the long jobs go ahead of their turn, and those live on spare ones. Off by itself until measured: a job near the front can
/// find them gone.
pub(crate) static WIDE_SPARE: Part = Part::new("wide_spare", "XIAOHU_NATIVE_PC_WIDE_SPARE", When::Never);

/// The process stands above the programs of normal priority (`system/priority.rs`, after pull request 30). Its switch takes words of its own (`auto`, `above`,
/// `high`), so that file reads it, and nobody asks [`Part::wanted`] here; held off, the class is normal. Off by itself until a run beside busy programs has
/// shown what it is worth in this engine.
pub(crate) static PROCESS_PRIORITY: Part = Part::new("process_priority", "XIAOHU_NATIVE_PROCESS_PRIORITY", When::Never);

/// With it, where the player chose no DLSS model, the card has one model lighter than by itself: E for K, K for M, as with the word `faster` in the row
/// "DLSS model" (`render/dlss.rs`, `chosen_or`). It is a question in our own code, so it takes turns without anything put in place; both models are kept
/// while it does. The picture is softer where things move, so it is the player's to choose and never there by itself.
pub(crate) static DLSS_LIGHTER: Part = Part::new("dlss_lighter", "XIAOHU_NATIVE_DLSS_LIGHTER", When::Never);

/// With it, where the player chose no Ray Reconstruction preset, tries the lighter model (`Preset A`, falling back to `Preset D` then the library's own
/// choice if refused; `render/rr.rs`, `render/dlss.rs`), as with `lighter` in F1 > Ray Reconstruction preset. Both features are kept while taking turns.
/// Off by itself until timed and visually checked.
pub(crate) static RR_LIGHTER: Part = Part::new("rr_lighter", "XIAOHU_NATIVE_RR_LIGHTER", When::Never);

/// Bit-exact leaner scheduling of our own Ray Reconstruction pre-passes (`render/rr.rs`, `render/rr/objects.rs`, `render/rr/light.rs`, `render/rr/energy.rs`):
/// replaces six full-GPU `SYNC_ALL + RT_AS` global barriers with targeted compute buffer UAV barriers, batches texture transitions, skips dead object-pairing
/// dispatches when there is no prior frame or hit buffer, and overlaps independent passes in waves. Bit-identical inputs to NGX; off by itself until timed.
pub(crate) static RR_OWN_LEAN: Part = Part::new("rr_own_lean", "XIAOHU_NATIVE_RR_OWN_LEAN", When::Never);

/// With ray tracing the light around is evened out with that round it in its first six frames, not in the first alone: where a car has just been there is dark
/// grain on the road else (`render/young_light.rs`). It is seen, and costs the card something in turns. Not by itself until films and a run have shown it.
pub(crate) static YOUNG_LIGHT: Part = Part::new("young_light", "XIAOHU_NATIVE_YOUNG_LIGHT", When::Never);

/// While the 112-job serial graph between two frames runs (`engine/gap.rs`, `engine/jobs.rs`), all recording threads stand idle, so the engine's workers
/// stay awake longer (`250 us`) to avoid kernel wake-ups between interdependent jobs. Off by itself until measured.
pub(crate) static GAP_AWAKE: Part = Part::new("gap_awake", "XIAOHU_NATIVE_PC_GAP_AWAKE", When::Never);

/// Per-queue deduplication of `Mapper::waits_for_mappings` (`render/mapper.rs`, `render/submit.rs`): skips redundant `ID3D12CommandQueue::Wait` calls when the
/// same command queue has already waited for at least that mapping fence value. Bit-exact (D3D12 queues execute waits in FIFO order).
pub(crate) static MAPPER_DEDUP: Part = Part::new("mapper_dedup", "XIAOHU_NATIVE_PC_MAPPER_DEDUP", When::Never);

/// While recording threads actively record a frame (`engine/order.rs::GATE`), throttles the engine's 13 spinning job workers
/// (`1..=3` active recorders: `<= 10 us`, `<= 2` lookers; `>= 4` active recorders: sleep at once) so idle workers stop stealing cores and
/// SMT siblings from short recording jobs, while leaving full `30 us` looking intact during simulation and the inter-frame gap
/// (`engine/jobs.rs`, `engine/order.rs`). Same picture.
pub(crate) static WORKERS_YIELD_RECORD: Part = Part::new("workers_yield_record", "XIAOHU_NATIVE_PC_WORKERS_YIELD_RECORD", When::Never);

/// Per-draw recording fast paths (`render/recorder.rs`): returns immediately from `barriers_for` when no inbox or engine barrier waits (~90% of
/// calls), caches raw scissor inputs `(viewport, raw_scissor)` to skip `engine::scissor` and `RSSetScissorRects` on identical draws, and caches
/// raw index/vertex buffer headers `(raw_addr, count, stride[, place])` to skip `title_address`/`Space::va`/`reach` lookups on repeated binds. Bit-exact.
pub(crate) static DRAW_FAST_STATE: Part = Part::new("draw_fast_state", "XIAOHU_NATIVE_PC_DRAW_FAST_STATE", When::Never);

/// Leaner view & ready-table hot path (`render/space.rs`, `render/views.rs`, `render/places.rs`): fuses `Space::buffer_place` (one lookup instead
/// of four per buffer view), avoids WC-draining `LOCK XCHG` (`short_of.swap`/`told.swap`) when unchanged, and checks `Places::already_borrows`
/// lock-free before acquiring `Places::making` on unchanged ready-table copies. Bit-exact; on by itself for all cards via `SAVINGS`.
pub(crate) static RECORD_LEAN: Part = Part::new("record_lean", "XIAOHU_NATIVE_PC_RECORD_LEAN", When::Never);

/// Tightens lean `lead_depth` when the card stands (`render/lead_depth.rs`): trims the intentional lean stand budget (`0.15 -> 0.04 ms`),
/// flexes `OWN_CAP` (`1.0 -> 1.15`) only when `floor > 0.5 ms` (leaving smooth scenes at `1.0`), and preserves `floor` across brief
/// CPU-pinched bursts while the card is actively standing. Bit-exact; on by itself on RTX cards ([`SAVINGS`]), not with generated pictures.
pub(crate) static LEAD_TIGHT: Part = Part::new("lead_tight", "XIAOHU_NATIVE_PC_LEAD_TIGHT", When::Never);

#[cfg(test)]
thread_local! {
    /// Per-thread override for [`KEPT_VIEWS`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_KEPT_VIEWS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Per-thread override for [`KEPT_RUNS`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_KEPT_RUNS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Per-thread override for [`KEEP_TABLE_CELLS`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_KEEP_TABLE_CELLS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// As that, for [`CACHED_SLOTS`].
    pub(crate) static TEST_CACHED_SLOTS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Per-thread override for [`LISTS_ONCE`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_LISTS_ONCE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Per-thread override for [`CONTIGUOUS_TILES`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_CONTIGUOUS_TILES: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Per-thread override for [`RING_SEEN_ONLY`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_RING_SEEN_ONLY: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Per-thread override for [`SUBMIT_BATCH`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_SUBMIT_BATCH: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Per-thread override for [`MAPPER_DEDUP`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_MAPPER_DEDUP: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Per-thread override for [`ASIDE_INLINE`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_ASIDE_INLINE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Per-thread override for [`TEXTURES_AGAIN`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_TEXTURES_AGAIN: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Per-thread override for [`DRAW_FAST_STATE`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_DRAW_FAST_STATE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Per-thread override for [`RECORD_LEAN`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_RECORD_LEAN: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Per-thread override for [`LEAD_TIGHT`] in unit tests (`None`: follow the switch).
    pub(crate) static TEST_LEAD_TIGHT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[inline]
pub(crate) fn draw_fast_state_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_DRAW_FAST_STATE.get() {
        return on;
    }
    DRAW_FAST_STATE.on()
}

#[inline]
pub(crate) fn record_lean_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_RECORD_LEAN.get() {
        return on;
    }
    RECORD_LEAN.on()
}

#[inline]
pub(crate) fn lead_tight_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_LEAD_TIGHT.get() {
        return on;
    }
    LEAD_TIGHT.on()
}

#[inline]
pub(crate) fn textures_again_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_TEXTURES_AGAIN.get() {
        return on;
    }
    TEXTURES_AGAIN.on()
}

#[inline]
pub(crate) fn report_apart_on() -> bool {
    REPORT_APART.on()
}

#[inline]
pub(crate) fn contiguous_tiles_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_CONTIGUOUS_TILES.get() {
        return on;
    }
    CONTIGUOUS_TILES.on()
}

#[inline]
pub(crate) fn ring_seen_only_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_RING_SEEN_ONLY.get() {
        return on;
    }
    RING_SEEN_ONLY.on()
}

#[inline]
pub(crate) fn submit_batch_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_SUBMIT_BATCH.get() {
        return on;
    }
    SUBMIT_BATCH.on()
}

#[inline]
pub(crate) fn mapper_dedup_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_MAPPER_DEDUP.get() {
        return on;
    }
    MAPPER_DEDUP.on()
}

#[inline]
pub(crate) fn aside_inline_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ASIDE_INLINE.get() {
        return on;
    }
    ASIDE_INLINE.on()
}

/// Whether [`LISTS_ONCE`] is put in place: asked once, when the views are made (it costs 8 MiB of memory).
pub(crate) fn lists_once_wanted() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_LISTS_ONCE.get() {
        return on;
    }
    LISTS_ONCE.wanted()
}

#[inline]
pub(crate) fn lists_once_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_LISTS_ONCE.get() {
        return on;
    }
    LISTS_ONCE.on()
}

/// Whether [`KEPT_VIEWS`] is put in place: asked once, when the views are made (its places are taken from the ring's blocks).
pub(crate) fn kept_views_wanted() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_KEPT_VIEWS.get() {
        return on;
    }
    KEPT_VIEWS.wanted()
}

#[inline]
pub(crate) fn kept_views_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_KEPT_VIEWS.get() {
        return on;
    }
    KEPT_VIEWS.on()
}

/// Whether [`KEPT_RUNS`] is put in place: asked once, when the views are made (its places are taken from the ring's blocks).
pub(crate) fn kept_runs_wanted() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_KEPT_RUNS.get() {
        return on;
    }
    KEPT_RUNS.wanted()
}

#[inline]
pub(crate) fn kept_runs_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_KEPT_RUNS.get() {
        return on;
    }
    KEPT_RUNS.on()
}

#[inline]
pub(crate) fn keep_table_cells_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_KEEP_TABLE_CELLS.get() {
        return on;
    }
    KEEP_TABLE_CELLS.on()
}

/// Whether [`CACHED_SLOTS`] is on now.
#[inline]
pub(crate) fn cached_slots_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_CACHED_SLOTS.get() {
        return on;
    }
    CACHED_SLOTS.on()
}

/// Those that can take turns.
static PARTS: [&Part; 282] = [
    &RAY_REST, &HITS_REST, &ESTIMATE_SHARED, &REFLECT_ROOM, &REFLECT_SKY, &GLASS_SEES, &ROOM_CONTRAST, &SKY_LIGHT, &SKY_GUARD, &SKY_SHADE, &SKY_WITH_REST, &ROOM_SHINE, &AIR_LAMPS, &RAY_AHEAD,
    &FAR_LIT,
    &ROOM_BY_SIGHT, &ROOM_GRAINS, &LOCAL_COVER,
    &RAY_GATHER, &WAKES, &FEW_LOOK, &FEW_AWAKE, &LOOK_FREE, &LOOK_RESTS, &FAST_CORES, &OWN_CORE, &WORLD_JOBS, &KEEP_YIELD, &QUEUE_TURN, &SCRIBE, &PORTER, &CHANGED_BYTES,
    &EXACT_WAITS, &COMPUTE_WAITS, &RAY_BUILDS_FAST, &ONE_WAIT, &FEWER_CHANGES, &DISCARDS, &ROWS_ASKED, &WRITES_THROUGH, &SECOND_QUEUE, &SUN_TILED_QUEUE, &LISTS_OVER_NOTES, &WAITS_SPARED, &FG_PASS, &FG_SHOW,
    &FG_SLEEPS, &FG_SHARPEN_LAST, &FG_OWN_WAITS, &SAME_VIEWS, &BODY_DETAIL, &BODY_BY_SCREEN, &BODY_JOINTS, &BODY_LOOKS, &BODY_COUNTS, &BODY_CROWD, &FIGHT_CARS, &WATER_REST, &CLOSER_THINGS,
    &CROWD_BODIES,
    &BODY_AT_SPEED,
    &CLOSER_PLANTS, &GRASS_NEAR, &GROUP_VOTE, &FAR_LEAVES, &LEAF_PIXELS_FAST, &TRUNK_DRY_FAST, &TRUNK_FAR_WIND_FAST, &LEAF_FAR_WIND_FAST, &PROBE_REST, &GI_CHECK_REST, &GATHER_REST, &MIRROR_REST, &WAVE_REST, &FOG_REST, &FOG_DRIVE, &FOG_DAY_REST, &FOG_CARRY_FAST, &FOG_NATIVE_CAP, &CUTOUT_SHADOWS_NEAR,
    &IMPOSTER_SHADOWS_NEAR, &NO_IMPOSTER_SHADOWS,
    &STEADY_SUN_SHADOWS, &SHADOW_SHARPNESS, &FINE_HAIR, &CALM_REFLECTIONS, &LIGHT_BEHIND, &TEXTURE_WAITS, &NOTHING, &FEWER_LOCKS, &FAST_TABLES, &FAST_STAGE,
    &EMPTY_MESH, &CARS_BY_DRAWN, &MODELS_BY_PIXELS, &SHADOW_SIMPLER, &RAY_SIMPLER, &HIDDEN_WIDE, &EMPTY_EFFECTS, &ANISO_CAP, &CALM_MIP, &POST_REST, &SKY_REST, &SLOT_INDEX, &TEX_SHARDS, &SHADER_KIN,
    &CHANGED_AVX512, &REPORT_APART, &CONTIGUOUS_TILES, &RING_SEEN_ONLY, &SUBMIT_BATCH, &ASIDE_INLINE, &RPF_OFTEN, &TEXTURES_AGAIN, &NOTED_SLOTS, &LASTING_WATCH, &LISTS_ONCE, &KEPT_VIEWS, &KEPT_RUNS, &KEEP_TABLE_CELLS, &RAY_LENGTHS_KEPT, &RAY_FAR_BEAT, &RAY_REFIT_CULL, &RAY_STILL_TRACE, &EMPTY_DISPATCH, &EMPTY_DRAW, &COLD_DOUBLES, &TAIL_FIRST, &EARLY_LONG, &FULL_PC, &FAR_BEAT, &FAR_RATES,
    &SHORT_FIRST,
    &STREAM_YIELD,
    &ANISO_SEEN,
    &ANISO_AT_SPEED,
    &WIDE_SPARE,
    &PUDDLE_REST,
    &BEATS_APART,
    &PIPELINES_BY_PLACE,
    &BESIDE_YIELDS,
    &PROCESS_PRIORITY,
    &FOG_REST_RAYLESS,
    &QUEUE_MORE_4, &QUEUE_MORE_8, &QUEUE_MORE_200, &QUEUE_MORE_8000, &QUEUE_MORE_400,
    &REST_WALK,
    &SMOKE_LIGHT, &REST_TURN, &REST_SLOW, &REST_SLOW_LESS, &REST_SLOW_EVEN, &REST_BY_ROOMS,
    &ENLARGED_REST,
    &ENLARGED_WHOLE,
    &LAMP_MAPS_WHOLE,
    &CASCADE_REST, &CASCADE_REST_FAST, &CASCADE_REST_STILL, &CASCADE_SPEED, &CASCADE_RAYS_REST, &FEWER_LAMP_MAPS, &PROBES_16,
    &SUN_CHEQUERED,
    &SUN_EVERY_OTHER,
    &SUN_CHEQUERED_LEAN,
    &MATERIAL_MASKS_LEAN,
    &PROJ_DECAL_FAST,
    &ALPHA_BLUR_FAST,
    &CULL_READS, &SMALL_MESHLETS,
    &LAMP_SQUARES,
    &TILED_NOLAMP,
    &LAMP_SQUARES_FAST,
    &SORTS_REST, &SHINE_ONCE, &ESTIMATE_HALF, &ESTIMATE_QUICK, &ESTIMATE_HIER, &ESTIMATE_RAISE_FAST,
    &HALF_GATHER_RAYLESS,
    &GATHER_REST_RAYLESS, &GATHER_DRIVE, &GATHER_PACE, &MIRROR_REST_RAYLESS, &MIRROR_DRIVE, &MIRROR_TURN, &MIRROR_WIDE, &MIRROR_RESOLVE_FAST, &MIRROR_REST_DEAD, &PROBES_SLOW, &ESTIMATE_REST, &REST_LEAN,
    &DLSS_LIGHTER,
    &RR_LIGHTER,
    &RR_OWN_LEAN,
    &WRITTEN_LATE,
    &WRITTEN_NAMED,
    &OWN_LEAD,
    &MIN_QUEUE,
    &UNMARKED,
    &COARSER_FROM_CARD,
    &HISTORY_REST,
    &BACKDROP_NEAR,
    &TABLES_REST,
    &MENU_CARD_LINE,
    &FEWER_CLOCKS,
    &TWIN_PLANES, &TWIN_ANEW, &MASKS_WHOLE, &TWIN_PLANES_LATE,
    &YOUNG_LIGHT,
    &GAP_AWAKE, &RAYLESS_REFL, &LAMPS_HIDDEN, &DEPTH_COPY_DIRECT, &EXPOSURE_REST, &EXPOSURE_DIRECT, &BEATS_EVEN, &BEATS_BALANCE, &SUN_PROP_CULL, &WATER_FAR, &ALPHA_GI_REST, &FG_FINE_SLEEP, &PROBES_SHINE, &FACE_REACH, &CALM_PIPELINES, &RANK_CACHE, &CACHED_SLOTS, &FOUND_DIRECT, &PIPELINE_KEYS, &WATER_HIDDEN, &GRASS_DEPTH, &MESHLET_CULL_LAZY, &WATER_CALM, &DRAWN_WARM, &PIPELINES_ROOM, &LEAD_EVEN, &LEAD_SHORT, &GPU_BOUND_REST,
    &PUDDLE_AT_SPEED,
    &MOTION_REST,
    &STILL_REST,
    &CARS_AT_SPEED,
    &SMALL_PARTS_AT_SPEED,
    &MIRROR_DECALS_AT_SPEED,
    &DAY_LAMPS_AT_SPEED,
    &FACES_AT_SPEED,
    &SMALL_CULL_AT_SPEED,
    &DETAIL_AT_SPEED,
    &POST_AT_SPEED,
    &MIRROR_DRY_AT_SPEED,
    &TREES_AT_SPEED,
    &REFL_RAYS,
    &ALPHA_GI_RAYS,
    &RESTED_HIT_BINS,
    &NATIVE_SAMPLERS,
    &SKY_SLOW,
    &GI_CACHE_SPREAD,
    &GATHER_1440_REST,
    &SHADER_BINS_FAST,
    &GATHER_QUARTER,
    &GATHER_REST_DEAD,
    &GATHER_WIDE_REST,
    &GATHER_ACTIVE_FAST,
    &GATHER_REST_RR,
    &FOG_KEEP_WAKE,
    &FACES_OFFSCREEN,
    &FOG_DRIVE_OUTDOORS,
    &ANISO_SPEED_FREE,
    &SPATIAL_FILTER_FAST,
    &BENT_CONES_FAST,
    &EVAL_RAYS_FAST,
    &GI_BARRIERS,
    &BILATERAL_GRID_FAST,
    &MAPPER_DEDUP,
    &WORKERS_YIELD_RECORD,
    &DRAW_FAST_STATE,
    &RECORD_LEAN,
    &LEAD_TIGHT,
];

// ---------------------------------------------------------------------------
// The turns.
// ---------------------------------------------------------------------------

/// So many parts can take turns in one run, and so many pairs of a row and its opposite there are.
const MOST: usize = 11;
const PAIRS: usize = 12;
const ROW: [bool; MOST] = {
    let (y, n) = (true, false);
    [y, y, n, y, y, y, n, n, n, y, n]
};
/// The frames at the beginning of a turn that do not count: several are under way at once, each still in the form it began with.
const SETTLES: u32 = 12;
/// Longer is no frame but a menu, a film or a loading screen.
const NO_FRAME: Duration = Duration::from_millis(250);
/// The frames at the end of a turn whose lists do not count for the card's time of it either: one that is begun in them may be open still when the parts
/// change, and would be half of each form.
const BEFORE: u32 = 2;

/// Whether part `part` is on in the first half of pair `pair`: the table's row, moved on by one each time, and a last one with none.
const fn on(pair: usize, part: usize) -> bool {
    pair < PAIRS - 1 && ROW[(part + pair * 5) % MOST]
}

/// What was asked for: the words, and how many frames a turn has.
#[derive(Debug, PartialEq)]
struct Asked<'a> {
    words: Vec<&'a str>,
    frames: u32,
}

fn asked(text: &str) -> Option<Asked<'_>> {
    let (words, frames) = text.split_once(':').map_or((text, Ok(60)), |(words, frames)| (words, frames.trim().parse()));
    let words: Vec<_> = words.split(',').map(str::trim).filter(|word| !word.is_empty()).collect();
    let frames = frames.ok().filter(|n| (2 * SETTLES..=6000).contains(n))?;
    let twice = words.iter().enumerate().any(|(n, word)| words[..n].contains(word));
    (!words.is_empty() && words.len() <= MOST && !twice).then_some(Asked { words, frames })
}

/// Those that take turns, and how long each of these is.
fn those() -> &'static (Vec<&'static Part>, u32) {
    static THOSE: OnceLock<(Vec<&'static Part>, u32)> = OnceLock::new();
    THOSE.get_or_init(|| {
        let Ok(text) = std::env::var("XIAOHU_NATIVE_PC_PARTS") else { return (Vec::new(), 0) };
        let find = |word: &&str| PARTS.into_iter().find(|part| part.word == *word);
        match asked(&text).and_then(|a| Some((a.words.iter().map(find).collect::<Option<Vec<_>>>()?, a.frames))) {
            Some(those) => those,
            None => {
                let all: Vec<_> = PARTS.iter().map(|part| part.word).collect();
                tracing::warn!("the engine: XIAOHU_NATIVE_PC_PARTS={text} says nothing: up to {MOST} of {all:?}, with commas between them, and perhaps :<frames>");
                (Vec::new(), 0)
            }
        }
    })
}

/// `XIAOHU_NATIVE_RT_FASTER=1`, the row "More fps with ray tracing" of F1 (off by itself): [`PROBE_REST`], [`GATHER_REST`] and [`MIRROR_REST`] together, from the
/// next start on. What a switch of their own says goes first. With Ray Reconstruction, which wants the rays of every frame, only the first does anything.
const RT_FASTER: &str = "XIAOHU_NATIVE_RT_FASTER";

/// Whether the part with this switch is one of the three and can be there. `steps`: the programs of the light around are the ones written by hand; `calm`: what
/// is mirrored is held in a longer history of ours. Either runs a program of its own where one of the three needs the pack's, so that one stays away.
fn is_rt_faster(switch: &str, steps: bool, calm: bool) -> bool {
    [(PROBE_REST.switch, true), (GATHER_REST.switch, !steps), (MIRROR_REST.switch, !calm)].contains(&(switch, true))
}

/// Whether that one word asks for the part with this switch. (Nothing is kept of it: other parts ask before the menu's file has said the word.)
fn rt_faster(switch: &str) -> bool {
    use xiaohu_native_core::switch::on;
    let by_another = crate::render::faster_rays::asks(RT_FASTER);
    if !is_rt_faster(switch, false, false) || !(on(RT_FASTER) || by_another) {
        return false;
    }
    // (In two pieces: that switch comes into the tree with its programs, and into the list of all switches with them.)
    let steps = on(concat!("XIAOHU_NATIVE_", "STEPS_BY_HAND"));
    let calm = on(CALM_REFLECTIONS.switch) || takes_turns(CALM_REFLECTIONS.word);
    let there = is_rt_faster(switch, steps, calm);
    let word = if by_another { crate::render::faster_rays::SWITCH } else { RT_FASTER };
    tracing::info!("the engine: {switch} is {} ({word}=1)", if there { "asked for" } else { "left out, for another program of ours runs in its place" });
    there
}

/// `XIAOHU_NATIVE_RT_OFF_LOOK=1` (off by itself): [`ROOM_CONTRAST`], [`REFLECT_ROOM`], [`GLASS_SEES`] and [`AIR_LAMPS`] together, for rooms and
/// reflections without ray tracing. [`SKY_LIGHT`] and [`REFLECT_SKY`] stay off, so roofs and bridges do not take the open sky's light. What a switch of
/// their own says goes first; with ray tracing on none of the four runs.
const RT_OFF_LOOK: &str = "XIAOHU_NATIVE_RT_OFF_LOOK";

/// Whether the part with this switch is one of the four for rooms and reflections without rays.
fn is_rt_off_look(switch: &str) -> bool {
    [ROOM_CONTRAST.switch, REFLECT_ROOM.switch, GLASS_SEES.switch, AIR_LAMPS.switch].contains(&switch)
}

/// Whether that one word asks for the part with this switch.
fn rt_off_look(switch: &str) -> bool {
    if !is_rt_off_look(switch) || !xiaohu_native_core::switch::on(RT_OFF_LOOK) {
        return false;
    }
    tracing::info!("the engine: {switch} is asked for ({RT_OFF_LOOK}=1)");
    true
}

/// `XIAOHU_NATIVE_RAYLESS_LIGHT=1`, the row "Better light without ray tracing" of F1: [`GLASS_SEES`], [`REFLECT_SKY`], [`SKY_LIGHT`] and [`SKY_GUARD`] together,
/// from the next start on: windows reflect what the screen shows and the sky beyond it, shade under the open sky keeps the sky's light, and under a roof that
/// light is held down. What a switch of their own says goes first, so each can be held off alone; with ray tracing on none of them is asked.
pub(crate) const RAYLESS_LIGHT: &str = "XIAOHU_NATIVE_RAYLESS_LIGHT";

/// Whether that row is on where nobody chose. Not yet: under a house on stilts the sky's light was too bright and too blue against rays (1 Jan 2027), which is
/// what [`SKY_GUARD`] is for, and nobody has seen a picture with that one.
pub(crate) const RAYLESS_LIGHT_BY_ITSELF: bool = false;

/// Whether the part with this switch is one of the four for light without rays.
fn is_rayless_light(switch: &str) -> bool {
    [GLASS_SEES.switch, REFLECT_SKY.switch, SKY_LIGHT.switch, SKY_GUARD.switch].contains(&switch)
}

/// Whether that one word asks for the part with this switch.
fn rayless_light(switch: &str) -> bool {
    if !is_rayless_light(switch) || !xiaohu_native_core::switch::on(RAYLESS_LIGHT) {
        return false;
    }
    tracing::info!("the engine: {switch} is asked for ({RAYLESS_LIGHT}=1)");
    true
}

/// `XIAOHU_NATIVE_RAYLESS_LEAN` ([`SAME`] on by itself on every card without rays, [`NEARLY`] on an RTX alone, [`RAYLESS_LEAN_BY_ITSELF`]; `0`: off;
/// `1`: [`NEARLY`] on every card of NVIDIA's too): without ray tracing, the counterpart of what "Faster ray tracing" gives a start with rays. Two kinds:
/// [`SAME`] and [`NEARLY`]; `=same` asks for the first alone. What a switch
/// of their own says goes first; it counts from the next start on, and with ray tracing on none of them is asked for.
const RAYLESS_LEAN: &str = "XIAOHU_NATIVE_RAYLESS_LEAN";

/// The same picture for less: nothing is shaded or sorted for hits, for there are none, and what the picture is like is asked once.
static SAME: [&Part; 3] = [&HITS_REST, &SORTS_REST, &SHINE_ONCE];
/// Nearly the same picture: our own light is worked out for four pixels at once, and the title's probes, whose light ours goes over, and what solid things
/// mirror are traced 30 times a second. What can be seen is shine that is a frame old.
///
/// Measured in turns on 1 January 2027 (RTX 4070, 1488x832 drawn, a car park; ms of the card, give or take 0.013): the light around 0.438, `hits_rest` with
/// `sorts_rest` 0.149, `shine_once` 0.072, the mirrored 0.065, `estimate_shared` 0.057. Two stay out: [`HALF_GATHER_RAYLESS`] (0.047; with the light at rest
/// it may tell a room from the open a quarter of a second late) and [`ESTIMATE_HALF`] (0.032; it does not stop while the view turns, and may waver there).
static NEARLY: [&Part; 5] = [&ESTIMATE_SHARED, &GATHER_REST, &GATHER_REST_RAYLESS, &MIRROR_REST, &MIRROR_REST_RAYLESS];

/// Whether that is so where nobody says the word, without rays (`SAME` on every card, `NEARLY` on an RTX alone). **`false` takes it back**: then it is for who asks.
const RAYLESS_LEAN_BY_ITSELF: bool = true;

/// Which of the two kinds a word of that switch asks for on `card` (`[nvidia, rtx, rays]`).
/// Without rays, [`SAME`] is on by itself on every card (and off with `=0`); [`NEARLY`] stays on an RTX by itself and on NVIDIA's cards with `=1`.
fn lean_asks(said: Option<&str>, by_itself: bool, [nvidia, rtx, rays]: [bool; 3]) -> [bool; 2] {
    if rays {
        return [false; 2];
    }
    match said.map(|said| said.trim().to_ascii_lowercase()).as_deref() {
        None => [by_itself, by_itself && rtx],
        Some("same") => [true, false],
        Some("1" | "on" | "true" | "yes") => [true, nvidia],
        _ => [false; 2],
    }
}

/// Whether `asked` has the part with this switch in it. `steps`, `calm`: see [`is_rt_faster`], for the two parts both words name.
fn is_rayless_lean(switch: &str, asked: [bool; 2], steps: bool, calm: bool) -> bool {
    let of = |parts: &[&Part]| parts.iter().any(|part| part.switch == switch);
    let away = steps && switch == GATHER_REST.switch || calm && switch == MIRROR_REST.switch;
    asked[0] && of(&SAME) || asked[1] && of(&NEARLY) && !away
}

/// Whether that word, said or by itself, asks for the parts that leave the picture the same: then nothing is shaded for hits in this run.
pub(crate) fn lean_without_rays() -> bool {
    let Some(card) = crate::render::faster_rays::card_and_rays() else {
        return false;
    };
    lean_asks(std::env::var(RAYLESS_LEAN).ok().as_deref(), RAYLESS_LEAN_BY_ITSELF, card)[0]
}

/// Whether that one word asks for the part with this switch.
fn rayless_lean(switch: &str) -> bool {
    use xiaohu_native_core::switch::on;
    if !is_rayless_lean(switch, [true; 2], false, false) {
        return false;
    }
    let Some(card) = crate::render::faster_rays::card_and_rays() else {
        return false;
    };
    // (It brings a program of ours, which has run on an RTX alone: elsewhere it is for who asks.)
    if switch == SHINE_ONCE.switch && !card[1] && std::env::var_os(RAYLESS_LEAN).is_none() {
        return false;
    }
    let steps = on(concat!("XIAOHU_NATIVE_", "STEPS_BY_HAND"));
    let calm = on(CALM_REFLECTIONS.switch) || takes_turns(CALM_REFLECTIONS.word);
    let asked = lean_asks(std::env::var(RAYLESS_LEAN).ok().as_deref(), RAYLESS_LEAN_BY_ITSELF, card);
    if !is_rayless_lean(switch, asked, steps, calm) {
        return false;
    }
    tracing::info!("the engine: {switch} is asked for, as ray tracing is off ({RAYLESS_LEAN}=0: not; =same: only what leaves the picture the same)");
    true
}

/// Cards a 4.3.2 saving is on by itself on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cards {
    /// RTX 20, 30, 40 and 50 (what was measured on an RTX 4070, or needs an RTX pack or stand-in layout).
    Rtx,
    /// Every card of NVIDIA's (no pack or stand-in layout of its own; stays off on AMD and Intel).
    Nvidia,
    /// Every card (only pure CPU omits or plain D3D12 copies/tracking in our own renderer: no pack, no stand-in layout, no wave intrinsics).
    All,
}

/// Ray states a 4.3.2 saving is on by itself in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum States {
    /// Without ray tracing alone.
    Rayless,
    /// With ray tracing alone.
    Rays,
    /// Both with ray tracing and without.
    Always,
}

#[derive(Clone, Copy)]
enum SavingOf {
    Part(&'static Part),
    Switch(&'static str),
}

/// One saving of 4.3.2 that comes by itself where nobody chose: its switch, which cards and which ray states.
/// **Strike a line from [`SAVINGS`] to keep that saving off in 4.3.2**: nothing else has to change.
#[derive(Clone, Copy)]
pub(crate) struct Saving {
    of: SavingOf,
    pub(crate) cards: Cards,
    pub(crate) states: States,
}

impl Saving {
    pub(crate) fn switch(self) -> &'static str {
        match self.of {
            SavingOf::Part(part) => part.switch,
            SavingOf::Switch(switch) => switch,
        }
    }
}

/// `XIAOHU_NATIVE_SAVINGS` (on by itself on the cards and in the states [`SAVINGS`] says, [`SAVINGS_BY_ITSELF`]; `0`: takes all of them back; `1`: asks
/// for every one whose state fits on NVIDIA's cards, and for `Cards::All` ones on AMD and Intel). Every switch of its own goes first (`=0` takes that one back, `=1` turns it on).
pub(crate) const SAVINGS_SWITCH: &str = "XIAOHU_NATIVE_SAVINGS";

/// Whether [`SAVINGS`] are on where nobody says the word. **`false` takes all of them back**: then they are for who asks.
pub(crate) const SAVINGS_BY_ITSELF: bool = true;

/// The one list of 4.3.2's savings. Strike any line that loses a measure, a stutter drive or the blind test.
#[rustfmt::skip]
pub(crate) static SAVINGS: &[Saving] = &[
    // Without ray tracing alone:
    Saving { of: SavingOf::Part(&ESTIMATE_HIER),                        cards: Cards::Rtx,    states: States::Rayless },
    Saving { of: SavingOf::Part(&PROBE_REST),                           cards: Cards::All,    states: States::Rayless },
    Saving { of: SavingOf::Part(&PROBES_SHINE),                         cards: Cards::Rtx,    states: States::Rayless },
    Saving { of: SavingOf::Part(&FOG_REST_RAYLESS),                     cards: Cards::Rtx,    states: States::Rayless },
    Saving { of: SavingOf::Switch(crate::render::faster_rays::RAYLESS), cards: Cards::Rtx,    states: States::Rayless },
    // (Nothing of these was measured on a card that is no RTX: there they stay with who asks. The ones that are on everywhere only leave
    // work of the processor's and the title's own programs out, and bring no program of ours to a card that has not run it. 2 January 2027.)
    // (CLOSER_PLANTS stays Rayless: `v1-rlive` T21 measured +0.023 ms with rays ON, and wind gusts can sway leaves past `mad(r, 1.05, 0.25)`.)
    Saving { of: SavingOf::Part(&CLOSER_PLANTS),                        cards: Cards::Rtx,    states: States::Rayless },
    Saving { of: SavingOf::Part(&PUDDLE_REST),                          cards: Cards::All,    states: States::Always },
    Saving { of: SavingOf::Part(&TWIN_PLANES),                          cards: Cards::All,    states: States::Always },
    Saving { of: SavingOf::Part(&ENLARGED_REST),                        cards: Cards::All,    states: States::Always },
    Saving { of: SavingOf::Part(&SUN_CHEQUERED),                        cards: Cards::Rtx,    states: States::Always },
    Saving { of: SavingOf::Part(&SKY_REST),                             cards: Cards::Rtx,    states: States::Always },
    Saving { of: SavingOf::Part(&DEPTH_COPY_DIRECT),                    cards: Cards::All,    states: States::Always },
    Saving { of: SavingOf::Part(&BEATS_EVEN),                           cards: Cards::All,    states: States::Always },
    Saving { of: SavingOf::Part(&CALM_PIPELINES),                       cards: Cards::All,    states: States::Always },
    Saving { of: SavingOf::Part(&BESIDE_YIELDS),                        cards: Cards::All,    states: States::Always },
    Saving { of: SavingOf::Part(&DRAWN_WARM),                           cards: Cards::All,    states: States::Always },
    // At speed alone (above 12 to 13 m/s, `render/samplers.rs`), and what the processor has less to do by (2 January 2027, city at 25 m/s):
    Saving { of: SavingOf::Part(&MOTION_REST),                   cards: Cards::Rtx,    states: States::Always },
    Saving { of: SavingOf::Part(&MIRROR_DRIVE),                  cards: Cards::Rtx,    states: States::Always },
    Saving { of: SavingOf::Part(&GATHER_DRIVE),                  cards: Cards::Rtx,    states: States::Always },
    Saving { of: SavingOf::Part(&ANISO_AT_SPEED),                cards: Cards::Rtx,    states: States::Always },
    Saving { of: SavingOf::Part(&ANISO_SPEED_FREE),              cards: Cards::Rtx,    states: States::Always },
    Saving { of: SavingOf::Part(&PUDDLE_AT_SPEED),               cards: Cards::Rtx,    states: States::Always },
    Saving { of: SavingOf::Part(&BODY_AT_SPEED),                 cards: Cards::Rtx,    states: States::Always },
    // Disocclusion search unused by DLSS/FSR (131-frame audit; cut/pause guarded, hardware UAV clear):
    Saving { of: SavingOf::Part(&HISTORY_REST),                  cards: Cards::Rtx,    states: States::Always },
    // At speed alone (above 12 to 13 m/s, `render/samplers.rs`), and what the processor has less to do by (2 January 2027, city at 25 m/s):
    Saving { of: SavingOf::Part(&FOG_DRIVE),                     cards: Cards::Rtx,    states: States::Always },
    Saving { of: SavingOf::Part(&GATHER_PACE),                   cards: Cards::Rtx,    states: States::Always },
    Saving { of: SavingOf::Part(&MIRROR_TURN),                   cards: Cards::Rtx,    states: States::Always },
    Saving { of: SavingOf::Part(&REST_SLOW_EVEN),                cards: Cards::Rtx,    states: States::Always },
    // 4.3.3 bit-exact and verified defaults:
    // Pure CPU / D3D12 omits (no custom shaders, no Wave32, no NVAPI, no AMD compiler wake):
    Saving { of: SavingOf::Part(&EMPTY_DRAW),                    cards: Cards::All,    states: States::Always },
    Saving { of: SavingOf::Part(&LISTS_OVER_NOTES),              cards: Cards::All,    states: States::Always },
    Saving { of: SavingOf::Part(&FACES_OFFSCREEN),               cards: Cards::All,    states: States::Always },
    // Bit-exact queue waits and depth-twin copy elisions:
    Saving { of: SavingOf::Part(&WAITS_SPARED),                  cards: Cards::All,    states: States::Always },
    Saving { of: SavingOf::Part(&TWIN_PLANES_LATE),              cards: Cards::All,    states: States::Always },
    Saving { of: SavingOf::Part(&ENLARGED_WHOLE),                cards: Cards::All,    states: States::Always },
    // Bit-exact NVIDIA-pack / Turing+ Wave32 shaders (RTX 20-50 and GTX 16; off on Radeon/Intel to keep COMPILER_GUARD & Wave32 rules):
    Saving { of: SavingOf::Part(&PROJ_DECAL_FAST),               cards: Cards::Nvidia, states: States::Always },
    Saving { of: SavingOf::Part(&LEAF_PIXELS_FAST),              cards: Cards::Nvidia, states: States::Always },
    Saving { of: SavingOf::Part(&TRUNK_DRY_FAST),                cards: Cards::Nvidia, states: States::Always },
    // Bit-exact far-wind and wave-uniform trunk mesh shaders (`903776ba`, `fe660f2d`, all 4 DXILs compiled):
    Saving { of: SavingOf::Part(&TRUNK_FAR_WIND_FAST),           cards: Cards::Nvidia, states: States::Always },
    Saving { of: SavingOf::Part(&LAMP_SQUARES_FAST),             cards: Cards::Nvidia, states: States::Always },
    Saving { of: SavingOf::Part(&MATERIAL_MASKS_LEAN),           cards: Cards::Nvidia, states: States::Always },
    Saving { of: SavingOf::Part(&MASKS_WHOLE),                   cards: Cards::Nvidia, states: States::Always },
    // (SHADER_BINS_FAST stays off by itself until measured.)
    Saving { of: SavingOf::Part(&TILED_NOLAMP),                  cards: Cards::Nvidia, states: States::Always },
    // Paired with RTX-only SAVINGS (`SUN_CHEQUERED` and `FOG_DRIVE`; `SUN_TILED_QUEUE` stays off: global `ACTIVE_SLOT` is cleared by sibling recording threads before reveal):
    Saving { of: SavingOf::Part(&SUN_CHEQUERED_LEAN),            cards: Cards::Rtx,    states: States::Always },
    Saving { of: SavingOf::Part(&FOG_DRIVE_OUTDOORS),            cards: Cards::Rtx,    states: States::Always },
    // Bit-exact ray structures, rested hit-bins, and dead rested GI passes (`GI_BARRIERS` stays off: 1-hop `DISJOINT_PAIRS` deferral can reorder transitive `X -> next` memory waits):
    Saving { of: SavingOf::Part(&RESTED_HIT_BINS),               cards: Cards::All,    states: States::Rays },
    Saving { of: SavingOf::Part(&GATHER_REST_DEAD),              cards: Cards::All,    states: States::Rays },
    // (RAY_STILL_TRACE stays off: caused 0.7 to 1.6 s freezes ~17 times/hour in testing, 8 of 16 runs vs 0 of 29 without.)
    Saving { of: SavingOf::Part(&RAY_BUILDS_FAST),               cards: Cards::Rtx,    states: States::Rays },
    // Bit-exact reflection savings:
    Saving { of: SavingOf::Part(&MIRROR_RESOLVE_FAST),           cards: Cards::Rtx,    states: States::Always },
    Saving { of: SavingOf::Part(&MIRROR_REST_DEAD),              cards: Cards::All,    states: States::Always },
    // Post-DLSS savings (1704x960 -> 2560x1440):
    // (`BACKDROP_NEAR` stays off: 1-2 frames of stale frozen blur behind newly opened hints/wheels and `in_the_corner` does not bound expanded minimap width;
    //  `EXPOSURE_DIRECT` stays off: skipping 13-tap Karis downsample drops firefly suppression and undersamples >85% of full-res HDR pixels.)
    // Lossless Wave32 NVIDIA-pack stand-in for CS_ComputeLuminanceBilateralGrid (`fd46520032208bed`):
    Saving { of: SavingOf::Part(&BILATERAL_GRID_FAST),           cards: Cards::Nvidia, states: States::Always },
    // Bit-exact and zero-picture-change G-buffer defaults:
    // Pure CPU / D3D12 omits and non-surface dynamic sampler revert (no custom shaders, no Wave32, no NVAPI):
    Saving { of: SavingOf::Part(&MESHLET_CULL_LAZY),                         cards: Cards::All,    states: States::Always },
    // Bit-exact render-target cast narrowing (`widen()` copies live texels via CopyResource, hands over Tracker UAV layout, re-binds all persistent slots, preserves `share()`, and skips row-major `in_place` targets):
    // (NARROW_CASTS stays off by itself until measured and verified in a long run.)
    // (ANISO_SEEN stays off: rejected in earlier measurement.)
    // Bit-exact NVIDIA-pack 16-bit pair packing for cars & people (keeps translated ground grass) + unread mesh output trim:
    // (PAIR_PACK_ACTORS stays off: rejected in earlier measurement.)
    Saving { of: SavingOf::Switch(crate::render::nvidia::MESH_TRIM_SWITCH),  cards: Cards::Nvidia, states: States::Always },
    // Bit-exact processor-side pacing, scheduling, buffer-copy offload, and queue-wait / timestamp trimming:
    // LEAD_EVEN stays off by itself: 1.85 * period starved frame pacing at 70+ fps (capped 298/300 frames, stood 0.35 -> 1.82 ms, 73.4 -> 69.3 fps).
    Saving { of: SavingOf::Part(&SHORT_FIRST),                   cards: Cards::All,    states: States::Always },
    Saving { of: SavingOf::Part(&RANK_CACHE),                    cards: Cards::All,    states: States::Always },
    // The card stands less between two frames (`render/lead_depth.rs`; not with generated pictures):
    Saving { of: SavingOf::Part(&LEAD_TIGHT),                    cards: Cards::Rtx,    states: States::Always },
    // LOOK_FREE stays off by itself on >12-thread CPUs: FULL_UNDER=1.5 / FREE_FROM=4.0 latches workers to sleep-at-once
    // (288-300/300 frames under background compile, 120-156/300 even at 0 ms/s), collapsing job finds 1065 -> 65/f and
    // lengthening the engine tick by +1.1 to +2.7 ms (rq-a1/c1 70.5-70.8 fps, rk-def 74.2 vs 4.3.2 75.5-76.1 fps).
    // (PORTER stays off: rejected in earlier measurement.)
    Saving { of: SavingOf::Part(&FEWER_CLOCKS),                  cards: Cards::All,    states: States::Always },
    Saving { of: SavingOf::Part(&MAPPER_DEDUP),                  cards: Cards::All,    states: States::Always },
    // Bit-exact recording, descriptor-table/run caching, buffer-copy diffing, and recording-aware worker yielding:
    // (KEEP_TABLE_CELLS stays off: could bind a wrong texture and showed no measured gain.)
    // (PIPELINE_KEYS stays off: unfixed UAF/ABA wrong-pipeline races across `KeyBook` and `Described::Drop` in `recorder.rs`.)
    // (RING_SEEN_ONLY stays off: has a known data race and showed no measured gain.)
    // (KEPT_RUNS stays off: could bind a wrong texture and showed no measured gain.)
    // (CHANGED_BYTES stays off: has a known data race and showed no measured gain.)
    // (CHANGED_AVX512 & LOOK_RESTS stay off: measured slower (+0.16 +- 0.14 ms and +0.05 +- 0.06 ms).)
    // Bounced light at 1704x960 and native widths:
    // (`GATHER_WIDE_REST`: outer 48/64 px rings require strict same-surface + planar midpoint continuity, and CPU budget
    //  stays strictly 31 px unless moving >=9 m/s or turning smoothly fast; kept off by itself until verified in blind pairs;
    //  `GI_CHECK_REST` stays off: only runs with rays ON where `PROBE_REST` is Rayless, so `watch_sky`/`whole_changes` never wakes `ShadeVerify` on dynamic lamps at 10 Hz.)
    Saving { of: SavingOf::Part(&GATHER_ACTIVE_FAST),            cards: Cards::Nvidia, states: States::Rays },
    // Mended `ASIDE_INLINE` (external upscalers isolated via `aside_alone`, deferred tracker re-entry, OM unbind) and
    // `ALPHA_BLUR_FAST` (NaN-proof `load_weighted`/`karis_accept_weight`, exact Mip-4 UV parity, `raw_shifts` validation):
    // (ASIDE_INLINE stays off in 4.3.3: 0.02 ms gain does not justify running external upscalers inline.)
    Saving { of: SavingOf::Part(&ALPHA_BLUR_FAST),               cards: Cards::Nvidia, states: States::Always },
    // Far sun-shadow cascade 3 rest (40..160 m trees/imposters/buildings) with rays ON alone (`cascade_rest.rs` self-gates on `finds_with_rays()` + stock `+0x980666`; Photo Mode, cutscene, clock, and movement guarded):
    // (CASCADE_RAYS_REST stays off until visually verified: CASCADE_REST caused moving cars to flicker.)
    // Bit-exact zero-VRAM CPU recording & scheduler savings for whole draw distance:
    // (In paired testing the 14-part bundle lost 1.4 fps because CACHED_SLOTS caused 48k-80k false-positive 64 KiB retries per 300 frames,
    //  doubling the frames' data copy time from 0.94 to 1.60 ms/f (peak 3.40 ms) and saturating PCIe WC buffers, while KEPT_VIEWS had 0/17.5M hits,
    //  LISTS_ONCE polled an 8 MiB table, and WORKERS_YIELD_RECORD bounced global atomics under look_free::full(). Those stay off; only the two
    //  proven high-impact reducers SAME_VIEWS (-2,088 buffer views/f) and FAST_TABLES (-29,629 WC table words/f) return, paired with EARLY_LONG
    //  and RECORD_LEAN.)
    // (EARLY_LONG: off by itself until measured.)
    // (RECORD_LEAN: off by itself until measured.)
    // (SAME_VIEWS: off by itself until measured.)
    // (FAST_TABLES: off by itself until measured.)
    // Keep `FOG_CARRY_FAST` off until barrier closing and a driving smoke test pass on GPU.
];

/// Whether a word of [`SAVINGS_SWITCH`] asks for [`SAVINGS`]. `None` or empty: follow `by_itself`.
fn savings_asks(said: Option<&str>, by_itself: bool) -> bool {
    match said.map(|said| said.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") => by_itself,
        Some("1" | "on" | "true" | "yes") => true,
        _ => false,
    }
}

/// Whether `switch` is in [`SAVINGS`] and allowed for `card` (`[nvidia, rtx, rays]`) with [`SAVINGS_SWITCH`] set to `said`.
fn is_saving(switch: &str, said: Option<&str>, by_itself: bool, [nvidia, rtx, rays]: [bool; 3]) -> bool {
    let Some(entry) = SAVINGS.iter().find(|entry| entry.switch() == switch) else {
        return false;
    };
    let state_fits = match entry.states {
        States::Rayless => !rays,
        States::Rays => rays,
        States::Always => true,
    };
    if !state_fits || (!nvidia && entry.cards != Cards::All) {
        return false;
    }
    let card_fits = match entry.cards {
        Cards::Rtx => rtx,
        Cards::Nvidia => nvidia,
        Cards::All => true,
    };
    savings_asks(said, by_itself && card_fits)
}

/// Whether [`SAVINGS`] asks for `switch` on this PC (silent: callers check `switch`'s own variable first).
pub(crate) fn saving_asked(switch: &str) -> bool {
    if !SAVINGS.iter().any(|entry| entry.switch() == switch) {
        return false;
    }
    let Some(card) = crate::render::faster_rays::card_and_rays() else {
        return false;
    };
    is_saving(switch, std::env::var(SAVINGS_SWITCH).ok().as_deref(), SAVINGS_BY_ITSELF, card)
}

/// Whether [`SAVINGS`] asks for the part with this switch, logging once when it does.
fn savings(switch: &str) -> bool {
    if !saving_asked(switch) {
        return false;
    }
    tracing::info!("the engine: {switch} is asked for by itself ({SAVINGS_SWITCH}=0: none; {switch}=0: not this one)");
    true
}

/// Whether the part with this switch is [`ESTIMATE_QUICK`], which is there by itself on `nvidias` cards: the same light for less, and only those have been
/// measured.
fn is_estimate_quick_by_itself(switch: &str, nvidias: impl FnOnce() -> bool) -> bool {
    switch == ESTIMATE_QUICK.switch && nvidias()
}

fn estimate_quick_by_itself(switch: &str) -> bool {
    is_estimate_quick_by_itself(switch, crate::render::is_nvidias)
}

/// Whether [`HISTORY_REST`] is there by itself on NVIDIA's cards. Not yet: `true` once somebody has looked at haze and blur behind what moves, and just after a
/// jump to another place. (Measured on an RTX 4070, 1 Jan 2027: 0.115 ms less in its own passes, give or take 0.01.)
const HISTORY_REST_BY_ITSELF: bool = false;

/// Whether the part with this switch is that one, on a card it is for. What its own switch says goes first.
fn history_rest_by_itself(switch: &str) -> bool {
    HISTORY_REST_BY_ITSELF && switch == HISTORY_REST.switch && crate::render::is_nvidias()
}

/// `XIAOHU_NATIVE_AFTER_PICTURE=1` (off by itself): what the engine does for nothing, or nearly so, behind the lit picture is left out: [`HISTORY_REST`],
/// [`BACKDROP_NEAR`] and [`ENLARGED_REST`] together, from the next start on. What a switch of their own says goes first, and each can take turns alone. Not
/// [`TABLES_REST`], which is for its own switch alone: who else writes a table twice in one list is not noticed, and colours could be wrong for 64 frames.
const AFTER_PICTURE: &str = "XIAOHU_NATIVE_AFTER_PICTURE";

/// Whether the part with this switch is one of the three behind the picture.
fn is_after_picture(switch: &str) -> bool {
    [HISTORY_REST.switch, BACKDROP_NEAR.switch, ENLARGED_REST.switch].contains(&switch)
}

/// Whether that one word asks for the part with this switch.
fn after_picture(switch: &str) -> bool {
    if !is_after_picture(switch) || !xiaohu_native_core::switch::on(AFTER_PICTURE) {
        return false;
    }
    tracing::info!("the engine: {switch} is asked for ({AFTER_PICTURE}=1)");
    true
}

/// Whether the part with this switch is one of the pixel-bounded distance parts driven by `XIAOHU_NATIVE_TINY_SOONER`.
fn is_tiny_sooner(switch: &str) -> bool {
    [MODELS_BY_PIXELS.switch, SMALL_MESHLETS.switch].contains(&switch)
}

/// Whether `XIAOHU_NATIVE_TINY_SOONER` asks for the part with this switch. Each part's own switch (`=0`) goes first.
fn tiny_sooner(switch: &str) -> bool {
    if !is_tiny_sooner(switch) || crate::settings::optimised::tiny_plan().is_none() {
        return false;
    }
    tracing::info!("the engine: {switch} is asked for ({})", crate::settings::optimised::TINY_SOONER);
    true
}

fn takes_turns(word: &str) -> bool {
    those().0.iter().any(|part| part.word == word)
}

/// A scene holds a part off, or lets it go on: two pictures of one moment then differ by that part alone. Only for one that this run has in place (its switch
/// says 1), and where none take turns, for these would not leave it so.
pub(crate) fn hold(word: &str, on: bool) -> Result<(), String> {
    let part = PARTS.into_iter().find(|part| part.word == word).ok_or_else(|| format!("no part is called `{word}`"))?;
    if !those().0.is_empty() {
        return Err("parts take turns in this run (XIAOHU_NATIVE_PC_PARTS)".into());
    }
    hold_this(part, on)
}

/// Parts that Photo Mode itself put on hold, so closing Photo Mode never re-enables a part that [`hold`] already held off.
static PHOTO_HELD: Mutex<Vec<&'static Part>> = Mutex::new(Vec::new());

/// Parts held off while Photo Mode is open: every live picture-affecting saving that can change from one frame to the next.
const PHOTO_PARTS: &[&Part] = &[
    &DLSS_LIGHTER, &RR_LIGHTER, &CASCADE_REST, &CASCADE_REST_FAST, &CASCADE_REST_STILL, &CASCADE_SPEED, &CASCADE_RAYS_REST, &SKY_REST, &SKY_SLOW, &FOG_REST, &FOG_REST_RAYLESS, &FOG_DRIVE, &FOG_DAY_REST,
    &GATHER_REST, &GATHER_REST_RAYLESS, &GATHER_DRIVE, &GATHER_PACE, &MIRROR_REST, &MIRROR_REST_RAYLESS, &MIRROR_DRIVE, &ESTIMATE_SHARED, &ESTIMATE_HALF, &HALF_GATHER_RAYLESS,
    &ESTIMATE_HIER, &ESTIMATE_REST, &PROBE_REST, &GI_CHECK_REST, &PROBES_SLOW, &EXPOSURE_REST, &EXPOSURE_DIRECT, &ALPHA_GI_REST, &POST_REST, &HISTORY_REST, &BACKDROP_NEAR,
    &CLOSER_THINGS, &CLOSER_PLANTS, &GRASS_DEPTH, &GRASS_NEAR, &FAR_LEAVES, &FACE_REACH, &ENLARGED_REST, &LAMPS_HIDDEN, &FEWER_LAMP_MAPS,
    &WATER_REST, &WATER_FAR, &WATER_HIDDEN, &WATER_CALM, &WAVE_REST, &PUDDLE_REST, &SUN_PROP_CULL, &CUTOUT_SHADOWS_NEAR, &IMPOSTER_SHADOWS_NEAR,
    &NO_IMPOSTER_SHADOWS, &SHADOW_SHARPNESS, &MODELS_BY_PIXELS, &SMALL_MESHLETS, &REST_LEAN, &ANISO_AT_SPEED,
    &BODY_AT_SPEED,
    &PUDDLE_AT_SPEED,
    &MOTION_REST,
    &STILL_REST,
    &CARS_AT_SPEED,
    &SMALL_PARTS_AT_SPEED,
    &MIRROR_DECALS_AT_SPEED,
    &DAY_LAMPS_AT_SPEED,
    &FACES_AT_SPEED,
    &SHADOW_SIMPLER,
    &RAY_SIMPLER,
    &SMALL_CULL_AT_SPEED,
    &DETAIL_AT_SPEED,
    &POST_AT_SPEED,
    &MIRROR_DRY_AT_SPEED,
    &TREES_AT_SPEED,
    &SKY_WITH_REST,
    &WAITS_SPARED,
    &ALPHA_GI_RAYS,
    &REFL_RAYS,
    &MIRROR_TURN,
    &SKY_SHADE,
    &RAY_STILL_TRACE,
    &RAY_REFIT_CULL,
    &RESTED_HIT_BINS,
    &MASKS_WHOLE,
    &TWIN_PLANES_LATE,
    &SUN_EVERY_OTHER,
    &NATIVE_SAMPLERS,
    &MIRROR_WIDE,
    &GI_CACHE_SPREAD,
    &GATHER_1440_REST,
    &GATHER_QUARTER,
    &GATHER_WIDE_REST,
    &GATHER_REST_RR,
    &REST_SLOW_EVEN,
    &SUN_TILED_QUEUE,
    &FOG_KEEP_WAKE,
    &FACES_OFFSCREEN,
    &FOG_DRIVE_OUTDOORS,
    &ANISO_SPEED_FREE,
    &BILATERAL_GRID_FAST,
];

/// While Photo Mode is open the parts of "Extra fps" that can change from one frame to the next rest: a photo is for the picture and not for its frames. (Not the
/// samples and levels of textures, which are written for a whole run, nor what is far away, which the title sets up as it starts.) Nothing where parts take turns.
pub(crate) fn rest_for_a_photo(open: bool) {
    if !those().0.is_empty() {
        return;
    }
    let mut held = PHOTO_HELD.lock().unwrap_or_else(PoisonError::into_inner);
    if open {
        for part in PHOTO_PARTS.iter().copied().filter(|part| part.is_in_place()) {
            if part.held.compare_exchange(false, true, Relaxed, Relaxed).is_ok() {
                held.push(part);
            }
        }
    } else {
        for part in held.drain(..) {
            part.held.store(false, Relaxed);
        }
    }
    drop(held);
    super::shadow_sharpness::follow();
    super::refl_rays::sync();
}

fn hold_this(part: &Part, on: bool) -> Result<(), String> {
    if !part.is_in_place() {
        return Err(format!("it is not in place in this run ({}=1?)", part.switch));
    }
    part.held.store(!on, Relaxed);
    super::shadow_sharpness::follow();
    super::refl_rays::sync();
    Ok(())
}

/// How many frames took so many tenths of a millisecond, with a part and without it.
type Times = [[u32; 2048]; 2];

struct Turns {
    /// The frame, counted from the first one of the world's.
    frame: u32,
    /// Of the turn under way: how many frames count, and how long they took (milliseconds).
    count: u32,
    sum: f64,
    /// Of the pair under way, the first half's mean; none: it had no frame that counts.
    first: Option<f64>,
    /// For each pair of the round under way, by how much its first half was longer than its second.
    pairs: [Option<f64>; PAIRS],
    /// Of all whole rounds: for each part by how many milliseconds the frames were longer with it, added up, and the same squared.
    rounds: u32,
    longer: [[f64; 2]; MOST],
    times: Vec<Times>,
}

/// A frame's place: the pair, whether it is its second half, and which frame of the turn.
fn place(frame: u32, frames: u32) -> (usize, bool, u32) {
    let turn = frame / frames;
    (turn as usize / 2 % PAIRS, turn % 2 == 1, frame % frames)
}

impl Turns {
    fn new(parts: usize) -> Turns {
        Turns { frame: 0, count: 0, sum: 0.0, first: None, pairs: [None; PAIRS], rounds: 0, longer: [[0.0; 2]; MOST], times: vec![[[0; 2048]; 2]; parts] }
    }

    /// Whether part `part` is on in the frame that is under way.
    fn on(&self, part: usize, frames: u32) -> bool {
        let (pair, second, _) = place(self.frame, frames);
        on(pair, part) != second
    }

    /// The turn that a list begun in the frame under way counts for in the card's time: none while a turn settles, and none just before it ends.
    fn for_the_card(&self, frames: u32) -> Option<u32> {
        (SETTLES..frames.saturating_sub(BEFORE)).contains(&(self.frame % frames)).then_some(self.frame / frames)
    }

    /// A frame was shown that took so long, in turns of `frames`.
    fn one(&mut self, took: Duration, frames: u32) {
        let (pair, second, at) = place(self.frame, frames);
        if at >= SETTLES && took < NO_FRAME {
            let ms = took.as_secs_f64() * 1000.0;
            self.count += 1;
            self.sum += ms;
            for part in 0..self.times.len() {
                let on = self.on(part, frames);
                self.times[part][usize::from(on)][((ms * 10.0) as usize).min(2047)] += 1;
            }
        }
        if at + 1 == frames {
            // (A turn that was half a menu says nothing.)
            let mean = (self.count >= (frames - SETTLES) / 2).then(|| self.sum / f64::from(self.count));
            (self.count, self.sum) = (0, 0.0);
            if second {
                self.pairs[pair] = self.first.zip(mean).map(|(first, second)| first - second);
                if pair + 1 == PAIRS {
                    self.round();
                }
            } else {
                self.first = mean;
            }
        }
        self.frame += 1;
    }

    /// All pairs are through: what they say of each part. (Every part is on in the first half of six of the twelve and in the second of the others, and
    /// of each two parts the pairs agree on six: so the others drop out of a part's sum, and so does what a second half is longer for.)
    fn round(&mut self) {
        let pairs = std::mem::replace(&mut self.pairs, [None; PAIRS]);
        if pairs.iter().any(Option::is_none) {
            return;
        }
        self.rounds += 1;
        for part in 0..self.times.len() {
            let longer = pairs.iter().enumerate().map(|(pair, first)| if on(pair, part) { first.unwrap_or(0.0) } else { -first.unwrap_or(0.0) }).sum::<f64>() / PAIRS as f64;
            self.longer[part][0] += longer;
            self.longer[part][1] += longer * longer;
        }
    }

    /// By how much the frames are longer with a part (milliseconds), and how far off that may be, as the rounds differ.
    fn says(&self, part: usize) -> Option<(f64, f64)> {
        let (n, [sum, squares]) = (f64::from(self.rounds), self.longer[part]);
        let mean = sum / n;
        (self.rounds >= 2).then(|| (mean, 2.0 * ((squares / n - mean * mean).max(0.0) / (n - 1.0)).sqrt()))
    }
}

/// So many of a thousand frames took no longer (milliseconds).
fn no_longer(times: &[u32; 2048], of_thousand: u64) -> f64 {
    let all: u64 = times.iter().map(|&n| u64::from(n)).sum();
    let wanted = (all * of_thousand).div_ceil(1000);
    let mut seen = 0;
    let at = times.iter().position(|&n| {
        seen += u64::from(n);
        seen >= wanted
    });
    at.unwrap_or(0) as f64 / 10.0
}

static TURNS: Mutex<Option<Turns>> = Mutex::new(None);

/// A frame of the world's was shown, so long after the one before it. (One thread shows them.)
pub(crate) fn frame(took: Duration) {
    super::hidden_wide::frame();
    let (parts, frames) = those();
    if parts.is_empty() {
        return;
    }
    let mut turns = TURNS.lock().unwrap_or_else(PoisonError::into_inner);
    let turns = turns.get_or_insert_with(|| {
        let words: Vec<_> = parts.iter().map(|part| if part.there.load(Relaxed) || part.word == NOTHING.word { part.word.to_string() } else { format!("{} (NOT in place)", part.word) }).collect();
        tracing::info!("parts: these take turns of {frames} frames from here on: {}", words.join(", "));
        Turns::new(parts.len())
    });
    turns.one(took, *frames);
    for (n, part) in parts.iter().enumerate() {
        part.held.store(!turns.on(n, *frames), Relaxed);
    }
    super::shadow_sharpness::follow();
    super::refl_rays::sync();
    // (The card's time of each turn apart, where somebody asked for that: off by itself.)
    let on = || parts.iter().enumerate().filter(|(n, _)| turns.on(*n, *frames)).map(|(_, part)| part.word).collect::<Vec<_>>().join(", ");
    if let Some(line) = crate::render::clock::turn(turns.for_the_card(*frames), took, on) {
        tracing::info!("PC renderer: {line}");
    }
}

/// What each is worth so far, for the log.
pub(crate) fn lines() -> Vec<String> {
    let (parts, _) = those();
    let turns = TURNS.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(turns) = turns.as_ref() else { return Vec::new() };
    let line = |(n, part): (usize, &&'static Part)| {
        let (longer, error) = turns.says(n)?;
        let [without, with] = &turns.times[n];
        Some(format!(
            "parts: {}: frames {:.2} ms {} with it, give or take {error:.2} ({} rounds); half within {:.1} with it and {:.1} without, 99 of 100 within {:.1} and {:.1}, 999 of 1000 \
             within {:.1} and {:.1}",
            part.word,
            longer.abs(),
            if longer < 0.0 { "shorter" } else { "longer" },
            turns.rounds,
            no_longer(with, 500),
            no_longer(without, 500),
            no_longer(with, 990),
            no_longer(without, 990),
            no_longer(with, 999),
            no_longer(without, 999),
        ))
    };
    parts.iter().enumerate().filter_map(line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fast processors, their cores, all processors: only eight fast cores and more with slow ones beside them are no longer few by the switch.
    #[test]
    fn eight_fast_cores_beside_slow_ones_are_few_only_without_the_switch() {
        // Core Ultra 7 265K / 255HX (8P+12E), 270K Plus / 285K / 275HX / 285HX (8P+16E),
        // i7-14700 HT-off (8P+12E), and 270K Plus held to 8P+8E: not few once BY_CORES is on (`=0` reverts).
        for (name, pc) in [
            ("265K / 255HX", [8, 8, 20]),
            ("270K Plus / 285K / 275HX / 285HX", [8, 8, 24]),
            ("270K Plus held to 8P+8E", [8, 8, 16]),
            ("270K Plus held to 8P+5E", [8, 8, 13]),
        ] {
            assert_eq!([false, true].map(|by| are_few(pc[0], pc[1], pc[2], by)), [true, false], "{name} {pc:?}");
        }
        // Stay few both ways: 6P Arrow Lake (245K, 255H, 285H), 6P-HT Intel (13600/14600K, 13400F/12600K),
        // 12700 HT-off (8P+4E=12), AMD 6C/12T (5600/7600), 4C/8T (7700), 8C/8T & 12C/12T no-SMT,
        // and a 270K Plus / 255H held to P-cores alone, 8P+4E, 6P+16E, 12 E-cores alone, or 8E+2LPE.
        for (name, pc) in [
            ("245K", [6, 6, 14]),
            ("255H / 285H", [6, 6, 16]),
            ("13600 / 14600K", [12, 6, 20]),
            ("12600K / 13400F", [12, 6, 16]),
            ("12700 HT-off", [8, 8, 12]),
            ("AMD 6C/12T", [12, 6, 12]),
            ("AMD 8C/8T or 270K Plus P-only", [8, 8, 8]),
            ("270K Plus held to 8P+4E", [8, 8, 12]),
            ("270K Plus held to 6P+16E", [6, 6, 22]),
            ("12C/12T or 12 E-cores only", [12, 12, 12]),
            ("255H held to 8E+2LPE", [8, 8, 10]),
            ("4C/8T", [8, 4, 8]),
        ] {
            assert_eq!([false, true].map(|by| are_few(pc[0], pc[1], pc[2], by)), [true; 2], "{name} {pc:?}");
        }
        // Never few: AMD 8C/16T (5800X3D/7800X3D/9800X3D), Intel 12700 (8P-HT+4E), Intel 14700/14700K (8P-HT+12E).
        for (name, pc) in [
            ("AMD 8C/16T", [16, 8, 16]),
            ("12700", [16, 8, 20]),
            ("14700 / 14700K", [16, 8, 28]),
        ] {
            assert_eq!([false, true].map(|by| are_few(pc[0], pc[1], pc[2], by)), [false; 2], "{name} {pc:?}");
        }
        if std::env::var_os(BY_CORES).is_none() {
            assert!(xiaohu_native_core::switch::default_on(BY_CORES), "{BY_CORES} is on by itself");
        }
    }

    #[test]
    fn six_fast_cores_have_the_second_queue_by_mode_and_guard_binds_only_to_six_core_rule() {
        assert_eq!(SixCores::parse(None), SixCores::All);
        assert_eq!(SixCores::parse(Some("1")), SixCores::All);
        assert_eq!(SixCores::parse(Some(" Hybrid ")), SixCores::Hybrid);
        assert_eq!(SixCores::parse(Some("0")), SixCores::Off);
        assert_eq!(SixCores::parse(Some("off")), SixCores::Off);
        // Processors that already had the second queue before (`fast > 12` or `>= 8` fast cores with `usable > 12`): NEVER bound to six-core guard.
        for (name, [fast, cores, usable]) in [
            ("i9-14900K", [16, 8, 32]),
            ("Core Ultra 7 265K", [8, 8, 20]),
            ("i9-10850K", [20, 10, 20]),
            ("Ryzen 7 9800X3D", [16, 8, 16]),
        ] {
            assert!(!are_few_with(fast, cores, usable, true, SixCores::All), "{name} not few");
            assert!(!admitted_by_six_cores(fast, cores, usable, true, SixCores::All), "{name} guard stays off");
        }
        // 6P + E hybrids: off -> few, hybrid/all -> not few and bound to six-core guard.
        for (name, [fast, cores, usable]) in [
            ("i5-14600K (6P/12T+8E)", [12, 6, 20]),
            ("i5-13400F (6P/12T+4E)", [12, 6, 16]),
            ("Core Ultra 5 245K (6P/6T+8E)", [6, 6, 14]),
            ("Core Ultra 7 285H (6P/6T+8E+2LPE)", [6, 6, 16]),
        ] {
            assert_eq!(
                [SixCores::Off, SixCores::Hybrid, SixCores::All].map(|m| are_few_with(fast, cores, usable, true, m)),
                [true, false, false],
                "{name}"
            );
            assert!(admitted_by_six_cores(fast, cores, usable, true, SixCores::All), "{name} guard on");
            assert!(admitted_by_six_cores(fast, cores, usable, true, SixCores::Hybrid), "{name} hybrid guard on");
        }
        // Pure 6C/12T (no slow cores) and 8P+4E HT-off (12 threads total): only `All` lets them in, bound to six-core guard.
        for (name, [fast, cores, usable]) in [
            ("i5-12400", [12, 6, 12]),
            ("Ryzen 5 7600 / 9800X3D @ 0xFFF", [12, 6, 12]),
            ("i7-12700 HT-off (8P+4E=12)", [8, 8, 12]),
        ] {
            assert_eq!(
                [SixCores::Off, SixCores::Hybrid, SixCores::All].map(|m| are_few_with(fast, cores, usable, true, m)),
                [true, true, false],
                "{name}"
            );
            assert!(admitted_by_six_cores(fast, cores, usable, true, SixCores::All), "{name} guard on");
            assert!(!admitted_by_six_cores(fast, cores, usable, true, SixCores::Hybrid), "{name} not admitted in hybrid");
        }
        // Stay few under every mode: <6 fast cores or <12 usable threads.
        for (name, [fast, cores, usable]) in [
            ("Core Ultra 5 225 (6P+4E=10)", [6, 6, 10]),
            ("9800X3D @ 0x5555 / i7-9700K (8C/8T)", [8, 8, 8]),
            ("i5-9600K / 5600 SMT-off (6C/6T)", [6, 6, 6]),
            ("i5-12450H (4P/8T+4E=12)", [8, 4, 12]),
            ("i3-12100 (4C/8T)", [8, 4, 8]),
            ("i5-7600K (4C/4T)", [4, 4, 4]),
        ] {
            assert_eq!(
                [SixCores::Off, SixCores::Hybrid, SixCores::All].map(|m| are_few_with(fast, cores, usable, true, m)),
                [true, true, true],
                "{name}"
            );
            assert!(!admitted_by_six_cores(fast, cores, usable, true, SixCores::All), "{name} not admitted");
        }
    }

    #[test]
    fn what_can_be_asked_for() {
        let of = |words: &[&'static str], frames| Some(Asked { words: words.to_vec(), frames });
        assert_eq!(asked("a"), of(&["a"], 60));
        assert_eq!(asked(" a, b:120"), of(&["a", "b"], 120));
        for not in ["", ":60", "a:", "a:5", "a,a", "a:x", "a,b,c,d,e,f,g,h,i,j,k,l"] {
            assert_eq!(asked(not), None, "{not}");
        }
    }

    #[test]
    fn every_part_has_a_word_and_a_switch_of_its_own() {
        for (n, part) in PARTS.iter().enumerate() {
            assert!(part.switch.starts_with("XIAOHU_NATIVE_") && !part.word.contains([',', ':', ' ']), "{}", part.word);
            assert!(PARTS[..n].iter().all(|other| other.word != part.word && other.switch != part.switch), "{}", part.word);
            assert!(part.works(), "nobody held it off");
        }
    }

    #[test]
    fn one_word_asks_for_the_three_that_let_rays_rest() {
        let three = [&PROBE_REST, &GATHER_REST, &MIRROR_REST];
        let of = |steps: bool, calm: bool| three.map(|part| is_rt_faster(part.switch, steps, calm));
        assert_eq!(of(false, false), [true; 3]);
        // Where another program runs in the place of the pack's, the part that needs that one stays away.
        assert_eq!([of(true, false), of(false, true), of(true, true)], [[true, false, true], [true, true, false], [true, false, false]]);
        // It asks for nothing else.
        for part in PARTS.iter().filter(|part| three.iter().all(|one| one.switch != part.switch)) {
            assert!(!is_rt_faster(part.switch, false, false) && !rt_faster(part.switch), "{}", part.word);
        }
        // Without a word nobody has it.
        let words = [RT_FASTER, "XIAOHU_NATIVE_PC_PARTS", PROBE_REST.switch, GATHER_REST.switch, MIRROR_REST.switch];
        if words.iter().all(|name| std::env::var_os(name).is_none()) {
            assert!(three.iter().all(|part| !part.wanted()));
        }
    }

    /// Both of these switches are named in the renderer too, by one word for several.
    #[test]
    fn faster_rays_ask_for_the_switches_that_are_read_here() {
        let asks = |switch: &str| crate::render::faster_rays::PARTS.contains(&switch);
        assert!(asks(RT_FASTER) && asks(CLOSER_THINGS.switch));
        // (Of the parts themselves it names that one alone: the three that rest come by [`RT_FASTER`], and a switch of theirs goes first.)
        assert_eq!(PARTS.iter().filter(|part| asks(part.switch)).count(), 1);
    }

    #[test]
    fn one_word_asks_for_the_four_for_rooms_without_rays() {
        let four = [&ROOM_CONTRAST, &REFLECT_ROOM, &GLASS_SEES, &AIR_LAMPS];
        assert!(four.iter().all(|part| is_rt_off_look(part.switch)));
        // It asks for nothing else, and never for the open sky's light or its reflections.
        for part in PARTS.iter().filter(|part| four.iter().all(|one| one.switch != part.switch)) {
            assert!(!is_rt_off_look(part.switch) && !rt_off_look(part.switch), "{}", part.word);
        }
        // Without a word nobody has it.
        let words = [RT_OFF_LOOK, RAYLESS_LIGHT, "XIAOHU_NATIVE_PC_PARTS", ROOM_CONTRAST.switch, REFLECT_ROOM.switch, GLASS_SEES.switch, AIR_LAMPS.switch];
        if words.iter().all(|name| std::env::var_os(name).is_none()) {
            assert!(four.iter().all(|part| !part.wanted()));
        }
    }

    #[test]
    fn one_word_asks_for_what_makes_a_frame_without_rays_cheaper() {
        // Without rays, SAME is on by itself on every card; NEARLY stays on an RTX by itself and on NVIDIA's cards with `=1`.
        assert_eq!([true, false].map(|by_itself| lean_asks(None, by_itself, [true, true, false])), [[true; 2], [false; 2]]);
        assert_eq!([true, false].map(|by_itself| lean_asks(None, by_itself, [true, false, false])), [[true, false], [false; 2]]);
        assert_eq!([true, false].map(|by_itself| lean_asks(None, by_itself, [false, false, false])), [[true, false], [false; 2]]);
        for card in [[true, true, true], [true, false, true], [false, false, true]] {
            for said in [None, Some("same"), Some("1")] {
                assert_eq!(lean_asks(said, true, card), [false; 2]);
            }
        }
        for by_itself in [true, false] {
            for (card, forced) in [([true, true, false], [true; 2]), ([true, false, false], [true; 2]), ([false, false, false], [true, false])] {
                let of = |said| lean_asks(Some(said), by_itself, card);
                assert_eq!(["", "0", "off", "turns"].map(of), [[false; 2]; 4]);
                assert_eq!([" Same ", "1", "on"].map(of), [[true, false], forced, forced]);
            }
        }
        let has = |parts: &[&Part], switch: &str| parts.iter().any(|one| one.switch == switch);
        // All of them are parts that can take turns, and it asks for nothing else.
        assert!(SAME.iter().chain(&NEARLY).all(|one| PARTS.iter().any(|part| part.switch == one.switch)));
        for part in PARTS.iter() {
            let (same, nearly) = (has(&SAME, part.switch), has(&NEARLY, part.switch));
            let of = [[true; 2], [true, false], [false; 2]].map(|asked| is_rayless_lean(part.switch, asked, false, false));
            assert_eq!(of, [same || nearly, same, false], "{}", part.word);
            assert!(same || nearly || !rayless_lean(part.switch), "{}", part.word);
        }
        // Where another program of ours runs in the place of the one a part needs, that part stays away, as with the word for more fps with rays.
        let of = |steps, calm| [&GATHER_REST, &MIRROR_REST, &HITS_REST].map(|part| is_rayless_lean(part.switch, [true; 2], steps, calm));
        assert_eq!([of(true, false), of(false, true)], [[false, true, true], [true, false, true]]);
    }

    #[test]
    fn one_list_turns_432_savings_on_by_themselves() {
        assert_eq!([true, false].map(|by| savings_asks(None, by)), [true, false]);
        assert_eq!([true, false].map(|by| savings_asks(Some(" "), by)), [true, false]);
        for by in [true, false] {
            let of = |said| savings_asks(Some(said), by);
            assert_eq!(["0", "off", "false", "no", "other"].map(of), [false; 5]);
            assert_eq!(["1", " On ", "true", "yes"].map(of), [true; 4]);
        }
        // No duplicates, no overlap with RAYLESS_LEAN or Extra fps / banned parts, and every Part entry is in PARTS.
        let forbidden = [
            CASCADE_REST.switch, CASCADE_REST_FAST.switch, POST_REST.switch, DLSS_LIGHTER.switch,
            CALM_MIP.switch, ANISO_CAP.switch, FEWER_LAMP_MAPS.switch,
        ];
        for (i, entry) in SAVINGS.iter().enumerate() {
            let sw = entry.switch();
            assert!(sw.starts_with("XIAOHU_NATIVE_"), "{sw}");
            assert!(SAVINGS[..i].iter().all(|other| other.switch() != sw), "duplicate {sw}");
            assert!(!SAME.iter().chain(&NEARLY).any(|part| part.switch == sw), "overlaps RAYLESS_LEAN: {sw}");
            assert!(!forbidden.contains(&sw), "forbidden: {sw}");
            if let SavingOf::Part(part) = entry.of {
                assert!(PARTS.iter().any(|one| one.switch == part.switch), "not in PARTS: {sw}");
            }
            let state_fits = |rays: bool| match entry.states {
                States::Rayless => !rays,
                States::Rays => rays,
                States::Always => true,
            };
            let on_all = entry.cards == Cards::All;
            let on_rtx_only = entry.cards == Cards::Rtx;
            // AMD and Intel get Cards::All entries alone (and stay off on Cards::Rtx / Cards::Nvidia even with =1).
            for rays in [false, true] {
                let fits = on_all && state_fits(rays);
                assert_eq!(is_saving(sw, None, true, [false, false, rays]), fits, "non-NVIDIA by itself (rays={rays}): {sw}");
                assert_eq!(is_saving(sw, Some("1"), false, [false, false, rays]), fits, "non-NVIDIA forced (rays={rays}): {sw}");
                assert!(!is_saving(sw, Some("0"), true, [false, false, rays]), "non-NVIDIA =0 (rays={rays}): {sw}");
                assert!(!is_saving(sw, None, false, [false, false, rays]), "non-NVIDIA by_itself=false (rays={rays}): {sw}");
            }
            // RTX, GTX, with and without rays; `=0` takes every one back.
            assert_eq!(is_saving(sw, None, true, [true, true, false]), state_fits(false), "RTX rayless: {sw}");
            assert_eq!(is_saving(sw, None, true, [true, true, true]), state_fits(true), "RTX rays: {sw}");
            assert_eq!(is_saving(sw, None, true, [true, false, false]), !on_rtx_only && state_fits(false), "GTX rayless: {sw}");
            assert_eq!(is_saving(sw, None, true, [true, false, true]), !on_rtx_only && state_fits(true), "GTX rays: {sw}");
            assert_eq!(is_saving(sw, Some("1"), false, [true, false, false]), state_fits(false), "GTX rayless forced: {sw}");
            assert_eq!(is_saving(sw, Some("1"), false, [true, false, true]), state_fits(true), "GTX rays forced: {sw}");
            for rays in [false, true] {
                assert!(!is_saving(sw, Some("0"), true, [true, true, rays]), "=0 takes back (rays={rays}): {sw}");
                assert!(!is_saving(sw, None, false, [true, true, rays]), "by_itself=false takes back (rays={rays}): {sw}");
            }
        }
        // Nothing outside SAVINGS is turned on by it.
        for part in PARTS.iter().filter(|part| SAVINGS.iter().all(|entry| entry.switch() != part.switch)) {
            assert!(!is_saving(part.switch, None, true, [true, true, false]), "{}", part.word);
            assert!(!is_saving(part.switch, Some("1"), true, [true, true, false]), "{}", part.word);
        }
    }

    #[test]
    fn bit_exact_queue_waits_and_depth_twin_savings_are_on_by_themselves() {
        for sw in [WAITS_SPARED.switch, TWIN_PLANES_LATE.switch, ENLARGED_WHOLE.switch] {
            for card in [[true, true, true], [true, true, false], [true, false, true], [false, false, true], [false, false, false]] {
                assert!(is_saving(sw, None, true, card), "Cards::All by itself ({card:?}): {sw}");
                assert!(!is_saving(sw, Some("0"), true, card), "=0 takes back ({card:?}): {sw}");
            }
        }
        // `MASKS_WHOLE` relies on the audited NVIDIA material-masks shader (same guard as `MATERIAL_MASKS_LEAN`).
        for card in [[true, true, true], [true, true, false], [true, false, true], [true, false, false]] {
            assert!(is_saving(MASKS_WHOLE.switch, None, true, card), "NVIDIA by itself ({card:?})");
        }
        for card in [[false, false, true], [false, false, false]] {
            assert!(!is_saving(MASKS_WHOLE.switch, None, true, card), "non-NVIDIA stays off ({card:?})");
        }
        assert!(!is_saving(MASKS_WHOLE.switch, Some("0"), true, [true, true, true]));
    }

    #[test]
    fn rays_only_savings_stay_off_without_rays() {
        for (sw, cards) in [
            (RESTED_HIT_BINS.switch, Cards::All),
            (GATHER_REST_DEAD.switch, Cards::All),
            (RAY_BUILDS_FAST.switch, Cards::Rtx),
            (GATHER_ACTIVE_FAST.switch, Cards::Nvidia),
        ] {
            for card in [[true, true, false], [true, false, false], [false, false, false]] {
                assert!(!is_saving(sw, None, true, card), "must stay off without rays ({card:?}): {sw}");
                assert!(!is_saving(sw, Some("1"), false, card), "SAVINGS=1 must stay off without rays ({card:?}): {sw}");
            }
            assert!(is_saving(sw, None, true, [true, true, true]), "RTX with rays: {sw}");
            assert_eq!(is_saving(sw, None, true, [true, false, true]), cards != Cards::Rtx, "GTX with rays: {sw}");
            assert_eq!(is_saving(sw, None, true, [false, false, true]), cards == Cards::All, "non-NVIDIA with rays: {sw}");
            assert!(!is_saving(sw, Some("0"), true, [true, true, true]), "=0 takes back: {sw}");
        }
        // RAY_STILL_TRACE stays out of SAVINGS (0.7-1.6 s pauses in long sessions).
        for card in [[true, true, true], [true, true, false], [true, false, true], [false, false, true], [false, false, false]] {
            assert!(!is_saving(RAY_STILL_TRACE.switch, None, true, card), "RAY_STILL_TRACE stays off ({card:?})");
        }
    }

    #[test]
    fn gain3_recording_savings_stay_off_until_measured() {
        for sw in [
            EARLY_LONG.switch,
            RECORD_LEAN.switch,
            SAME_VIEWS.switch,
            FAST_TABLES.switch,
            CACHED_SLOTS.switch,
            KEPT_VIEWS.switch,
            LISTS_ONCE.switch,
            WORKERS_YIELD_RECORD.switch,
        ] {
            for card in [[true, true, true], [true, true, false], [true, false, true], [false, false, true], [false, false, false]] {
                assert!(!is_saving(sw, None, true, card), "must stay out of SAVINGS ({card:?}): {sw}");
            }
        }
        // LOOK_FREE stays out of SAVINGS: sleep-at-once under FREE_FROM=4.0 hysteresis lengthened engine ticks by +1.1-2.7 ms on 16-thread CPUs.
        for card in [[true, true, true], [true, true, false], [true, false, true], [false, false, true], [false, false, false]] {
            assert!(!is_saving(LOOK_FREE.switch, None, true, card), "LOOK_FREE must stay out of SAVINGS ({card:?})");
        }
    }

    #[test]
    fn sun_chequered_runs_with_rays_too_on_rtx() {
        let sw = SUN_CHEQUERED.switch;
        assert!(is_saving(sw, None, true, [true, true, true]));
        assert!(is_saving(sw, None, true, [true, true, false]));
        assert!(!is_saving(sw, None, true, [true, false, true]));
        assert!(!is_saving(sw, None, true, [false, false, true]));
        assert!(!is_saving(sw, Some("0"), true, [true, true, true]));
        assert!(!is_saving(sw, None, false, [true, true, true]));
    }

    #[test]
    fn f7_post_savings_are_on_for_their_cards_and_always() {
        for sw in [BACKDROP_NEAR.switch, EXPOSURE_DIRECT.switch] {
            for card in [[true, true, true], [true, true, false], [true, false, true], [false, false, true], [false, false, false]] {
                assert!(!is_saving(sw, None, true, card), "stays off by default: {sw} {card:?}");
            }
        }
        let bg = BILATERAL_GRID_FAST.switch;
        assert!(is_saving(bg, None, true, [true, true, true]));
        assert!(is_saving(bg, None, true, [true, true, false]));
        assert!(is_saving(bg, None, true, [true, false, true]));
        assert!(is_saving(bg, None, true, [true, false, false]));
        assert!(!is_saving(bg, None, true, [false, false, true]));
        assert!(!is_saving(bg, Some("1"), true, [false, false, true]));
        assert!(!is_saving(bg, Some("0"), true, [true, true, true]));
        assert!(!is_saving(bg, None, false, [true, true, true]));
    }

    #[test]
    fn g2_closer_plants_and_cascade_rays_rest_are_on_with_rays() {
        let plants = CLOSER_PLANTS.switch;
        assert!(!is_saving(plants, None, true, [true, true, true]), "off with rays on");
        assert!(is_saving(plants, None, true, [true, true, false]), "on rayless RTX");
        assert!(!is_saving(plants, None, true, [true, false, false]));
        assert!(!is_saving(plants, None, true, [false, false, false]));
        assert!(!is_saving(plants, Some("0"), true, [true, true, false]));
        assert!(!is_saving(plants, None, false, [true, true, false]));

        let c3 = CASCADE_RAYS_REST.switch;
        for card in [[true, true, true], [true, true, false], [true, false, true], [false, false, true], [false, false, false]] {
            assert!(!is_saving(c3, None, true, card), "stays off by default: {c3} {card:?}");
        }

        let trunk_wind = TRUNK_FAR_WIND_FAST.switch;
        assert!(is_saving(trunk_wind, None, true, [true, true, true]));
        assert!(is_saving(trunk_wind, None, true, [true, true, false]));
        assert!(is_saving(trunk_wind, None, true, [true, false, true]));
        assert!(is_saving(trunk_wind, None, true, [true, false, false]));
        assert!(!is_saving(trunk_wind, None, true, [false, false, true]));
        assert!(!is_saving(trunk_wind, Some("1"), true, [false, false, true]));
        assert!(!is_saving(trunk_wind, Some("0"), true, [true, true, true]));
        assert!(!is_saving(trunk_wind, None, false, [true, true, true]));

        let leaf_wind = LEAF_FAR_WIND_FAST.switch;
        for card in [[true, true, true], [true, true, false], [true, false, true], [false, false, true]] {
            assert!(!is_saving(leaf_wind, None, true, card), "stays off until DXILs are built: {leaf_wind} {card:?}");
        }
    }

    #[test]
    fn our_light_is_gathered_in_less_time_by_itself_on_nvidias_cards_alone() {
        assert_eq!([true, false].map(|nvidias| is_estimate_quick_by_itself(ESTIMATE_QUICK.switch, || nvidias)), [true, false]);
        // No other part comes with it, and nobody asks after the card for one.
        let mut others = PARTS.iter().filter(|part| part.switch != ESTIMATE_QUICK.switch);
        assert!(others.all(|part|!is_estimate_quick_by_itself(part.switch, || unreachable!("{}", part.word))));
    }

    #[test]
    fn one_word_asks_for_the_four_for_light_without_rays() {
        let four = [&GLASS_SEES, &REFLECT_SKY, &SKY_LIGHT, &SKY_GUARD];
        assert!(four.iter().all(|part| is_rayless_light(part.switch)));
        // It asks for nothing else: not for what changes rooms, and not for what the other word for rooms alone brings.
        for part in PARTS.iter().filter(|part| four.iter().all(|one| one.switch != part.switch)) {
            assert!(!is_rayless_light(part.switch) && !rayless_light(part.switch), "{}", part.word);
        }
        // Without a word nobody has it, and the row is not on by itself before somebody has seen the guard's pictures.
        let words = [RAYLESS_LIGHT, RT_OFF_LOOK, "XIAOHU_NATIVE_PC_PARTS", GLASS_SEES.switch, REFLECT_SKY.switch, SKY_LIGHT.switch, SKY_GUARD.switch];
        if words.iter().all(|name| std::env::var_os(name).is_none()) {
            assert!(four.iter().all(|part| !part.wanted()));
        }
        assert!(!RAYLESS_LIGHT_BY_ITSELF);
        // The guard can be held off and let go again while the game runs, as the three it goes with.
        assert!(four.iter().all(|part| PARTS.iter().any(|one| one.word == part.word)));
    }

    #[test]
    fn one_word_asks_for_the_three_behind_the_picture() {
        let three = [&HISTORY_REST, &BACKDROP_NEAR, &ENLARGED_REST];
        assert!(three.iter().all(|part| is_after_picture(part.switch)));
        // Not for the bloom at half its pace, which can be seen, nor for the colour tables, nor for anything else.
        for part in PARTS.iter().filter(|part| three.iter().all(|one| one.switch != part.switch)) {
            assert!(!is_after_picture(part.switch) && !after_picture(part.switch), "{}", part.word);
        }
        // Each can take turns alone, and without a word nobody has any.
        assert!(three.iter().chain([&&TABLES_REST]).all(|part| PARTS.iter().any(|one| one.word == part.word)));
        let words = [AFTER_PICTURE, "XIAOHU_NATIVE_PC_PARTS", HISTORY_REST.switch, BACKDROP_NEAR.switch, ENLARGED_REST.switch];
        if words.iter().all(|name| std::env::var_os(name).is_none()) {
            // (But for the first, once it is there by itself.)
            assert!(three[usize::from(HISTORY_REST_BY_ITSELF)..].iter().all(|part| !part.wanted()));
        }
    }

    #[test]
    fn a_scene_holds_only_what_is_there() {
        assert!(hold("no_such_part", false).is_err());
        // (One of its own: other tests look whether those of the list work.)
        let part = Part::new("a_tests", "XIAOHU_NATIVE_TEST_PART", When::Never);
        assert!(hold_this(&part, false).is_err() && part.works(), "not in place");
        part.there.store(true, Relaxed);
        assert!(hold_this(&part, false).is_ok() && !part.works());
        assert!(hold_this(&part, true).is_ok() && part.works());
    }

    #[test]
    fn what_no_run_has_shown_is_not_there_by_itself() {
        for part in [&LEAD_TIGHT, &WORKERS_YIELD_RECORD, &DRAW_FAST_STATE, &RECORD_LEAN, &GATHER_ACTIVE_FAST, &MAPPER_DEDUP, &BILATERAL_GRID_FAST, &MIRROR_REST_DEAD, &SPATIAL_FILTER_FAST, &BENT_CONES_FAST, &EVAL_RAYS_FAST, &GI_BARRIERS, &MIRROR_RESOLVE_FAST, &LAMP_SQUARES_FAST, &ASIDE_INLINE, &PROJ_DECAL_FAST, &LEAF_PIXELS_FAST, &TRUNK_DRY_FAST, &TRUNK_FAR_WIND_FAST, &LEAF_FAR_WIND_FAST, &RR_LIGHTER, &RR_OWN_LEAN, &LEAD_SHORT, &GPU_BOUND_REST, &ANISO_SPEED_FREE, &FOG_DRIVE_OUTDOORS, &FACES_OFFSCREEN, &EMPTY_DRAW, &FOG_KEEP_WAKE, &LISTS_OVER_NOTES, &GATHER_REST_RR, &SUN_TILED_QUEUE, &PIPELINES_ROOM, &LEAD_EVEN, &FOG_CARRY_FAST, &FOG_NATIVE_CAP, &REST_SLOW_EVEN, &BEATS_BALANCE, &ALPHA_BLUR_FAST, &SUN_CHEQUERED_LEAN, &MATERIAL_MASKS_LEAN, &TILED_NOLAMP, &GATHER_QUARTER, &GATHER_REST_DEAD, &GATHER_WIDE_REST, &SHADER_BINS_FAST, &GATHER_1440_REST, &GI_CACHE_SPREAD, &EXPOSURE_DIRECT, &FOG_DAY_REST, &SKY_SLOW, &MIRROR_WIDE, &NATIVE_SAMPLERS, &SUN_EVERY_OTHER, &TWIN_PLANES_LATE, &MASKS_WHOLE, &RESTED_HIT_BINS, &RAY_REFIT_CULL, &STILL_REST, &GI_CHECK_REST, &MIRROR_TURN, &REFL_RAYS, &ALPHA_GI_RAYS, &TREES_AT_SPEED, &POST_AT_SPEED, &MIRROR_DRY_AT_SPEED, &SMALL_CULL_AT_SPEED, &DETAIL_AT_SPEED, &STREAM_YIELD, &RAY_SIMPLER, &SHADOW_SIMPLER, &FACES_AT_SPEED, &DAY_LAMPS_AT_SPEED, &SMALL_PARTS_AT_SPEED, &MIRROR_DECALS_AT_SPEED, &MOTION_REST, &PUDDLE_AT_SPEED, &BODY_AT_SPEED, &DRAWN_WARM, &WATER_CALM, &MESHLET_CULL_LAZY, &GRASS_DEPTH, &WATER_HIDDEN, &PIPELINE_KEYS, &FOUND_DIRECT, &CACHED_SLOTS, &RANK_CACHE, &CALM_PIPELINES, &FACE_REACH, &PROBES_SHINE, &FG_FINE_SLEEP, &ALPHA_GI_REST, &WATER_FAR, &SUN_PROP_CULL, &BEATS_EVEN, &EXPOSURE_REST, &DEPTH_COPY_DIRECT, &LAMPS_HIDDEN, &RAYLESS_REFL, &POST_REST, &SKY_REST, &HITS_REST, &MIRROR_REST_RAYLESS, &MIRROR_DRIVE, &ESTIMATE_SHARED, &REFLECT_ROOM, &REFLECT_SKY, &GLASS_SEES, &ROOM_CONTRAST, &SKY_LIGHT, &SKY_GUARD, &SKY_SHADE, &SKY_WITH_REST, &AIR_LAMPS, &LOOK_RESTS, &FAST_CORES, &OWN_CORE, &WAKES, &SAME_VIEWS, &EXACT_WAITS, &COMPUTE_WAITS, &WAITS_SPARED, &RAY_BUILDS_FAST, &DISCARDS, &RINGS, &CHANGED_BYTES, &FG_SLEEPS, &FG_OWN_WAITS, &FIGHT_CARS, &BODY_DETAIL, &BODY_BY_SCREEN, &BODY_JOINTS, &BODY_LOOKS, &BODY_COUNTS, &WATER_REST, &CLOSER_THINGS, &CLOSER_PLANTS, &GRASS_NEAR, &GROUP_VOTE, &FAR_LEAVES, &PROBE_REST, &GATHER_REST, &MIRROR_REST, &WAVE_REST, &FOG_REST, &FOG_DRIVE, &CUTOUT_SHADOWS_NEAR, &IMPOSTER_SHADOWS_NEAR, &NO_IMPOSTER_SHADOWS, &STEADY_SUN_SHADOWS, &SHADOW_SHARPNESS, &CALM_REFLECTIONS, &LIGHT_BEHIND, &TEXTURE_WAITS, &FEWER_LOCKS, &FAST_TABLES, &FAST_STAGE, &CARS_BY_DRAWN, &HIDDEN_WIDE, &EMPTY_EFFECTS, &ANISO_CAP, &CALM_MIP, &SLOT_INDEX, &TEX_SHARDS, &SHADER_KIN, &CHANGED_AVX512, &REPORT_APART, &CONTIGUOUS_TILES, &RING_SEEN_ONLY, &SUBMIT_BATCH, &RPF_OFTEN, &TEXTURES_AGAIN, &NOTED_SLOTS, &LASTING_WATCH, &LISTS_ONCE, &KEPT_VIEWS, &KEPT_RUNS, &KEEP_TABLE_CELLS, &RAY_LENGTHS_KEPT, &EMPTY_DISPATCH, &COLD_DOUBLES, &FEW_AWAKE, &LOOK_FREE, &TAIL_FIRST, &EARLY_LONG, &FULL_PC, &FAR_BEAT, &FAR_RATES, &SUN_BIAS_HIGH, &WIDE_SPARE, &PIPELINES_BY_PLACE, &CASCADE_REST, &CASCADE_REST_FAST, &CASCADE_REST_STILL, &CASCADE_SPEED, &CASCADE_RAYS_REST, &SUN_CHEQUERED, &CULL_READS, &SMALL_MESHLETS, &FEWER_LAMP_MAPS, &WRITTEN_LATE, &ENLARGED_REST, &DLSS_LIGHTER, &BESIDE_YIELDS, &SORTS_REST, &SHINE_ONCE, &ESTIMATE_HALF, &HALF_GATHER_RAYLESS, &GATHER_REST_RAYLESS, &GATHER_DRIVE, &GATHER_PACE, &ROOM_BY_SIGHT, &LOCAL_COVER, &HISTORY_REST, &BACKDROP_NEAR, &TABLES_REST, &RAY_FAR_BEAT, &RAY_STILL_TRACE, &CROWD_BODIES, &PUDDLE_REST, &SMOKE_LIGHT, &REST_TURN, &WRITTEN_NAMED, &SHORT_FIRST, &ANISO_SEEN, &ANISO_AT_SPEED, &BEATS_APART, &FEWER_CLOCKS, &TWIN_PLANES, &TWIN_ANEW, &LAMP_SQUARES, &REST_BY_ROOMS, &YOUNG_LIGHT, &REST_SLOW, &ENLARGED_WHOLE, &REST_SLOW_LESS, &ROOM_GRAINS, &LAMP_MAPS_WHOLE, &PROBES_SLOW, &ESTIMATE_REST, &FG_SHARPEN_LAST, &PROBES_16, &FAR_LIT, &GAP_AWAKE, &ESTIMATE_HIER, &ESTIMATE_RAISE_FAST, &REST_LEAN, &MODELS_BY_PIXELS] {
            assert!(matches!(part.when, When::Never), "{}", part.word);
        }
        // ("More fps" of the row "Reflex timing" is the first of these; standing in the city, 1 January 2027: 1.07 ms a frame, give or take 0.28.)
        assert_eq!([&OWN_LEAD, &MIN_QUEUE].map(|part| matches!(part.when, When::Always)), [true, false]);
        // (Five minute drives on an RTX 4070, 31 Dec 2026: 54.4 frames a second without, 55.1 and 56.0 with them.)
        for part in [&ROWS_ASKED, &WRITES_THROUGH, &EMPTY_MESH, &RAY_GATHER, &FINE_HAIR] {
            assert!(matches!(part.when, When::Always), "{}", part.word);
        }
        assert!(matches!(FEW_LOOK.when, When::FourOnWine));
        if ["XIAOHU_NATIVE_PC_FEW_LOOK", "XIAOHU_NATIVE_PC_PARTS"].iter().all(|n| std::env::var_os(n).is_none()) {
            assert_eq!(FEW_LOOK.wanted(), xiaohu_native_core::few::on_wine() && xiaohu_native_core::few::four_threads());
        }
        // (These come together, and only when they are asked for.)
        for part in [&RAY_AHEAD, &WORLD_JOBS] {
            assert!(matches!(part.when, When::InTheSet), "{}", part.word);
            if [part.switch, "XIAOHU_NATIVE_FEW_CORES_SET", "XIAOHU_NATIVE_PC_PARTS"].iter().all(|n| std::env::var_os(n).is_none()) {
                assert!(!part.wanted(), "{}", part.word);
            }
        }
        assert!(matches!(KEEP_YIELD.when, When::WithFew));
        if [KEEP_YIELD.switch, "XIAOHU_NATIVE_PC_PARTS"].iter().all(|n| std::env::var_os(n).is_none()) {
            assert_eq!(KEEP_YIELD.wanted(), xiaohu_native_core::few::twelve_or_fewer());
        }
    }

    /// Measured, and dearer than what they are for.
    #[test]
    fn what_cost_frames_is_not_there_by_itself() {
        for part in [&QUEUE_TURN, &LOCK_LOOP] {
            assert!(matches!(part.when, When::Never), "{}", part.word);
        }
    }

    #[test]
    fn no_two_parts_go_together() {
        for a in 0..MOST {
            assert_eq!((0..PAIRS).filter(|&pair| on(pair, a)).count(), 6, "{a}");
            for b in 0..a {
                assert_eq!((0..PAIRS).filter(|&pair| on(pair, a) == on(pair, b)).count(), 6, "{a} and {b}");
            }
        }
    }

    /// Three parts of which two change something, a game that gets slower all the time, and a menu now and then.
    #[test]
    fn each_parts_share_is_found_in_one_run() {
        const FRAMES: u32 = 40;
        let mut turns = Turns::new(3);
        let mut noise = 7u32;
        for n in 0..FRAMES * 24 * 20 {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let on = [0, 1, 2].map(|part| turns.on(part, FRAMES));
            let ms = 20.0 + f64::from(n) * 1e-4 + f64::from(noise >> 16) / 65536.0 - if on[0] { 1.5 } else { 0.0 } + if on[2] { 0.4 } else { 0.0 };
            let took = if n % 5_000 == 4_999 { Duration::from_secs(9) } else { Duration::from_secs_f64(ms / 1000.0) };
            turns.one(took, FRAMES);
        }
        assert_eq!(turns.rounds, 20);
        for (part, is) in [-1.5, 0.0, 0.4].into_iter().enumerate() {
            let (longer, error) = turns.says(part).unwrap();
            assert!((longer - is).abs() < 0.06 && error < 0.06, "{part}: {longer} give or take {error}, and it is {is}");
        }
        // As many frames with it as without.
        for [without, with] in &turns.times {
            let [without, with] = [without, with].map(|times| times.iter().sum::<u32>());
            assert!(without.abs_diff(with) < 20, "{without} {with}");
        }
    }

    /// The card's time of a turn is that of the lists begun in its middle: not while the parts settle, and not in the frames before they change.
    #[test]
    fn a_turns_first_and_last_frames_are_not_the_cards() {
        const FRAMES: u32 = 60;
        let mut turns = Turns::new(1);
        let mut counted = Vec::new();
        for _ in 0..FRAMES * 3 {
            counted.push(turns.for_the_card(FRAMES));
            turns.one(Duration::from_millis(16), FRAMES);
        }
        for (frame, turn) in counted.iter().enumerate() {
            let at = frame as u32 % FRAMES;
            assert_eq!(*turn, (at >= SETTLES && at < FRAMES - BEFORE).then_some(frame as u32 / FRAMES), "{frame}");
        }
        assert_eq!(counted.iter().filter(|turn| **turn == Some(1)).count() as u32, FRAMES - SETTLES - BEFORE);
        // The shortest turn one can ask for has frames that count too, and a part is in one form through all of them.
        let shortest = 2 * SETTLES;
        assert_eq!(asked(&format!("a:{shortest}")).map(|a| a.frames), Some(shortest));
        let mut turns = Turns::new(1);
        let mut forms = std::collections::HashMap::<u32, Vec<bool>>::new();
        for _ in 0..shortest * 48 {
            if let Some(turn) = turns.for_the_card(shortest) {
                forms.entry(turn).or_default().push(turns.on(0, shortest));
            }
            turns.one(Duration::from_millis(16), shortest);
        }
        assert_eq!(forms.len(), 48);
        assert!(forms.values().all(|f| f.len() as u32 == shortest - SETTLES - BEFORE && f.iter().all(|on| *on == f[0])));
        // A turn and the one behind it differ in every part: half of all turns have it.
        assert_eq!(forms.values().filter(|f| f[0]).count(), 24);
    }

    #[test]
    fn a_round_with_a_long_menu_in_it_says_nothing() {
        const FRAMES: u32 = 30;
        let mut turns = Turns::new(1);
        for n in 0..FRAMES * 24 * 3 {
            let menu = (100..160).contains(&n);
            turns.one(Duration::from_millis(if menu { 400 } else { 20 }), FRAMES);
        }
        assert_eq!(turns.rounds, 2);
        assert_eq!(no_longer(&turns.times[0][0], 990), 20.0);
    }
}
