//! Puts the renderer together and in the engine's place (`docs/PC_RENDER.md`, "Switches").
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

use super::ahead::{Drawn, Wanted};
use super::broken::Broken;
use super::card;
use super::compiled::{self, Compiled, HEAD};
use super::device::{self, Device, Parts};
use super::driver;
use super::engine::Engine;
use super::files::Files;
use super::frames;
use super::handles;
use super::hooks;
use super::layouts::Near;
use super::met::Met;
use super::objects::Objects;
use super::pace::Pace;
use super::pack::Pack;
use super::pipelines::{Pipelines, kept_here};
use super::prepare;
use super::programs::Programs;
use super::recorder::Renderer;
use super::sampler_places;
use super::screen::{Asked, Screen};
use super::space::Space;
use super::submit::Submission;
use super::textures::Textures;
use super::thread_times;
use super::views::{Views, Writer};
use crate::panels::building;
use crate::system::window;

/// The buffer of the tables' words: one for every persistent view, twice, and what draws of [`super::space`]'s frames in flight need besides.
const TABLES: u64 = 64 << 20;
/// The same with [`super::space::small_rooms`]: the views' words take 4.7 MiB, and of the 64 KiB pieces behind them 110 were the most in any log. Here are 309.
const SMALL_TABLES: u64 = 24 << 20;
/// Threads that make pipelines, where nobody says otherwise.
const PIPELINE_THREADS: usize = 8;

/// How many make pipelines, as `XIAOHU_NATIVE_PC_PIPELINE_THREADS` says: a number, or `auto`: half of the processors the game may use, up to
/// [`PIPELINE_THREADS`]. (With four cores eight threads leave the frame's none while a street comes. But fewer take longer over what a draw waits for, so
/// `auto` is not by itself until a run on few processors has shown which counts for more.) Of three one is left for what draws wait for
/// (`Pipelines::with`), so it is never fewer.
fn pipeline_threads(said: Option<&str>, usable: usize) -> usize {
    match said.map(str::trim) {
        Some("auto") => (usable / 2).clamp(3, PIPELINE_THREADS),
        Some(number) => number.parse::<usize>().ok().filter(|n| (1..=32).contains(n)).unwrap_or(PIPELINE_THREADS),
        None => PIPELINE_THREADS,
    }
}
/// Threads that lay out textures which came whole with their resource.
const LOAD_THREADS: usize = 2;
/// How long a draw waits for its pipeline before it is left out.
const WAIT: Duration = Duration::from_secs(5);
/// A turn of the pipelines ([`Pipelines::turn`]).
const TURN: Duration = Duration::from_secs(1);

/// Where this renderer finds its things.
pub struct Places {
    /// The pack with the PC programs ([`super::pack`]). Beside it, with the ending `pipelines`, lies the list of the engine's pipelines.
    pub programs: PathBuf,
    /// The folder for what is kept of pipelines from run to run.
    pub pipelines: PathBuf,
}

impl Places {
    /// The pack beside the other with what mods bring ([`Pack::with_more`]).
    pub(super) fn more(&self) -> PathBuf {
        self.programs.with_file_name("render.more.pack")
    }
}

/// The folder for what is kept of pipelines (`XIAOHU_NATIVE_PC_RENDER_KEEP=0`: nothing is).
pub(super) fn folder(places: &Places) -> Option<PathBuf> {
    let kept = !std::env::var("XIAOHU_NATIVE_PC_RENDER_KEEP").is_ok_and(|v| v.trim() == "0");
    kept.then(|| places.pipelines.join("pc"))
}

/// The lists of the engine's pipelines: what it was seen to create anywhere, a file beside the pack; what else it created on this PC ([`met`]), also
/// with the renderer before this one. (A few are created only where the game needs them, so no single run knows them all.)
pub(super) fn known(places: &Places) -> Vec<PathBuf> {
    vec![places.programs.with_extension("pipelines"), prepare::own_list(places), places.pipelines.join("created-pipelines.bin")]
}

/// What the driver made of pipelines in earlier runs, and what those drew with. Without a folder, or if somebody else is at its files, the renderer
/// does without: all is compiled at its first use.
pub(super) fn kept(device: &ID3D12Device, queue: &ID3D12CommandQueue, folder: Option<&Path>) -> (Option<Compiled>, Option<Drawn>, Vec<Wanted>) {
    let Some(folder) = folder else { return (None, None, Vec::new()) };
    let say = |why: String| tracing::warn!(why, "PC renderer: pipelines are not kept");
    let compiled = compiled::card(device).and_then(|head| {
        let mut all = match Compiled::open(folder, head) {
            Ok(open) => Some(open),
            Err(why) if prepare::only_compiles().is_none() && compiled::read_only_fallback_on() => {
                let ro = Compiled::open_to_read(folder, head).map_err(|e| format!("{why}; read-only fallback failed: {e}"))?;
                tracing::warn!(
                    "PC renderer: pipeline cache in {} is locked by another program ({why}); using it read-only (XIAOHU_NATIVE_COMPILED_READ_ONLY=1)",
                    folder.display()
                );
                Some(ro)
            }
            Err(why) => return Err(why),
        };
        let keeps = all.as_ref().is_some_and(Compiled::keeps);
        let mut anew = || {
            drop(all.take());
            all = Some(begun_anew(folder, head)?);
            Ok(())
        };
        // (A process that only compiles may have other company than the game, and it is the game that has to read right.)
        let anew: Option<sampler_places::Anew> = if prepare::only_compiles().is_none() && keeps { Some(&mut anew) } else { None };
        // (AMD's driver has no such table: a sampler of a program stands in what it compiled. The question wants to the last bit what an NVIDIA card
        // reads, and with a wrong answer nothing at all would be kept.)
        if !super::card::is_amds() || std::env::var("XIAOHU_NATIVE_SAMPLER_PLACES").is_ok_and(|v| v.trim() == "1") {
            sampler_places::hold(device, queue, folder, anew)?;
        }
        all.ok_or_else(|| "they are open no more".to_owned())
    });
    let compiled = compiled.map_err(say).ok();
    if compiled.is_some() {
        let own = driver::with_its_own(device);
        tracing::info!("PC renderer: compiled pipelines are kept in {}; what Windows and the driver keep of them {own}", folder.display());
    }
    // (Such a process draws nothing, and the game may be running beside it.)
    if prepare::only_compiles().is_some() {
        return (compiled, None, Drawn::read(folder));
    }
    match Drawn::open(folder) {
        Ok((drawn, before)) => (compiled, Some(drawn), before),
        Err(why) => {
            say(why);
            (compiled, None, Vec::new())
        }
    }
}

/// The kept pipelines of a folder, without any. (They begin anew with another card, and nobody's looks like this.) So the next step before play finds
/// that everything is missing.
fn begun_anew(folder: &Path, head: [u8; HEAD]) -> Result<Compiled, String> {
    drop(Compiled::open(folder, [0; HEAD])?);
    Compiled::open(folder, head)
}

/// The pipelines this driver's compiler crashes on, as far as that is known. The log names them.
pub(super) fn broken(device: &ID3D12Device, folder: Option<&Path>) -> Option<Broken> {
    let mut broken = Broken::open(folder?, &compiled::card(device).ok()?);
    if super::filling::amds_compiler() {
        broken = broken.after_play();
    }
    broken.say();
    Some(broken)
}

/// The driver would fill the PC over one pipeline: the game begins again without it. (If it could not be put on the list, that would happen again and
/// again: then the game only ends.)
fn without_it(is_listed: bool) {
    if is_listed { crate::system::again(Vec::new(), Vec::new()) } else { crate::system::end("a pipeline the driver finds no end with, which could not be put on the list") }
}

/// Replaces the engine's graphics functions. On an error the title must not be started: it would draw with half of each.
///
/// # Safety
/// `base` is where the build all of this is for is mapped, for good, and none of its code has run. Behind [`super::card`].
pub unsafe fn install(base: usize, places: &Places) -> Result<(), String> {
    let card::Card { device, graphics, .. } = card::get().ok_or("PC renderer: there is no device")?;
    let device = device.clone();
    crate::system::priority::begin();
    let folder = folder(places);
    super::work::start(&device);
    prepare::before_play(&device, places);
    let (compiled, drawn, before) = kept(&device, graphics, folder.as_deref());
    super::rr::made::if_wanted(&places.programs.with_file_name("render.raw.pack"));
    let mut pack = Pack::open(&places.programs)?.with_others(std::env::var_os("XIAOHU_NATIVE_PC_RENDER_SWAP").map(Into::into));
    if super::rr::raw_wanted() {
        pack = pack.with_raw(&places.programs.with_file_name("render.raw.pack"));
    }
    let pack = Arc::new(pack.with_more(&places.more()));
    if xiaohu_native_core::switch::on("XIAOHU_NATIVE_PACK_READ_AHEAD") {
        if pack_read_ahead_fits(true, crate::system::ram::is_careful(), crate::system::ram::now()) {
            tracing::info!("PC renderer: reading native.pack ahead in the background (XIAOHU_NATIVE_PACK_READ_AHEAD=1)");
            pack.read_ahead();
        } else {
            tracing::info!("PC renderer: native.pack read-ahead skipped (little free memory; XIAOHU_NATIVE_PACK_READ_AHEAD=1)");
        }
    }
    super::rr::raw_is_there(pack.any_raw());
    let most = std::env::var("XIAOHU_NATIVE_PC_RENDER_PIPELINES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or_else(kept_here);
    let threads = pipeline_threads(std::env::var("XIAOHU_NATIVE_PC_PIPELINE_THREADS").ok().as_deref(), xiaohu_native_core::few::counted());
    tracing::info!("PC renderer: {threads} threads make pipelines (XIAOHU_NATIVE_PC_PIPELINE_THREADS=auto: by the processors)");
    let pipelines = Pipelines::with(&device, pack.clone(), super::filling::threads_in_play(threads), compiled)?.at_most(most).without(broken(&device, folder.as_deref()).map(|broken| if super::filling::amds_compiler() { broken.in_play() } else { broken })).guarded(without_it);
    let pipelines = if super::defer::on() { pipelines.resting(super::defer::others_rest).deferring(frames::world_drawn) } else { pipelines };
    let yields = &crate::engine::parts::BESIDE_YIELDS;
    let pipelines = if !yields.wanted() {
        pipelines
    } else if super::defer::on() {
        yields.is_not("XIAOHU_NATIVE_PC_RENDER_DEFER=1 does the same");
        pipelines
    } else {
        yields.is_there("while a draw stands for its pipeline no other is begun ahead, and in play one at a time");
        pipelines.yielding(|| crate::engine::parts::BESIDE_YIELDS.works(), frames::world_drawn)
    };
    let space = Arc::new(Space::new(&device)?);
    let asked_near = xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_RENDER_NEAR");
    let asked_written = xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_RENDER_NEAR_WRITTEN");
    let near = rest_near(crate::engine::threads::one_queue(), asked_near, asked_written);
    if asked_near && near == Near::No {
        tracing::warn!("PC renderer: XIAOHU_NATIVE_PC_RENDER_NEAR=1 ignored because more than one queue is active");
    } else if near == Near::Written {
        tracing::info!("PC renderer: targets, depth and what shaders write have the direct queue's own layouts (XIAOHU_NATIVE_PC_RENDER_NEAR_WRITTEN=1)");
    } else if near == Near::Home {
        tracing::info!("PC renderer: targets and depth rest in DIRECT_QUEUE_COMMON (XIAOHU_NATIVE_PC_RENDER_NEAR=1)");
    }
    if asked_written && !asked_near {
        tracing::warn!("PC renderer: XIAOHU_NATIVE_PC_RENDER_NEAR_WRITTEN=1 does nothing without XIAOHU_NATIVE_PC_RENDER_NEAR=1");
    }
    let mut textures = Textures::new(&device)?.on_one_queue(near);
    if super::mirror_ahead::on()
        && let Some(folder) = folder.as_deref()
    {
        textures = textures.with_mirror_ahead(folder.join(super::mirror_ahead::FILE));
    }
    let textures = Arc::new(textures);
    let tables = Arc::new(space.near(if super::space::small_rooms() { SMALL_TABLES } else { TABLES })?);
    let files = Files::new(&device)?;
    let views = Views::new(&device, space.clone(), textures.clone(), tables, files.clone())?;
    // A draw waits for its pipeline. What is left out may never come again: the engine fills tables its lighting divides by once, while it
    // starts, and draws into atlases when something appears.
    let wait = if std::env::var("XIAOHU_NATIVE_PC_RENDER_WAIT").is_ok_and(|v| v.trim() == "0") { Duration::ZERO } else { WAIT };
    let programs = Programs::new(pipelines, Box::new(device::described), wait).noted_in(drawn).with_raw_of(pack.clone()).deferring(super::defer::on().then(super::defer::Defer::new));
    super::rays::the_programs_find_normals(super::rays::wants_normals() && super::renewed::finds_normals(&pack));
    super::clock::start(&device);
    crate::panels::card_in_the_log();
    {
        let (space, views, all) = (space.clone(), views.clone(), space.clone());
        super::crash::ask(Box::new(move |va| space.what_is(va).or_else(|| views.beside(va))), Box::new(move || all.whereabouts()));
    }
    let lists = Arc::new(Submission::new(&device, graphics.clone(), space.mapper().clone())?);
    let screen = Arc::new(Screen::new(&device, lists.queue(0).clone(), textures.clone(), Box::new(Asked), |_| window::handle(), crate::panels::over)?);
    {
        let screen = Arc::downgrade(&screen);
        super::reset::screen_is(Box::new(move || screen.upgrade().is_some_and(|screen| screen.makes_room())));
    }
    // SAFETY: the caller's.
    let engine = unsafe { Engine::at(base) };
    let met = Arc::new(Met::new(pack));
    let made: &'static Device = Box::leak(Device::new(Parts {
        objects: Objects::new(lists.clone(), screen.clone(), base),
        writer: Writer::new(views.clone(), engine.views),
        files: files.clone(),
        hears: views.clone(),
        met: met.clone(),
        // SAFETY: as above.
        memory: unsafe { crate::system::allocator(base) },
        pace: Pace::new(frames::most, frames::begins),
    }));
    super::libraries::device_is(made.address());
    let r = Arc::new(Renderer::new(&device, engine, space, textures, views.clone(), programs, lists.clone())?);
    if super::careful::on(super::careful::Part::Record) {
        let (files, r) = (files.clone(), r.clone());
        super::crash::ask_heaps(Box::new(move |object, va| files.heap_there(object, va).or_else(|| r.rays.heap_there(object))));
    }
    let thread = |name: String, f: Box<dyn FnOnce() + Send>| {
        std::thread::Builder::new().name(name).spawn(f).map(drop).map_err(|e| format!("PC renderer: a thread: {e}"))
    };
    {
        let f = files.clone();
        thread("pc-files".into(), Box::new(move || {
            crate::system::cores::prefer_slow();
            f.work();
        }))?;
    }
    for i in 0..LOAD_THREADS {
        let f = files.clone();
        thread(format!("pc-loads-{i}"), Box::new(move || {
            crate::system::cores::prefer_slow();
            f.work_loads();
        }))?;
    }
    {
        let f = files.clone();
        thread("pc-keeps".into(), Box::new(move || {
            crate::system::cores::prefer_slow();
            f.work_keeps();
        }))?;
    }
    // (The functions in place of its streaming name textures by handles, and write views of them without the device.)
    if !handles::answer(files, Writer::new(views, r.engine.views)) {
        return Err("PC renderer: it is there already".into());
    }
    if let Some(folder) = folder {
        let (known, r) = (known(places), r.clone());
        // (Behind what draws wait for, on the threads that make those.)
        thread("pc-met".into(), Box::new(move || {
            crate::system::cores::prefer_slow();
            let make = |of: &_| drop(r.programs.pipelines.prepare(of, false));
            // (With `XIAOHU_NATIVE_PC_RENDER_RELATIVES=1` one after the other, and the forms that fade.)
            let one_by_one = (super::relative::on() && !super::filling::amds_compiler()).then(|| {
                let r = r.clone();
                super::relative::maker(move |of, quad| r.programs.pipelines.prepare(of, quad))
            });
            let one_by_one = one_by_one.and_then(|made| made.inspect_err(|e| tracing::warn!("PC renderer: a thread: {e}")).ok());
            if let Some(make) = &one_by_one {
                return met.work(&folder, &known, Some(make));
            }
            met.work(&folder, &known, if super::met::Met::makes_at_once() { Some(&make) } else { None });
        }))?;
    }
    {
        let l = lists.clone();
        thread("pc-landed".into(), Box::new(move || l.work()))?;
        let l = lists.clone();
        thread("pc-lists".into(), Box::new(move || l.make_ready()))?;
    }
    {
        let (r, mapper) = (r.clone(), r.space.mapper().clone());
        thread("pc-memory".into(), Box::new(move || r.space.work()))?;
        let copies = mapper.clone();
        thread("pc-mapping".into(), Box::new(move || mapper.work()))?;
        thread("pc-copies".into(), Box::new(move || copies.work_copies()))?;
    }
    {
        let (r, lists) = (r.clone(), lists.clone());
        let mut tell = std::env::var("XIAOHU_NATIVE_PC_RENDER_LEARN").is_ok_and(|v| v.trim() == "0").then(|| device.clone());
        let keep_device = (driver::keeps_wanted() && tell.is_none()).then(|| device.clone());
        let turns = move || {
            let (mut driver_last, mut threads) = (None, thread_times::asked());
            let (mut world_since, mut committed) = (None, false);
            for turn in 0u64.. {
                std::thread::sleep(TURN);
                if turn.is_multiple_of(5) {
                    driver::look(&mut driver_last);
                    if let Some(times) = &mut threads {
                        times.look();
                    }
                }
                if let Some(Err(why)) = tell.as_ref().map(driver::learnt_nothing) {
                    tracing::warn!(why, "PC renderer: the driver goes on learning");
                    tell = None;
                }
                if let Some(dev) = keep_device.as_ref().filter(|_| !committed && frames::world_drawn()) {
                    let since = *world_since.get_or_insert_with(Instant::now);
                    if driver::should_commit_midplay(Some(since), Instant::now(), committed) {
                        committed = true;
                        match driver::commit_learnt(dev, Duration::ZERO) {
                            Ok(out) => tracing::info!(
                                "PC renderer: committed driver background shader measurements (mid-play, further_desired={}; {}=1)",
                                out.further_desired,
                                driver::KEEPS_SWITCH,
                            ),
                            Err(why) => tracing::warn!(why, "PC renderer: could not commit driver background shader measurements"),
                        }
                    }
                }
                // SAFETY: a draw has a pipeline in its list, or is through with it, within microseconds; or the title stands still for good.
                unsafe { r.programs.turn(&|when| lists.through(when)) };
            }
        };
        thread("pc-pipelines".into(), Box::new(turns))?;
    }
    {
        let r = r.clone();
        let build = blake3::Hash::from_hex(crate::title::BUILD).ok();
        // SAFETY: the engine's own time of its last frame, eight bytes at an address of eight's multiple, there as long as the program is. It is only
        // ever stored to and compared.
        let beats = build.and_then(|build| xiaohu_native_loader::watchdog_heartbeat(base, &build)).map(|at| unsafe { &*(at as *const AtomicU64) });
        let turns = move || {
            let mut since = None;
            building::turns(&mut || {
                since = beats.and_then(|beats| alive(beats, r.programs.waiting(), since));
                r.programs.waits()
            })
        };
        thread("pc-alive".into(), Box::new(turns))?;
    }
    if crate::engine::parts::SHADER_KIN.wanted() {
        crate::engine::parts::SHADER_KIN.is_there("creation-order sibling shaders are preloaded from disk before first draw");
        let (r, lists, known_before) = (r.clone(), known(places), before.clone());
        let follow = move || {
            crate::system::cores::prefer_slow();
            // SAFETY: plain priority call on the worker thread itself.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            r.programs.follow(|| {
                let began = Instant::now();
                let kin = super::kin::Listed::of(lists.iter().map(PathBuf::as_path), &known_before);
                drop((lists, known_before));
                tracing::info!(ms = began.elapsed().as_millis() as u64, "pc-kin: creation-order shader siblings indexed (XIAOHU_NATIVE_SHADER_KIN=0: off)");
                kin
            });
        };
        thread("pc-kin".into(), Box::new(follow))?;
    }
    // (Where the camera is, the engine says once its code was found as expected: until then, and without that, the thread looks and finds no place.)
    if crate::engine::parts::PIPELINES_BY_PLACE.wanted()
        && let Some(folder) = self::folder(places)
    {
        let (r, before) = (r.clone(), before.clone());
        let by_place = move || {
            crate::system::cores::prefer_slow();
            // SAFETY: plain priority call on the worker thread itself.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            let pipelines = &r.programs.pipelines;
            let hands = super::by_place::Hands {
                at: &|| super::frames::world_drawn().then(crate::engine::camera_place::now).flatten(),
                turn: &|| pipelines.turn_now(),
                wanted_since: &|turn| pipelines.wanted_since(turn),
                room: &|| super::kin::has_headroom(crate::system::ram::now()),
                ask: &|of, quad| pipelines.prepare_beside(of, quad),
                works: &|| crate::engine::parts::PIPELINES_BY_PLACE.works(),
                limit: &|| {
                    let beside = super::pipelines::beside_first();
                    super::by_place::ask_limit(
                        beside,
                        if beside { pipelines.ahead_workers_in_play() } else { 0 },
                        beside && pipelines.stood_within(super::by_place::COOLDOWN),
                    )
                },
            };
            super::by_place::work(&folder, before, TURN, hands);
        };
        thread("pc-by-place".into(), Box::new(by_place))?;
    }
    {
        let (r, own) = (r.clone(), prepare::own_list(places));
        // (A run as on a PC that never played: what this one drew with is written down as always, and not made ahead.)
        let before = if crate::system::ram::on("XIAOHU_NATIVE_PC_RENDER_OWN_DRAWN") { before } else { Vec::new() };
        let ahead = move || {
            crate::system::cores::prefer_slow();
            r.programs.ahead(&before);
            let began = Instant::now();
            let [usual, missing, more] = r.programs.usual(&before, crate::system::ram::now());
            let took = began.elapsed().as_secs_f64() * 1000.0;
            tracing::info!(
                "PC renderer: made ahead: of {} pipelines this PC drew with, and {usual} more that runs usually draw with ({took:.0} ms); of those {missing} are not on \
                 disk and {more} find no room",
                before.len()
            );
            // (Not AMD's: this thread is none of those a crash of its may cost.)
            if !super::filling::amds_compiler() {
                match driver::wake(&device) {
                    Ok(took) => tracing::info!("PC renderer: the driver's compiler is awake after {:.0} ms", took.as_secs_f64() * 1000.0),
                    Err(why) => tracing::warn!(why, "PC renderer: the driver's compiler was not woken"),
                }
            }
            // (What a draw asked for meanwhile is waited for with them.)
            while r.programs.waiting() > 0 && began.elapsed() < Duration::from_secs(300) {
                std::thread::sleep(Duration::from_millis(50));
            }
            tracing::info!("PC renderer: what was to be made ahead is there {:.1} s after it was begun; {} still wait", began.elapsed().as_secs_f64(), r.programs.waiting());
            let new = r.programs.keep(&own);
            if new > 0 {
                let done = if super::filling::amds_compiler() { "wait to be compiled" } else { "are compiled and kept" };
                tracing::info!("PC renderer: {new} pipelines the last runs met {done}");
            }
            // (By now the engine has made most of its pipelines, and all when it draws the world: then the rest is known by name.)
            let mut mirrors = r.programs.mirrors(&before, crate::system::ram::now());
            let mut early = EarlyMirrors::new(mirrors);
            let since = Instant::now();
            while !frames::world_drawn() && since.elapsed() < Duration::from_secs(1800) {
                std::thread::sleep(Duration::from_millis(250));
                mirrors += early.step(super::pipelines::calm_pipelines(), r.programs.waiting(), || r.programs.mirrors(&before, crate::system::ram::now()));
            }
            mirrors += r.programs.mirrors(&before, crate::system::ram::now());
            if super::pipelines::calm_pipelines() {
                tracing::info!(
                    "PC renderer: {mirrors} pipelines more are made ahead for the first mirror ({} before the world drew; XIAOHU_NATIVE_PC_RENDER_MIRRORS_AHEAD=0: none)",
                    early.found
                );
            } else {
                tracing::info!("PC renderer: {mirrors} pipelines more are made ahead for the first mirror (XIAOHU_NATIVE_PC_RENDER_MIRRORS_AHEAD=0: none)");
            }
            if let Some(shadows) = r.programs.ray_shadows() {
                tracing::info!("PC renderer: {shadows} pipelines more are made ahead for the sun's traced shadows (XIAOHU_NATIVE_PC_RENDER_RAY_SHADOWS_AHEAD=1)");
            }
            if super::defer::on() {
                let compute = r.programs.compute_ahead(&before, crate::system::ram::now());
                tracing::info!("PC renderer: {compute} compute pipelines more are made ahead (XIAOHU_NATIVE_PC_RENDER_DEFER=1)");
            }
        };
        thread("pc-ahead".into(), Box::new(ahead))?;
    }
    if r.textures.wants_mirror_ahead() {
        let textures = r.textures.clone();
        thread("pc-mirror-ahead".into(), Box::new(move || {
            crate::system::cores::prefer_slow();
            textures.work_mirror_ahead();
        }))?;
    }
    if r.programs.brings_neighbours() {
        let r = r.clone();
        thread("pc-beside".into(), Box::new(move || {
            crate::system::cores::prefer_slow();
            r.programs.work_beside();
        }))?;
    }
    super::scribe::start().and_then(|()| super::porter::start()).map_err(|e| format!("PC renderer: a thread: {e}"))?;
    super::looks::start().map_err(|e| format!("PC renderer: a thread: {e}"))?;
    // SAFETY: as above, and no code of the title runs yet.
    unsafe { hooks::install(base, r, lists, screen, made) }.map_err(|e| format!("PC renderer: {e}"))?;
    tracing::info!("PC renderer: it is in the engine's place");
    Ok(())
}

/// The engine ends itself when none of its frames got anywhere for 30 seconds. A draw waits for its pipeline, and where a world is entered for the
/// first time on a PC that has none of them yet, one frame waits for hundreds, half a minute and more. So the engine is told that it gets on for as long
/// as pipelines are being made; when none is, a frame that stands still ends it as before. Returns since when they are made without a pause.
fn alive(beats: &AtomicU64, waiting: u64, since: Option<Instant>) -> Option<Instant> {
    if waiting == 0 {
        if let Some(began) = since.filter(|s| s.elapsed() >= Duration::from_secs(10)) {
            tracing::info!("PC renderer: pipelines were being made for {:.0} s without a pause; they are there now", began.elapsed().as_secs_f64());
        }
        return None;
    }
    beats.fetch_add(1, Ordering::Relaxed);
    since.or_else(|| Some(Instant::now()))
}

/// With `calm_pipelines`: poll `mirrors()` at most once every 2 s (8 x 250 ms) during loading while nothing else is waiting,
/// until `world_drawn()` ends the loading loop (catching mirror shaders registered in later loading waves).
const EARLY_MIRROR_TICKS: u32 = 8;

struct EarlyMirrors {
    ticks: u32,
    found: usize,
}

impl EarlyMirrors {
    fn new(found: usize) -> Self {
        Self { ticks: 0, found }
    }

    fn step(&mut self, calm: bool, waiting: u64, mut load: impl FnMut() -> usize) -> usize {
        self.ticks = self.ticks.wrapping_add(1);
        if !calm || waiting > 0 || !self.ticks.is_multiple_of(EARLY_MIRROR_TICKS) {
            return 0;
        }
        let added = load();
        self.found += added;
        added
    }
}

/// Minimum free physical memory required before prefetching `native.pack` in play (`XIAOHU_NATIVE_PACK_READ_AHEAD=1`).
const PACK_PREFETCH_FREE: u64 = 4 << 30;

fn pack_read_ahead_fits(wanted: bool, careful: bool, ram: Option<crate::system::ram::Ram>) -> bool {
    wanted && !careful && ram.is_some_and(|r| r.free >= PACK_PREFETCH_FREE)
}

/// Which textures have the direct queue's own layouts: none unless asked (`XIAOHU_NATIVE_PC_RENDER_NEAR=1`) and on one queue; what shaders write only when that
/// is asked for besides (`XIAOHU_NATIVE_PC_RENDER_NEAR_WRITTEN=1`).
fn rest_near(one_queue: bool, asked: bool, written: bool) -> Near {
    match (one_queue && asked, written) {
        (false, _) => Near::No,
        (true, false) => Near::Home,
        (true, true) => Near::Written,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_layout_needs_both_the_switch_and_one_queue() {
        for written in [false, true] {
            assert_eq!([(true, false), (false, false), (false, true)].map(|(one_queue, asked)| rest_near(one_queue, asked, written)), [Near::No; 3]);
        }
        assert_eq!([false, true].map(|written| rest_near(true, true, written)), [Near::Home, Near::Written]);
    }

    #[test]
    fn threads_for_pipelines_go_by_the_processors_only_when_asked_to() {
        assert_eq!([4, 6, 8, 12, 16, 32].map(|usable| pipeline_threads(Some(" auto"), usable)), [3, 3, 4, 6, 8, 8]);
        assert_eq!([None, Some("5"), Some("0"), Some("33"), Some("many")].map(|said| pipeline_threads(said, 4)), [8, 5, 8, 8, 8]);
    }

    #[test]
    fn the_engine_is_told_that_it_gets_on_only_while_pipelines_are_made() {
        let beats = AtomicU64::new(7);
        assert_eq!((alive(&beats, 0, None), beats.load(Ordering::Relaxed)), (None, 7));
        let since = alive(&beats, 3, None);
        assert_eq!((since.is_some(), beats.load(Ordering::Relaxed)), (true, 8));
        assert_eq!((alive(&beats, 1, since), beats.load(Ordering::Relaxed)), (since, 9));
        assert_eq!((alive(&beats, 0, since), beats.load(Ordering::Relaxed)), (None, 9));
    }

    #[test]
    fn pack_read_ahead_only_runs_when_asked_and_ram_permits() {
        let plenty = Some(crate::system::ram::Ram { all: 32 << 30, free: 12 << 30, promise: 12 << 30, promises: 32 << 30 });
        let tight = Some(crate::system::ram::Ram { all: 32 << 30, free: (4 << 30) - 1, promise: 12 << 30, promises: 32 << 30 });
        assert!(!pack_read_ahead_fits(false, false, plenty));
        assert!(!pack_read_ahead_fits(true, true, plenty));
        assert!(!pack_read_ahead_fits(true, false, tight));
        assert!(!pack_read_ahead_fits(true, false, None));
        assert!(pack_read_ahead_fits(true, false, plenty));
    }

    #[test]
    fn early_mirrors_polls_when_calm_and_idle_across_loading_waves() {
        let mut calls = 0;
        let mut off = EarlyMirrors::new(0);
        for _ in 0..24 {
            assert_eq!(off.step(false, 0, || { calls += 1; 5 }), 0);
        }
        assert_eq!((calls, off.found), (0, 0));

        let mut on = EarlyMirrors::new(0);
        // Busy startup (waiting > 0) skips polling even on the 8th tick.
        for _ in 0..EARLY_MIRROR_TICKS {
            assert_eq!(on.step(true, 1, || { calls += 1; 5 }), 0);
        }
        assert_eq!(calls, 0);
        // Idle 16th tick loads wave 1 (120 mirrors); 24th tick sees 0 during a pause; 32nd tick still catches wave 2 (45 mirrors).
        let mut seq = [120usize, 0, 45].into_iter();
        let mut got = 0;
        for _ in 0..(EARLY_MIRROR_TICKS * 3) {
            got += on.step(true, 0, || {
                calls += 1;
                seq.next().unwrap_or(0)
            });
        }
        assert_eq!((got, on.found, calls), (165, 165, 3));
    }
}

#[cfg(test)]
#[test]
fn what_is_kept_begins_anew_for_the_same_card() {
    let at = compiled::tests::folder("begun-anew");
    let head = [7; HEAD];
    let kept = Compiled::open(&at, head).unwrap();
    kept.put(1, vec![1; 1000]);
    drop(kept);
    assert_eq!(Compiled::open(&at, head).unwrap().len(), 1);
    let kept = begun_anew(&at, head).unwrap();
    assert_eq!(kept.len(), 0);
    kept.put(2, vec![2; 500]);
    drop(kept);
    let kept = Compiled::open(&at, head).unwrap();
    assert_eq!((kept.get(1), kept.get(2)), (None, Some(vec![2; 500])));
    drop(kept);
    let _ = std::fs::remove_dir_all(&at);
}
