//! `XIAOHU_ROAD_AHEAD`: the title also asks for the models where the player
//! will be in a few seconds, not only for those round the player
//! (`xiaohu_game::road_ahead` has how the title asks). Off, nothing is placed.

use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use xiaohu_game::road_ahead::{self as road, RoadAhead, Sphere, Way};
use xiaohu_gpu::{cardmem, moment};

/// The function that makes the wide search, as it was.
static WIDE_SEARCH: AtomicUsize = AtomicUsize::new(0);
/// The image's base, the table and the seconds, set before the hook is placed.
static PLACED: OnceLock<(usize, RoadAhead, f32)> = OnceLock::new();
static WAY: Mutex<Option<(Way, Instant)>> = Mutex::new(None);
/// Frames with one more search.
static ADDED: AtomicU64 = AtomicU64::new(0);

/// Places the hook if the switch asks for it and the build is one we have the
/// table for. Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let said = std::env::var_os("XIAOHU_ROAD_AHEAD").filter(|v| !v.is_empty());
    let Some(raw) = said.or_else(|| xiaohu_core::menu_defaults::ROAD_AHEAD.then(|| "1".into())) else { return };
    let Some(seconds) = raw.to_str().and_then(road::parse_seconds) else {
        tracing::info!(value = ?raw, "road ahead: XIAOHU_ROAD_AHEAD is off, or not 2 to 4 seconds: the title asks for what is round the player");
        return;
    };
    let Some(table) = road::build(blake3_hex) else {
        tracing::warn!("hook: XIAOHU_ROAD_AHEAD left out: no table for this build");
        return;
    };
    for (at, expected) in table.checks {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`; the bytes lie in its code.
        let found = unsafe { std::slice::from_raw_parts((base + at) as *const u8, expected.len()) };
        if found != expected {
            tracing::warn!("hook: XIAOHU_ROAD_AHEAD left out: title+{at:#x} is not the code expected");
            return;
        }
    }
    let _ = PLACED.set((base, table, seconds));
    let f = table.wide_search;
    // SAFETY: as above, and no title code runs yet; the hook has the
    // function's signature.
    match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, searched as *const () as usize, &WIDE_SEARCH) } {
        Ok(()) => {
            moment::want();
            tracing::info!(seconds, "hook: the search for models at title+{:#x}: one more where the player will be", f.rva);
        }
        Err(e) => tracing::warn!("hook: XIAOHU_ROAD_AHEAD left out: title+{:#x} not placed: {e}", f.rva),
    }
}

/// In place of `wide_search(renderer, all)`: the function, then one more entry
/// behind the one it made. The title fills the list on this thread and hands
/// it to its workers later.
extern "system" fn searched(renderer: usize, all: u8) {
    // SAFETY: the function as it was, with its two arguments.
    let original: extern "system" fn(usize, u8) = unsafe { std::mem::transmute(WIDE_SEARCH.load(Ordering::Acquire)) };
    let Some((base, table, seconds)) = PLACED.get() else { return original(renderer, all) };
    // SAFETY: a word of the title's image, which only this thread writes now.
    let count = unsafe { &*((base + table.count) as *const AtomicU16) };
    let before = count.load(Ordering::Relaxed);
    original(renderer, all);
    let after = count.load(Ordering::Relaxed);
    if after != before.wrapping_add(1) || after >= road::ENTRIES_MOST {
        return;
    }
    let made = base + table.entries + usize::from(before) * road::ENTRY_SIZE;
    // SAFETY: `made` is the entry the function just made, in the title's list.
    let (options, place) = unsafe {
        (
            ((made + road::ENTRY_OPTIONS) as *const u64).read(),
            ((made + road::ENTRY_SPHERE) as *const [f32; 3]).read(),
        )
    };
    if options != road::WIDE_OPTIONS {
        return;
    }
    let Some(sphere) = ahead(*base, table, *seconds, place) else { return };
    let ours = made + road::ENTRY_SIZE;
    // SAFETY: the next entry of the list, free by the count and inside it by
    // the test above; the title's own workers have not started.
    unsafe {
        std::ptr::copy_nonoverlapping(made as *const u8, ours as *mut u8, road::ENTRY_SIZE);
        let [x, y, z] = sphere.middle;
        ((ours + road::ENTRY_SPHERE) as *mut [f32; 4]).write([x, y, z, sphere.radius]);
        ((ours + road::ENTRY_SPHERE_WIDE) as *mut [[f32; 4]; 4]).write([[x; 4], [y; 4], [z; 4], [sphere.radius; 4]]);
        ((ours + road::ENTRY_DETAIL_PLACE) as *mut [f32; 3]).write(sphere.middle);
    }
    count.store(after + 1, Ordering::Release);
    let added = ADDED.fetch_add(1, Ordering::Relaxed) + 1;
    // The first, the ramp behind it (about 3 and 7 s at 45 frames a second), then now and then.
    if matches!(added, 1 | 120 | 300) || added.is_multiple_of(3_000) {
        let way = (sphere.middle[0] - place[0]).hypot(sphere.middle[1] - place[1]);
        tracing::info!(added, metres = way, radius = sphere.radius, "road ahead: models asked for where the player will be (XIAOHU_ROAD_AHEAD)");
    }
}

/// Where to search this frame, if anywhere.
fn ahead(base: usize, table: &RoadAhead, seconds: f32, place: [f32; 3]) -> Option<Sphere> {
    let mut state = WAY.try_lock().ok()?;
    let at = Instant::now();
    let (way, last) = state.get_or_insert((Way::new(), at));
    let dt = at.duration_since(std::mem::replace(last, at)).as_secs_f32();
    // SAFETY: two dwords and three floats of the title's image; it writes them
    // on its own frame, and a torn velocity is only a wrong guess for a frame.
    let (kind, over, velocity) = unsafe {
        (
            (*((base + table.focus_kind) as *const AtomicU32)).load(Ordering::Relaxed),
            (*((base + table.focus_override) as *const AtomicU32)).load(Ordering::Relaxed),
            [0, 4, 8].map(|o| f32::from_bits((*((base + table.velocity + o) as *const AtomicU32)).load(Ordering::Relaxed))),
        )
    };
    // Bench only: the sliding test drive moves the player without a velocity of
    // the title's, so there it is taken from the way really gone.
    let slid = crate::test_drive::slides().then(|| gone(place, dt));
    let velocity = slid.unwrap_or(velocity);
    let speed = velocity[0].hypot(velocity[1]);
    // The way the player really went must agree with the title's velocity.
    let driving = moment::now().is_some_and(|m| {
        m.playing && !m.cinematic && !m.jumped && !m.aircraft && (m.speed - speed).abs() <= 5.0 + 0.3 * speed
    });
    if kind != 0 || over != 0 || !(driving || slid.is_some()) {
        *way = Way::new();
        return None;
    }
    let room = road::room(cardmem::last_used_and_budget(), cardmem::pressure_level());
    way.step(place, velocity, seconds, room, dt)
}

/// The velocity by the way gone since the last frame, smoothed over 0.3 s; nothing after a jump.
fn gone(place: [f32; 3], dt: f32) -> [f32; 3] {
    static LAST: Mutex<([f32; 3], [f32; 3])> = Mutex::new(([0.0; 3], [0.0; 3]));
    let Ok(mut last) = LAST.lock() else { return [0.0; 3] };
    let (before, mut v) = *last;
    let k = (dt / 0.3).clamp(0.0, 1.0);
    for i in 0..3 {
        v[i] += ((place[i] - before[i]) / dt.max(0.001) - v[i]) * k;
    }
    if v[0].hypot(v[1]) > 80.0 {
        v = [0.0; 3];
    }
    *last = (place, v);
    v
}
