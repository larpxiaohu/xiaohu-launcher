//! The renderer: what draws the game's frame (`docs/PC_RENDER.md`).
//!
//! The engine's own graphics functions are replaced as a whole: what they would have written as console commands is read from the
//! engine's state and recorded into D3D12 command lists of ours. No console command, table or descriptor is made or read on the way.
//!
//! * [`desc`]: a pipeline as the engine describes it (programs by hash, fixed-function state).
//! * [`plan`]: what a pipeline of ours wants set before a draw or dispatch, in root parameter order.
//! * [`pack`]: the finished PC programs and their binding data ([`bindings`]). [`rootsig`]: a pipeline's root signature and its plan, made
//!   of that data. [`pipelines`]: all of it for a description, and the pipeline state from a thread of its own ([`values`] and [`joined`]: which
//!   programs fit each other; [`formats`]: the engine's formats as the card has them). [`programs`]: the engine's pipeline objects.
//! * [`card`]: which card, and its device. [`space`]: the title's memory on the card, [`buffers`]: what the engine puts into it. [`textures`], [`targets`], [`views`]: what is
//!   drawn into and read from. [`files`]: the textures of the game's files. [`rays`]: the structures rays are traced through.
//! * [`device`]: what the engine takes for the console's device; [`objects`], [`resources`], [`samplers`]: what that gives it; [`sizes`], [`pace`],
//!   [`met`]: what it answers and hears.
//! * [`engine`]: what is read of the engine's state. [`recorder`]: draws, dispatches, clears, copies and queries, made of it; [`layouts`]: the
//!   barriers between them, [`waits`]: what those wait for. [`submit`]: the lists on the card's queues. [`present`]: the end of a frame. [`screen`]: the window.
//! * [`neural`]: NVIDIA's neural rendering on the finished picture, under the interface.
//! * [`dlss`]: NVIDIA's upscaler in the place of the engine's. [`generate`], [`dlssg`]: pictures between the engine's frames.
//! * [`hooks`]: the engine's functions that all this takes the place of, [`on256`]: numbers changed in others; [`start`]: how it gets there. [`sheet`]: what is in our textures,
//!   [`listing`]: what was drawn, [`figures`]: what the player's panel shows of it, [`crash`]: what the card was at when it stopped, [`driver`]: what the driver does about pipelines,
//!   [`broken`]: those its compiler crashes on.
mod ahead;
pub(crate) mod alias;
mod alike;
mod cadence;
mod amds_files;
mod antilag;
mod apart;
mod asked;
mod astray;
mod awake;
mod ballast;
mod arch;
pub mod bindings;
mod book;
mod broken;
pub(crate) mod buffers;
mod by_place;
mod cached;
mod call_cost;
mod carry;
mod changed;
mod backdrop;
mod bilateral_grid;
pub(crate) mod canvas;
pub(crate) mod careful;
mod card;
mod clear_census;
pub(crate) mod clock;
pub(crate) mod compiled;
mod crash;
pub(crate) mod crawl;
pub(crate) use crash::after_loss as watch_the_card;
pub(crate) use crash::watches_lightly;
pub(crate) mod cvv;
mod drain;
mod driver;
mod driver_profile;
mod driver_threads;
pub(crate) mod created;
pub mod desc;
pub(crate) mod dlss;
pub(crate) mod neural;
mod dlssg;
mod many;
mod nvidia_files;
mod device;
pub mod formats;
pub mod joined;
pub mod pack;
pub mod pipelines;
pub mod plan;
pub(crate) mod pool;
pub mod rootsig;
mod rings;
pub(crate) mod rr;
pub mod values;
pub(crate) mod decode;
mod defer;
mod delay;
mod empty_draw;
mod ends;
mod even;
mod exposure_direct;
pub(crate) mod exposure_rest;
pub(crate) mod engine;
pub(crate) mod fast;
pub(crate) mod faster_rays;
mod fg_times;
mod field;
pub(crate) mod figures;
mod filling;
mod finished;
pub(crate) mod fog_rest;
mod gather_fast;
pub(crate) mod gather_quarter;
pub(crate) mod gather_rest;
pub mod generate;
mod gaps;
mod given_back;
mod gi_pace;
mod grass_depth;
mod guard;
pub(crate) mod hair;
mod half_gather;
mod far_lit;
mod rayless_refl;
mod rested_hit_bins;
mod alpha_gi_rest;
mod history_rest;
pub(crate) mod files;
pub(crate) mod host_cache;
mod host_rule;
mod kin;
mod files_card;
mod files_census;
mod files_heat;
mod leave;
mod files_tiles;
pub mod frames;
pub(crate) mod fsr;
mod handed;
pub(crate) mod handles;
pub(crate) mod hdr;
mod hooks;
mod hudless;
pub(crate) mod kept;
mod kept_runs;
mod kept_views;
pub(crate) mod labels;
pub(crate) mod laid;
mod lead;
pub(crate) mod leaner_objects;
mod lead_depth;
mod lend;
pub(crate) mod light;
mod layout_ledger;
mod layouts;
pub(crate) mod libraries;
pub(crate) mod limit;
mod line;
pub(crate) mod mapper;
mod material_masks;
mod meanwhile;
pub(crate) use meanwhile::is_full as pc_is_full;
pub(crate) use meanwhile::{full_with as pc_full_with, processors_lately as pc_lately};
mod meshtrim;
mod met;
pub(crate) mod mirror_rest;
mod mirror_ahead;
mod mirror_decals;
mod ngx_memory;
mod noise_cycle;
pub(crate) mod nvidia;
mod objects;
mod on256;
mod orderly;
pub(crate) mod idle;
mod hollow;
mod mvfg;
pub(crate) mod outputrate;
mod pace;
mod passes;
pub mod pictures;
mod porter;
mod post_at_speed;
mod present;
pub(crate) mod present_hook;
pub(crate) mod pressure;
mod proj_decal;
mod purpose;
mod reactive_mask;
mod alpha_blur;
mod reflection_depth;
mod smoke_light;
mod bent_cones;
mod eval_rays;
mod gi_barriers;
mod shader_bins;
mod spatial_filter;
pub(crate) mod sun_chequered;
mod sun_prop_cull;
pub(crate) mod sun_tiled_queue;
mod listing;
mod looks;
mod room_left;
mod screen;
mod scribe;
pub(crate) mod sharpen;
mod sheet;
pub(crate) mod places;
mod prepare;
pub(crate) mod refresh;
pub(crate) mod programs;
pub(crate) mod promise;
pub(crate) mod rays;
pub(crate) mod read_back;
mod record;
pub(crate) use record::{crashes as record_crash, ends as record_ends, ends_by_itself as record_ends_itself, ends_here as record_ends_here, flush as record_flush, settings as record_settings};
pub(crate) mod recorder;
mod rectangles;
mod relative;
mod reset;
mod rests;
pub(crate) mod reflex;
mod reflex_frames;
pub(crate) mod records;
pub(crate) mod renewed;
pub(crate) mod resources;
mod sampler_places;
pub(crate) mod samplers;
mod shadow_rests;
mod sizes;
pub(crate) mod slow;
pub(crate) mod smooth;
pub(crate) mod space;
pub(crate) mod stages;
mod stale;
mod stand_in;
mod start;
mod stock;
mod strangers;
pub(crate) mod strayed;
pub(crate) mod streamline;
mod stretch;
mod thread_times;
mod unbound;
mod unseen;
pub(crate) mod submit;
mod tables_rest;
pub(crate) mod targets;
pub(crate) mod textures;
/// Whether anything of ours asks which pages of the engine's pool lie behind an address ([`crate::system::memory::pool_pages_of`]).
pub(crate) fn wants_pool_pages() -> bool {
    textures::by_pages() || textures::proactive_dead() || alias::enabled() || alias::watches() || textures::census_on()
}
/// The number of the frame that is under way.
pub(crate) fn frame_now() -> u32 {
    stale::now()
}
pub mod upscaler;
mod tokens;
mod trial;
mod usual;
mod noted;
mod through;
mod tick;
pub(crate) use tick::{Stretch, on_slow_core};
mod turns;
pub(crate) mod views;
pub(crate) mod warp;
pub(crate) mod xess;
mod waits;
mod work;
mod written;
pub(crate) mod hold;
mod probes_shine;
mod world_icons;
mod young_light;
#[cfg(test)]
pub(crate) mod testgpu;
#[cfg(test)]
mod barriers_cost;
#[cfg(test)]
mod generated_truth_tests;
#[cfg(test)]
mod indirect_cost;

pub(crate) use broken::nothing_in_hand;
pub(crate) use files::Landing;
pub use prepare::{compile_everything, only_compiles};
pub use start::{Places, install};

/// Makes the device this renderer draws with. An error says what the PC's cards lack. Call once, before anything else asks for a device.
pub fn card() -> Result<(), String> {
    card::make().map_err(|e| format!("PC renderer: {e}"))?;
    driver_threads::keep_aside();
    Ok(())
}

/// The maker of the card that will draw and the megabytes it has, before it is made.
pub(crate) fn first_card() -> Option<(u32, u64)> {
    card::first()
}

pub(crate) use upscaler::Lack;

/// Whether ray tracing is only on trial on the player's card, which the menu says beside its row: with an RX 9000 under Windows ([`careful`]).
pub(crate) fn rays_are_on_trial() -> bool {
    card::rx_9000() && !crate::panels::on_wine()
}

/// See [`upscaler::lacks`].
pub(crate) fn lacks_dlss() -> Option<(Lack, String)> {
    upscaler::lacks()
}

/// See [`crash::is_after_loss`].
pub(crate) fn lost_lately() -> bool {
    crash::is_after_loss()
}

/// The player's card: so many-th of [`cards`], from 1 (none: Windows' choice). Before [`card`].
pub(crate) fn choose_card(which: Option<usize>) {
    card::choose(which);
}

pub(crate) use canvas::{meant_for, stretches};
pub(crate) use prepare::{ANEW, begins_again, set_threads as set_compile_threads};

/// How far the engine's bars above and below its scenes are in is known from here on.
///
/// # Safety
/// The program of this build is mapped at `base`, for good.
pub unsafe fn watch_scene_bars(base: usize) {
    // SAFETY: the caller's.
    unsafe { canvas::install(base) }
}

/// The names of the PC's graphics cards, in the order the setting `adapter` counts them: `#1` is the first.
pub fn cards() -> Vec<String> {
    card::names()
}

/// Wants pictures of everything this renderer draws into, at the end of the next frame: files whose names begin with `path`.
pub fn contact_sheet(path: &std::path::Path) {
    sheet::ask(path);
}

/// How many of the engine's pipelines are asked for and not made yet.
pub fn pipelines_waiting() -> u64 {
    hooks::pipelines_waiting()
}

/// Notes pipelines drawn since the last periodic recency tick without blocking (`XIAOHU_NATIVE_DRAWN_FLUSH=1`).
pub(crate) fn note_drawn_lately() {
    hooks::note_drawn_lately();
}

/// What was drawn with so far is written down when this comes back, or `most` is over; `last`: and nothing more is ([`ahead::written`]).
pub(crate) fn drawn_is_written(most: std::time::Duration, last: bool) -> bool {
    ahead::written(most, last)
}

/// Writes any refused pipelines that have not reached disk yet ([`broken::Broken::flush`]).
pub(crate) fn flush_broken() {
    hooks::flush_broken();
}

/// Whether pipelines nobody wants any more stay ([`pipelines::all_stay`]).
pub(crate) fn pipelines_stay(on: bool) {
    pipelines::all_stay(on);
}

/// Whether pipelines are being made, or the driver's own threads work on some.
pub(crate) fn compiles() -> bool {
    /// Milliseconds in a second that are nothing (`driver::quiet` has the same measure).
    const NOTHING: f64 = 20.0;
    pipelines_waiting() > 0 || driver::lately() > NOTHING
}

/// Processors used lately by D3D12 background shader-compile threads (0.0 when idle).
pub(crate) fn driver_compile_cores() -> f64 {
    driver::lately() / 1000.0
}

/// Commits D3D12 background shader measurements before process termination when `XIAOHU_NATIVE_PC_DRIVER_KEEPS=1`.
pub(crate) fn commit_driver_learnt(wait: std::time::Duration) {
    if !driver::keeps_wanted() {
        return;
    }
    let Some(card) = card::get() else { return };
    match driver::commit_learnt(&card.device, wait) {
        Ok(out) => tracing::info!(
            "PC renderer: committed driver background shader measurements (shutdown, completed={}, further_desired={}, took {:.0} ms; {}=1)",
            out.completed,
            out.further_desired,
            out.elapsed.as_secs_f64() * 1000.0,
            driver::KEEPS_SWITCH,
        ),
        Err(why) => tracing::warn!(why, "PC renderer: could not commit driver background shader measurements at shutdown"),
    }
}

/// How many bytes of the card's memory are in pictures that the engine gave up and that are not gone yet.
pub(crate) fn pictures_given_up() -> u64 {
    hooks::pictures_given_up()
}

/// How far the card has come with what it was given, for a game that stands still.
pub(crate) fn how_far() -> String {
    hooks::how_far().unwrap_or_else(|| "the card has been given nothing".into())
}

/// The PC is a Steam Deck.
pub(crate) fn is_steam_deck() -> bool {
    card::is_steam_deck()
}

/// The card is one of AMD's, under Windows.
pub(crate) fn is_a_radeon() -> bool {
    card::radeon().is_some() && !crate::panels::on_wine()
}

/// Whether rays find anything in this run: settled at the start (`light`).
pub(crate) fn finds_with_rays() -> bool {
    light::rays()
}

/// How many bytes of memory the card has (0: there is no card yet).
pub(crate) fn card_memory() -> u64 {
    card::get().map_or(0, |card| card.memory)
}

/// Whether that is the PC's own memory.
pub(crate) fn card_shares() -> bool {
    card::shares()
}

/// How many bytes of it the game may have, by the player's own limit.
pub(crate) fn card_memory_capped() -> u64 {
    limit::of(card_memory())
}

/// The same before the renderer has its card: of the one it will take.
pub(crate) fn card_memory_to_be() -> u64 {
    card::memory_of_the_first()
}

/// The card runs programs that trace rays (`true` while none is chosen).
pub(crate) fn card_traces() -> bool {
    card::traces()
}

/// The cards a player can choose, as [`card_names`] has them, with the bytes of memory each has.
pub(crate) fn cards_to_choose() -> Vec<(String, u64)> {
    card::to_choose()
}

/// The card that will draw, before it is made: itself, its name and the bytes it has.
pub(crate) fn card_to_be() -> Option<(windows::Win32::Graphics::Dxgi::IDXGIAdapter1, String, u64)> {
    card::to_be()
}

/// Whether the card of this name is an RTX 40 or 50.
pub(crate) fn is_rtx_40_or_50(name: &str) -> bool {
    arch::is_rtx_40_or_50(name)
}

/// Whether the card of this name is an RTX 40.
pub(crate) fn is_rtx_40(name: &str) -> bool {
    arch::is_rtx_40(name)
}

/// Whether the card of this name reads textures slowly ([`arch::reads_slowly`]).
pub(crate) fn reads_slowly(name: &str) -> bool {
    arch::reads_slowly(name)
}

/// Whether the renderer's card is NVIDIA's. (Not before there is one.)
pub(crate) fn is_nvidias() -> bool {
    card::is_nvidias()
}

/// Whether the card of this name is an RTX 30.
pub(crate) fn is_rtx_30(name: &str) -> bool {
    arch::is_rtx_30(name)
}

/// Whether the player's settings want rays, and pictures generated. (Known once they are read, before there is a card.)
pub(crate) fn rays_and_pictures_wanted() -> [bool; 2] {
    [light::wanted(), generate::is_on()]
}

/// For an RTX 20 or 30 by its name: whether it is about as fast as an RTX 4070, and the DLSS model for it ([`arch::older_rtx`]).
pub(crate) fn older_rtx(name: &str) -> Option<(bool, &'static str)> {
    arch::older_rtx(name)
}

/// The graphics cards of this PC by name, the fastest first.
pub(crate) fn card_names() -> Vec<String> {
    card::names()
}

/// What the game has of the card's memory, and what it may have.
pub(crate) fn card_memory_used() -> Option<[u64; 2]> {
    card::memory_used()
}

/// How many bytes of that give way to anything that wants them: textures nobody shows any more, and empty places in their heaps. (Under Wine empty
/// heaps stay.)
pub(crate) fn card_memory_gives_way() -> u64 {
    handles::files().map_or(0, |files| files.kept_for_later() + if crate::panels::on_wine() { 0 } else { files.memory().1 })
}

/// Whether the card is currently short of memory ([`card::short`]).
pub(crate) fn card_memory_short() -> bool {
    card::short()
}

/// How many bytes of the card's budget remain unused right now.
pub(crate) fn card_memory_headroom() -> Option<u64> {
    card::memory_used()
        .filter(|&[_, room]| room != 0)
        .map(|[used, room]| room.saturating_sub(used))
}

/// What the game can still put on the card before that is near its limit; below nought: what is over. Textures that only stay for later make room.
/// And whether the PC has memory to spare besides.
pub(crate) fn card_memory_left() -> Option<(i64, bool)> {
    let [used, room] = card::memory_used()?;
    let room = room.saturating_sub(guard::fg_room_unallocated().min(room / 2));
    let later = handles::files().map_or(0, |files| files.kept_for_later());
    let card = [used.saturating_sub(later), room];
    Some((line::held(limit::left(card), card), limit::ordinary_has(0)))
}

/// Like [`card_memory_left`], also returning the headroom with reclaimable file-heap holes counted (omitted on Wine, where empty heaps stay
/// allocated) so [`unseen`] trims do not trigger the tight small-card floor while upward growth still uses real [`card_memory_left`].
pub(crate) fn card_memory_left_with_emergency() -> Option<(i64, i64, bool)> {
    let [used, room] = card::memory_used()?;
    let room = room.saturating_sub(guard::fg_room_unallocated().min(room / 2));
    let (kept, holes) = handles::files().map_or((0, 0), |files| {
        (files.kept_for_later(), if crate::panels::on_wine() { 0 } else { files.memory().1 })
    });
    let card = [used.saturating_sub(kept), room];
    let left = line::held(limit::left(card), card);
    let severe_left = limit::left([used.saturating_sub(kept.saturating_add(holes)), room]);
    Some((left, severe_left, limit::ordinary_has(0)))
}

/// What a large card has left until textures lose detail; below nought: what is over. And whether the PC has memory to spare besides.
pub(crate) fn large_card_left() -> Option<(i64, bool)> {
    let [used, room] = card::memory_used()?;
    let files = handles::files();
    let later = files.map_or(0, |files| files.kept_for_later());
    if !guard::soft_headroom() {
        return Some((guard::left_for_large([used.saturating_sub(later), room]), limit::ordinary_has(0)));
    }
    if room == 0 {
        return None;
    }
    let room = room.saturating_sub(guard::fg_room_unallocated().min(room / 2));
    let spare = files.map_or(0, |files| files.memory().1);
    let active = used.saturating_sub(later.saturating_add(spare));
    Some((guard::left_with_demoted([active, room], strayed::demoted_active()), limit::ordinary_has(0)))
}

/// Records the planned output resolution and HDR flag before the first frame so `fg_room` can reserve from the start.
pub(crate) fn plan_fg_output(width: u32, height: u32, hdr: bool) {
    guard::plan_output(width, height, hdr);
}

/// Whether anybody looks after a full card ([`guard`]).
pub(crate) fn guards_the_card() -> bool {
    guard::on()
}

/// Whether proactive VRAM headroom and the deep overflow floor are enabled ([`guard::soft_headroom`]).
pub(crate) fn soft_headroom() -> bool {
    guard::soft_headroom()
}

/// The card's name.
pub(crate) fn card_name() -> Option<String> {
    figures::card_name()
}

/// How busy the card is, in percent, by its driver's word and by the time of our own lists ([`work`]).
pub(crate) fn card_busy() -> Option<f32> {
    // (NVIDIA's driver speaks of its own card, which may stand idle beside the one that draws.)
    let said = if card::is_amds() { None } else { driver_profile::busy() };
    work::busier(said, work::share())
}

/// A round of "Tune my PC" begins that lasts so many milliseconds: the card's clock runs for it ([`work`]).
pub(crate) fn card_round_begins(ms: u128) {
    work::round_begins(std::time::Duration::from_millis(ms.min(600_000) as u64));
}

/// That round is over: the milliseconds the card worked for a frame of it, by its own clock. (Our lists on the graphics queue alone: not what another
/// program has the card do, and not the driver's word.)
pub(crate) fn card_round() -> Option<f32> {
    work::round()
}

/// The screen's rate, once it is known.
pub(crate) fn screen_rate() -> Option<u32> {
    frames::screen()
}

/// Where so many bytes of the game's files go that somebody wants at this address.
pub(crate) fn landing(at: usize, bytes: usize) -> Landing {
    handles::files().map_or(Landing::There, |files| files.landing(at, bytes))
}

/// They are there, or (`ok`) will not come.
pub(crate) fn landed(landing: Landing, bytes: usize, ok: bool) {
    if let (Landing::Texture(buffer, from), Some(files)) = (landing, handles::files()) {
        files.bytes_landed(&buffer, from, bytes, ok);
    }
}

/// Streamed memory goes back to its pool, and others get it: nothing of it may be seen any more.
pub(crate) fn memory_goes(address: usize, bytes: usize) {
    hooks::streamed_out(address, bytes);
}
