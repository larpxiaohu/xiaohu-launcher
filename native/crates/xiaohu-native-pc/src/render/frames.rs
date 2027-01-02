//! The engine's frames as the rest of the program counts them: which one it is at, how many a second the player wants at the most, whether the world
//! is drawn yet, and how fast they are shown.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::System::Threading::{WaitOnAddress, WakeByAddressAll};

use super::meanwhile::Meanwhile;
use super::slow::Slow;

/// Films, menus and the pictures while the game loads have a few hundred draws; the world has thousands.
const WORLD: u64 = 1000;
/// A mod's camera inside a wall, or close before one, still has some 960 (1 Jan 2027, the Replay Editor's free camera); pictures of a load have 4 to 24.
const STILL: u64 = 300;
/// How often the log hears of the rate.
const SAID: Duration = Duration::from_secs(5);

/// Nought: as many as the engine likes.
static MOST: AtomicU32 = AtomicU32::new(0);
static BEGUN: AtomicU64 = AtomicU64::new(0);
static IN_THE_WORLD: AtomicBool = AtomicBool::new(false);

/// At most so many frames a second from here on, as the engine's settings have it; none: as many as the engine likes.
pub fn limit(most: Option<u32>) {
    MOST.store(most.unwrap_or(0), Relaxed);
}

pub(crate) fn most() -> Option<u32> {
    if super::idle::rests() {
        return Some(super::idle::RATE);
    }
    let asked = Some(MOST.load(Relaxed)).filter(|&n| n > 0);
    fewest([asked, for_screen(), unseen(), behind()])
}

/// Active frame-rate cap period (`Duration::ZERO` when uncapped).
pub(super) fn cap_period() -> Duration {
    most().filter(|&c| c > 0).map_or(Duration::ZERO, |c| Duration::from_secs(1) / c)
}

fn fewest(limits: [Option<u32>; 4]) -> Option<u32> {
    limits.into_iter().flatten().min()
}

/// Nought: as many as ever.
static BEHIND: AtomicU32 = AtomicU32::new(0);

/// At most so many frames a second from here on while another window is in front; nought: as many as ever.
pub(crate) fn limit_behind(most: u32) {
    BEHIND.store(most, Relaxed);
}

/// That, if it counts now: in the world, in the pause menu (which the game may go to by itself when it is left), or in F1. Not while the world loads (at the
/// start or on a later reload, for what loads goes by the frames), nor in a cutscene, nor while the benchmark of the menu runs, whose numbers would be this one.
fn behind() -> Option<u32> {
    let most = BEHIND.load(Relaxed);
    if most == 0 {
        return None;
    }
    behind_with(
        most,
        world_drawn(),
        OF_THE_WORLD.load(Relaxed) || crate::panels::open() || xiaohu_native_input::paused(),
        crate::script_watch::cutscene_plays(),
        crate::system::window::is_behind(),
        crate::scene::bench::runs(),
    )
}

fn behind_with(most: u32, drawn: bool, playing_or_paused: bool, cutscene: bool, behind: bool, bench: bool) -> Option<u32> {
    Some(most).filter(|&n| n > 0 && drawn && playing_or_paused && !cutscene && behind && !bench)
}

/// How long the window has to be put away.
const AWAY: Duration = Duration::from_secs(2);
/// The last frame was one of the world's.
static OF_THE_WORLD: AtomicBool = AtomicBool::new(false);

/// The console's own rate while the window is put away and nobody sees it: its presents wait for nothing, and the card would run as fast as it can. The
/// game itself goes on. Not while something loads, which goes by the frames, nor in menus. `XIAOHU_NATIVE_MINIMISED_FPS`: another rate, 10 to 240; 0: as
/// many as ever. From Classic's `minimised.rs` (GPL-3.0-or-later).
fn unseen() -> Option<u32> {
    static RATE: OnceLock<Option<u32>> = OnceLock::new();
    if !OF_THE_WORLD.load(Relaxed) || !crate::system::window::put_away(AWAY) {
        return None;
    }
    *RATE.get_or_init(|| rate_unseen(std::env::var("XIAOHU_NATIVE_MINIMISED_FPS").ok().as_deref()))
}

fn rate_unseen(said: Option<&str>) -> Option<u32> {
    const USUAL: u32 = 30;
    match said.unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => None,
        text => Some(text.parse::<u32>().ok().filter(|&n| n > 1).map_or(USUAL, |n| n.clamp(10, 240))),
    }
}

/// How many pictures the window's screen shows a second; nought: not known.
static SCREEN: AtomicU32 = AtomicU32::new(0);
static UNDER_SCREEN: AtomicBool = AtomicBool::new(false);
static FEW_REAL_WARN: AtomicBool = AtomicBool::new(false);

/// The window is on a screen that shows so many a second. (Windows says 0 or 1 where it does not know.)
pub(crate) fn screen_shows(hertz: u32) {
    SCREEN.store(if hertz > 1 { hertz } else { 0 }, Relaxed);
}

/// The screen's rate, once somebody has said it.
pub(crate) fn screen() -> Option<u32> {
    Some(SCREEN.load(Relaxed)).filter(|&hertz| hertz > 0)
}

/// Fewer frames where the finished ones, generated ones too, would be more than the screen shows (`stay_under_screen`).
pub(crate) fn keep_under_screen(on: bool) {
    UNDER_SCREEN.store(on, Relaxed);
}

/// The most of the engine's frames a second that a screen of `hertz` shows with `made` more to each: with a little to spare, for one that follows
/// the frames tears at its own rate (116 for 120 and 138 for 144, as `frame_rate` has them). Fewer than 30 nobody wants to play with.
fn under(hertz: u32, made: u32) -> u32 {
    const LEAST: u32 = 30;
    ((hertz - hertz.saturating_mul(hertz).div_ceil(3600).min(hertz)) / (made + 1)).max(LEAST)
}

/// That for this screen now, if the player wants it.
fn for_screen() -> Option<u32> {
    let hertz = Some(SCREEN.load(Relaxed)).filter(|&hertz| hertz > 0 && UNDER_SCREEN.load(Relaxed))?;
    Some(under(hertz, super::generate::to_a_frame()))
}

/// The screen's rate is what holds the frames back, and not the limit the player set.
pub(crate) fn screen_holds() -> bool {
    !super::idle::rests() && for_screen().is_some_and(|few| match MOST.load(Relaxed) {
        0 => true,
        asked => few < asked,
    })
}

/// For the menu's row.
pub(crate) fn screen_status() -> String {
    let (hertz, made) = (SCREEN.load(Relaxed), super::generate::to_a_frame());
    if hertz == 0 {
        return "Windows does not say how many pictures this screen shows a second, so nothing is held back".into();
    }
    let few = under(hertz, made);
    let all = few * (made + 1);
    let too_many = if all > hertz { ": still more than it shows, so choose a lower frame generation" } else { "" };
    match made {
        0 => format!("This screen shows {hertz} a second: at most {few} frames"),
        _ => format!("This screen shows {hertz} a second: at most {few} real frames, {all} with frame generation{too_many}"),
    }
}

/// Whether F1 warns when VSync with frame generation leaves fewer than 30 real frames a second (`fg_few_real_warn`). Off by default.
pub(crate) fn set_few_real_warn(on: bool) {
    FEW_REAL_WARN.store(on, Relaxed);
}

/// What a screen of `hertz` has room for: so many of the engine's own frames a second with `made` more to each, where that is fewer than 30. (Windows
/// says 59 of a screen with 59.94.)
fn few_real(hertz: u32, made: u32) -> Option<u32> {
    (hertz > 0 && made > 0 && (hertz + 1) / (made + 1) < 30).then_some(hertz / (made + 1))
}

/// For the menu, where the finished frames wait for the screen's refresh: its rate, how many times the frames there are, and the few real ones.
pub(crate) fn few_real_now() -> Option<[u32; 3]> {
    if !FEW_REAL_WARN.load(Relaxed) || !super::screen::pictures_wait() {
        return None;
    }
    let (hertz, made) = (SCREEN.load(Relaxed), super::generate::to_a_frame());
    few_real(hertz, made).map(|few| [hertz, made + 1, few])
}

/// All draws since the start, up to the frame that ended last.
pub(super) fn drawn() -> u64 {
    DRAWN.load(Relaxed)
}

/// The number of the frame the engine is at.
pub fn now() -> u64 {
    BEGUN.load(Relaxed)
}

/// The world has been drawn: the game is past its menus.
pub fn world_drawn() -> bool {
    IN_THE_WORLD.load(Relaxed)
}

/// The last frame was one of the world's (not a film, a menu, or a load).
pub(crate) fn of_the_world() -> bool {
    OF_THE_WORLD.load(Relaxed)
}

/// For whoever knows that the world was there a moment ago: whether the last frame can be one of it all the same, seen from a place with little in sight.
/// ([`of_the_world`] says no there, and a mod that is stopped for it can never fetch its camera out of the wall again.)
pub(crate) fn still_the_world() -> bool {
    LAST.load(Relaxed) >= STILL
}

/// A frame begins: its number.
pub(super) fn begins(_: Duration) -> u64 {
    BEGUN.fetch_add(1, Relaxed) + 1
}

/// The draws of the last frame.
static LAST: AtomicU64 = AtomicU64::new(0);
/// All draws since the start.
static DRAWN: AtomicU64 = AtomicU64::new(0);

/// A frame is over; `draws`: all since the start.
pub(super) fn ends(draws: u64) {
    let of_it = draws.saturating_sub(DRAWN.swap(draws, Relaxed));
    let world = of_it >= WORLD;
    OF_THE_WORLD.store(world, Relaxed);
    LAST.store(of_it, Relaxed);
    if world {
        IN_THE_WORLD.store(true, Relaxed);
    }
    if super::defer::on() {
        super::defer::frame(world);
    }
    super::awake::frame(of_it);
    crate::settings::tries::frame(world);
    crate::engine::car_detail::frame(of_it);
    crate::engine::models_by_pixels::frame();
    crate::engine::shadow_simpler::frame();
    crate::engine::trees_at_speed::frame();
    crate::engine::ray_gather::frame();
    crate::settings::world_at_speed::record_draws(of_it, world);
}

/// Whether this program's window is currently in the foreground.
pub(crate) fn in_front() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut of = 0;
    // SAFETY: plain queries.
    unsafe {
        let hwnd = GetForegroundWindow();
        !hwnd.is_null() && {
            GetWindowThreadProcessId(hwnd, &mut of);
            of == std::process::id()
        }
    }
}

/// How many the window has shown.
pub(crate) fn so_far() -> u64 {
    SHOWN.all.load(Relaxed)
}

/// Sleeps until it has shown more than `shown`, for `time` at the most; how many then (none: no more than that).
pub(super) fn next(shown: u64, time: Duration) -> Option<u64> {
    let until = Instant::now() + time;
    loop {
        let now = so_far();
        if now != shown {
            return Some(now);
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        // (In whole milliseconds, and none would be no wait at all.)
        let left = (left.as_micros().div_ceil(1000)).min(1000) as u32;
        // SAFETY: the word, and what it was, for as long as the call takes. (It comes back at once if that is not what is there any more.)
        let _ = unsafe { WaitOnAddress(SHOWN.all.as_ptr().cast(), (&raw const shown).cast(), 8, Some(left)) };
    }
}

/// What the window was given in the last second, and whether it was generated.
static GIVEN: Mutex<Given> = Mutex::new(Given(VecDeque::new()));

struct Given(VecDeque<(Instant, bool)>);

impl Given {
    fn one(&mut self, now: Instant, generated: bool) {
        self.0.push_back((now, generated));
        self.old(now);
    }

    fn old(&mut self, now: Instant) {
        while self.0.front().is_some_and(|&(at, _)| now.saturating_duration_since(at) >= Duration::from_secs(1)) {
            self.0.pop_front();
        }
    }

    fn rate(&mut self, now: Instant) -> Option<u32> {
        self.old(now);
        self.0.iter().any(|&(_, generated)| generated).then_some(self.0.len() as u32)
    }

    /// The same to a tenth: from the first of them to the last. (Few: only how many there were.)
    fn rate_to_a_tenth(&mut self, now: Instant) -> Option<f32> {
        let many = self.rate(now)?;
        let took = self.0.back()?.0.saturating_duration_since(self.0.front()?.0).as_secs_f32();
        Some(if many > 10 && took > 0.5 { (many - 1) as f32 / took } else { many as f32 })
    }
}

/// The window was given a picture: one of the engine's, or a generated one between two of them.
pub(super) fn given(generated: bool) {
    GIVEN.lock().unwrap_or_else(PoisonError::into_inner).one(Instant::now(), generated);
}

/// How many pictures it was given in the last second, the generated ones too (none: there were none of those).
pub fn with_generated() -> Option<u32> {
    GIVEN.lock().unwrap_or_else(PoisonError::into_inner).rate(Instant::now())
}

/// ... to a tenth, as the fps line says it.
pub(crate) fn with_generated_to_a_tenth() -> Option<f32> {
    GIVEN.lock().unwrap_or_else(PoisonError::into_inner).rate_to_a_tenth(Instant::now())
}

/// How long one takes lately (nought: nobody knows yet).
pub(super) fn usual() -> Duration {
    SHOWN.usual()
}

/// Somebody asks for [`real_rate`]; and that rate (nought: not known yet).
static FOLLOWED: AtomicBool = AtomicBool::new(false);
static REAL: AtomicI32 = AtomicI32::new(0);
/// Play goes on for so long before the rate is looked at (again).
const REAL_EVERY: Duration = Duration::from_secs(2);

/// From now on [`real_rate`] is known.
pub(crate) fn follow_real_rate() {
    FOLLOWED.store(true, Relaxed);
}

/// How many of the engine's frames (not generated ones) there are a second in play, as a steady whole number: what is held on to through pauses,
/// menus and loads, whose own rate says nothing. None: there was no play yet.
pub(crate) fn real_rate() -> Option<i32> {
    Some(REAL.load(Relaxed)).filter(|&rate| rate > 0)
}

/// With each frame that is shown `now`.
fn follow_real(now: Instant) {
    static SINCE: Mutex<Option<Instant>> = Mutex::new(None);
    let plays = OF_THE_WORLD.load(Relaxed) && !xiaohu_native_input::paused() && !crate::panels::open() && !super::idle::rests() && unseen().is_none() && behind().is_none();
    let mut since = SINCE.lock().unwrap_or_else(PoisonError::into_inner);
    if !plays {
        *since = None;
    } else if now.saturating_duration_since(*since.get_or_insert(now)) >= REAL_EVERY {
        *since = Some(now);
        if let Some(rate) = steady(REAL.load(Relaxed), usual()) {
            REAL.store(rate, Relaxed);
        }
    }
}

/// The rate for frames that take `usual`: `before` as long as it is within a twelfth of that, so that it does not go up and down with every look; and
/// one of the title's own modes where it is that by a hair. (None: nobody knows how long they take.)
fn steady(before: i32, usual: Duration) -> Option<i32> {
    if usual.is_zero() {
        return None;
    }
    let rate = (1.0 / usual.as_secs_f64()).round().clamp(1.0, 1000.0) as i32;
    if before > 0 && (rate - before).abs() * 12 <= before {
        return Some(before);
    }
    Some([30, 40, 60, 120].into_iter().find(|mode| (rate - mode).abs() * 30 <= *mode).unwrap_or(rate))
}

/// Frames at or above this duration emit an extra diagnostic line naming stages, driver calls, GPU/pipeline queues, write I/O, and background driver threads.
const HANG: Duration = Duration::from_millis(100);

/// Formats the extra diagnostic line emitted only for frames >= [`HANG`].
#[allow(clippy::too_many_arguments)]
fn hang_detail(
    number: u64,
    prev_shown: Instant,
    now: Instant,
    took: Duration,
    recorded: Option<super::stages::Recorded>,
    frame_end: Option<Instant>,
    hang_calls: Option<String>,
    card_max_us: u64,
    written_bytes: Option<u64>,
    queues: Option<String>,
    bg_threads: String,
) -> Option<String> {
    if took < HANG {
        return None;
    }
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let mut parts: Vec<String> = Vec::new();
    if let Some(rec) = recorded {
        let before_rec = ms(rec.began.saturating_duration_since(prev_shown));
        let rec_ms = ms(rec.done);
        let rec_end = rec.began + rec.done;
        let job_info = rec.last_job();
        if let Some(end_at) = frame_end
            && end_at >= prev_shown
        {
            let rec_to_end = ms(end_at.saturating_duration_since(rec_end));
            let end_to_show = ms(now.saturating_duration_since(end_at));
            parts.push(format!("stages: before rec {before_rec:.1} ms, rec {rec_ms:.1} ms ({job_info}), rec->end {rec_to_end:.1} ms, end->show {end_to_show:.1} ms"));
        } else {
            let after_rec = ms(now.saturating_duration_since(rec_end));
            parts.push(format!("stages: before rec {before_rec:.1} ms, rec {rec_ms:.1} ms ({job_info}), after rec {after_rec:.1} ms"));
        }
    } else if let Some(end_at) = frame_end
        && end_at >= prev_shown
    {
        parts.push(format!("stages: before end {:.1} ms, end->show {:.1} ms", ms(end_at.saturating_duration_since(prev_shown)), ms(now.saturating_duration_since(end_at))));
    }
    if let Some(calls) = hang_calls {
        parts.push(format!("slow calls: {calls}"));
    }
    if card_max_us > 0 {
        parts.push(format!("card list max {:.1} ms", card_max_us as f64 / 1000.0));
    }
    if let Some(written) = written_bytes {
        parts.push(format!("{:.2} MiB written", written as f64 / (1024.0 * 1024.0)));
    }
    if let Some(q) = queues {
        parts.push(q);
    }
    parts.push(bg_threads);
    Some(format!("hang detail for frame {number} ({:.1} ms): {}", ms(took), parts.join("; ")))
}

/// It shows another one.
pub(super) fn shown() {
    static RATE: Mutex<Option<Rate>> = Mutex::new(None);
    let (now, drawn) = (Instant::now(), DRAWN.load(Relaxed));
    crate::system::priority::look(now);
    let (past, slow, felt, hang, stages) = {
        let mut rate = RATE.lock().unwrap_or_else(PoisonError::into_inner);
        let rate = rate.get_or_insert_with(|| Rate::from(now, Duration::ZERO, drawn));
        let prev_shown = rate.last;
        let (took, usual) = (now.saturating_duration_since(prev_shown), SHOWN.usual());
        let is_hang = world_drawn() && took >= HANG;
        SHOWN.one(took);
        if !usual.is_zero() && took > super::slow::late(usual) {
            super::defer::is_late();
        }
        crate::engine::title_ends::frame();
        crate::system::reads_frame(took, world_drawn());
        if world_drawn() {
            crate::engine::jobs::frame(took);
            crate::engine::parts::frame(took);
        }
        let lately = super::meanwhile::lately();
        let since = rate.meanwhile.frame();
        // (Whoever else asks whether the PC is full, by the same reading: also outside the world, so that nothing stays as a drive left it.)
        crate::engine::jobs::any_frame();
        let card_max_us = super::submit::take_frame_card_max_us();
        let card_max = super::submit::format_card_max(card_max_us);
        let hang_calls = super::slow::take_hang_calls(is_hang);
        let written_bytes = since.as_ref().map(super::meanwhile::Since::written_bytes);
        // (What the engine's thread made is shown one or two frames later.)
        let felt = rate.slow.frame(so_far(), took, usual).filter(|_| world_drawn()).map(|line| {
            let parts = [
                super::tick::longest_or_active(took + 2 * usual, is_hang),
                super::reflex::last_sleep(took + 2 * usual),
                card_max,
                since.map(|s| s.to_string()),
                lately,
                crate::engine::order::recorded().and_then(|recorded| recorded.in_words(prev_shown, now)),
            ];
            (line, parts.into_iter().flatten().map(|p| format!("; {p}")).collect::<String>())
        });
        let hang = is_hang.then_some((so_far(), prev_shown, took, hang_calls, card_max_us, written_bytes));
        let stages = if world_drawn() { super::stages::shown(so_far(), now, took, usual) } else { Vec::new() };
        let past = rate.one(now, drawn);
        let slow = if past.is_some() { rate.slow.told() } else { Vec::new() };
        (past, slow, felt, hang, stages)
    };
    crate::test_drive::meter::shown(now, drawn);
    if FOLLOWED.load(Relaxed) {
        follow_real(now);
    }
    if let Some((line, pc)) = felt {
        let memory = super::card::memory().map_or(String::new(), |memory| format!("; {}", super::card::memory_line(memory)));
        tracing::info!("{line}{memory}; the driver's own threads worked {:.1} ms a second lately{pc}", super::driver::lately());
    }
    if let Some((number, prev_shown, took, hang_calls, card_max_us, written_bytes)) = hang
        && let Some(detail) = hang_detail(
            number,
            prev_shown,
            now,
            took,
            crate::engine::order::recorded(),
            super::hooks::last_frame_end(),
            hang_calls,
            card_max_us,
            written_bytes,
            super::hooks::hang_snapshot(),
            super::driver::hang_threads(),
        )
    {
        tracing::info!("{detail}");
    }
    stages.iter().for_each(|line| tracing::info!("{line}"));
    if let Some(past) = past {
        let memory = super::card::memory();
        let all = with_generated().map_or(String::new(), |n| format!("; {n} fps with generated ones"));
        tracing::info!("{past}{all}{}", memory.map_or(String::new(), |memory| format!("; {}", super::card::memory_line(memory))));
        slow.iter().for_each(|long| tracing::info!("{long}"));
        if let Some(sum) = super::stages::sum() {
            tracing::info!("{sum}");
        }
        let mut times: Vec<_> = SHOWN.back().take(past.frames as usize).map(ms).collect();
        crate::session::figures(&mut times, past.gone, past.draws, memory);
    }
}

fn ms(microseconds: u32) -> f32 {
    microseconds as f32 / 1000.0
}

/// The frames the window has shown: how many, and how long the last of them took (microseconds), each in the place its number leaves over.
struct Shown {
    all: AtomicU64,
    took: [AtomicU32; 1 << 14],
}

static SHOWN: Shown = Shown { all: AtomicU64::new(0), took: [const { AtomicU32::new(0) }; 1 << 14] };

impl Shown {
    /// One more. (One thread shows them.)
    fn one(&self, took: Duration) {
        let n = self.all.load(Relaxed);
        self.took[n as usize % self.took.len()].store(took.as_micros().try_into().unwrap_or(u32::MAX), Relaxed);
        self.all.store(n + 1, Relaxed);
        // SAFETY: only the address counts.
        unsafe { WakeByAddressAll(self.all.as_ptr().cast()) };
    }

    /// The one in the middle of the last ninety, by how long they took: a few long ones do not change that.
    fn usual(&self) -> Duration {
        let mut last = [0; 90];
        let n = self.back().zip(&mut last).map(|(took, to)| *to = took).count();
        if n < last.len() / 3 {
            return Duration::ZERO;
        }
        Duration::from_micros(u64::from(*last[..n].select_nth_unstable(n / 2).1))
    }

    /// How long they took, from the last one back. (The first is left out: nobody knows how long it took. So is the one whose place the next gets.)
    fn back(&self) -> impl Iterator<Item = u32> {
        let all = self.all.load(Relaxed);
        (all.saturating_sub(self.took.len() as u64 - 1).max(1)..all).rev().map(|n| self.took[n as usize % self.took.len()].load(Relaxed))
    }

    fn last_minute(&self) -> Vec<f32> {
        let mut gone = 0;
        let within = |&t: &u32| {
            let within = gone < 60_000_000u64;
            gone += u64::from(t);
            within
        };
        let mut times: Vec<_> = self.back().take_while(within).map(ms).collect();
        times.reverse();
        times
    }
}

/// How long the frames of the last minute took, in milliseconds, the oldest first. (Of very many the last.)
pub fn last_minute() -> Vec<f32> {
    SHOWN.last_minute()
}

/// How fast frames come.
struct Rate {
    since: Instant,
    last: Instant,
    /// The draws there had been when it began.
    drawn: u64,
    frames: u32,
    longest: Duration,
    /// How long one took in the time before (nought: nobody knows), and how many have taken more than twice that since: what a player feels.
    usual: Duration,
    long: u32,
    slow: Slow,
    meanwhile: Meanwhile,
}

/// Some seconds of frames.
struct Past {
    frames: u32,
    gone: Duration,
    longest: Duration,
    long: u32,
    draws: u64,
}

impl std::fmt::Display for Past {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (each, longest) = (self.gone.as_secs_f64() / f64::from(self.frames), self.longest.as_secs_f64());
        write!(f, "{:.1} fps, {:.1} ms a frame, the longest {:.1} ms", 1.0 / each, each * 1000.0, longest * 1000.0)?;
        if self.long > 0 { write!(f, ", {} long", self.long) } else { Ok(()) }
    }
}

impl Rate {
    fn from(now: Instant, usual: Duration, drawn: u64) -> Rate {
        Rate { since: now, last: now, drawn, frames: 0, longest: Duration::ZERO, usual, long: 0, slow: Slow::default(), meanwhile: Meanwhile::default() }
    }

    /// Another frame, with so many draws since the start; what the last seconds were like, if it is time to say so.
    fn one(&mut self, now: Instant, drawn: u64) -> Option<Past> {
        let took = now.saturating_duration_since(self.last);
        // (The one it begins with took no time that anybody knows of.)
        self.frames += u32::from(now != self.since);
        self.last = now;
        self.longest = self.longest.max(took);
        self.long += u32::from(!self.usual.is_zero() && took > 2 * self.usual);
        let gone = now.saturating_duration_since(self.since);
        if gone < SAID || self.frames == 0 {
            return None;
        }
        let past = Past { frames: self.frames, gone, longest: self.longest, long: self.long, draws: drawn.saturating_sub(self.drawn) };
        let (slow, meanwhile) = (std::mem::take(&mut self.slow), std::mem::take(&mut self.meanwhile));
        *self = Rate { slow, meanwhile, ..Rate::from(now, gone / past.frames, drawn) };
        Some(past)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rate_is_said_every_few_seconds_with_the_longest_frame() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut rate = Rate::from(start, Duration::ZERO, 700);
        // (Each frame has five draws.)
        let mut drawn = 700;
        let mut one = |rate: &mut Rate, now| {
            drawn += 5;
            rate.one(now, drawn).map(|past| (past.to_string(), past.frames, past.draws))
        };
        assert_eq!(one(&mut rate, start), None);
        // Twenty a second, one of them late. (Nobody knows yet what is usual.)
        let said: Vec<_> = (1..=97).map(|i| i * 50).chain([4990, 5000, 5050]).filter_map(|ms| one(&mut rate, at(ms))).collect();
        assert_eq!(said, [("19.8 fps, 50.5 ms a frame, the longest 140.0 ms".to_owned(), 99, 500)]);
        // The next count begins where that one ended, and knows what is usual.
        assert_eq!((rate.since, rate.frames, rate.usual), (at(5000), 1, Duration::from_millis(5000) / 99));
        let said: Vec<_> = [5140, 5200, 5310].into_iter().chain((7..=100).map(|i| 5010 + i * 50)).filter_map(|ms| one(&mut rate, at(ms))).collect();
        assert_eq!(said, [("19.6 fps, 51.1 ms a frame, the longest 110.0 ms, 1 long".to_owned(), 98, 490)]);
        assert_eq!(one(&mut rate, at(17000)), Some(("0.1 fps, 6990.0 ms a frame, the longest 6990.0 ms, 1 long".to_owned(), 1, 5)));
    }

    #[test]
    fn too_many_pictures_for_the_screen_leave_few_real_frames() {
        assert!(!FEW_REAL_WARN.load(Relaxed));
        assert_eq!([(75, 2), (60, 2), (60, 3), (144, 5), (165, 5)].map(|(hertz, made)| few_real(hertz, made)), [Some(25), Some(20), Some(15), Some(24), Some(27)]);
        // Thirty are enough, one of 59.94 Hz has them at 2x, and nothing is said without generated ones or of a screen nobody knows.
        assert_eq!([(60, 1), (59, 1), (119, 3), (144, 3), (240, 5), (24, 0), (0, 3)].map(|(hertz, made)| few_real(hertz, made)), [None; 7]);
    }

    #[test]
    fn the_real_rate_is_steady_and_follows_what_changes() {
        let of = |before, fps: f64| steady(before, Duration::from_secs_f64(1.0 / fps));
        assert_eq!(steady(60, Duration::ZERO), None);
        assert_eq!([29.6, 41.0, 59.2, 61.9, 117.0, 123.0].map(|fps| of(0, fps)), [30, 40, 60, 60, 120, 120].map(Some));
        assert_eq!([35.0, 52.0, 73.0, 97.0, 144.0].map(|fps| of(0, fps)), [35, 52, 73, 97, 144].map(Some));
        // Near enough to what was said: it stays. So it is never off by more than that.
        assert_eq!([(60, 55.0), (60, 65.0), (120, 111.0), (30, 32.0)].map(|(before, fps)| of(before, fps)), [60, 60, 120, 30].map(Some));
        assert_eq!([(60, 54.0), (60, 66.0), (120, 109.0), (30, 33.0)].map(|(before, fps)| of(before, fps)), [54, 66, 109, 33].map(Some));
    }

    #[test]
    fn generated_ones_are_counted_beside_the_engine_s() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut given = Given(VecDeque::new());
        (0..100).for_each(|i| given.one(at(i * 20), false));
        assert_eq!(given.rate(at(1980)), None, "none of them is generated");
        (0..200).for_each(|i| given.one(at(2000 + i * 10), i % 2 == 0));
        assert_eq!(given.rate(at(3990)), Some(100));
        assert_eq!(given.rate(at(9000)), None);
    }

    #[test]
    fn the_last_minute_is_kept_frame_by_frame() {
        let shown = Shown { all: AtomicU64::new(0), took: [const { AtomicU32::new(0) }; 1 << 14] };
        let one = |ms| shown.one(Duration::from_millis(ms));
        assert!(shown.last_minute().is_empty());
        one(9000);
        assert!(shown.last_minute().is_empty(), "nobody knows how long the first took");
        [16, 17, 300].into_iter().for_each(one);
        assert_eq!(shown.last_minute(), [16.0, 17.0, 300.0]);
        // Seconds long each: no more of them than a minute has.
        (0..100).for_each(|_| one(7000));
        assert_eq!(shown.last_minute(), [7000.0; 9]);
        // Very fast ones: the last there is room for.
        (0..40_000).for_each(|i| one(1 + i / 39_999));
        let fast = shown.last_minute();
        assert_eq!((fast.len(), fast[0], fast[fast.len() - 1]), ((1 << 14) - 1, 1.0, 2.0));
    }

    #[test]
    fn what_is_usual_a_few_long_ones_do_not_change() {
        let shown = Shown { all: AtomicU64::new(0), took: [const { AtomicU32::new(0) }; 1 << 14] };
        let some = |n, ms| (0..n).for_each(|_| shown.one(Duration::from_millis(ms)));
        some(30, 16);
        assert_eq!(shown.usual(), Duration::ZERO, "too few");
        some(1, 16);
        assert_eq!(shown.usual(), Duration::from_millis(16));
        some(20, 300);
        some(60, 17);
        assert_eq!(shown.usual(), Duration::from_millis(17));
        // It follows when they get longer for good.
        some(44, 40);
        assert_eq!(shown.usual(), Duration::from_millis(17));
        some(2, 40);
        assert_eq!(shown.usual(), Duration::from_millis(40));
    }

    #[test]
    fn who_waits_for_the_next_wakes_when_it_is_shown_or_late() {
        let shown = so_far();
        let began = Instant::now();
        assert_eq!(next(shown, Duration::from_millis(30)), None);
        assert!(began.elapsed() >= Duration::from_millis(30));
        let waits = std::thread::spawn(move || next(shown, Duration::from_secs(20)));
        std::thread::sleep(Duration::from_millis(20));
        SHOWN.one(Duration::from_millis(16));
        assert_eq!(waits.join().unwrap(), Some(shown + 1));
        assert_eq!(next(shown, Duration::ZERO), Some(shown + 1));
    }

    #[test]
    fn a_window_that_is_put_away_gets_the_consoles_rate_and_no_limit_is_raised() {
        assert_eq!([None, Some(""), Some("on"), Some("1"), Some("60"), Some("5"), Some("0"), Some("Off")].map(rate_unseen), [Some(30), Some(30), Some(30), Some(30), Some(60), Some(10), None, None]);
        assert_eq!([fewest([None; 4]), fewest([Some(60), None, Some(30), None]), fewest([Some(20), Some(59), Some(30), None])], [None, Some(30), Some(20)]);
        assert_eq!(unseen(), None, "there is no window");
    }

    #[test]
    fn behind_another_window_only_a_limit_the_player_chose_counts() {
        assert_eq!(behind_with(0, true, true, false, true, false), None);
        // Initial load, post-boot reload, cutscene, foreground, and benchmark are never capped.
        assert_eq!(behind_with(30, false, true, false, true, false), None);
        assert_eq!(behind_with(30, true, false, false, true, false), None);
        assert_eq!(behind_with(30, true, true, true, true, false), None);
        assert_eq!(behind_with(30, true, true, false, false, false), None);
        assert_eq!(behind_with(30, true, true, false, true, true), None);
        // In the world, pause menu or F1 behind another window: capped.
        assert_eq!(behind_with(30, true, true, false, true, false), Some(30));
        // It never makes more of a lower one.
        assert_eq!([fewest([Some(120), None, None, Some(15)]), fewest([Some(20), None, None, Some(60)])], [Some(15), Some(20)]);
    }

    #[test]
    fn the_world_is_a_frame_of_many_draws() {
        for draws in [300, 900, 1899] {
            ends(draws);
            assert!(!world_drawn());
        }
        ends(2899);
        ends(2900);
        assert!(world_drawn());
        limit(Some(75));
        assert_eq!(most(), Some(75));
        limit(None);
        assert_eq!(most(), None);
        // A screen that shows fewer than that (no pictures are generated in tests).
        screen_shows(60);
        assert_eq!(most(), None);
        keep_under_screen(true);
        assert_eq!((most(), screen_holds()), (Some(59), true));
        limit(Some(40));
        assert_eq!((most(), screen_holds()), (Some(40), false));
        assert_eq!(screen_status(), "This screen shows 60 a second: at most 59 frames");
        // One nothing is known of.
        screen_shows(1);
        assert_eq!((most(), screen_holds()), (Some(40), false));
        keep_under_screen(false);
        limit(None);
    }

    #[test]
    fn the_finished_frames_stay_under_the_screens_rate() {
        assert_eq!([60, 120, 144, 165, 240].map(|hertz| under(hertz, 0)), [59, 116, 138, 157, 224]);
        assert_eq!([(144, 1), (144, 3), (240, 3), (165, 2)].map(|(hertz, made)| under(hertz, made)), [69, 34, 56, 52]);
        // Four to each of 30 are more than a screen of 60 shows: the game still gets its 30.
        assert_eq!((under(60, 3), under(24, 0), under(5000, 0)), (30, 30, 30));
    }

    #[test]
    fn hang_detail_emits_only_for_frames_at_or_above_100ms() {
        let t0 = Instant::now();
        let rec = super::super::stages::Recorded {
            began: t0 + Duration::from_millis(20),
            done: Duration::from_millis(80),
            last: 1,
            took: 55_000,
            ran: 4_000,
            usual: 4_500,
        };
        let end_at = t0 + Duration::from_millis(130);
        let t_short = t0 + Duration::from_millis(99);
        assert_eq!(
            hang_detail(10, t0, t_short, Duration::from_millis(99), Some(rec), Some(end_at), None, 0, Some(0), None, "bg".into()),
            None
        );
        let t_hang = t0 + Duration::from_millis(550);
        let line = hang_detail(
            32421,
            t0,
            t_hang,
            Duration::from_millis(550),
            Some(rec),
            Some(end_at),
            Some("list.Close 410.0/410.0 ms (1)".into()),
            185_000,
            Some(4 << 20),
            Some("the card is there; 12 lists open (10 sent, oldest 510.0 ms)".into()),
            "D3D Background threads: 4 of 64 (1200.0 ms total CPU)".into(),
        )
        .expect("hang detail emitted");
        assert!(line.contains("hang detail for frame 32421 (550.0 ms):"), "{line}");
        assert!(line.contains("before rec 20.0 ms, rec 80.0 ms"), "{line}");
        assert!(line.contains("rec->end 30.0 ms, end->show 420.0 ms"), "{line}");
        assert!(line.contains("slow calls: list.Close 410.0/410.0 ms (1)"), "{line}");
        assert!(line.contains("card list max 185.0 ms"), "{line}");
        assert!(line.contains("4.00 MiB written"), "{line}");
        assert!(line.contains("D3D Background threads: 4 of 64"), "{line}");
    }
}
