//! The block of memory the engine cuts its back buffers from.
//!
//! It asks for one block, as large as a number it has for each kind of console says, cuts every back buffer out of it, and stops the program unless
//! less than 2 MiB are left. So the number must fit the output of this run: two pictures of that size, and two for the interface, which has a plane
//! of its own (at 3840x2160 only with [`apart`]). Wide output keeps a separate plane even when both sizes match.

/// The default interface size.
const INTERFACE: (u32, u32) = (3840, 2160);
/// A picture is kept in squares of so many pixels a side, 64 KiB each.
const SQUARE: u32 = 128;
const SQUARE_BYTES: u64 = 64 << 10;
/// What is left must be less than this.
const STEP: u64 = 2 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Auto,
    Enabled,
    Disabled,
}

impl Mode {
    fn applies(self, width: u32, height: u32) -> bool {
        // Compare to 16:9 in integers. Auto leaves rounded modes like 1366x768 alone.
        let x = u64::from(width) * 9;
        let y = u64::from(height) * 16;
        height != 0 && match self {
            Self::Auto => x * 100 > y * 101,
            Self::Enabled => x > y,
            Self::Disabled => false,
        }
    }

    /// Whether a picture that is more than 1 % narrower than 16:9 (16:10, 3:2, 4:3) gets an interface of its own shape instead of squeezing the
    /// engine's 16:9 one into it. Auto does so too unless `XIAOHU_NATIVE_NARROW_INTERFACE=0` restores the old rule.
    fn applies_to_narrow(self, width: u32, height: u32, auto_narrow: bool) -> bool {
        let active = match self {
            Self::Auto => auto_narrow,
            Self::Enabled => true,
            Self::Disabled => false,
        };
        active && width != 0 && u64::from(width) * 9 * 101 < u64::from(height) * 16 * 100
    }
}

#[derive(Clone, Copy)]
struct Layout {
    mode: Mode,
    percent: u32,
}

impl Layout {
    fn from_menu(mode: Option<&str>, scale: Option<&str>) -> Self {
        let mode = match mode {
            Some("enabled") => Mode::Enabled,
            Some("disabled") => Mode::Disabled,
            _ => Mode::Auto,
        };
        let percent = match scale {
            Some("80") => 80,
            Some("120") => 120,
            _ => 100,
        };
        Self { mode, percent }
    }

    fn plane(self, width: u32, height: u32) -> (u32, u32) {
        self.plane_with(width, height, narrow_auto_effective(narrow_auto(), HUD_CUSTOM.load(std::sync::atomic::Ordering::Relaxed)))
    }

    fn plane_with(self, width: u32, height: u32, auto_narrow: bool) -> (u32, u32) {
        if self.mode.applies_to_narrow(width, height, auto_narrow) {
            // As wide as the engine's own, so that a menu made for all of its width has room; what is taller is there above and below.
            let w = width.max(384_000 / self.percent);
            let h = (u64::from(height) * u64::from(w) + u64::from(width / 2)) / u64::from(width);
            return if w > 16384 || h > 16384 { INTERFACE } else { (w, h as u32) };
        }
        if !self.mode.applies(width, height) {
            return INTERFACE;
        }
        // A larger interface plane makes widgets smaller. Keep the same
        // aspect for world markers, the pointer and the composited picture.
        let h = height.max(216_000 / self.percent);
        let w = (u64::from(width) * u64::from(h) + u64::from(height / 2)) / u64::from(height);
        if w > 16384 || h > 16384 { (width, height) } else { (w as u32, h) }
    }
}

static LAYOUT: std::sync::OnceLock<Layout> = std::sync::OnceLock::new();
static WIDE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The interface's size if it is narrower than 16:9, its width in the upper half.
static NARROW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Whether the player changed `hud_scale` or `hud_placement` from its default (`settings::load`, before [`fit`]).
/// While so, Auto leaves narrow outputs on the 16:9 interface so those two keep working; Enabled still reshapes it.
static HUD_CUSTOM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn keep_hud_custom(custom: bool) {
    HUD_CUSTOM.store(custom, std::sync::atomic::Ordering::Relaxed);
}

fn narrow_auto_effective(env_on: bool, hud_custom: bool) -> bool {
    env_on && !hud_custom
}

/// F1 persists changes for the next process. The engine allocates the buffers only once.
pub(crate) fn configure(mode: Option<&str>, scale: Option<&str>) {
    LAYOUT.get_or_init(|| Layout::from_menu(mode, scale));
}

/// The interface has the shape of the output, which isn't 16:9.
pub(crate) fn wide() -> bool {
    WIDE.load(std::sync::atomic::Ordering::Relaxed)
}

/// The interface's size, if it is narrower than 16:9.
pub(crate) fn narrow() -> Option<(u32, u32)> {
    let size = NARROW.load(std::sync::atomic::Ordering::Relaxed);
    (size != 0).then_some(((size >> 32) as u32, size as u32))
}

pub(crate) fn interface_size(width: u32, height: u32) -> (u32, u32) {
    LAYOUT.get().copied().unwrap_or_else(|| Layout::from_menu(None, None)).plane(width, height)
}

/// The size the block was made for.
static FITS: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();

/// `XIAOHU_NATIVE_NARROW_INTERFACE=0` keeps Auto from giving narrow outputs (16:10, 3:2, 4:3) an interface of their own shape, as before;
/// `Enabled` still does.
const NARROW_SWITCH: &str = "XIAOHU_NATIVE_NARROW_INTERFACE";

fn narrow_auto_of(said: Option<&str>) -> bool {
    !said.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn narrow_auto() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = narrow_auto_of(std::env::var(NARROW_SWITCH).ok().as_deref());
        if !on {
            tracing::info!("the engine: {NARROW_SWITCH}=0 keeps Auto from reshaping narrow interfaces (Enabled still does)");
        }
        on
    })
}

/// Whether the interface has a plane of its own at an output of 3840x2160 too, for which the engine by itself draws it into the picture. Generated
/// pictures and Frame Warp would move it with the scene there; and in another project an RX 6700 XT stopped at that size in 28 of 28 runs with one
/// plane, and in none with two. It takes 64 MiB. `XIAOHU_NATIVE_UI_PLANE_4K=0`: it has none.
pub(crate) fn apart() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("XIAOHU_NATIVE_UI_PLANE_4K").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")))
}

/// Whether there is room for that plane: the engine stops at a block that is not of the size its back buffers need.
pub(crate) fn has_room_apart() -> bool {
    apart() && FITS.get() == Some(&INTERFACE)
}

fn bytes_for(width: u32, height: u32, ui: (u32, u32), apart: bool) -> Option<u32> {
    if width == 0 || height == 0 {
        return None;
    }
    let picture = |(w, h): (u32, u32)| u64::from(w.div_ceil(SQUARE)) * u64::from(h.div_ceil(SQUARE)) * SQUARE_BYTES;
    let interface = if (width, height) == INTERFACE && !apart { 0 } else { picture(ui) };
    u32::try_from((2 * (picture((width, height)) + interface)).next_multiple_of(STEP)).ok()
}

/// Makes the block fit an output of this size.
///
/// # Safety
/// The program of this build is mapped at `base` and has not made its back buffers yet. (That happens once, after its first settings.)
pub unsafe fn fit(base: usize, width: u32, height: u32) -> Result<(), String> {
    if FITS.get() == Some(&(width, height)) {
        return Ok(());
    }
    let sites = super::known(super::places()?.capacities.as_ref(), "the back buffers' block")?.backbuffer_budget;
    let ui = interface_size(width, height);
    let bytes = bytes_for(width, height, ui, apart()).ok_or_else(|| format!("no back buffers for an output of {width}x{height}"))?;
    if ui == INTERFACE
        && HUD_CUSTOM.load(std::sync::atomic::Ordering::Relaxed)
        && narrow_auto()
        && LAYOUT.get().copied().unwrap_or_else(|| Layout::from_menu(None, None)).mode == Mode::Auto
        && Mode::Auto.applies_to_narrow(width, height, true)
    {
        tracing::info!("the engine: Auto kept the 16:9 interface for {width}x{height} because hud_scale or hud_placement was changed (Enabled overrides)");
    }
    if ui != INTERFACE {
        tracing::info!("Ultrawide: planned interface {}x{} for {width}x{height}", ui.0, ui.1);
    }
    for (rva, opcode, stock) in sites {
        let code = |n: u32| {
            let mut code = [opcode; 5];
            code[1..].copy_from_slice(&n.to_le_bytes());
            code
        };
        // SAFETY: by contract: only making the back buffers runs this code.
        unsafe { super::change(base, rva, &code(stock), &code(bytes), "the back buffers' block") }?;
    }
    let _ = FITS.set((width, height));
    WIDE.store(ui != INTERFACE, std::sync::atomic::Ordering::Relaxed);
    if u64::from(ui.0) * 9 < u64::from(ui.1) * 16 {
        NARROW.store(u64::from(ui.0) << 32 | u64::from(ui.1), std::sync::atomic::Ordering::Relaxed);
    }
    tracing::info!("the engine: {} MiB for the back buffers of an output of {width}x{height}", bytes >> 20);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(w: u32, h: u32) -> Option<u32> {
        bytes_for(w, h, INTERFACE, false)
    }

    fn plane(w: u32, h: u32, mode: Mode) -> (u32, u32) {
        Layout { mode, percent: 100 }.plane_with(w, h, true)
    }

    #[test]
    fn ultrawide_modes_and_scale() {
        for (w, h) in [(0, 0), (1920, 0), (1920, 1080), (3840, 2160), (2560, 1600), (1920, 1440)] {
            assert!(!Mode::Auto.applies(w, h) && !Mode::Enabled.applies(w, h));
        }
        assert!(!Mode::Auto.applies(1366, 768));
        assert!(Mode::Enabled.applies(1366, 768));
        assert!(!Mode::Auto.applies(1616, 900));
        assert!(Mode::Auto.applies(1617, 900));
        assert!(!Mode::Auto.applies(u32::MAX, u32::MAX));
        assert_eq!(Layout::from_menu(Some("disabled"), Some("80")).plane_with(5120, 1440, true), INTERFACE);
        assert_eq!(Layout::from_menu(None, None).plane_with(5120, 1440, true), (7680, 2160));
        assert_eq!(Layout::from_menu(Some("enabled"), Some("80")).plane_with(5120, 1440, true), (9600, 2700));
        assert_eq!(Layout::from_menu(Some("auto"), Some("120")).plane_with(5120, 1440, true), (6400, 1800));
        assert_eq!(Layout::from_menu(Some("?"), Some("0")).plane_with(1366, 768, true), INTERFACE);
    }

    #[test]
    fn a_narrow_picture_has_an_interface_of_its_shape_by_default() {
        for (w, h, expected, mib) in [
            (1280, 800, (3840, 2400), 80),
            (1920, 1200, (3840, 2400), 90),
            (2304, 1440, (3840, 2400), 100),
            (2560, 1600, (3840, 2400), 104),
            (2256, 1504, (3840, 2560), 102),
            (1600, 1200, (3840, 2880), 104),
            (1920, 1440, (3840, 2880), 110),
            (1280, 1024, (3840, 3072), 100),
        ] {
            assert_eq!(plane(w, h, Mode::Auto), expected, "{w}x{h} auto");
            assert_eq!(plane(w, h, Mode::Enabled), expected, "{w}x{h} enabled");
            assert_eq!(plane(w, h, Mode::Disabled), INTERFACE, "{w}x{h} disabled");
            // With XIAOHU_NATIVE_NARROW_INTERFACE=0 Auto keeps the old squeezed 16:9 plane while Enabled still reshapes it.
            assert_eq!(Layout { mode: Mode::Auto, percent: 100 }.plane_with(w, h, false), INTERFACE, "{w}x{h} auto off");
            assert_eq!(Layout { mode: Mode::Enabled, percent: 100 }.plane_with(w, h, false), expected, "{w}x{h} enabled off");
            assert_eq!(bytes_for(w, h, expected, true), Some(mib << 20), "{w}x{h} bytes");
            assert!(bytes_for(w, h, expected, true) > bytes(w, h));
        }
        assert!(Mode::Auto.applies_to_narrow(1584, 900, true));
        assert!(!Mode::Auto.applies_to_narrow(1585, 900, true));
        assert!([None, Some(""), Some("1"), Some("on")].into_iter().all(narrow_auto_of));
        assert!([Some("0"), Some("off"), Some("FALSE"), Some(" no ")].into_iter().all(|v| !narrow_auto_of(v)));
        // Custom hud_scale or hud_placement keeps Auto on the 16:9 interface for narrow outputs, while Enabled and ultrawide still reshape.
        assert!(narrow_auto_effective(true, false));
        assert!(!narrow_auto_effective(true, true) && !narrow_auto_effective(false, false) && !narrow_auto_effective(false, true));
        assert_eq!(Layout { mode: Mode::Auto, percent: 100 }.plane_with(1920, 1200, narrow_auto_effective(true, true)), INTERFACE);
        assert_eq!(Layout { mode: Mode::Enabled, percent: 100 }.plane_with(1920, 1200, narrow_auto_effective(true, true)), (3840, 2400));
        assert_eq!(Layout { mode: Mode::Auto, percent: 100 }.plane_with(3440, 1440, narrow_auto_effective(true, true)), (5160, 2160));
        assert_eq!(Layout::from_menu(None, Some("80")).plane_with(2560, 1600, true), (4800, 3000));
        assert_eq!(Layout::from_menu(None, Some("120")).plane_with(2560, 1600, true), (3200, 2000));
        // A rounded or exact 16:9 is none (a 16:10 monitor running at 16:9 stays untouched), and neither is a wide one, or nothing at all.
        for (w, h) in [(1360, 768), (1366, 768), (1920, 1080), (2560, 1440), (3840, 2160), (0, 0), (0, 1600), (1, u32::MAX)] {
            assert_eq!(plane(w, h, Mode::Auto), INTERFACE, "{w}x{h}");
            // (One point wide counts as narrow, but no plane of that shape can be made: the size above is the engine's own.)
            assert!(h == u32::MAX || !Mode::Enabled.applies_to_narrow(w, h, true), "{w}x{h}");
        }
        assert_eq!(plane(5120, 1440, Mode::Enabled), (7680, 2160));
    }

    #[test]
    fn wide_interface_tracks_output_and_keeps_both_pairs() {
        for (w, h, expected, mib) in [(5120, 1440, 7680, 188), (3440, 1440, 5160, 128), (2560, 1080, 5120, 108), (3840, 1600, 5184, 136)] {
            let ui = plane(w, h, Mode::Auto);
            assert_eq!(ui, (expected, 2160));
            assert_eq!(bytes_for(w, h, ui, true), Some(mib << 20));
        }
        for (w, h) in [(3840, 2160), (2560, 1440), (1920, 1080), (1360, 768)] {
            assert_eq!(plane(w, h, Mode::Auto), INTERFACE);
            assert_eq!(bytes_for(w, h, plane(w, h, Mode::Auto), false), bytes(w, h));
        }
    }

    #[test]
    fn the_block_fits_each_output() {
        // The engine's own two numbers: two pictures of 3840x2160 on one console, two of 1920x1080 and the interface's on the other.
        assert_eq!((bytes(3840, 2160), bytes(1920, 1080)), (Some(0x0400_0000), Some(0x0520_0000)));
        assert_eq!([(2560, 1440), (1664, 936), (1280, 720)].map(|(w, h)| bytes(w, h)), [Some(0x05E0_0000), Some(0x04E0_0000), Some(0x0480_0000)]);
        // Outputs of another shape: as large as in Xiaohu Native, where they run.
        assert_eq!([(3440, 1440), (5120, 1440)].map(|(w, h)| bytes(w, h)), [Some(106 << 20), Some(124 << 20)]);
        // 30 by 13 squares and the interface's 30 by 17, each twice, 64 KiB each.
        assert_eq!(bytes(3840, 1600), Some(114 << 20));
        assert_eq!(bytes(2560, 1080), Some(88 << 20));
        assert_eq!((bytes(0, 1440), bytes(2560, 0)), (None, None));
        // 3840x2160 with the interface's beside it: four of that size. Every other output has it beside it anyway.
        assert_eq!(bytes_for(3840, 2160, INTERFACE, true), Some(0x0800_0000));
        assert_eq!(bytes_for(2560, 1440, INTERFACE, true), bytes(2560, 1440));
    }
}
