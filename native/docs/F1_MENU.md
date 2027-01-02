# The F1 menu: everything Xiaohu Native's has

Made from Xiaohu Native's source (`settings/look.rs`, `extra.rs`, `menu.rs`, `neural.rs`, `studio.rs`, `tools.rs`, `keybinds.rs`) and the native program at f31793634, 2026-12-23. "works": the native program's settings or bindings.ini do it today, by its code, not by a run. "nat-xx": that branch adds it; "(to be asked)": it fits there, but nothing there shows it yet. "nobody": no branch has it.

The last column is the plan from before the menu was merged. Which rows are dim now, and what they say, is in `crates/xiaohu-native-pc/src/panels/f1/base/ready.rs` (`not_ready`).

Without Expert, tabs are joined: Picture (with Screen effects, Lighting, Shadows, Frame generation, Memory), Display (with Stats panel), Advanced (with Tools), and rows for experts are hidden; the search finds all. It takes words from an input method too, in the language shown or in English.

Rows in this list by state (QUICK counts twice): nat-ext 2, nat-f3 16, nat-hud 5, nat-keys 15, nat-menu 45, nat-nr 9, nothing to do 4, nobody 95, works 146.

**The first page** (`panels/f1/front.rs`, tab `look.tab.front`, first in the order): F1 opens on it. Some nine rows over the same settings, each asking for a result, with the
technical word small beside it and one sentence of what one gains and gives up: Tune my PC, 60 fps (Extra fps set in under it while that is on, else a row of its own), Sharper or
faster (`upscaler_mode` at 67, 58 or 50 %; any other percent shows as the player's own choice), what upscales with "Change" (`upscaler`: only what works on this card, the best one
marked), Real light and reflections (`ray_tracing`, off or hardware), Extra-smooth motion (`frame_generation`), Faster reaction to your controls (`reflex`), Screen (a page with
`resolution`, `hdr`, `frame_rate`) and All settings, which leads to the pages below. It keeps nothing of its own. A card that could have DLSS and has not got it is told why, and nothing is called the best one then; Reflex is there on NVIDIA's cards alone; a card that
traces no rays is told so. At a percent of the player's own a press opens the list, and nothing changes before something is picked there. A mark says what a row costs in fps only where that was measured
(`SOME` in `front.rs` has the runs). The names are the launcher's. The search goes over the other pages and knows the names here too; the row "F1 opens on" (`menu_opens`) has F1 open on the last page instead.

**The mouse** (`panels/f1/look.rs`, `row_press`): a left click on a row does what Enter does there. A row of more than two values goes to the next one, or back on its `<`
(Enter opens their list, and a click takes one from it); the presets' row is stepped too. On the render scale a click beside the bar only picks the row. The second press
of a double click does nothing where the first has opened a page or asked for a second press, and is never the key of a row that the first made listen.

**Does it fit the card?** (`panels/f1/fits.rs`) Beside console, presets, resolution, aspect ratio, supersampling, HDR, upscaler and its mode, render scale,
frame generation, ray tracing, Ray Reconstruction, texture detail, sharper textures and the texture distances an orange line says when a choice needs more of
the card's memory than the game can have, or nearly so: also for a preset that still waits for Enter and for a value the open list is at. On a 6 GB card where
even the lightest setup reckons above the budget, it warns only where a choice makes memory use worse than now. It warns and changes nothing. The need is
reckoned, by a sum fitted to the logs of three set-ups on an RTX 4070 and an RTX 5080 (within 6 % of the highest each of them needed); it leaves out the
textures that only stay while there is room, which fill every card in time. What Ray Reconstruction, HDR, sharper textures and the texture distances take by themselves is a guess: no run had them alone.

**How full the card is, and what a choice takes** (`panels/f1/card_line.rs`; `XIAOHU_NATIVE_MENU_CARD_LINE=1`, off by itself). At the top of Graphics and of Frame generation
a line says what the game needs of the card's memory and what it may have: room left, nearly full (from nine tenths on, or with less than 512 MiB left) or too full (more
than it may have, or nearly full with 256 MiB or more moved out by Windows). Textures that are only kept do not count. Ray tracing, Crisp shadows and, with DLSS as the
generator, Frame generation have beside them what they take while they are on ("about +0.5 GB"). Under an open list stands what the value the cursor is on changes: for these,
console, resolution, aspect ratio, supersampling, the upscaler's mode, render scale and the DLSS model (NVIDIA's numbers). Rows nobody has measured alone say nothing: Ray
Reconstruction, HDR, the texture rows, the other generators, the upscaler itself, the presets and model J.

**On where nobody chose** (`panels/f1/base/begin.rs`, `BY_THEMSELVES`, `is_by_itself`): "Load more shaders at the start", "Faster ray tracing on NVIDIA", "Shorter shader
waits" and "Lighting on two threads", each on the PCs its row is for. Off and On are both written into the menu's file. Until 4.2.2 an Off of the first three left no line
there, so it cannot be told from a row nobody touched, and is an On since. Put back (one row, or everything), a row has no line, and neither has "More fps with ray tracing".
An export or a profile from before 4.2.3 has an Off for each of the three whoever chose it: it is passed over (`share.rs`, `ON_SINCE`), its On counts.

## Quick

The rows players change most (each is in its own tab too), then the pinned rows (Favourites) and the rows changed this session (Recent). Button: Auto Optimize.

### Quick Settings

| Row | Setting key | Native program |
| --- | --- | --- |
| Presets | menu `picture_preset` | nat-menu |
| Resolution | `resolution` | works |
| Frame rate cap | `frame_rate` | works |
| Upscaler | `upscaler` | works |
| Render scale (DLSS/FSR) | `upscaler_mode` | works; a bar from 33 to 100 percent of the width (`render_scale.rs`), the modes are marks on it, given when it is let go |
| Frame generation | `frame_generation` | works |
| Ray tracing | menu `ray_tracing` | works |
| NVIDIA Reflex | `reflex` | works |

## Picture

### Presets

| Row | Setting key | Native program |
| --- | --- | --- |
| Presets | menu `picture_preset` | nat-menu; "Max" and "Like a PS5 Pro" also turn `sharper_textures` on from 10 GB on (`picture.rs`), and "Like a PS5 Pro" raises `global_illumination_quality` and `reflection_quality` to high where it turns rays on, and `bvh_quality` to ultra on the cards that draw the most; another preset or Custom takes these back (sharpening, sharpener, LOD bias and 16x filtering stay with the player). "Photographic" (`photo`) matches `Max` under 10 GB and from 10 GB on adds `aniso` 16, `sharper_textures`, `crisp_shadows`, and where rays stay on `global_illumination_quality` and `reflection_quality` at high (`bvh_quality` at ultra from 20 GB); like `veryhigh`/`max`/`pro`, it leaves automatic `extra_fps` and `optimised` off unless chosen by hand; another preset or Custom takes all of these back |
| 60 fps | menu `fps60` | next start (`base/begin.rs`; by the card and the picture, on every RTX and as a beta on a Radeon RX 6000, 7000 and 9000: `base/sixty.rs`; `XIAOHU_NATIVE_FPS60_CLEVER=0`: not). Who goes first stands in `base/who.rs`, for this row and for "Extra fps"; the rows the player changed himself while it is on are kept in one line (`fps60_mine`: `rays`, `reconstruction`, `scale`, `model`, `far`, `lead`, between commas; the launcher writes it too). Each such row says in one line that "60 fps" sets it, or that it is the player's own; a click on "60 fps" itself takes the line out. Ray tracing on a Radeon alone does not give way |
| Extra fps | menu `extra_fps` | next start (`base/extra_fps.rs`: one table of the parts; "Faster" by itself since 4.3.3 on NVIDIA's cards, "Fastest" until 4.3.2, by `BY_ITSELF` and `ITS_STEP`, and told once at the start, `extra_fps_told`; off by itself on Radeon and Intel where "Faster" does nothing; who goes first stands in `base/who.rs`: a variable, the player's hand, "60 fps", the player's files, then this). While "60 fps" is on the same row stands under it as well, set in: one line in the menu's file, one value in both places. Where the two ask for the same thing, the DLSS model and the far things, the one that gives more frames counts (`beside_sixty`) |
| Simpler far things | menu `optimised` | next start; "Small things sooner" where nobody chose (keeps the console's full detail distance and leaves only small things out sooner; "Trees and fog too" also shortens detail distance to 75 % and lowers trees and fog) |
| Reflex timing | menu `reflex_own_lead` | next start; "More fps" by itself with NVIDIA's cards, "NVIDIA's own" is the driver's sleep (`render/reflex.rs`, `TIMING`). It counts with Reflex "On" alone. Until 4.3.0 it was "Our own lead (Reflex)", whose Off left no line in the file and is "More fps" now |
| Light beside drawing (second queue) | menu `second_queue` | next start; a beta, on by itself with an RTX 30, 40 or 50 of 10 GB or more (`XIAOHU_NATIVE_SECOND_QUEUE_RTX30=0`, `XIAOHU_NATIVE_SECOND_QUEUE_RTX50=0`: not), more than twelve fast processors, eight fast cores beside slow ones (`XIAOHU_NATIVE_SECOND_QUEUE_BY_CORES=0`: not), or six fast cores with twelve usable threads or more (`XIAOHU_NATIVE_SECOND_QUEUE_SIX_CORES=0`: not; guarded by `XIAOHU_NATIVE_SECOND_QUEUE_CPU_GUARD`), and rays — including with generated pictures (`XIAOHU_NATIVE_SECOND_QUEUE_GENERATED=0`: not) and mods (`XIAOHU_NATIVE_SECOND_QUEUE_MODS=0`: not), else off: `XIAOHU_NATIVE_SECOND_QUEUE`, and beside it `XIAOHU_NATIVE_SECOND_QUEUE_LISTS_GO_ON`; after a run with it that was cut short it goes off until it is turned on again |

### Output

| Row | Setting key | Native program |
| --- | --- | --- |
| Resolution | `resolution` | works |
| Console | `console` | works, from the next start (`XIAOHU_NATIVE_CONSOLE`; `xiaohu-native run … --console` goes before it). With no choice made a card of 8 GB or less is a Series S, any other a Series X |
| Aspect ratio | menu `aspect_ratio` | works, from the next start: 2304x1440, 3440x1440, 5120x1440, 2160x1440 or 1920x1440 in place of 2560x1440 (`engine/shapes.rs`) |
| Ultrawide compatibility | menu `ultrawide` | works, from the next start (`engine/budget.rs`, `engine/wide_interface.rs`): gives non-16:9 outputs an interface of their own shape. "Auto" activates when the output is more than 1 % wider or narrower than 16:9 (ultrawide as well as 16:10, 3:2 and 4:3, unless `hud_scale` or `hud_placement` was changed by the player; `XIAOHU_NATIVE_NARROW_INTERFACE=0` restores the old rule where only "Enabled" reshapes narrow outputs); "Enabled" also covers any slightly wider output; "Disabled" keeps the original 16:9 interface |
| Ultrawide UI scale | menu `ultrawide_scale` | works, from the next start: scales the reshaped interface (height 2160 at 100 % on wide outputs, width 3840 at 100 % on narrow ones). Shown only while the interface is reshaped; HUD placement and HUD scale are hidden then |
| Supersampling | menu `supersampling` | works, from the next start: 3840x2160 (2560x1440 on Series S) brought down to the Resolution, or nothing, as in Xiaohu Native (`settings/shape.rs`) |
| Stretch to the window | menu `stretch` | works |
| Bars beside the pause menu and map | menu `pause_bars` | works |
| Black bars in cutscenes | menu `cutscene_bars` | works |
| Upscaler | `upscaler` | works; says so when the one chosen is not to be had (DLSS on a card without it) |
| Render scale (DLSS/FSR) | `upscaler_mode` | works; a bar from 33 to 100 percent of the width (`render_scale.rs`), the modes are marks on it, given when it is let go |
| Render scale (title's) | `scaling_mode` | works, from the next start (`scale.rs`); only under the game's own upscaler. Not chosen, the game draws two thirds of the output, and the row says so: every pixel is "1/1" chosen by hand |
| Frame rate cap | `frame_rate` | works |
| NVIDIA Reflex | `reflex` | works |
| Shorter shader waits (beta) | menu `shorter_waits` | next start (`XIAOHU_NATIVE_PC_RENDER_RELATIVES`, `render/relative.rs`); on by itself since 4.2.3, but for Wine. Not for a Radeon: the row is dim there and says so, and what the file has of it does nothing |
| NVIDIA Frame Warp | `frame_warp` | nat-hud |
| Frame Warp reach | `frame_warp_reach` | nat-hud |
| GPU | menu `adapter` | works, from the next start |
| Monitor | menu `monitor` | works, from the next start: the window, HDR and the window of the preparation open there; one that is unplugged leaves the main one (`system/screens.rs`) |

### Upscaler

| Row | Setting key | Native program |
| --- | --- | --- |
| DLSS model | menu `dlss_preset` | works; "Faster" and "Sharper" are one model lighter or heavier than the card's own (`render/dlss.rs`) |
| Sharpen amount | `upscaler_sharpening` | works |
| Sharpener | menu `sharpener` | works (native key `upscaler_sharpener`) |

### Detail

| Row | Setting key | Native program |
| --- | --- | --- |
| Texture LOD bias | menu `mip_bias` | works; Off keeps what the engine adds for its upscaler, any other choice stands in its place (0.00: nothing is added) |
| Anisotropic filtering | menu `aniso` | works from the next start: handed over as `XIAOHU_NATIVE_ANISO` (`panels/f1/base/begin.rs`); a value set outside is read first (`panels/f1/extra.rs`) |
| Temporal anti-aliasing | `taa` | works |
| Draw distance | `draw_distance` | works |
| Car detail distance | `car_detail_distance` | works (`engine/car_detail.rs`) |
| More detail far away (beta) | menu `far_detail` | next start (`XIAOHU_NATIVE_FAR_DETAIL`, `engine/far_detail.rs`, which names the parts; `docs/PC_SYSTEM.md` has their switches); off by itself, and after a run with it that was cut short off until it is turned on again. It costs some of the card, nobody has measured how much. On a card with less than 7 GiB, beside "60 fps" or "Simpler far things", or with "Draw distance" or "Object detail distance" above 100 %, only the softer changes |
| Finer hair | menu `fine_hair` | works (`at_once::set`, at once, on by itself; `XIAOHU_NATIVE_FINE_HAIR=0` off): `render/hair.rs`; on NVIDIA (pack 9+) with DLSS (incl. DLAA) draws strands 1 drawn pixel wide instead of 2 and skips the close-up hair blur. Dimmed on non-NVIDIA cards or without DLSS |
| Leaner drawing of objects on NVIDIA (beta) | menu `leaner_objects` | next start (`XIAOHU_NATIVE_LEANER_OBJECTS`, `render/leaner_objects.rs`, which names the three switches: `XIAOHU_NATIVE_PAIR_PACK=1`, `XIAOHU_NATIVE_MESH_TRIM=1`, `XIAOHU_NATIVE_WIDE_PAIRS=1`; what one of them says itself goes first); off by itself. For NVIDIA's cards alone: with another the row is dim and says so. Compiles the affected mesh pipelines once at the next start |

### World

| Row | Setting key | Native program |
| --- | --- | --- |
| Crowd density | `crowd_density` | works |
| Traffic density | `traffic_density` | works |

### Ray tracing

| Row | Setting key | Native program |
| --- | --- | --- |
| Ray tracing | menu `ray_tracing` | works |
| Better light without ray tracing (beta) | menu `rayless_light` | next start (`XIAOHU_NATIVE_RAYLESS_LIGHT`, `engine/parts.rs`: `glass_sees`, `reflect_sky`, `sky_light` and `sky_guard` together; what a switch of one of them says goes first, and with ray tracing on none runs); off by itself until `RAYLESS_LIGHT_BY_ITSELF` there says otherwise |
| More fps with ray tracing (beta) | menu `rt_faster` | next start (`XIAOHU_NATIVE_RT_FASTER`, `engine/parts.rs`); off by itself |
| Faster ray tracing on NVIDIA (beta) | menu `faster_rays` | next start (`XIAOHU_NATIVE_FASTER_RAYS`, `render/faster_rays.rs`, which names the five switches; what one of them says itself goes first, so "More fps with ray tracing" chosen Off stays off, and `rt_faster = 0` of an older file leaves four of the five); on by itself since 4.2.3. For NVIDIA's cards alone: with another the row is dim and says so. Nothing without ray tracing |
| Ray Reconstruction (DLSS) | menu `ray_reconstruction` | works; says what it does now, or why nothing |
| Ray Reconstruction preset | menu `rr_preset` | works |
| Raw reflections (Beer RR) | menu `rr_raw` | works, from the next start, with Ray Reconstruction on; says what becomes of it now. The start before it, or a start that finds it missing (`render/rr/made.rs`), makes `render.raw.pack` (the raw forms of the programs behind the reflections and the light), beside `render.pack`, which stays as it is |
| Water reflections filter | menu `water_filter` | works (`rows::set`, at once): on by itself (`XIAOHU_NATIVE_WATER_FILTER=0` off), `render/smooth/water.rs` (a little softer; ~0.26 ms / ~1 fps where much water is in view); nothing while Ray Reconstruction makes the pictures |
| Reflection quality | `reflection_quality` | works |
| RT build (hardware) | menu `hw_rt_host` | works (one choice: there is one way) |
| RT hit triangles (HW) | menu `hw_rt_positions` | works (one choice: there is one way) |
| RT compaction (HW) | menu `hw_rt_compact` | works (one choice: there is one way) |

### The game's own options of unknown effect (tag UNTESTED)

| Row | Setting key | Native program |
| --- | --- | --- |
| Desired frame rate | `desired_fps` | no row: the title does not read it (`UNREAD` in `panels/f1/base/settings.rs`, as in Classic); its key stays in the file |
| Global illumination quality | `global_illumination_quality` | works |
| Graphics quality preset | `graphics_quality_preset` | no row: the title does not read it (`UNREAD` in `panels/f1/base/settings.rs`, as in Classic); its key stays in the file |
| Lighting quality | `lighting_quality` | works |
| Mirror quality | `mirror_quality` | works |
| Particle quality | `particle_quality` | works |
| Subsurface scattering | `subsurface_scatter_quality` | works |
| Tessellation | `tessellation` | works |
| Asynchronous compute | `async_compute_enabled` | does nothing with more than the engine's own recording threads, as it is by default: its switch is held off then (`engine/threads.rs`) |
| Light through thin surfaces | `alpha_transmission` | works |
| Ray-tracing structure quality | `bvh_quality` | works |
| Damage models | `damage_models_enabled` | works |
| Decal quality | `decal_quality` | works |
| Deep surface quality | `deepsurface_quality` | works |
| Fur display quality | `fur_display_quality` | works |
| Hair memory budget | `hair_gpu_memory_budget` | works |
| Hair simulation quality | `hair_simulation_quality` | works |
| Lens flare resolution shift | `lens_flares_screen_res_div_exponent` | works |
| Parallax occlusion quality | `pom_quality` | works |
| Sharpening strength (adv.) | `sharpen_intensity` | no row: the title does not read it (`UNREAD` in `panels/f1/base/settings.rs`, as in Classic); its key stays in the file |
| Screen-space samples | `ssro_sample_count` | works |
| Transfer queues | `transfer_queues_enabled` | works |
| Tree quality | `tree_quality` | works |
| Tree tessellation | `tree_tessellation_enabled` | works |
| Imposter quality | `imposter_quality` | works |
| High-detail vehicles | `vehicle_hd_count` | works |
| Map multisampling | `map_msaa` | works |
| Variable-rate shading | `vrs_enabled` | does nothing: the renderer leaves the console's shading rate out, and the row says so |
| Time-of-day quality | `timecycle_quality` | works |

## DLSS 5

| Row | Setting key | Native program |
| --- | --- | --- |
| Enable DLSS 5 | dlss5.ini `enabled` | nat-nr |
| NR Passes | dlss5.ini `passes` | nat-nr |
| NR Resolution | `neural_rendering_scale` in settings.ini | nat-nr |
| NR Preset | dlss5.ini `preset` | nat-nr |
| NR Style | dlss5.ini `style` | nat-nr |
| NR Intensity | dlss5.ini `intensity` | nat-nr |
| NR Local Tone | dlss5.ini `tone` | nat-nr |
| NR Color Tone | dlss5.ini `color` | nat-nr |
| NR Keep Lights | dlss5.ini `lights` | nat-nr |
| NR Local Structure | dlss5.ini `structure` | nat-nr |
| NR Skin Structure | dlss5.ini `skin` | nat-nr |
| NR Automatic Mask | dlss5.ini `mask` | nat-nr |
| NR UI Correction | dlss5.ini `ui` | nat-nr |

## Screen effects

### Screen effects

| Row | Setting key | Native program |
| --- | --- | --- |
| Vignette | menu `vignette` | works |
| Aim and speed vignette | menu `aim_vignette` | works |
| Screen darkening strength | menu `darkening_strength` | works |
| Dark screen edges | menu `screen_gradient` | works (native key `dark_edges`) |
| Screen overlay | menu `screen_overlay` | works |
| Film grain | menu `film_grain` | works, from the next start (`XIAOHU_NATIVE_NO_FILM_GRAIN`, handed over by `panels/f1/base/begin.rs`; `engine/effects.rs`). On by itself, as the game has it; Off leaves the noise out. Build b99f876b only: on another the noise stays, and the log says so. Not seen in the game yet |
| Lens flare | menu `lens_flare` | works |
| Depth of field | menu `depth_of_field` | works (Off, Cutscenes only, On; takes effect at once) |
| Heat haze | menu `heat_haze` | works |
| Fog and smoke filter | menu `fog_filter` | works (`rows::set`, at once): `XIAOHU_NATIVE_FOG_FILTER`, `render/smooth/fog.rs` |
| Weather | menu `weather` | works |

### Motion blur

| Row | Setting key | Native program |
| --- | --- | --- |
| Motion blur | `motion_blur` | works |
| Motion blur limit | `motion_blur_limit` | works |
| Motion blur scale | `motion_blur_scale` | works |

## Lighting

### Picture

| Row | Setting key | Native program |
| --- | --- | --- |
| Light estimate | menu `light_estimate` | works |
| Gray shadow lift | menu `shadow_lift` | works |
| Exposure | `exposure` | works |
| Color temperature | `color_temperature` | works; not in Classic |
| Picture grading (SDR/HDR) | menu `picture_grade` | works from the next start (`XIAOHU_NATIVE_PICTURE_GRADE=1`, off by default): enables live Contrast, Saturation, Highlights and Shadows in `screen.hlsl` (`render/laid.rs`) |
| Picture contrast | menu `picture_contrast` | works, at once (`XIAOHU_NATIVE_CONTRAST`, 100% neutral) when `picture_grade` is on |
| Picture saturation | menu `picture_saturation` | works, at once (`XIAOHU_NATIVE_SATURATION`, 100% neutral) when `picture_grade` is on |
| Picture highlights | menu `picture_highlights` | works, at once (`XIAOHU_NATIVE_HIGHLIGHTS`, 100% neutral) when `picture_grade` is on |
| Picture shadows | menu `picture_shadows` | works, at once (`XIAOHU_NATIVE_SHADOWS`, 100% neutral) when `picture_grade` is on |
| Gamma | `gamma` | works |
| Neutral probe light | menu `neutral_probe` | works |
| Reflection estimate | menu `reflection_estimate` | works |
| Fog cap | menu `fog_cap` | works |
| Water light | menu `water_light` | works |
| Heap defrag and heat haze | menu `leave_out` | works |
| Repainted textures | menu `repainted_textures` | nothing to do: it had Xiaohu Native look again at textures the title paints over in memory; here a texture the card paints is one object from the start, and the few the processor paints are read again when it says so (`PC_RENDER.md`, "Textures"). Locked in Xiaohu Native too |
| Foliage speck fix | menu `chroma_scrub` | nothing to do: in Xiaohu Native it filters what is left of the engine's own light under the estimate, and that is dropped by default there and always here |
| Mirror light | menu `mirror_light` | works |

### The game's own options of unknown effect (tag UNTESTED)

| Row | Setting key | Native program |
| --- | --- | --- |
| Volumetrics quality | `volumetrics_quality` | does nothing by itself: the engine keeps 4 ("custom") there and goes by the two rows its text names; it spreads a preset only where it makes its first settings |
| Water quality | `water_quality` | does nothing by itself, for the same reason |
| Volumetric lighting quality | `volumetrics_lighting_quality` | works |
| Volumetric ray marching quality | `volumetrics_raymarch_quality` | works; not in Classic |
| Volumetric full resolution | `volumetrics_raymarch_resolution_unclamped` | works |
| Water lighting quality | `water_lighting_quality` | works |
| Water reflection width | `water_reflection_res_x` | works |
| Water reflection height | `water_reflection_res_y` | works |
| Water screen-space reflection | `water_reflection_ssr` | works |
| Water simulation quality | `water_simulation_quality` | works |
| Water wave simulation | `water_surface_wave_sim_quality` | works |
| Water tessellation | `water_tessellation_quality` | works |

## Shadows

### Sun shadows

| Row | Setting key | Native program |
| --- | --- | --- |
| Crisp shadows | menu `crisp_shadows` | next start (`XIAOHU_NATIVE_CRISP_SHADOWS`, `engine/crisp_shadows.rs`, `settings/mod.rs`); off by default, visible outside Expert too. Coordinates High sun shadow map size by free card memory (4096 on 16 GB+, 3072 on 10–12 GB, capped at 2048 under 10 GB / UMA / 8 GB mode / tight VRAM / `rt_directional_shadows` > Low, title's own on <= 6 GB), cascade reach lambda, full-res every-pixel CSM, no cascade-0 bubble, `shadow_soft_shadows = low` unless chosen by hand, near edge sharpness, and 4th cascade with rays off |
| Shadows under far cars | menu `far_car_shadows` | next start (`XIAOHU_NATIVE_FAR_CAR_SHADOWS`, `engine/mends/far_car_shadows.rs`); off by default, visible outside Expert too. Keeps moving vehicles in sun-shadow cascades 2 and 3 past ~12 m instead of letting the game drop them while in motion; adds depth-only vehicle shadow draws in busy traffic |

### Ray-traced shadows

| Row | Setting key | Native program |
| --- | --- | --- |
| Distant RT shadows | menu `distant_rt_shadows` | works |

### The game's own options of unknown effect (tag UNTESTED)

| Row | Setting key | Native program |
| --- | --- | --- |
| Sun shadow quality | `directional_shadow_quality` | works |
| Local shadow quality | `local_shadow_quality` | works |
| Sun screen-space shadows | `directional_screen_space_shadow_quality` | works |
| Ray-traced sun shadows | `rt_directional_shadows` | works |
| Ray-traced local shadows | `rt_local_shadows` | works |
| Ray-traced distant lights | `rt_lod_light_shadows` | works |
| Ray-traced moving shadows | `rt_dynamic_shadows` | works |
| See-through shadow quality | `shadow_alpha_shadow_quality` | works |
| Tinted see-through shadows | `shadow_alpha_tinted_shadows` | works |
| Grass shadows | `shadow_grass_shadows` | works |
| Long shadows | `shadow_long_shadows` | works |
| Particle shadows | `shadow_particle_shadows` | works |
| Soft shadows | `shadow_soft_shadows` | works |
| Height-map shadow quality | `world_height_shadow_quality` | works |

## Memory

### Memory budgets

| Row | Setting key | Native program |
| --- | --- | --- |
| 8 GB mode (beta) | menu `eight_gb` | next start (`XIAOHU_NATIVE_EIGHT_GB_MODE`, `render/limit.rs`); off by itself, and not in shared settings |
| Video memory limit | menu `card_budget` | works (`rows::set`, at once): `XIAOHU_NATIVE_CARD_BUDGET_MB`, `render/limit.rs`. Without a value: what Windows gives |
| Unpacked textures on disk | menu `texture_store` | works from the next start on: `XIAOHU_NATIVE_DSTORAGE_CACHE_GB`, off by itself |
| Streaming budget | menu `stream_budget` | works from the next start: handed over as `XIAOHU_NATIVE_STREAM_BUDGET_MB` (`panels/f1/base/begin.rs`); the program reads it at its start (`start.rs`) |
| REBAR MEMORY | menu `rebar` | nothing to change: the renderer writes into the card's memory directly where it can, and copies what it writes there where it cannot |
| REVERSE REBAR | menu `rrb` | works (`rows::set`, at once): `XIAOHU_NATIVE_RRB`. Textures of the files the card has no room for lie in the PC's memory |
| RAM→VRAM texture cache | menu `host_cache` | works (`rows::set`, at once): `auto` (default, a quarter of the PC's memory at the most), `0`/off, or a fixed 256 MiB–16 GiB. Textures evicted from VRAM are kept in GPU-visible system memory and restored by the copy queue |
| NVAPI CPU-Visible VRAM (CVV) | `nvapi_cvv` | nobody |
| REBAR MEMORY | menu `rebar` | nobody |
| REVERSE REBAR | menu `rrb` | nobody |
| NVAPI CPU-Visible VRAM (CVV) | `nvapi_cvv` | nat-hud |

### Copies of game memory

| Row | Setting key | Native program |
| --- | --- | --- |
| Skip big copy-backs | menu `wc_no_back` | always so, nothing to change: only the few pictures the engine reads are copied back |
| Card reads game memory | menu `inplace_view` | always so, nothing to change: the card reads the engine's memory where it is |
| Soft views (no cut freezes) | menu `soft_views` | always so, nothing to change: no Windows views are made or cut |
| Texture no wait | menu `texture_no_wait` | nothing to change: a draw waits, 50 ms at most, only for a texture of a picture the engine keeps (`Views::bring`); without that it stays wrong |

### Textures

| Row | Setting key | Native program |
| --- | --- | --- |
| Texture quality | `texture_detail` | works |
| Nearest textures | menu `texture_nearest` | works (`at_once::set`, at once, As Texture quality by default): `XIAOHU_NATIVE_TEXTURE_NEAREST`, `engine/small.rs`; keeps the closest streamed band (`band 3`: ground underfoot, people, player vehicle) sharper than `texture_detail` (`full`, `1`, `2`), never coarser than `texture_detail`, with geometric soft stepping across the boundary so nothing pops while walking |
| Near textures | menu `texture_near` | works (`at_once::set`, at once, As Texture quality by default): `XIAOHU_NATIVE_TEXTURE_NEAR`, `engine/small.rs`; keeps the nearby streamed band (`band 2`: signs, walls, close cars) sharper than `texture_detail` (`full`, `1`, `2`), never coarser than `texture_detail`, stepping down at most one mip level per boundary |
| Sharper textures | `sharper_textures` | works; not in Classic |
| Sharper while driving fast (beta) | menu `sharp_at_speed` | next start (`XIAOHU_NATIVE_SHARP_AT_SPEED`, `engine/at_speed.rs`, `world_fade.rs`, `mends/tree_fade.rs`); off by itself. On a card with less than 7 GiB the textures stay nearly as the game has them; nothing for speed while "Sharper textures" is on |
| Texture pass budget | menu `texture_pass_budget` | nothing to change: there is no pass over the textures once a frame; a thread of their own brings them |

### PC memory (RAM)

| Row | Setting key | Native program |
| --- | --- | --- |
| RAM trim | menu `ram_trim` | works (`rows::set`, at once): `XIAOHU_NATIVE_RAM_TRIM`, `system/trim.rs` |
| Free idle pipelines | menu `pipeline_release` | works (`rows::set`, at once): `XIAOHU_NATIVE_PIPELINE_RELEASE`; off: none are taken away |
| Keep audio in RAM | menu `audio_heap_lock` | works (`rows::set`, at once): `XIAOHU_NATIVE_AUDIO_HEAP_LOCK`, `xiaohu-native-sound` |

### The game's own options of unknown effect (tag UNTESTED)

| Row | Setting key | Native program |
| --- | --- | --- |
| Texture quality | `texture_quality` | no row: the title does not read it (`UNREAD` in `panels/f1/base/settings.rs`, as in Classic); its key stays in the file |
| Decoration texture shift | `decoration_texture_shift` | works |
| Grass detail distance | `grass_lod` | works |
| Object detail distance | `object_detail_distance` | works |
| Texture distance, all | `texture_distance_all` | works |
| Texture distance, high mat. | `texture_distance_high_mat` | works |
| Texture distance, medium mat. | `texture_distance_medium_mat` | works |
| Texture distance, low mat. | `texture_distance_low_mat` | works |
| Texture distance, buildings | `texture_distance_buildings` | works |
| Texture distance, objects | `texture_distance_objects` | works |
| Texture distance, HD models | `texture_distance_hd_models` | works |
| Texture distance, lone HD | `texture_distance_lone_hd` | works |
| Texture distance, distant | `texture_distance_distant` | works |
| Texture distance, far 1 | `texture_distance_far_1` | works |
| Texture distance, far 2 | `texture_distance_far_2` | works |
| Texture distance, far 3 | `texture_distance_far_3` | works |
| Texture distance, far 4 | `texture_distance_far_4` | works |
| Small object cull size | `small_cull_threshold` | works |
| Texture upgrades a frame | `texture_upgrades_a_frame` | works |
| Texture streaming quality | `texture_streaming_quality` | works |
| People texture limit | `people_texture_limit` | works |
| People props texture limit | `people_props_texture_limit` | works |
| Vehicle detail bias | `vehicle_lod_bias` | works |
| Vehicle texture limit | `vehicle_texture_limit` | works |
| Weapon texture limit | `weapon_texture_limit` | works |
| Texture level bias | `texture_level_bias` | works |

## Frame generation

### Frame generation

| Row | Setting key | Native program |
| --- | --- | --- |
| Frame generation | `frame_generation` | works: DLSS up to 6x where the card makes so many, FSR 2x |
| FRAME GEN TYPE | `frame_generator` | works: `dlss`, `fsr` and `xess`. AMD's and Intel's files are the player's: `Get-AMD-FSR.cmd` and `Get-Intel-XeSS.cmd` beside the launcher fetch them, this program fetches nothing. Where Intel XeSS is the chosen maker and its files are missing, the launcher asks at PLAY and fetches them from Intel on a yes (`scripts/launcher-native.ps1`); on a card that is not Intel's it makes one picture to a frame (2x) |
| Stay under the screen's rate | `stay_under_screen` | works; not in Classic |
| Frame generation pacing | menu `fg_backend` | works from the next start on (`begin::rows`): `XIAOHU_NATIVE_FG_BACKEND`, `render/streamline.rs`; with `fsr` always our own. Where Windows' GPU scheduling is off, which Streamline needs, this row says so, and the one above if there is no frame generation then |
| FSR 4 INT8 MODEL | menu `fsr4_int8` | works |
| Frame gen paused in cutscenes | menu `cutscene_gate` | works |
| FRAME GEN PAUSED IN MOVIES | menu `movie_gate` | nothing to do: always so |

## Display and info

### On-screen indicators

| Row | Setting key | Native program |
| --- | --- | --- |
| WHAT LIMITS FPS (F2) | menu `what_limits_fps` | works (`rows::set`, at once): `XIAOHU_NATIVE_WHAT_LIMITS_FPS`, F2, `panels/limits.rs` |
| FPS AT THE TOP (F4) | menu `fps_line` | works |
| FPS AND STATS POSITION | menu `panel_corner` | works for the F9 panel (`panel_side`, two corners); nat-f3 for F3 |
| Start-up advice | menu `advisor` | works (`rows::set`, next start): `XIAOHU_NATIVE_ADVISOR=0` for none. Memory below its rated speed, and the driver's small room for shaders |

### HUD

| Row | Setting key | Native program |
| --- | --- | --- |
| HUD placement | `hud_placement` | nat-hud |
| HUD scale | `hud_scale` | nat-hud |

### Language

| Row | Setting key | Native program |
| --- | --- | --- |
| INTERFACE LANGUAGE | `language` | nat-hud |

### Output

| Row | Setting key | Native program |
| --- | --- | --- |
| FULLSCREEN (NO BORDER) | menu `display_mode` | works |
| HDR (TURN ON WINDOWS HDR) | menu `hdr` | works |
| HDR PAPER WHITE | menu `hdr_paper_white` | nat-menu (`XIAOHU_NATIVE_HDR_PAPER_WHITE` at the start, then at once: `render/hdr.rs` `set_white`); the interface only |
| HDR PEAK BRIGHTNESS | menu `hdr_max_nits` | works from the next start: handed over as `XIAOHU_NATIVE_HDR_MAX_NITS` (`panels/f1/base/begin.rs`); a value set outside is read first (`panels/f1/extra.rs`) |
| Sync interval | `sync_interval` | works. Not chosen, no present waits for the screen, and the row says 0 |
| TEARING (NO VSYNC) | menu `tearing` | works from the next start: handed over as `XIAOHU_NATIVE_NO_TEARING` (`panels/f1/base/begin.rs`), either word sets the other (`XIAOHU_NATIVE_TEARING` is the row's own, `panels/f1/extra.rs`) |
| FRAME PACING | menu `pace` | works |

### Start

| Row | Setting key | Native program |
| --- | --- | --- |
| Skip intro videos | menu `skip_intro` | works |
| SKIP START SCREEN | menu `skip_start` | works |
| Dark title bar | menu `dark_title` | works |

### Power

| Row | Setting key | Native program |
| --- | --- | --- |
| KEEP SCREEN ON | menu `keep_awake` | works |
| FRAME RATE IN THE BACKGROUND | menu `background_fps` | works, at once: at most so many frames a second while another window is in front, not while a world loads or in a cutscene; off by itself (`render/frames.rs`) |
| IDLE POWER SAVER | menu `pause_idle` | works: fewer frames, nothing of the card's is touched |
| RENDER THREAD PRIORITY BOOST | menu `record_side` | works |
| One chiplet for the game | menu `cores` | works (`rows::set`, at once): `XIAOHU_NATIVE_CORES`, `system/cores.rs`; dim on a processor that is not made of two pieces of six cores or more |

### Achievements

| Row | Setting key | Native program |
| --- | --- | --- |
| ACHIEVEMENTS | menu `achievements` | nat-ext |
| PAUSE MENU ENTRIES | menu `pause_entries` | nat-ext (named as missing there) |

### SCREENSHOTS

| Row | Setting key | Native program |
| --- | --- | --- |
| SCREENSHOT FOLDER | menu `screenshot_folder` | works |
| PHONE PHOTOS AS FILES | menu `phone_photos` | from the next start (`phone_photos.rs`); not seen in the game yet |
| PHOTO MODE | menu `photo_mode` | from the next start (`XIAOHU_NATIVE_PHOTO_MODE`, `scene/photo.rs`); off by itself. The End key (`XIAOHU_NATIVE_PHOTO_KEY` names another) stops the world and frees the camera (fly, lean, zoom, hour, weather, character hidden, PNG without our panels); End or Esc puts everything back. "Open now" opens it when the menu is closed and is not kept. Build b99f876b only: on another the key says that it is not there. The game's own HUD is out of the picture while it is open (J brings it back) |

### Sound

| Row | Setting key | Native program |
| --- | --- | --- |
| WORLD SPEAKER VOLUME | menu `dsp_gain` | works |

## Stats panel (F3)

### Performance panels

| Row | Setting key | Native program |
| --- | --- | --- |
| Panel shown | menu `panel_shown` | nat-f3 draws it; the row is nat-menu's |
| Performance panel at start (F9) | menu `perf_overlay` | works from the next start: handed over as `XIAOHU_NATIVE_PERF_OVERLAY` (`panels/f1/base/begin.rs`); a value set outside is read first (`panels/f1/extra.rs`) |
| SEE-THROUGH | menu `stats_see` | nat-f3 draws it; the row is nat-menu's |
| FPS AND FRAME TIME | menu `stats_fps` | nat-f3 draws it; the row is nat-menu's |
| CONSOLE AND BUILD | menu `stats_game` | nat-f3 draws it; the row is nat-menu's |
| RESOLUTION, DLSS, RAYS | menu `stats_picture` | nat-f3 draws it; the row is nat-menu's |
| GPU TIME AND DRAWS | menu `stats_gpu` | nat-f3 draws it; the row is nat-menu's |
| GPU TEMPERATURE | menu `stats_gpu_temp` | works, NVIDIA cards only (as in Xiaohu Native). Whether it is shown or not, the log has a line "the card itself" every half minute: clocks, power, temperature, load, PCIe link and what holds the clock down. A card that works with 4 PCIe lanes or fewer gets a warning there, and F3 the line PCIE LANES |
| GAME RAM AND VRAM | menu `stats_memory` | nat-f3 draws it; the row is nat-menu's |
| CPU USE AND FREE RAM | menu `stats_cpu` | nat-f3 draws it; the row is nat-menu's |
| PC SPECS (CPU, RAM, GPU) | menu `stats_specs` | nat-f3 draws it; the row is nat-menu's |
| GRAPHS | menu `stats_graphs` | nat-f3 draws it; the row is nat-menu's |
| WHAT THE PANEL COSTS | menu `stats_cost` | nat-f3 draws it; the row is nat-menu's |
| Panels size | menu `panel_scale` | works for the F9 panel; nat-f3 for F3 |
| Panel background | menu `panel_opacity` | nat-f3 draws it; the row is nat-menu's |
| Panel colour | menu `panel_color` | not in the menu: the panels have Classic's colours |

### Small panel

| Row | Setting key | Native program |
| --- | --- | --- |
| Frame time and 1% low | menu `panel_small_detail` | nat-f3 draws it; the row is nat-menu's |

## Controls

### Input

| Row | Setting key | Native program |
| --- | --- | --- |
| Input mode | menu `controls` | works from the next start: handed over as `XIAOHU_NATIVE_MNK`, with `XIAOHU_NATIVE_NO_PADS`, `XIAOHU_NATIVE_DUALSENSE` and `XIAOHU_NATIVE_PROMPTS` beside it (`panels/f1/base/begin.rs`); the row's own variable is `XIAOHU_NATIVE_CONTROLS` (`panels/f1/extra.rs`) |
| Mouse and keyboard | controls.ini `enabled` | nat-keys |
| Keyboard and mouse controls | menu `pc_controls` | works, from the next start: TrueKeys (`native/truekeys`) or Xiaohu Native's own. With TrueKeys the rows of Xiaohu Native's own controls (key bindings, map, wheel, trigger strength of keys, prompts) are left out of the page, and a search finds them dim; sensitivity, up and down swapped, and the camera in vehicles change `truekeys.ini`. A mod in the `mods` folder that brings its own keyboard and mouse has them whatever the row says |
| Keyboard in the game | menu `game_keyboard` | nat-keys (to be asked) |
| Mouse capture | menu `mouse_capture` | nat-keys (to be asked) |
| English keyboard | menu `english_keyboard` | nat-keys (to be asked) |

### Mouse

| Row | Setting key | Native program |
| --- | --- | --- |
| Mouse sensitivity | menu `sensitivity` | works (bindings.ini `AimSensitivity`) |
| Direct mouse aim | menu `native_mouse` | nat-keys (bindings.ini `NativeAim` is read; no function sets it) |
| INVERT MOUSE Y | menu `invert_y` | works (bindings.ini) |
| Unarmed left click | menu `lmb_melee` | nat-keys (to be asked) |
| Mouse in game menus | menu `menu_mouse` | nat-keys (bindings.ini `MenuMouse` is read; no function sets it) |
| Invert mouse wheel | menu `wheel_invert` | nat-keys (to be asked) |
| No stick acceleration for mouse | menu `mouse_linear_look` | nat-keys (to be asked) |
| Radial wheel sensitivity | menu `wheel_sensitivity` | nat-keys (to be asked) |
| Invert map drag | menu `map_drag_invert` | nat-keys (to be asked) |
| Map drag sensitivity | menu `map_drag_sensitivity` | nat-keys (to be asked) |
| Map key speed | menu `map_key_speed` | nat-keys (to be asked) |

### Camera

| Row | Setting key | Native program |
| --- | --- | --- |
| First-person view | `first_person` | works |
| VIEW CHANGE NOTICE | menu `view_notice` | works |
| SHADER MESSAGE WHILE PLAYING | menu `building_notice` | works (at once; the one before the start stays) |
| F7 CHANGES THE VIEW | menu `view_key` | works (at once; the controller's buttons and the row above go on) |
| First-person FOV on foot | `first_person_fov` | works |
| First-person FOV in vehicles | `first_person_vehicle_fov` | to be tested |
| Third-person FOV on foot | `third_person_fov` | to be tested |
| Third-person FOV in vehicles | `third_person_vehicle_fov` | to be tested |
| VEHICLE AUTO-CENTER | menu `vehicle_auto_center` | works (bindings.ini) |

### Vehicle

| Row | Setting key | Native program |
| --- | --- | --- |
| Keyboard driving | controls.ini | works (bindings.ini) |
| Gradual gas on keyboard | menu `gas_rise` | works at once (truekeys.ini `gas_rise_ms`, or bindings.ini `GasRiseMs`) |
| Fly planes and helicopters with | menu `fly_keys` | works at once (`truekeys.ini` `[options]` `fly_keys = numpad \| arrows`; Numpad default, Arrow keys adds Up/Down/Left/Right in `[heli]`/`[plane]` while keeping numpad working and resting arrow D-pad jobs only while flying as driver; TrueKeys only — Xiaohu Native's own controls already fly without a numpad) |
| Hold radio wheel while driving | menu `wheel_hold` | nat-keys (to be asked) |

### Binding options

| Row | Setting key | Native program |
| --- | --- | --- |
| Use assigned bindings only | menu `bindings_only` | nat-keys (to be asked) |

### Controller

| Row | Setting key | Native program |
| --- | --- | --- |
| BUTTON PROMPTS | menu `prompts` | works (bindings.ini, next start) |
| PlayStation pads | menu `dualsense` | works from the next start: handed over as `XIAOHU_NATIVE_DUALSENSE` (`panels/f1/base/begin.rs`); a value set outside is read first (`panels/f1/extra.rs`) |
| (no row) | | while a report (motors, triggers, lights) goes out to a PlayStation pad its reader waits, up to 100 ms where the pad does not take it, and input comes that much later; `XIAOHU_NATIVE_PAD_WRITES_WAIT=0`: the pad is read on meanwhile, which nobody has tried on a real pad yet (`xiaohu-native-input`, `playstation/letter.rs`). The log has a line for each minute in which a pad was sent something: `PlayStation pad: DualSense, last 60 s: … ms the longest between two; … ms the slowest` |
| Controller connection | menu `ds_link` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Other controllers | menu `generic_pads` | nobody |
| Map controller buttons | controls.ini | nobody |
| Stadia controller | menu `hid_pads` | nobody |
| Steam Controller haptics | menu `sc_haptics` | works at once (`xiaohu-native-input/src/dualsense.rs`, `xiaohu-native-grips`) |
| Gyro aiming (Steam Controller) | menu `sc_gyro` | works at once (`xiaohu-native-input/src/dualsense.rs`, `sdl/gyro.rs`) |
| Left and right stick: dead zone, sensitivity, response curve | controls.ini `pad_left_dead` `pad_left_sens` `pad_left_curve`, `pad_right_*` | works at once with `XIAOHU_NATIVE_STICKS=1`, left out without it (`xiaohu-native-input/src/sticks.rs`) |
| Triggers: dead zone | controls.ini `pad_trigger_dead` | the same |

### DualSense

| Row | Setting key | Native program |
| --- | --- | --- |
| Adaptive triggers | menu `ds_triggers` | works (`XIAOHU_NATIVE_DS_TRIGGERS`, handed over at the start) |
| Adaptive speed limiter | menu `ds_speed_limiter` | works at once, with adaptive triggers on; off by default (`xiaohu-native-input/src/engine/ps5_speed_limiter.rs`) |
| DualSense haptics | menu `ds_haptics` | works at once while the mixer hook is in place, else at the next start |
| Haptics boost | menu `ds_haptics_boost` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Trigger strength | menu `ds_trigger_strength` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Aim, shoot, brake and gas trigger | menu `ds_aim_trigger` `ds_shoot_trigger` `ds_brake_trigger` `ds_gas_trigger` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Steady trigger resistance | menu `ds_stiffness` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Controller speaker | menu `ds_speaker` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Controller speaker volume | menu `ds_speaker_volume` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Phone and GPS on the controller | menu `ds_phone` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Police radio on the controller | menu `ds_police_radio` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Mute button | menu `ds_mute_button` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| DualSense light bar | menu `ds_lightbar` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Light bar: first and second character | menu `ds_lightbar_first` `ds_lightbar_second` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Police lights on the light bar | menu `ds_police_lights` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Wanted stars on the player lights | menu `ds_wanted_stars` | works at once (`xiaohu-native-input/src/dualsense.rs`) |

### Touchpad

| Row | Setting key | Native program |
| --- | --- | --- |
| Touchpad | menu `ds_touchpad` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Touchpad sensitivity | menu `ds_touch_speed` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Invert the map on the touchpad | menu `ds_touch_invert` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Swipe up, down, left, right | menu `ds_swipe_up` `ds_swipe_down` `ds_swipe_left` `ds_swipe_right` | works at once (`xiaohu-native-input/src/dualsense.rs`) |
| Swipe and hold | menu `ds_swipe_up_hold` `ds_swipe_down_hold` `ds_swipe_left_hold` `ds_swipe_right_hold` | works at once (`xiaohu-native-input/src/dualsense.rs`) |

### Vibration

| Row | Setting key | Native program |
| --- | --- | --- |
| Vibration strength | menu `vibration_strength` | nobody |
| Trigger vibration strength | menu `trigger_vibration_strength` | nobody |
| Game rumble | menu `vibration_game` | nobody |
| Vehicle feedback: braking | menu `vibration_braking` | nobody |
| Vehicle feedback: wheel spin and drifts | menu `vibration_traction` | nobody |
| Vehicle feedback: gear shifts | menu `vibration_shifts` | nobody |
| Vehicle feedback: engine damage | menu `vibration_damage` | nobody |
| Vehicle feedback: crashes | menu `vibration_crashes` | nobody |
| Vehicle feedback: landings | menu `vibration_landings` | nobody |

### Key press strength

| Row | Setting key | Native program |
| --- | --- | --- |
| Left trigger key strength (aim / brake) | menu `lt_strength` | nobody |
| Right trigger key strength (shoot / gas) | menu `rt_strength` | nobody |
| Key strength step | menu `strength_step` | nobody |

## Tools

### Menu

| Row | Setting key | Native program |
| --- | --- | --- |
| Benchmark and settings advisor |  | opens the advisor (T, Settings advisor), which the search does not reach otherwise |
| Menu background transparency | menu `see` | nat-menu |
| Interface text size | menu `text` | nat-menu |
| Extra menu key | menu `menu_key` | works, at once: Insert, Home, End or F11 opens the menu beside F1 and F10, and the game no longer hears it |
| F1 opens on | menu `menu_opens` | works, at once: the first page, or the page that was open when the menu was closed |
| Menu layout | menu `menu_layout` | nat-menu |
| Graphs | menu `menu_graphs` | nat-menu |

### Shaders

| Row | Setting key | Native program |
| --- | --- | --- |
| PRECOMPILE WORKERS | menu `preload_workers` | works, from the next start |
| Load more shaders at the start (beta) | menu `more_shaders` | next start (`XIAOHU_NATIVE_PC_RENDER_AHEAD_COMPLETE`, `render/programs.rs`); on by itself since 4.2.3. It rests on a PC with 16 GB of memory or less, where it is off by itself. For NVIDIA's cards alone: with another the row is dim and does nothing |

## Advanced (for tests)

### Renderer

| Row | Setting key | Native program |
| --- | --- | --- |
| Early depth test | menu `early_depth` | nothing to change: the programs are finished before the game runs |
| Relay (speed, triangles) | menu `relay` | always so, nothing to change: the engine's own threads record the card's lists |
| Card steps | menu `card_steps` | always so, nothing to change: queues wait for each other on the card |
| Constants after placed copies | menu `placed_fills` | always so, nothing to change: constants and copies run on the card in the engine's order |
| Narrow GPU barriers | menu `narrow_barriers` | nothing to change: layout changes name what they wait for; the engine does not say it of memory, so that waits for everything |
| Indirect batch | menu `indirect_batch` | nothing to change: each indirect draw goes to the card by itself, nothing is translated that could be shared |
| Card compares from (KB) | menu `card_buffers_min_kb` | nothing to change: memory is not compared |
| Constants heap in place | menu `port_constants` | always so, nothing to change: constants are read where the engine wrote them |
| Thin lists | menu `thin` | always so, nothing to change: there is only the list the engine records |
| Join parts | menu `join_parts` | nothing to change: lists are not cut into parts |
| ASYNC SUBMIT (FRAME GEN WITHOUT THIN) | menu `async_submit` | always so, nothing to change: the engine's own thread hands the lists over |
| Recording threads | menu `recording_threads` | works from the next start: handed over as `XIAOHU_NATIVE_SUBRENDER_WORKERS` (`panels/f1/base/begin.rs`); Auto is half of the processor's threads, 6 to 8 |
| Lighting on two threads (beta) | menu `light_halves` | next start (`XIAOHU_NATIVE_PC_LIGHT_HALVES`, `engine/light_halves.rs`; which cut it stands for is `OF_THE_ROW` there), with every card; by itself as `BY_ITSELF` there says: on. After a run with it that was cut short it goes off until it is turned on again. Also without Expert |
| Narrow bake waits | menu `bake_flush_narrow` | always so, nothing to change: such work waits for its own textures only |

### Fixes of the game's code

| Row | Setting key | Native program |
| --- | --- | --- |
| Rain fog fix | menu `rain_range` | always on: the fix is part of this version, so the row shows On and cannot be changed (`panels/f1/base/ready.rs`). `XIAOHU_NATIVE_RAIN_FIX=1` only turns the engine's own default on (`engine/rain.rs`); the row's variable is `XIAOHU_NATIVE_RAIN_RANGE` (`panels/f1/extra.rs`) |
| Record set guard | menu `record_guard` | works from the next start: handed over as `XIAOHU_NATIVE_RECORD_GUARD` (`panels/f1/base/begin.rs`); a value set outside is read first (`panels/f1/extra.rs`) |
| Step over game checks | menu `skip_title_asserts` | works (`rows::set`, at once): `XIAOHU_NATIVE_SKIP_TITLE_ASSERTS`, `xiaohu-native-loader/src/crash.rs` |

## Online

Needs `xiaohu-native-coop`, `xiaohu-native-mp` in the native program. Settings: `online\NOTICE#15Config.ini`.

| Row | Setting key | Native program |
| --- | --- | --- |
| The session's state, shown while one is on | Status, Mission, TpHost, VoteSkip, Error, FarAway | nobody |
| Hosting and joining | HostStory, PartySize, HostFreeRoam, CopyInvite, CopyLan, Leave, JoinCode, JoinPassword, Open | nobody |
| Players & teleport | NoSession, TpFriend, Ride, TpObjective, SummonAll, SendInvite, AcceptInvite, Player | nobody |
| A player's page | PlayerInfo, Partner, TpTo, Board, Kick, Ban | nobody |
| Session options | Name, Uid, CopyUid, Public, LobbyName, Password, MaxPlayers, FriendlyFire, Passive, SharedWanted, AcceptSummons, Traffic | nobody |
| Chat | Say, Quick | nobody |
| Party modes | Chaos, Race, Tag, Spooner | nobody |
| Advanced network | Transport, Nat, Upnp, Ipv6, Stun, Region, Probe, Relay, Recent, ClearRecent, FairPlay, AutoTp, VehCap, NpcCap, LocalRelay, LocalRoom, DirectHost, CopyV6, JoinAddr, PasteJoin, ScanLan, Lan | nobody |
| Public & lan lobbies | Refresh, Browser, Room | nobody |

## The bar under every tab and its menus

| Row | Setting key | Native program |
| --- | --- | --- |
| Profile: the profiles, add a profile, switch | profiles in the data folder | works; a restart with the other profile |
| Settings: import, export | `share.rs` | works (exports stamped with local `YYYY-MM-DD-HHMMSS`) |
| Settings: import and export controls | `share.rs` | works (exports stamped with local `YYYY-MM-DD-HHMMSS`) |
| Settings: auto-detect run again, with its list and UNDO | `rig` | nat-menu (needs the card and processor facts of `rig`) |
| Settings: reset all to play defaults | all rows | works: every row goes back to what it is by itself (DLSS or FSR at Quality, sharpening 0.2 by RCAS, rays by the card); the frame rate cap and `nvapi_cvv` stay |
| Save data: import a save (list), export the save | data folder | works (`src/player/`) |
| Shaders: preload and restart | `look.preload` | works: looks for what is missing at the next start |
| Shaders: clear and restart | `look.clear_shaders` | works: compiled pipelines only |
| Zip logs for a bug report | `xiaohu-native zip-logs` | works; on the bar, in the simple view's footer ("Zip logs"), and a row under Folders in both views |
| Close |  | nat-menu |
| Save changes |  | nat-menu |
| Save and restart, save and close the game |  | works |

## Tools (T; More actions)

| Row | Setting key | Native program |
| --- | --- | --- |
| Quick tools: undo, redo, pin, revert, reset section, menu scale, original toolbar, return |  | nat-menu |
| Hold V: the menu hidden; hold B: compare with the last edit |  | nat-menu |
| Settings advisor: 7 goals, apply now |  | nat-menu |
| Settings advisor: 7 goals, run benchmark; plan page; results page | `optimise`, `route`, `bench_run.rs` | the run works (`scene::bench::ready` and `results`): measured at three places instead of along a flight, the winner is not saved as a slot. The menu's pages: nat-menu |
| My profiles (also F1 > Picture > My profiles): up to 10 of the picture and performance rows (save as new, load, undo, overwrite, rename, delete), the benchmark's results in the first 6; restore session, before a test, earlier session, import, export | `GraphicsProfiles\profile-N.ini`, the name: `profile_name_N` in `menu_style.ini` | works (`f1/mine.rs`) |
| Changed settings: each with its opening value |  | nat-menu |
| About |  | nat-menu |

## The menu itself

| Row | Setting key | Native program |
| --- | --- | --- |
| Tabs (Q, E; LB, RB), mouse, wheel, search (/), Expert switch, value lists, reset row and reset tab with its question, notes |  | nat-menu |
| Text box with its own keyboard |  | nat-menu |
| Now card: fps, card use, memory; Restart card |  | nat-menu |
| Live scene window in the menu | the overlay's hole over the game | nat-menu |
| Move the menu (Ctrl + arrows, View + cross), left or right column | menu `menu_position` | nat-menu |
| 12 languages | `locales/*.json` | nat-menu (the texts are Xiaohu Native's files; the native program has no language code yet) |
