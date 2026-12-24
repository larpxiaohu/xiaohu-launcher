//! How the picture gets to the screen, said in plain words.
//!
//! Windows either puts our buffers on the screen as they are ("independent flip", by
//! itself or as a plane of the display hardware) or draws them into its desktop first
//! ("composed"). Composed is less smooth: a picture waits for the desktop's next turn,
//! pictures sent faster than that are thrown away, variable refresh does not follow the
//! game, and presents can wait (measured: a composed window dropped a quarter of the
//! pictures at 79 a second, one that filled the screen none; frame generation came
//! uneven in the one and even in the other).
//!
//! DXGI has no answer that is known to be right for a window with tearing allowed, so
//! this says what the window's place tells: whether it fills its monitor, what stands in
//! front of it, which card the monitor hangs on. Next to it, what is measured: how many
//! presents waited. The word DXGI has for it (`IDXGISwapChainMedia`) is written down as
//! it is, to be held against PresentMon; nothing is decided by it.
//!
//! A thread of its own looks every five seconds and says a line when the answer has
//! changed and stayed for two looks. `XIAOHU_SCREEN_PATH=0`: none of this.
//! `XIAOHU_SCREEN_NOTICE=1`: the player is told once on the screen as well.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dxgi::{DXGI_FRAME_STATISTICS_MEDIA, IDXGISwapChain3, IDXGISwapChainMedia};
use windows::Win32::UI::WindowsAndMessaging::{
    GW_HWNDPREV, GWL_EXSTYLE, GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindow,
    IsWindowVisible, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};
use windows::core::Interface;

/// Between two looks.
const EVERY: Duration = Duration::from_secs(5);
/// Lines a run says at most.
const MOST_LINES: u32 = 24;
/// Windows in front of ours that are looked at, at most: the chain can change meanwhile.
const MOST_WINDOWS: usize = 512;
/// A present that took longer waited. Presents that go straight to the screen take 0.2 ms.
const LONG: Duration = Duration::from_millis(4);
/// Presents between two looks from which on a share of them says something.
const ENOUGH: u32 = 60;

/// Presents that may tear, since the last look, and how many of them waited.
static PRESENTS: AtomicU32 = AtomicU32::new(0);
static WAITED: AtomicU32 = AtomicU32::new(0);
/// The next present asks DXGI for its word; the word (`u32::MAX`: none).
static ASK: AtomicBool = AtomicBool::new(false);
static WORD: AtomicU32 = AtomicU32::new(u32::MAX);

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked("XIAOHU_SCREEN_PATH")
            .or_else(|| xiaohu_core::switch::asked("VICTORY_SCREEN_PATH"))
            .unwrap_or(true)
    })
}

/// A present with tearing allowed was made and took `took`.
pub(crate) fn presented(swap_chain: &IDXGISwapChain3, took: Duration) {
    PRESENTS.fetch_add(1, Relaxed);
    if took >= LONG {
        WAITED.fetch_add(1, Relaxed);
    }
    if ASK.load(Relaxed) && ASK.swap(false, Relaxed) {
        WORD.store(dxgi_word(swap_chain).unwrap_or(u32::MAX), Relaxed);
    }
}

fn dxgi_word(swap_chain: &IDXGISwapChain3) -> Option<u32> {
    if crate::slfg::live() {
        return None; // Streamline's own swap chain.
    }
    let media: IDXGISwapChainMedia = swap_chain.cast().ok()?;
    let mut stats = DXGI_FRAME_STATISTICS_MEDIA::default();
    // SAFETY: a live swap chain; the figures go to our structure.
    unsafe { media.GetFrameStatisticsMedia(&mut stats) }.ok()?;
    // With tearing the figures can stay empty, and 0 would read as "composed".
    (stats.PresentCount != 0).then_some(stats.CompositionMode.0 as u32)
}

fn word_text(word: u32) -> &'static str {
    match word {
        0 => "composed",
        1 => "overlay",
        2 => "none",
        3 => "composition failure",
        _ => "no word",
    }
}

/// What one look finds.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Facts {
    /// The window's client area and its monitor, in the monitor's own pixels.
    client: (u32, u32),
    monitor: (u32, u32),
    /// `XIAOHU_FLIP_WINDOWED`: a framed window made to go to the screen directly.
    promoted: bool,
    /// The taskbar lies over the picture.
    taskbar: bool,
    /// Other windows over the picture, and of those that let everything through (the
    /// ones overlays keep, mostly empty).
    in_front: u32,
    see_through: u32,
    /// The monitor hangs on another card than the one we draw with.
    other_card: bool,
    /// Presents since the last look, and those that waited.
    presents: u32,
    waited: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    NotFilling,
    OnePixelShort,
    Taskbar,
    InFront,
    OtherCard,
    /// Nothing seen, but most presents wait.
    Waits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Path {
    Direct,
    MaybeComposed,
    Composed,
}

impl Facts {
    fn fills(&self) -> bool {
        self.client.0 >= self.monitor.0 && self.client.1 >= self.monitor.1
    }

    fn waits(&self) -> bool {
        self.presents >= ENOUGH && self.waited > self.presents / 2
    }

    /// How the picture gets to the screen, and every reason against the direct way.
    fn judge(&self) -> (Path, Vec<Reason>) {
        let mut why = Vec::new();
        if !self.fills() && !self.promoted {
            let short = self.client.0 >= self.monitor.0 && self.client.1 + 1 == self.monitor.1;
            why.push(if short { Reason::OnePixelShort } else { Reason::NotFilling });
        }
        let framed = !why.is_empty();
        // Over a framed window they change nothing any more.
        if self.fills() {
            if self.taskbar {
                why.push(Reason::Taskbar);
            }
            // The windows overlays keep over the whole screen all the time let everything
            // through and are empty: only with presents that wait are they a reason.
            if self.in_front > self.see_through || (self.in_front > 0 && self.waits()) {
                why.push(Reason::InFront);
            }
        }
        if self.other_card {
            why.push(Reason::OtherCard);
        }
        if why.is_empty() && self.waits() {
            why.push(Reason::Waits);
        }
        let path = match (framed, why.is_empty()) {
            (true, _) => Path::Composed,
            (false, true) => Path::Direct,
            (false, false) => Path::MaybeComposed,
        };
        (path, why)
    }
}

fn reason_text(reason: Reason, facts: &Facts) -> String {
    match reason {
        Reason::NotFilling => format!(
            "it does not fill the screen ({}x{} of {}x{})",
            facts.client.0, facts.client.1, facts.monitor.0, facts.monitor.1
        ),
        Reason::OnePixelShort => "it is kept one pixel short of the screen (picture larger than the screen, or \
                                  XIAOHU_NO_TEARING / XIAOHU_BORDERLESS_COMPOSED)"
            .to_owned(),
        Reason::Taskbar => "the taskbar stands in front of it".to_owned(),
        Reason::InFront => format!(
            "{} other window(s) stand in front of it, an overlay or another program",
            facts.in_front
        ),
        Reason::OtherCard => "this screen hangs on another graphics chip than the one the game runs on".to_owned(),
        Reason::Waits => "its presents wait, though nothing is seen in its way".to_owned(),
    }
}

fn cure_text(reason: Reason) -> &'static str {
    match reason {
        Reason::NotFilling => "Alt+Enter, or Window mode = Full screen in the F1 menu",
        Reason::OnePixelShort => "a resolution no larger than the screen",
        Reason::Taskbar => "a click into the game, or Alt+Tab away and back",
        Reason::InFront => "closing overlays or moving the other window away",
        Reason::OtherCard => {
            "a socket that belongs to the graphics card, or the laptop's setting that gives the screen to it"
        }
        Reason::Waits => "closing overlays, and trying without a second screen",
    }
}

fn say(facts: &Facts, path: Path, why: &[Reason]) -> String {
    let (w, h) = facts.monitor;
    if path == Path::Direct {
        return if facts.fills() {
            format!("screen: the picture should go to the screen directly: the window fills it ({w}x{h}), nothing in its way")
        } else {
            format!("screen: the picture should go to the screen directly from its window, made for that (XIAOHU_FLIP_WINDOWED), on a {w}x{h} screen")
        };
    }
    let because: Vec<String> = why.iter().map(|&r| reason_text(r, facts)).collect();
    let cures: Vec<&str> = why.iter().map(|&r| cure_text(r)).collect();
    format!(
        "screen: your window {} drawn by Windows (composed): less smooth, because {}. What helps: {}",
        if path == Path::Composed { "is" } else { "may be" },
        because.join("; "),
        cures.join("; ")
    )
}

/// The text for the player's screen, for the first reason they can do something about.
fn notice_key(why: &[Reason]) -> Option<&'static str> {
    why.iter().find_map(|r| match r {
        Reason::NotFilling => Some("screen.notice_window"),
        Reason::Taskbar | Reason::InFront => Some("screen.notice_in_front"),
        Reason::OtherCard => Some("screen.notice_other_card"),
        Reason::OnePixelShort | Reason::Waits => None,
    })
}

/// Lets an answer through once it has come twice in a row and is not the one last said.
struct Settled<T> {
    seen: Option<T>,
    said: Option<T>,
}

impl<T: PartialEq + Clone> Settled<T> {
    const fn new() -> Self {
        Self { seen: None, said: None }
    }

    fn look(&mut self, now: T) -> bool {
        let twice = self.seen.as_ref() == Some(&now);
        self.seen = Some(now.clone());
        if !twice || self.said.as_ref() == Some(&now) {
            return false;
        }
        self.said = Some(now);
        true
    }
}

/// Whether two rectangles share a pixel.
fn overlap(a: &RECT, b: &RECT) -> bool {
    a.left.max(b.left) < a.right.min(b.right) && a.top.max(b.top) < a.bottom.min(b.bottom)
}

fn is_taskbar(class: &str) -> bool {
    matches!(class, "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// Whether Windows hides `hwnd` though it is "visible" (a suspended app, another desktop).
fn cloaked(hwnd: HWND) -> bool {
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmGetWindowAttribute(
            hwnd: *mut std::ffi::c_void,
            attribute: u32,
            value: *mut std::ffi::c_void,
            size: u32,
        ) -> i32;
    }
    const DWMWA_CLOAKED: u32 = 14;
    let mut value = 0u32;
    // SAFETY: a plain query into a four-byte value of ours.
    let hr = unsafe { DwmGetWindowAttribute(hwnd.0, DWMWA_CLOAKED, (&raw mut value).cast(), size_of_val(&value) as u32) };
    hr >= 0 && value != 0
}

/// What stands in front of `ours` over `picture`: the taskbar, other windows, and how
/// many of those let everything through.
fn in_front(ours: HWND, picture: &RECT) -> (bool, u32, u32) {
    let (mut taskbar, mut others, mut see_through) = (false, 0, 0);
    let mut at = ours;
    for _ in 0..MOST_WINDOWS {
        // SAFETY: plain queries of windows that may be gone, which only fails them.
        unsafe {
            let Ok(next) = GetWindow(at, GW_HWNDPREV) else { break };
            at = next;
            let mut rect = RECT::default();
            if !IsWindowVisible(at).as_bool()
                || IsIconic(at).as_bool()
                || GetWindowRect(at, &mut rect).is_err()
                || !overlap(&rect, picture)
                || cloaked(at)
            {
                continue;
            }
            let mut class = [0u16; 64];
            let len = GetClassNameW(at, &mut class).max(0) as usize;
            if is_taskbar(&String::from_utf16_lossy(&class[..len])) {
                taskbar = true;
                continue;
            }
            others += 1;
            let style = GetWindowLongPtrW(at, GWL_EXSTYLE) as u32;
            let through = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
            if style & through == through {
                see_through += 1;
            }
        }
    }
    (taskbar, others, see_through)
}

fn look() -> Option<Facts> {
    let hwnd = crate::host::shown_window()?;
    // SAFETY: plain queries.
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() || unsafe { IsIconic(hwnd) }.as_bool() {
        return None;
    }
    let client = crate::host::client_size(hwnd.0 as isize)?;
    let screen = crate::host::monitor_rect_pixels(hwnd)?;
    let (taskbar, in_front, see_through) = crate::host::with_per_monitor_dpi(|| {
        let mut rect = RECT::default();
        // SAFETY: a plain query into our rectangle.
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
            return (false, 0, 0);
        }
        self::in_front(hwnd, &rect)
    });
    Some(Facts {
        client,
        monitor: (screen.right.abs_diff(screen.left), screen.bottom.abs_diff(screen.top)),
        promoted: crate::host::window_promoted(),
        taskbar,
        in_front,
        see_through,
        other_card: other_card(hwnd),
        presents: PRESENTS.swap(0, Relaxed),
        waited: WAITED.swap(0, Relaxed),
    })
}

/// Whether the window's monitor hangs on another card than ours, by the display
/// configuration (DXGI can list a laptop's screen under either card).
fn other_card(hwnd: HWND) -> bool {
    let Some(host) = crate::host::host() else { return false };
    let Some(theirs) = crate::outputrate::monitor_adapter(hwnd.0 as usize) else { return false };
    // SAFETY: a plain query of the device.
    let ours = unsafe { host.device.GetAdapterLuid() };
    theirs != ours
}

/// Starts the looking, once a run, when the first swap chain is made.
pub(crate) fn start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if cfg!(test) || !on() || crate::host::on_wine() || STARTED.swap(true, Relaxed) {
        return;
    }
    let made = std::thread::Builder::new().name("xiaohu-screen-path".to_owned()).spawn(run);
    if let Err(e) = made {
        tracing::warn!(error = %e, "screen: no thread to look at how the picture gets to the screen");
    }
}

fn run() {
    let notice = xiaohu_core::switch::on_either("XIAOHU_SCREEN_NOTICE", "VICTORY_SCREEN_NOTICE");
    let mut settled = Settled::new();
    let mut lines = 0;
    let mut told = false;
    while lines < MOST_LINES {
        std::thread::sleep(EVERY);
        let Some(facts) = look() else { continue };
        let word = WORD.swap(u32::MAX, Relaxed);
        ASK.store(true, Relaxed);
        let (path, why) = facts.judge();
        if !settled.look((path, why.clone())) {
            continue;
        }
        lines += 1;
        tracing::info!(
            waited = facts.waited,
            presents = facts.presents,
            see_through = facts.see_through,
            dxgi = word_text(word),
            "{}",
            say(&facts, path, &why)
        );
        if notice
            && !told
            && let Some(key) = notice_key(&why)
        {
            told = true;
            crate::overlay::show_notice(xiaohu_core::i18n::text(key), Duration::from_secs(12));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILLS: Facts = Facts {
        client: (3440, 1440),
        monitor: (3440, 1440),
        promoted: false,
        taskbar: false,
        in_front: 0,
        see_through: 0,
        other_card: false,
        presents: 400,
        waited: 0,
    };

    #[test]
    fn a_window_that_fills_the_screen_goes_there_directly() {
        assert_eq!(FILLS.judge(), (Path::Direct, vec![]));
        // A maximised window can be larger than its monitor.
        assert_eq!(Facts { client: (3456, 1456), ..FILLS }.judge().0, Path::Direct);
        assert!(say(&FILLS, Path::Direct, &[]).contains("directly"));
    }

    #[test]
    fn a_framed_window_is_composed_and_the_line_says_why_and_what_helps() {
        let facts = Facts { client: (1904, 1041), in_front: 2, taskbar: true, ..FILLS };
        let (path, why) = facts.judge();
        assert_eq!((path, why.as_slice()), (Path::Composed, &[Reason::NotFilling][..]));
        let line = say(&facts, path, &why);
        assert!(line.contains("is drawn by Windows") && line.contains("1904x1041 of 3440x1440"), "{line}");
        assert!(line.contains("Alt+Enter"), "{line}");
        // The same window with the switch that lets it go to the screen directly.
        assert_eq!(Facts { promoted: true, ..facts }.judge().0, Path::Direct);
        // The pixel kept off for a picture larger than the screen.
        let short = Facts { client: (3440, 1439), ..FILLS };
        assert_eq!(short.judge(), (Path::Composed, vec![Reason::OnePixelShort]));
    }

    #[test]
    fn what_stands_in_front_or_another_card_only_may_be_the_cause() {
        for (facts, reason) in [
            (Facts { taskbar: true, ..FILLS }, Reason::Taskbar),
            (Facts { in_front: 2, see_through: 1, ..FILLS }, Reason::InFront),
            (Facts { in_front: 1, see_through: 1, waited: 390, ..FILLS }, Reason::InFront),
            (Facts { other_card: true, ..FILLS }, Reason::OtherCard),
            (Facts { waited: 201, ..FILLS }, Reason::Waits),
        ] {
            let (path, why) = facts.judge();
            assert_eq!((path, why.as_slice()), (Path::MaybeComposed, &[reason][..]));
            assert!(say(&facts, path, &why).contains("may be drawn by Windows"));
        }
        // An overlay's empty window alone is no reason: nearly every PC has one.
        assert_eq!(Facts { in_front: 1, see_through: 1, ..FILLS }.judge().0, Path::Direct);
        // Half of them or a handful of presents say nothing.
        assert_eq!(Facts { waited: 200, ..FILLS }.judge().0, Path::Direct);
        assert_eq!(Facts { presents: 59, waited: 59, ..FILLS }.judge().0, Path::Direct);
    }

    #[test]
    fn an_answer_is_said_once_it_stays_and_again_when_it_changes() {
        let mut s = Settled::new();
        let said: Vec<bool> = [1, 1, 1, 2, 1, 1, 2, 2, 1, 1].into_iter().map(|v| s.look(v)).collect();
        assert_eq!(said, [false, true, false, false, false, false, false, true, false, true]);
    }

    #[test]
    fn the_player_is_told_only_what_they_can_change_and_every_text_exists() {
        assert_eq!(notice_key(&[Reason::Waits]), None);
        assert_eq!(notice_key(&[Reason::OnePixelShort, Reason::OtherCard]), Some("screen.notice_other_card"));
        for why in [Reason::NotFilling, Reason::Taskbar, Reason::InFront, Reason::OtherCard] {
            let key = notice_key(&[why]).unwrap();
            assert_ne!(xiaohu_core::i18n::text(key), key);
        }
    }

    #[test]
    fn windows_that_only_touch_do_not_lie_over_each_other() {
        let r = |left, top, right, bottom| RECT { left, top, right, bottom };
        let picture = r(0, 0, 3440, 1440);
        assert!(overlap(&r(3400, 1400, 3500, 1500), &picture));
        // The second screen's window, the taskbar below the picture, an empty window.
        assert!(!overlap(&r(3440, 0, 6000, 1440), &picture));
        assert!(!overlap(&r(0, 1440, 3440, 1488), &picture));
        assert!(!overlap(&r(10, 10, 10, 10), &picture));
        assert!(is_taskbar("Shell_TrayWnd") && !is_taskbar("Chrome_WidgetWin_1"));
    }
}
