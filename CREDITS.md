# Credits

Xiaohu builds on other people's work. Thank you to:

- **VIctory** (trustno1-coder/VIctory-NVIDIA): the original project everything started from.
- **larp** (larpcity/larp): the v3 base, its shader fixes, many later fixes and speed-ups, and the Intel Arc fixes.
- **vicebridge**: finding that a waiting queue pass should stop and release its locks at the in-flight list limit.
- **Heatwave** (GPL-3.0-or-later): the idea of leaving the render-target flag off 3D alias-pool volumes where it costs extra memory. The code here is our own.
- **Bionov** (via larp): the idea of fading reflections by the whole frame number instead of its low three bits.
- **PandaChanMan** (via larp): finding why distant street lamps sampled cube-array light profiles as 2D arrays.
- **r3d** (via larp): why lights past the sixteenth of a tile made dark boxes on night roads, and where the game keeps that limit.
- **zeldapkmn** and **MarkPorohnja** (via larp, GPL-3.0-or-later): room for the texels of full-size reflections in two of the
  reflection programs; the other three are from Coroq (below).
- **SousaTrashBin's fork** and **VGLALALA** (via larp, GPL-3.0-or-later): why some Radeon cards hang while the world loads with
  ray tracing, and leaving those dispatches out. The code is written anew.
- **PANDIK's fork** (via larp): reading the game's files past Windows' file cache on PCs with little memory.
- **Clancy** (GPL-3.0-or-later), after the Kelvaroq contributors, and **Darner** (GPL-3.0-or-later): what stops Radeon cards with ray
  tracing: updates of top-level structures, too many builds side by side on the RX 6000, the traced light's first gather without a
  wait round it, and memory given back while a list not yet submitted may name it.
- **mandy** (Leonida, GPL-3.0): ray tracing's memory left mapped on a Radeon (seen on an RX 9060 XT).
- **Darner** (TrustNo1/Darner, tyr0nsur/Darner) and **VI-Patch** by ZiZc3: the weather fix; the find that the game
  frees a program a frame still draws with; Darner also that the light
  grid's edges go by the count of tiles and not by the picture's size.
- **vodka** (skuza-oss/vodka): ideas for performance; the find that the screen pass of the ray-traced local shadows
  judges a tile as a whole (the rule for it in `crates/xiaohu-shader/src/emit/by_hash/whole.rs`); and (with frizzynero,
  via larp) the sun-shadow tile material-flag 4-bit mask fix.
- **VIctory-Intel-Arc** (MRSEEO/VIctory-Intel-Arc): ideas for Intel Arc support.
- **larp-amd** (iceboerg00/larp-amd): ideas for AMD support.
- **conewaffler** and **vanya890** (larp pull request 6596), **soothad**, **Neutralepflaume** and **JonasGMorsch** (via vodka and
  VGLALALA's vodka-rdna, all GPL-3.0-or-later): what the light probes' ray program costs a Radeon, and making the values its
  branches share once (`crates/xiaohu-shader/src/emit/bitcode/opt/place.rs`: after their pass, changed for our optimiser).
- **ButterCream** (GPL-3.0-or-later), with an RX 6700 XT at hand: that a Radeon stops at 3840x2160 with the interface in the
  picture's own plane; a run there of compiles left to guarded threads; and why falling rain has
  green and blue streaks on Radeon cards.
- **Clancy** (GPL-3.0-or-later) and **ButterCream**: that car lamps sparkle on Radeon cards with the depth pass of their glass.
- **PengVIn** and **ButterCream** (GPL-3.0-or-later): that a small volume need not be cleared, and that clearing it blackens the
  smoke of explosions on an RX 6700 XT.
- **KittenSX** (engine GPL-3.0-or-later, driver patch MIT): rays that start or go nowhere real are not given to the card.
- **Clancy** (GPL-3.0-or-later), after the Kelvaroq contributors, and **Darner** (GPL-3.0-or-later): what stops Radeon cards with ray
  tracing: updates of top-level structures, too many builds side by side on the RX 6000, the traced light's first gather without a
  wait round it or an end to its last loop, and memory given back while a list not yet submitted may name it.
- **mandy** (Leonida, GPL-3.0): ray tracing's memory left mapped on a Radeon (seen on an RX 9060 XT), the times of 24 programs on
  an RX 9070 in waves of 64 and 32 lanes, a sixth program that leaves at the kill, and joins put inside one another for AMD's compiler, with its test of tangled programs
  (`crates/xiaohu-shader/src/emit/bitcode/opt/nests.rs`).
- **advantyx** (VIctyx, GPL-3.0-or-later): copying shared tails in loops for Radeon cards, with its tests and what it gained on an
  RX 7900 XTX (`crates/xiaohu-shader/src/emit/bitcode/opt/tails.rs`); the idea is **Edynu**'s (larp-amd-rdna, GPL-3.0).
- **cokko22** (Heatwave, GPL-3.0-or-later): that a mesh program which writes each output once needs far less group memory on a
  Radeon; and **gamingwithhomie** (larp pull request 1447, GPL-3.0-or-later): the pass that does it, with its tests
  (`crates/xiaohu-shader/src/emit/bitcode/mesh_once.rs`).
- **vodka-rdna** once more (VGLALALA, Zalthor; GPL-3.0): for the light probes' programs `2dc364df`, `940c2635` and `34fb51b8` and
  the material masks `f0c91b4d` in their `radeon/` builds, which work can be left out: a probe that faces away or lies too far
  off, the light through leaves where none gets through, the last frame's light and the occlusion where no history counts, the
  colour of the mirror image where a ray is sent anyway, tangents nobody asks for. The programs are our own.
- **vodka-rdna** (VGLALALA, GPL-3.0): the finds that Radeon cards gain by their own float operations with the NaN rules kept, and
  that cards before the RX 9000 are better served by FSR 3.1. The code for both is our own.
- **VCRR** (GPL-3.0-or-later): the finds that an NVIDIA card reads a raw view of the heap slower than one of a table, and runs a read of
  sixteen bytes as four where it does not name their alignment. The code for both (`apps/xiaohu/build_support/wide_loads.rs`) is our own.
- **JustCity** (JustNowaa/JustCity): ideas from comparing builds.
- **foxhound**: ideas from comparing builds.
- **Coroq** (InternalEXE/coroq, GPL-3.0-or-later): ideas for timers, memory, controllers, start and window handling, and places
  it found in the game. Its finds in the game's shaders came to us by way of larp: waits that half a wave can jump over, the
  lamps' shadows, the place of a ray's record, the history of bounced light at Low, and three of the reflection programs. The code for them here is our own, but for the march through fog, air and clouds
  (`shaders/replace-candidates/fog_march.hlsli`): taken over from it and changed, copyright (C) 2026 the Coroq
  contributors. Native's light caches at the console's pace (`engine/probe_rest.rs`) are taken over from it too, and changed. Also the find why glass is black from under water, the eight bytes that mend it, and
  the finds that the game prepares its scene for rays with ray tracing off too and has a form without, that two of
  its threads can free the same asset, and that the thread which brings the world in falls behind with few cores.
- **larp-more-better** (GPL-3.0): the finds that the game counts a save's wait for memory in frames, and that its memory
  for materials can run out. The code for both here is our own.
- **vi-ultrawide** (outcome/vi-ultrawide): the ultrawide HUD idea.
- **Larp More Better** (larp-more-better, GPL-3.0-or-later): four faults of the game it mends and the places it found
  for them (a pool without room, the brightness while the phone is opened, loading screens without a limit, prompts
  on the handbrake key). The code for them here is our own. Also the find that a part of a thing that is gone is still
  asked for.
- **geanpn** (larp-more-better's pull request 120, GPL-3.0-or-later), by way of **Golden Hour** and **RYUKI**: the find that
  the game widens what it loads and draws at each pull of the trigger, and where. The code for it here is our own.
- **PengVIn** (GPL-3.0-or-later): the finds that a vehicle's list of places outgrows the room the game reads it into during
  a pause, that a search for a thing that is gone never ends, and that a page of the menus keeps an animation of
  another screen. The code for them here is our own. The arithmetic that keeps distant lights from flashing before an
  upscaler (`main_steady` in `crates/xiaohu-gpu/src/upscale_sanitize.rs`) is taken over from it. Also the finds that the
  area for near things swings with the camera still, that a phone photo is copied before its flash is gone and that the
  light cache is not cleared after a change of the settings (`apps/xiaohu/src/title_looks`, our own code), and that the game ends when more jobs wait than it has room for.
- **larp-club-sandwich** (ZakME/larp-club-sandwich, GPL-3.0-or-later): what the game leaves out of ray-traced reflections. The
  places and bytes in `apps/xiaohu/src/reflected.rs` (lamps, wheels, people, houses, cranes) are taken over from it.
- **Darner** (GPL-3.0-or-later), by way of **Tequila** (GPL-3.0-or-later): the finds that the game loads textures for the smaller
  picture an upscaler starts from and has a factor for it that nothing uses, and that it holds finer ones back above a speed, with
  the two places (`apps/xiaohu/src/screen_textures.rs`, from `engine/finer.rs`). What gives the memory back is our own.
- **lmb-sun-shadow-fix** by **Peacerabbit** (GPL-3.0-or-later), by way of **Tequila**: where the game keeps the sizes of its shadow
  maps, halves the sun's, splits their reach and ranks the lamps, and the values for the last two. `apps/xiaohu/src/sharp_shadows.rs`
  is adapted from it and changed: other sizes, by the card and for every quality, and a way back where memory is short.
- **Beer** (0.15.5, GPL-3.0-or-later): how the light of the probes stays calm on smooth metal and under a moving camera without
  leaving trails or old light. The rule, its numbers and several of its functions are taken over from its program for
  `34fb51b8a0312e82` and changed (`shaders/replace/gi_hold.hlsli`). Also the find that the game's hair colours can be
  written over before they are read is one we share; the code for that here is our own.
  And the idea of a slider for the game's color tint, with the place where the game takes it; the code here is our own.
- **Clancy** (ka1qux/clancy-larp, GPL-3.0-or-later): the find that a thread waiting for its turn in a queue of the game's keeps its
  processor from the thread it waits for, and that recording jobs without a place in their ring are left out. The code
  for both here is our own. Also that on a full card the driver takes long over the small heaps that copies are packed into,
  and that a few can stand ready (`crates/xiaohu-gpu/src/copyheaps.rs`, written for our own allocator).
- **Kelvaroq-Resurrectum** (GPL-3.0-or-later): the find that the game asks whether no model is loaded.
- **Suspect** 3.1.0 (DKSus17/Suspect, GPL-3.0-or-later), for the Native engine: that the blur of what is out of focus was put back in
  every frame, that the pipelines a PC is likeliest to want were the first to go, and that the mouse stays with an overlay
  when the game has the focus again (that code is taken over); the ideas of a frame limit of its own while the game is behind other
  windows, and of a key of the player's own for the menu (written anew here). By way of it: from PengVIn that an entity is asked for a part it
  does not have, from Clancy that an entry of a game file has no size, from Coroq that scripts are told 1,000 frames a second,
  from LMB's RT Ultra that the reflections' buffers are given back twice, and from LFreitag (hustler-amd) that a Radeon can be
  lost over memory that was put away (that code is taken over). `native/NOTICE.md` has the places.
- **mythical-larp** and **VIne-xmem**, by way of PengVIn and **Suspect** (DKSus17/Suspect), GPL-3.0-or-later: the find that
  the game reads the bounds of interiors that are not made yet.
- **Redemption Editor** (rossignolli/redemption-editor, GPL-3.0): the replay editor that the camera suite (`camera-suite`) is
  made from. Its own notices and its source are in that folder.
- **GTA6 Director** (MIT, Copyright (c) 2026 Marayco): how the look of a person is built once more as a whole: the order of
  the calls and the game's four routines that go with it. The code for it here is our own.
- **Darner** and **Coroq** once more: which small functions the game asks how full its streets are. The code in
  `apps/xiaohu/src/streets.rs` is our own and goes another way. Darner also: that the pool of the things of the world
  that are there in full can run empty, and which one it is (`apps/xiaohu/src/object_room.rs`); and that AMD's frame
  generation wants each place's depth as the camera before saw it, and the shadow under a car the car's motion, or it draws
  both once more on the road: the way to tell and the limits in `crates/xiaohu-gpu/src/fsrfg/earlier.hlsl` are Darner's
  (GPL-3.0-or-later), written anew here. And from Darner that a request can be emptied while the game works on it, and that
  a list of loading work goes on behind its end, and that a pad can hold a button for good (`Stuck` in
  `crates/xiaohu-hle/src/modules/gameinput/generic.rs`, our own code); from **Larp More Better** that a save's patience is counted in frames
  (`apps/xiaohu/src/title_ends/late_lists.rs`, the code is our own).
- **Mandy** (GPL-3.0-or-later): the find, made with AMD's own library, that its frame generation makes a worse frame from a
  picture in a texture that shaders may write (`crates/xiaohu-gpu/src/fsrfg.rs`, `plain_picture`; the code is our own).
- **Tequila** (recompdev/tequila), **Beer** (readmet3xt-lab/Beer-by-Foxhound) and **Larp More Better** once more, all
  GPL-3.0-or-later: the idea of giving DLSS Ray Reconstruction the rays of the reflections as they are, and how far they went.
  **NEAT** (clemthohere/NEAT-Xbox-compatibility-layer, GPL-3.0-or-later): that the reflecting colour of skin and hair is read
  in another way for it. **Beer** 0.15.5 again, whose players found it: that single rays which meet a lamp on wet asphalt stay
  as jumping points unless they are held to those around them, that a reflection on a rough surface is best told to lie on it,
  and that the G-buffer it reads needs memory no other target shares. The code for all of it here is our own and goes another
  way.
- Mark Jarzynski and Marc Olano, "Hash Functions for GPU Rendering" (Journal of Computer Graphics Techniques, 2020): the hash
  `pcg3d` in `crates/xiaohu-gpu/src/refl_calm/raw.hlsl`.
- **Beer** (Beer-XOF/Beer, v0.15.5, GPL-3.0-or-later): crash log caller bytes and 12-row raw stack dump on jumps to unreadable addresses (`crates/xiaohu-loader/src/crash.rs`, rewritten here without heap allocation).
- **Beer** (Beer-XOF/Beer, v0.15.5, GPL-3.0-or-later): first-person recovery after putting binoculars away (`Views`/`Shown` optical-view check in `crates/xiaohu-hle/src/firstperson.rs` and `apps/xiaohu/src/hooks.rs`).
- **Beer** (Beer-XOF/Beer, v0.15.5-0.15.6, GPL-3.0-or-later): gameplay-only watcher for Direct3D 12 background shader threads (`NtGetNextThread`, `BELOW_NORMAL`, EcoQoS, soft 2-LP CPU sets in `crates/xiaohu-gpu/src/d3dbg.rs`).
- **larp** once more, and **vodka**, from which larp has part of it (GPL-3.0): the ray-traced lamp shadows above low. The
  light above the class in the byte of their atlas, the places for it in two translated programs, the mean of nine values
  and the tenth for a pixel at rest (`shaders/replace/linear_shadow_atlas.hlsli`, `emit/by_hash/shadow_atlas.rs`). That
  they are builds beside the title's own, and the choice between them, is ours.
- **larp** (GPL-3.0-or-later) again: that on an NVIDIA card a copy or an indirect fetch does not wait behind a barrier that
  names no access, the rule for it and the test on a card (`crates/xiaohu-gpu/src/barriers.rs`, `full_ahead_of_copies_for`).
- **Tequila** (recompdev/tequila, v0.7.2, GPL-3.0-or-later): the two mesh programs of the ground cover, which work out both
  frames' wind in one go and share what the lanes of a wave load (`shaders/replace/ground_plants.hlsli`), and the two for
  things on bones, which ask for all they can at a time (`shaders/replace/boned_things.hlsli`), adapted to our bindings
  and to the title's own rounding of halves. It and **mandy** (GPL-3.0) also showed on several cards that
  sending all of a mesh program's halves two in a number pays, not only where another group fits (`XIAOHU_PAIR_PACK=all`,
  our own code).
- **KittenSX** (GPL-3.0-or-later): the find that a Toolhelp list of the PC's threads costs thousands of page faults a look
  (`crates/xiaohu-core/src/own_threads.rs`, our own code), and that Windows tells how much of a game's
  memory it has moved off the card, which may cost a stop when it comes back (`crates/xiaohu-gpu/src/moved_out.rs`, our own code).
- **vodka** and **vodka-continued**, by way of **Beddie** (GPL-3.0-or-later): that a thread waiting for a new upload heap can go on
  with room that comes back meanwhile (`XIAOHU_HEAP_ROOM_WAKES` in `crates/xiaohu-gpu/src/heaps.rs`, our own code).
- **Darner**, by way of **Beddie** (GPL-3.0-or-later): that the memory is looked at before a driver is asked to compile, and that
  no thread of the game waits longer than 200 ms for it (`crates/xiaohu-gpu/src/pipeline/compile_room.rs`, our own code).
- **Darner** and **Tequila** once more: that a wait for a pipeline ends when its compile does not (`XIAOHU_PIPELINE_WAIT_MOST_S` in
  `crates/xiaohu-gpu/src/pipeline/make.rs`, our own code).
- **Darner** (TrustNo1/Darner) and **Tequila** (recompdev/tequila, 0.8.1), GPL-3.0-or-later: the trophies. From Darner, by way of
  Tequila: the list of their names and what they are won for, in eleven languages, which are worth most and which stay hidden
  (`locales/*.json`, `trophy.*`), the one function of the game that takes a new count, where the number and the percentage
  lie, and that what comes in the first minute is what a save had already (`crates/xiaohu-hle/src/trophies.rs`). From Tequila the
  idea of a page in the launcher with a notice one can place. The code, the cup and the sound here are our own.
- **VCRR** (sh4rron/vcrr, GPL-3.0-or-later): the longest free run of a full streamed buffer is remembered (`FreeUnits` in
  `crates/xiaohu-gpu/src/pieces.rs`, after its code), and that a menu needs no more than 125 pictures a second
  (`crates/xiaohu-gpu/src/loading_rest.rs`, our own code); that the old render targets have to go before the new ones are made
  (`XIAOHU_POOL_GO_FIRST` in `crates/xiaohu-gpu/src/host.rs`, our own code); that Windows' energy saver can hold a processor back
  with the PC plugged in, and which question tells it (`Get-EffectivePowerMode` in `scripts/launch-checks.ps1`, our own code).
- **JuanFrancisco-Mateo** (pull request 13, GPL-3.0): `XIAOHU_PRESET_SETTINGS`, so a graphics preset's own picture settings stand in place of the player's saved ones for that run while leaving the saved files untouched (`crates/xiaohu-hle/src/title_presets.rs`, `crates/xiaohu-hle/src/settings.rs`).
- **JuanFrancisco-Mateo** (pull request 14, GPL-3.0): exposing Console and the 16 GB RAM profile as F1 and launcher Settings rows and wiring `XIAOHU_CONSOLE` into `resolve_play_console`.
- **JuanFrancisco-Mateo** (pull requests 18, 20 and 21, GPL-3.0): mode 16 as the 16 GB RAM profile in the console menu, two choices of another program taken out of the F1 lists, and the right step of the drawn size in the F1 text.
- **JuanFrancisco-Mateo** (pull request 24, GPL-3.0): in the Native engine a start no longer looks the carried list of usual pipelines up on disk where this PC's own list leaves it no room, with the test and the numbers of a start's time from a log of theirs (`render/programs.rs`, `docs/PC_RENDER.md`).
- **JuanFrancisco-Mateo** (pull request 30, GPL-3.0): `XIAOHU_NATIVE_PROCESS_PRIORITY` in the Native engine, carried over from Classic's `XIAOHU_PROCESS_PRIORITY`: above normal only in front and in the world, the class kept when Windows gives it back, and its tests (`system/priority.rs`); here off by itself, and a part that can take turns.
- **JuanFrancisco-Mateo** (pull request 32, GPL-3.0): the lamps' own structures for rays shown to the programs by the setting `rt_local_shadows` alone, with its test (`settings/mod.rs`, `render/views.rs`); here behind `XIAOHU_NATIVE_LAMPS_BY_SETTING=1`, off by itself, on NVIDIA cards alone.
- **JuanFrancisco-Mateo** (pull request 46, GPL-3.0): Safe Start clearing `XIAOHU_NATIVE_CRISP_SHADOWS` (and lamp ray-structure switches) plus switch-parsing tests (`safe_start.rs`, `engine/crisp_shadows.rs`, `settings/mod.rs`); both features stay off by themselves here until measured and proven on cards.
- **JuanFrancisco-Mateo** (pull request 47, GPL-3.0): `XIAOHU_NATIVE_DLSS_CLEAN_INPUTS` asked for by itself, with one place that says so and its tests (`render/dlss.rs`), on by itself here since 4.3.3; and the anti-flicker switches measured against frozen frames (the other three stay off by themselves).
- **JuanFrancisco-Mateo** (pull request 50, GPL-3.0): turning `sharper_textures` on in the Native engine's `Max` and `Like a PS5 Pro` F1 presets (`native/crates/xiaohu-native-pc/src/panels/f1/picture.rs`, `native/docs/F1_MENU.md`), here gated to cards with 10 GB or more and undone on switching preset or choosing Custom, with sharpening, LOD bias and 16x filtering left to the player.
- **JuanFrancisco-Mateo** (pull requests 22, 23, 25, 28 and 29, GPL-3.0): the measurements behind "How do I get a sharper picture?" in `docs/faq.md`; a script that compares settings run by run (`scripts/bench-settings.ps1`, with its example and test; mended by us); with "Keep room for frame generation" the short-of-memory line counts that room (`native/crates/xiaohu-native-pc/src/render/guard.rs`); no F1 row for a setting the title does not read (`native/crates/xiaohu-native-pc/src/panels/f1/base/settings.rs`); and which variables the game itself does not read (`docs/environment-variables.md`, `native/docs/F1_MENU.md`).
- **Luislariosss** (pull request 37, GPL-3.0-or-later): two faults of AMD's shader compiler on an RX 9060 XT found, proven on the card and cured: a computed row of a
  constant buffer that read 4 GiB too far and stopped the card with ray tracing on, and a mask that lost half of the movement of glass, so that lamps trembled
  (`emit/lower/radeon.rs`, `emit/bitcode/opt/halves.rs` of `native/crates/xiaohu-native-shader`, `render/pipelines.rs`, `docs/RADEON.md`); here on RX 9000 cards alone.
- **Luislariosss** (pull request 44, GPL-3.0-or-later): seven compute programs by hand of the Coroq contributors fitted to the Native engine for RX 9000 cards, with the lists
  of their registers and the measurements on an RX 9060 XT (`native/shaders/radeon`, `native/crates/xiaohu-native-pack`, `docs/RADEON.md`).
- **AryanPatelx** (pull request 15, GPL-3.0-or-later): VISE in the Native engine for players who have it and ask for it: begun without its
  controller library, with a profile for Native's program, and the game's input held back while its menu is open
  (`native/crates/xiaohu-native-pc/src/vise.rs`, `native/crates/xiaohu-native-input/src/vise_input.rs`; joined with our own work).
- **Neo664evr** (pull request 16, GPL-3.0-or-later): the page Mods in the Native engine's F1 menu: the list of the installed mods, adding one in a dialog,
  switching it off by its name, moving it away instead of deleting it, loading it while the game runs, and telling a plugin of VISE from a plain mod
  (`native/crates/xiaohu-native-pc/src/mods.rs`, `native/crates/xiaohu-native-pc/src/panels/f1/mods.rs`; joined with our own work).
- **babushka02t** (pull request 17, GPL-3.0-or-later): in the Native engine's own generated pictures, shadows and glows beside a car stay whole while the
  road goes under them (`light`, off by itself; `native/crates/xiaohu-native-pc/shaders/mvfg.hlsl`, `src/render/mvfg.rs`), with its test.
- **A community member**: the launcher's new look (`scripts/launcher-gui.ps1`; joined with our own work).
- **VISE** (VI Script Extender) by letilav0 (letilav0/VISE, MIT): the script extender itself. It is not part of Xiaohu; players install it themselves.
- **Kziox**, maker of the mod KZIOX REAL: the launcher's Mods page links to the mod's own page, with permission. Nothing of the mod is in Xiaohu.
- NVIDIA DLSS, frame generation, Reflex and Streamline; AMD FSR; Intel XeSS: upscaling and frame generation.
- Tracy and PresentMon: measuring frame times.

## Xiaohu Native (`native/`)

The second engine is taken over from **Darner** (TrustNo1/Darner, commit 7eff009, GPL-3.0-or-later), renamed and changed here. It is Darner's
form of **Hustler** by CoinTosser (GPL-3.0-or-later), which stands on **larp** by CNF and LarpCity (GPL-3.0-or-later). Everybody they
name is named in `native/NOTICE.md` and `native/CREDITS.md`, their own pages word for word; `native/NOTICE-KEYS.md` says which project a mark
`NOTICE#nn` in the code means. Among them:

- **worldsmith by worldsmithh** and the worldsmith contributors (GPL-3.0-or-later, with the term that this credit stays): the addresses and checks of the game's
  script functions that `script_watch.rs` calls. The trainer itself is not in here.
- **TrueKeys** by FiveNine (GPL-3.0-only), with button and key pictures by **Kenney** (CC0): keyboard and mouse. TrueKeys is part of the finished
  Native programs, so those are given out under the **GNU GPL, version 3 only** (`native/PROGRAM-LICENSE.txt`).
- **Vodka** by skuza, **vodka-rdna** (VGLALALA), **larp-more-better**, **PengVIn**, **Coroq**, **kelvaroq**, **tequila** (recompdev),
  **clancy-larp** (ka1qux), **larp-amd** (iceboerg00), **larp-nerr**, **larp-rt-ultra**, **larp-weather-fix** (sov87), **funk-larp**, **Whiskey**
  (nerofrizzy), **jaxe** (MrEikka), **VIctory** and its forks, **SAS CNF LARP LAUNCHER** (SASKOMANDO), **ImpulseTriggersVI** (okone1995),
  **VI-Patch** (ZiZc3), all under the GPL version 3; **VI-Ultrawide** (outcome), **Meritline** (SumoNoir), **DriveLab** and **Larp Universal Rain Fix**
  (KetcappDev), under the MIT licence. The multiplayer and the weapon list after **Menyoo DX12** (joeplenty, MIT) are not in here.
- **z3r0's port** by GamingRipperDoc (GPL-3.0-or-later), by way of larp (gamingwithhomie): no library for
  upscaling is called on a card that is gone.
- **NEAT by clemthohere - https://github.com/clemthohere/NEAT-Xbox-compatibility-layer** (GPL-3.0-or-later, with
  the term that this line stays), which stands on Hustler too: the second thread that makes the driver's calls and the one that carries big buffers
  (`render/scribe.rs`, `render/porter.rs`) follow two of its files; mends of eleven faults of the memory, the lists, the textures and the kept
  pipelines, most of them with its code and its tests (branch `claude/bug-check`; the messages of the commits say which); and the idea of fetching
  ahead what rays can hit. For PCs with two graphics cards only the fault is from there, the code is ours.
- **Tequila** (recompdev/tequila, 0.8.1, recompdev and contributors, GPL-3.0-or-later) further: that the interface has a picture
  of its own at 3840x2160 too; how a finished mesh program is made to hand on only what its pixel program reads
  (`render/meshtrim.rs`, its code and most of its tests), with the room an NVIDIA card has for that; three compute programs of the
  light (group `light` in `native/shaders/nvidia/programs.txt`); and, written anew here, the exact waits between two commands, one wait between two lists, one change of a texture's layout in place of several, rows read
  back by address, the rings for particles and the waits of the exposure.
- **Tequila** once more (commit f0890fd), by way of **Suspect** (DKSus17/Suspect, 3.1.0), both GPL-3.0-or-later: that a limit for textures nobody
  shows any more helps a full card. The rule in `render/unseen.rs` and its code are our own.
- **LZ4**'s block format by Yann Collet, after its public description (lz4/lz4, `doc/lz4_Block_format.md`): how prepared pieces lie on the drive where they are to take less room (`xiaohu-native-deflate` `quick.rs`). Packer and unpacker are our own; nothing of the library is in here.
- **fast-bcpack** (Sergey Aksenov, MIT or Apache-2.0), **libdeflate** (Eric Biggers, MIT), **Opus** (Xiph.Org and others, BSD) and **mimalloc**
  (Microsoft, MIT); **opus-pure** (Stephen Berry and restsend.com, BSD); **addrlib**, **FidelityFX CAS** and **RCAS** (AMD, MIT); **Image
  Scaling** (NVIDIA, MIT); the instruction tables of **ACO** in Mesa (Valve, MIT); **FFmpeg**'s reading of the console's sound format (LGPL 2.1 or
  later, used here under the GPL); Microsoft's **silicon-rans** and the BC2 work of the **Xbox2Windows** contributors (MIT). Their licences word for
  word are in `native/THIRD-PARTY-NOTICES.md`.
- **Avngr001** (pull request 1346 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): a loop in the place of two unrolled ones in the program of the light probes (`xiaohu-native-shader` `emit/by_hash`).
- **dude-VIctory-lmao** (pull request 1388 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): the lead that goes by the frame limit (`render/lead.rs`, `render/reflex.rs`).
- **Me** (pull request 1351 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): our own pace beside Streamline's frame generation (`render/reflex.rs`).
- **Avngr001** (pull request 1354 to Darner (TrustNo1/Darner, GPL-3.0-or-later), with earlier work of ggwp, cool_fox and ambrosia-works): how a program's loop is left (`xiaohu-native-shader` `emit/leave.rs`).
- **paales** (pull request 1364 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): what is kept of moving ray structures from one frame to the next (`render/structures.rs`).
- **Avngr001** (pull request 1350 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): a step of the reflection estimate that nobody reads (`render/estimate.rs`).
- **Zenka** (pull request 1378 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): one skin guide a picture for Ray Reconstruction (`render/rr/skin.rs`).
- **Me** (pull request 1377 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): the order of the kept streamed memory (`system/streamed.rs`).
- **Me** (pull request 1383 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): the end of a task queue (`system/tasks.rs`).
- **Me** (pull request 1384 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): reads behind a file's end (`system/files.rs`).
- **Me** (pull request 1372 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): how a broken save version is put aside (`system/saves.rs`).
- **Avngr001** (pull request 1392 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): the larger budget for ray structures (`render/hooks_rays.rs`).
- **Avngr001** (pull request 1391 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): ray structures of files made smaller behind the picture (`render/structures.rs`, `shaders/rays.hlsl`).
- **sher1y** (pull request 1356 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): other keys for the panels (`xiaohu-native-input` `controls_ini.rs`).
- **Nerr** (Nerr/larp-nerr 7.0 to 7.2 and its main branch of 28 Dec 2026, GPL-3.0-or-later), by beefsugar, Magnus Carlsen, Dratius0705 and the Nerr team, itself from **Hustler** d137 by CoinTosser: that only the changed parts of a buffer go to the card (`render/changed.rs`); written anew here.
- **Beer** by Beer-XOF (GPL-3.0-or-later), by way of Nerr 7.2: the memory for the sizes of ray structures (`render/rays.rs`); written anew here.
- **Nerr** (Nerr/larp-nerr 7.0 to 7.2 and its main branch of 28 Dec 2026, GPL-3.0-or-later), by beefsugar, Magnus Carlsen, Dratius0705 and the Nerr team, itself from **Hustler** d137 by CoinTosser: a larger reserve of heaps (`render/space.rs`); written anew here.
- **Nerr** (Nerr/larp-nerr 7.0 to 7.2 and its main branch of 28 Dec 2026, GPL-3.0-or-later), by beefsugar, Magnus Carlsen, Dratius0705 and the Nerr team, itself from **Hustler** d137 by CoinTosser: waits between queues that are not needed (`render/submit.rs`); written anew here.
- **Nerr** (Nerr/larp-nerr 7.0 to 7.2 and its main branch of 28 Dec 2026, GPL-3.0-or-later), by beefsugar, Magnus Carlsen, Dratius0705 and the Nerr team, itself from **Hustler** d137 by CoinTosser: waits that leave out the drawing stages (`render/waits.rs`, `render/layouts.rs`); written anew here.
- **LarpSandwich Native** 0.2.0 by MochaMishu (GPL-3.0-or-later): lists that go to the card before a late job (`engine/early_flush.rs`).
- **larp-more-better** (pull request 740), **clancy-larp** and **Suspect** 3.0.1 (GPL-3.0-or-later): asking Windows to keep room on the card (`render/card.rs`).
- **LarpSandwich Native** 0.2.0 by MochaMishu (GPL-3.0-or-later): the quick look for shared pages (`engine/fast_shared_pages.rs`).
- **LarpSandwich Native** 0.2.0 by MochaMishu (GPL-3.0-or-later): the clock of shallow water (`engine/water_clock.rs`).
- **LarpSandwich Native** 0.2.0 by MochaMishu (GPL-3.0-or-later): the longer noise (`render/noise_cycle.rs`).
- **LarpSandwich Native** 0.2.0 by MochaMishu (GPL-3.0-or-later): how the world fades in and the guard for parts (`engine/world_fade.rs`, `engine/parts_guard.rs`).
- **bandaid** 0.0.3 by dasidk, by way of **larp-more-better** 0.6.3 and **Tequila** 0.8.0 (GPL-3.0-or-later): two busy places of the game's (`engine/cpu_hotspots.rs`).
- **Nerr** (Nerr/larp-nerr 7.0 to 7.2 and its main branch of 28 Dec 2026, GPL-3.0-or-later), by beefsugar, Magnus Carlsen, Dratius0705 and the Nerr team, itself from **Hustler** d137 by CoinTosser: more threads ahead of their turn (`engine/order.rs`); written anew here.
- **Nerr** (Nerr/larp-nerr 7.0 to 7.2 and its main branch of 28 Dec 2026, GPL-3.0-or-later), by beefsugar, Magnus Carlsen, Dratius0705 and the Nerr team, itself from **Hustler** d137 by CoinTosser: files opened for reading here and there (`system/files.rs`); written anew here.
- **Hustler** d137 by CoinTosser (GPL-3.0-or-later): which kinds of the title's passes are worth a compute queue (`engine/threads_async.rs`).
- **Me** (pull request 1385 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): the window whose screen is gone (`system/window.rs`).
- **Coroq** 1.6.0 (InternalEXE/coroq, GPL-3.0-or-later), copyright (C) 2026 the Coroq contributors: the engine's busiest loops, eight at a time, with their tests, taken over into `engine/hot_loops.rs` and `engine/hot_loops/` and changed on 30 December 2026.
- **Coroq** 1.6.0 (InternalEXE/coroq, GPL-3.0-or-later), copyright (C) 2026 the Coroq contributors: a processor core for the lighting alone, taken over into `engine/own_core.rs` and changed on 30 December 2026.
- **dude-VIctory-lmao** (pull request 1292 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): only pages somebody wrote to go to the card (`render/cached.rs`).
- **relaymlg** (pull request 1331 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): targets nobody uses go beside a full card (`render/textures.rs`).
- **relaymlg** (pull request 1283 to Darner (TrustNo1/Darner, GPL-3.0-or-later)), the program from **Tequila** 0.7.2 by recompdev: the sun's shadows through leaves (`shaders/programs`).
- **sher1y** (pull request 1301 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): two rounds of the filter of the fog (`render/smooth`).
- **ywyw2811** (pull request 1281 to Darner (TrustNo1/Darner, GPL-3.0-or-later)), with XboxRumble-gun-triggers by yisallu, LMB-Xbox-trigger-vibration by SkullboyNL and Fidelity 1.7.2 by 808squigg (GPL-3.0): guns in the triggers of Xbox pads.
- **Ghost** (pull request 1269 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): the picture without the interface for FSR's frame generation (`render/hudless.rs`).
- **Ghost** (pull request 1267 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): leaving first person by the camera button (`engine/first_person.rs`).
- **MesoPlz** (pull request 457 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): waits that rest on newer Intel processors (`engine/console_only.rs`).
- **VGLALALA** (vodka-rdna, the hurricane tree), LeagueRaINi and hodenbaer (GPL-3.0-or-later): moving bodies of people with rays on an RX 7000 (`xiaohu-native-shader` `emit/bitcode/opt`).
- **hustler-amd** by Macko and grumpyOrange (GPL-3.0), with Victory Bogdy, Triv89, Lgrme, BoogieWoogie23 and xSimple-Jack: cables and seats that make a Radeon stop (`render/pipelines.rs`, `render/drain.rs`).
- **hustler-amd** by Macko and grumpyOrange (GPL-3.0), with LFreitag: the game's memory in reach of every Radeon (`system/pieces.rs`).
- **hustler-amd** by Macko and grumpyOrange, and **vodka-rdna** 1.4.2 by VGLALALA (GPL-3.0): FSR 3.1 as the usual one on Radeons (`render/fsr.rs`).
- **hustler-amd** by Macko and grumpyOrange (GPL-3.0): no texture is moved before it is filled (`render/files_card.rs`).
- **Shiraz** by 2archiver (GPL-3.0): new buffers go into the fullest heap first (`render/space.rs`).
- **WingVIn / PengVIn** (wingvindev/WingVIn 0.3.3, GPL-3.0-or-later), by wingvindev and the PengVIn contributors, with mends from larp-more-better: room for a frame's data without waiting (`engine/frame_heap.rs`).
- **WingVIn / PengVIn** (wingvindev/WingVIn 0.3.3, GPL-3.0-or-later): more blocks for recording (`engine/recording_blocks.rs`).
- **WingVIn / PengVIn** (wingvindev/WingVIn 0.3.3, GPL-3.0-or-later): numbers of things in sixteens (`engine/instance_batch.rs`).
- **WingVIn / PengVIn** (wingvindev/WingVIn 0.3.3, GPL-3.0-or-later): a pause in the job queue (`engine/mpmc_pause.rs`).
- **WingVIn / PengVIn** (wingvindev/WingVIn 0.3.3, GPL-3.0-or-later): the glow of lamps in sixteens (`engine/coronas_batch.rs`).
- **Vilocity** (Voidopcode/Vilocity 1.1.0, GPL-3.0-or-later), by Voidopcode with KettyDev: the grids of light stay at a change of size (`engine/light_grids.rs`).
- **Beer** by Beer-XOF, **Beer-FPS-Fixes** by Skalle-Per and **LarpSandwich Native** (GPL-3.0-or-later): the game's sound decoded faster (`xiaohu-native-formats` `xma.rs`).
- **Beer** 0.15.4 by Beer-XOF (GPL-3.0-or-later): raw reflections without a mask of our own for sparks (`render/dlss.rs`).
- **Beer** by Beer-XOF, and the contributors of Darner (GPL-3.0-or-later): raw reflections with the usual masks of materials (`render/rr.rs`).
- **Beer** 0.15.5 by Beer-XOF (GPL-3.0-or-later): rough things follow their surface with Ray Reconstruction (`render/rr/motion.rs`).
- **Ghost** (pull request 1269 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): Anti-Lag 2 beside frame generation (`render/antilag.rs`).
- **Suspect** 3.2.0 by DKSuspect (DKSus17/Suspect, GPL-3.0-or-later) and **clancy-larp** by ka1qux: the pass of breaking glass is left out on an RTX 50 (`render/pipelines.rs`).
- **Mandy** by OreoFR (Mandy/Mandy, GPL-3.0-or-later), after Anachronic 1.0.4: the memory of DLSS frame generation goes back behind its last pictures (`render/streamline.rs`).
- **Mandy** by OreoFR (Mandy/Mandy, GPL-3.0-or-later), after TrinityForever15's larp-amd-rdna2 by way of Palmline: a triangle far away in an empty structure (`render/rays_far.rs`).
- **Mandy** by OreoFR (Mandy/Mandy, GPL-3.0-or-later): quicker look-ups for each draw (`engine/threads.rs`, `render/engine.rs`, `render/fast.rs`).
- **Mandy** by OreoFR (Mandy/Mandy, GPL-3.0-or-later): pictures shown in turn are one (`render/textures.rs`, `render/views.rs`).
- **Mandy** by OreoFR (Mandy/Mandy, GPL-3.0-or-later), after Cointoss: workers sleep at once on few threads (`engine/jobs.rs`).
- **Mandy** by OreoFR (Mandy/Mandy, GPL-3.0-or-later): the cache in memory falls slowly, and heaps go back one by one (`render/host_cache.rs`, `render/space.rs`).
- **davetheshrew** (pull request 1177 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): a highest rank for the game's threads.
- **cafe** (pull request 802 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): which skips around loops are needed (`xiaohu-native-shader`).
- **beTheOne** (pull request 1022 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): small kinds of textures keep their budget.
- **duckey-dev** (pull request 446 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): ray structures brought up to date only from one that was handed over (`render/structures.rs`).
- **qnjk** (pull requests 370 and 407 to Darner (TrustNo1/Darner, GPL-3.0-or-later)): stricter checks of program files.
- **Suspect** 3.2.0 by DKSuspect (DKSus17/Suspect, GPL-3.0-or-later) and **clancy-larp** by ka1qux: dots in the fog of an RX 9000 (`shaders/fog_dots.hlsl`, `render/smooth/fog.rs`).
- **Suspect** 3.2.0 by DKSuspect (DKSus17/Suspect, GPL-3.0-or-later) and **Mandy** by OreoFR: a view written meanwhile stays (`render/views.rs`).
- **clancy-larp** by ka1qux, **Tequila** by recompdev after Ememas07, and Suspect 3.2.0 by DKSuspect (GPL-3.0-or-later): more room for moving things with rays Low (`engine/corner_room.rs`).
- **Mandy** by OreoFR (Mandy/Mandy, GPL-3.0-or-later) and Suspect 3.2.0 by DKSuspect: the driver's own threads in efficiency mode (`render/driver.rs`).
- **FasterMP** (sld/FasterMP, GPL-3.0), by sld and contributors: seven faults of the game's own in single player are caught (`engine/extra_guards.rs`; nothing of its online code).
- **Kerosene** (ACDevkit/Kerosene, MIT), **ViceHook** (0x000NULL/vicehook, MIT) and **JF PC Native Controls** (TheBETTERLordAnimity/jf-pc-native-controls, GPL-3.0): what their mods need of the order of loading and of the folder beside them (`mods.rs`).
- **FasterMP** (sld/FasterMP, GPL-3.0), by sld and contributors, among them TideOPL: more room for cars and their parts (`engine/vehicle_pools.rs`).
- **Suspect** 3.2.0 by DKSuspect (GPL-3.0-or-later), from Darner's contributors: the game is silent behind other windows (`xiaohu-native-sound` `quiet.rs`).
- **Suspect** 3.2.0 by DKSuspect (GPL-3.0-or-later), from Darner's contributors and SMT: aiming by turning a PlayStation pad (`xiaohu-native-input` `sony_gyro.rs`).
- **Suspect** 3.2.0 by DKSuspect (GPL-3.0-or-later), with yisallu, SkullboyNL, 808squigg and ywyw2811: the row for the triggers' feel of gunfire.
- **Suspect** 3.2.0 by DKSuspect (GPL-3.0-or-later): a word when fewer than 30 real frames are drawn (`render/frames.rs`).
- **RenoDX** by clshortfuse (Carlos Lopez Jr., MIT) and **PhotopicDRT** by Musa Haji (MIT): the idea of contrast, saturation, highlights and shadows round the middle grey, for SDR and HDR alike; written anew here (`shaders/screen.hlsl`, `render/laid.rs`).
- **schema-naps**, by way of **Tequila** 1.0.0 by recompdev (recompdev/tequila, GPL-3.0-or-later): Steam's virtual pad stays in use (`xiaohu-native-input` `sdl.rs`).
- **VK** by skuzadev and **Kole**, by way of **Tequila** 1.0.0 by recompdev (recompdev/tequila, GPL-3.0-or-later): marks on the map under the cursor (`xiaohu-native-input` `mapmark.rs`, `menumouse.rs`).
- **Tequila** 1.0.0 by recompdev and Marc Mas (recompdev/tequila, GPL-3.0-or-later): the choice of a monitor in the launcher (`system/screens.rs`, `scripts/launcher-native.ps1`).
- **VISE** by letilav0 (MIT), **Kole** and **Tequila** 1.0.0 by recompdev (recompdev/tequila, GPL-3.0-or-later): scripts for VISE in F1 > Mods (`mods.rs`, `panels/f1/mods.rs`, `panels/f1/share.rs`).
- **larp-more-better** 0.9.1 and **albiiced**, by way of **Tequila** 1.0.0 by recompdev (recompdev/tequila, GPL-3.0-or-later): the row of the pause menu that leaves the game (`engine/exit_game.rs`).
- **VISE** by letilav0 (github.com/letilav0/VISE, MIT): the form of a texture file (its `docs/custom-textures.md`), its folders for scripts and libraries, the way its plugin for textures reaches the game's files (`mods/pack.rs`, `system/storage.rs`), and the rules for its packages (`vise/packages.rs`). Nothing of VISE is given out with the program.
- **EngineHook** 3.3 by SavageCore (GPL-3.0-or-later): how a zip's list is read and what in one is refused (`mods/pack.rs`); the list in F1 > Mods that this goes on from is by Neo664evr.
- **EngineHook** 3.4.0 by SavageCore and the EngineHook contributors (GPL-3.0-or-later), its title fix "Trees at every distance" (`crates/enginehook-settings/src/fixes.rs`, `sites/title-fixes.toml`: `tree_stand_in_factor`), read in **Engine Hook Enhanced** (GPL-3.0-or-later), and **Tequila** 1.0.0 by recompdev (recompdev/tequila, GPL-3.0-or-later), whose tree code says the same of the title: with the trees' quality above Medium the flat pictures of far trees begin where the real trees end, and no tree is gone between the two (`engine/tree_quality.rs`, `XIAOHU_NATIVE_TREE_GAP`). The place was read again in the title; the code is our own.
- **Engine Hook Enhanced** 3.4 by codyrainy1 (a fork of EngineHook 3.4.0, GPL-3.0-or-later), `apps/enginehook/src/launcher/downloads.rs`, which by its own words has it from **EngineHook Revamped** 0.1.4 by Volteone and from Darner's `sdk_offer.rs`: that the launcher fetches a maker's files when the player takes the option that needs them (`scripts/launcher-native.ps1`, Intel's frame generation, January 2027), and that film grain is a row of the menu (`panels/f1/extra.rs`, `film_grain`). Ideas; the code is our own, and the switch for the grain was here.
- **Engine Hook Enhanced** by codyrainy1 (GPL-3.0-or-later), commit `e46544b` (`crates/enginehook-pads/src/playstation.rs`): that a PlayStation pad is read on while a report goes out to it, where its reader stood still for up to 100 ms, a line in the log each minute that shows it, and a test with a pipe in the pad's place (`native/crates/xiaohu-native-input/src/playstation/letter.rs`, January 2027). Written anew for our reader, whose ways out are others.
- **Mandy** (GPL-3.0-or-later), by Tweek: an arena's room of addresses is kept as a placeholder until it is filled (`render/space.rs`).
- **Mandy** by OreoFR and MoonEyes (GPL-3.0-or-later), by way of **clancy-larp** by ka1qux (github.com/ka1qux/clancy-larp, GPL-3.0-or-later): threads that wait are woken before the last jobs run (`system/tasks.rs`).
- **VIctory Bogdy** V3.4 (GPL-3.0-or-later), by way of **clancy-larp** by ka1qux (GPL-3.0-or-later): two places where the game reads a pipeline that is not there (`xiaohu-native-loader` `empty_draws.rs`).
- **Mandy** by MoonEyes (GPL-3.0-or-later), by way of **clancy-larp** by ka1qux (GPL-3.0-or-later): a thread's block is read before it runs (`system/threads.rs`).
- **Mandy** by OreoFR, Tweek and underlight3d (GPL-3.0-or-later), by way of **clancy-larp** by ka1qux (GPL-3.0-or-later): empty pipelines of a driver's (`render/pipelines.rs`).
- **clancy-larp** by ka1qux (GPL-3.0-or-later): new heaps for copies are emptied (`render/space.rs`).
- **Darner** by TrustNo1 (GPL-3.0-or-later), by way of **clancy-larp** by ka1qux (GPL-3.0-or-later): when a card counts as slow (`render/crawl.rs`).
- **clancy-larp** 3.1.11 by ka1qux (GPL-3.0-or-later): how cold a texture is and how much the card reads of it (`render/files_heat.rs`).
- **clancy-larp** by ka1qux (GPL-3.0-or-later): structures for rays wait on a full card (`render/rays_turns.rs`).
- **clancy-larp** by ka1qux (GPL-3.0-or-later): the room for building structures shrinks (`render/structures.rs`).
- **Tequila** 1.0.0 by recompdev, Marc Mas and thefrizzynero (recompdev/tequila, GPL-3.0-or-later), after **LarpSandwich Native** by MochaMishu (GPL-3.0-or-later) and **VK** by skuzadev (GPL-3.0-or-later): the detail of textures in a fast car (`engine/at_speed.rs`).
- **Mandy** (GPL-3.0-or-later), after **Coroq** 1.6.0 by the Coroq contributors (GPL-3.0-or-later), and **Champagne/Water** by tobias77jo-pixel (GPL-3.0): doors, lists of returns and sound effects past what the game has room for (`engine/many_doors.rs`, `engine/lists_of_returns.rs`, `engine/sound_effects.rs`).
- **Tequila** 1.0.0 by recompdev, Marc Mas and thefrizzynero (recompdev/tequila, GPL-3.0-or-later), after **larp-more-better** 0.6.3 (GPL-3.0-or-later): which worker is woken (`engine/warm_wakes.rs`).
- **Tequila** 1.0.0 by recompdev, Marc Mas and contributors (recompdev/tequila, GPL-3.0-or-later), with **LarpSandwich Native** by MochaMishu (GPL-3.0-or-later): barriers and layouts without memory of their own (`render/layouts.rs`, `render/waits.rs`).
- **Tequila** 1.0.0 by recompdev, Marc Mas and contributors (recompdev/tequila, GPL-3.0-or-later): the recorder's quicker ways (`render/recorder.rs`).
- **Tequila** 1.0.0 by recompdev, Marc Mas and contributors (recompdev/tequila, GPL-3.0-or-later), after **VK** 0.9.2 by skuzadev (GPL-3.0-or-later) and **LarpSandwich Native** by MochaMishu (GPL-3.0-or-later): a small store of views for each list (`render/views.rs`).
- **Mandy** by OreoFR, Tweek and underlight3d (GPL-3.0-or-later, commit `6ef00b432`), via **clancy-larp** (`github.com/ka1qux/clancy-larp`, commit `ba6297e4` by ka1qux, GPL-3.0-or-later): partial buffer unlock copies for six hot game buffer-unlock callers (`render/written.rs`, `buffers.rs`, `hooks.rs`).
- **VIctory Bogdy** V3.4 (GPL-3.0-or-later, commit `545b6df`), via **clancy-larp** (`github.com/ka1qux/clancy-larp`, commit `67ef1b11` by ka1qux, GPL-3.0-or-later): 64-byte-aligned per-thread counters for hot view and ready-table recording atomics (`render/apart.rs`, `views.rs`, `recorder.rs`, `hooks.rs`).
- **Mandy** by OreoFR (GPL-3.0-or-later, commit `4b99db2d`): four of the game's own steps done in place, with fewer turns through memory (`engine/in_place.rs`).
- **clancy-larp** 3.1.11 by ka1qux (GPL-3.0-or-later, commit `4dd41feb`): textures leave a full card by how much is read of them, and 64 MiB stay free there (`render/leave.rs`; when it begins, ends and gives up is our own).
- **Mandy** by OreoFR (GPL-3.0-or-later, `crates/leonida-loader/src/title_faults.rs` at `aced9d161`, with `nameless` after Darner via LarpSandwich Native / MochaMishu and Tequila, and `collector`/`helper` after larpcity/larp 1.4.1 and WingVIn, all GPL-3.0-or-later), via **clancy-larp** (`github.com/ka1qux/clancy-larp`, commit `4dd41feb` by ka1qux, GPL-3.0-or-later): VEH guard table for 16 plain null-read title faults verified by exact FNV-1a-64 code hashes (`xiaohu-native-loader/src/title_faults.rs`, `crash.rs`, `hooks.rs`, `lib.rs`, `start.rs`).
- **Mandy** by OreoFR (GPL-3.0-or-later, commit `f1b5f57ca`), via **clancy-larp** (`github.com/ka1qux/clancy-larp`, commit `4dd41feb` by ka1qux, GPL-3.0-or-later): default DLSS Ray Reconstruction subsurface-scattering skin guide (`XIAOHU_NATIVE_RR_SSS_GUIDE`) to OFF so tattoos, beards, and pores are not smoothed away (`render/rr/skin.rs`, `dlss.rs`, `rr_tests.rs`).
- **clancy-larp** (`github.com/ka1qux/clancy-larp`, commit `4dd41feb` by ka1qux, GPL-3.0-or-later): keep Shift/Ctrl for motorbike leaning beside car-only nitrous/duck (`vehicle.rs`, `actions.rs`) and exclude Win32 `VK_GAMEPAD_*`/`VK_NAVIGATION_*`/`VK_PACKET` virtual keys from `GAME_KEYS` so controllers never flip prompts to keyboard (`keys.rs`, `frame.rs`).
- **EngineHook** 3.3 by SavageCore and the EngineHook contributors (GPL-3.0-or-later), `crates/enginehook-adapter/src/script_fixes` and `sites/script-time-rows.toml`: scripts that count their own updates take as long above 30 frames a second as at 30 (`engine/mends/script_time.rs`). The finding, the table of the places and the rules are theirs, taken over in part and changed; the code is written anew.
- **EngineHook** 3.4.0 by SavageCore and the EngineHook contributors (GPL-3.0-or-later), read in **Engine Hook Enhanced** (a fork on 3.4.0, GPL-3.0), `crates/enginehook-adapter/src/title_fixes/lamp_maps.rs` and `sites/title-fixes.toml`: that a small lamp past the eighth draws its shadows into a middle lamp's map, with the places in the title and the way it is mended (`engine/mends/lamp_maps.rs`; off by itself). The finding is theirs; the places and all their callers were read again in the title here, and the code is written anew.
- **EngineHook** 3.2 (GPL-3.0-or-later): how the list at the beginning of a game archive is laid out (`system/archives.rs`; the code is our own).
- **Hurricane** by -Kham- and contributors (`github.com/Kham-Dev/Hurricane`, GPL-3.0-or-later, commit `2a13610384d8b793f01021826dd74851b27fb91e`, `crates/hurricane-dx12/src/engine/fast_simulation*`), itself after **PengVIn**, whose Fast Simulation Native has already: full rate in cutscenes and behind a camera cut, the title's own slowest rate given back meanwhile, 24 frames until somebody counts as out of sight. The reading of the cameras, scenes and fades is after our own `render/hold/guard.rs`; the rates for what no view shows at 30 frames a second, the switch for the world alone and the log lines are ours.
- **Avngr001** (GPL-3.0-or-later): new structures of files for rays are held to so many a frame (`render/hooks_rays.rs`).
- **Mandy** by OreoFR, after **clancy-larp** by ka1qux (GPL-3.0-or-later): a card whose memory Windows had moved out is not noted as one that is slow by itself (`render/crawl.rs`).
- **yotikz** (`github.com/Kosko4578/yotikz`, commit `f44323af` by Kosko4578, GPL-3.0-or-later): keep `"D3D Background Thread*"` on the last core at lowest priority and park Streamline's idle `"nv.sl.dlss_g.thread.flip-tracker"` spinner at idle priority on the last core whenever DLSS frame generation is off (`render/driver_threads.rs`, `streamline.rs`, `render/mod.rs`).
- **Palmline** (`github.com/DismalWraps/Palmline`, commit `216e4b0e` by DismalWraps, GPL-3.0-or-later): Reflex pre-tick sleep hang bailout (`SleepGuard`, 5 consecutive sleeps >250 ms) keeping Reflex and PCL markers running (`render/reflex.rs`).
- **Avngr001** (pull request 1391 to Darner (TrustNo1/Darner, GPL-3.0-or-later), its later commits 32e19986 and 93470142, after a proposal of TrustNo1's): a structure of instances the game still reads but no longer builds is built again, and old places wait for it, with the tests (`render/rays.rs`, `render/structures.rs`). (This goes on from the line for pull request 1391 that is there already.)
- **Nerr** (Nerr/larp-nerr 7.2, GPL-3.0-or-later) by beefsugar, Magnus Carlsen, Dratius0705 and the Nerr team, from **Hustler** by CoinTosser: structures of still geometry built to be traced fast (`render/rays.rs`). Written anew here; that the flag for the least memory goes as well is ours.
- **EngineHook** 3.3 by SavageCore (GPL-3.0-or-later): that a draw goes without a pipeline that is not made yet, that this pipeline is made before others, and that other making rests after a late frame (`render/defer.rs`, off by itself). Written anew here.
- **EngineHook** 3.3 by SavageCore (GPL-3.0-or-later), `acceleration/warm.rs`: the driver's programs for building ray structures are asked for by a list that never runs (`render/rays_ready.rs`). Written anew here.
- **EngineHook** 3.3 by SavageCore and the EngineHook contributors (GPL-3.0-or-later), `crates/enginehook-rt-gather` and `crates/enginehook-adapter/src/rt_gather`: the engine's walk that gathers what rays can hit, written anew by them: a look ahead that only reads, a helper thread, the commit in the engine's order, the check beside the engine's own walk, and the places in the game. **Taken over with its tests** (`native/crates/xiaohu-native-ray-gather`, `engine/ray_gather`, `XIAOHU_NATIVE_PC_RAY_GATHER`, off by itself) and changed on 31 December 2026: without its measuring build, with our own checks of the game's bytes, going on without a helper where theirs ends the program.
- **EngineHook** 3.3 by SavageCore and the EngineHook contributors (git.gtahub.st/SavageCore/EngineHook, GPL-3.0-or-later; its NOTICE names Leila, larp and VIctory as what it comes from, and **larp-more-better** for the idea of drawing what is hidden sixteen samples at a time; its `docs/provenance.tsv` has these files as its own): the two functions that draw what is hidden, with AVX-512 and with AVX2, the plain copy they are tested against, and the check that draws beside the title's and compares, taken over from `occlusion_raster` into `engine/hidden_wide.rs` and `engine/hidden_wide/` and changed on 31 December 2026; the tests follow theirs, and the one against the title's own code is written here.
- **EngineHook** 3.3 by SavageCore and the EngineHook contributors (GPL-3.0-or-later): that the target for the solid pieces of effects need not be emptied while it is empty, nor be looked through, with the places in the title and how one knows, taken over from `wide_clear` into `engine/empty_effects.rs` and changed on 31 December 2026 (a fire counts as an effect; a frame with one empties it in any case, and so does every 64th).
- **Tequila** 1.0.0 by recompdev (recompdev/tequila, GPL-3.0-or-later), after **LarpSandwich Native** by MochaMishu and **larp-more-better** 0.8.1 (GPL-3.0-or-later): 3D trees farther out, with the list of the trees (`engine/tree_quality.rs`, `engine/tree_keys.rs`).
- **Tequila** 1.0.0 by recompdev (recompdev/tequila, GPL-3.0-or-later), after **LarpSandwich Native** by MochaMishu (GPL-3.0-or-later): how a tree takes over from its flat picture, and how single things fade in (`engine/tree_change.rs`).
- **Tequila** 1.0.0 by recompdev (recompdev/tequila, GPL-3.0-or-later), after **LarpSandwich Native** by MochaMishu (GPL-3.0-or-later): finer models of things and people by the height of the picture (`engine/model_detail.rs`, `engine/people.rs`).
- **Tequila** 1.0.0 by recompdev (recompdev/tequila, GPL-3.0-or-later), after **LarpSandwich Native** by MochaMishu (GPL-3.0-or-later): models that blend into each other in time (`engine/gradient.rs`).
- **Tequila** 1.1.0 (`recompdev/tequila`, GPL-3.0-or-later), by **freshdyn0** (`Ememas07/tequila` PRs #87–#90, commit `607b68eb`), after **crsN**'s Nightlight Fix via **LarpSandwich Native** by **MochaMishu** (GPL-3.0-or-later): distant street lamps lighting roads out to 850 m at night (`engine/street_lamps.rs`, `XIAOHU_NATIVE_STREET_LAMPS=1`, off by default), and default-on shallow-water real-time pacing (`engine/water_clock.rs`, commit `89a0481f`).
- **Tequila** 1.1.0 (`recompdev/tequila`, GPL-3.0-or-later), by **r3d** (`Ememas07/tequila` PR #84, commit `340a3b4c`): offset-matrix drawables (shop-shelf goods) stop resetting GI probes every frame (`engine/drawn_steps.rs`, `XIAOHU_NATIVE_DRAWN_STEPS=1`, off by default).
- **Tequila** 1.1.0 (`recompdev/tequila`, GPL-3.0-or-later), by **r3d** (commit `2c7e8b6c`), **Alfex** and **nbidal18** (`Ememas07/tequila` PR #82 / commit `3905fe35`, #26, commit `7d4ff2e0`), building on **Beer** 0.15.6 by **Beer-XOF**, **Fidelity** by **808squigg**, and **Darner** (#1161 by `luoshengjin`, #1252 by `pixzl`, #1273 by `nandakoin`, `Volteone`, `HissingCat`), all GPL-3.0-or-later: steady indirect light and dusk/night foliage anti-flicker shaders without a new pack (`render/renewed.rs`, `shaders/programs/34fb51b8a0312e82.steady.{compute.hlsl,tabled.dxil}`, `34fb51b8a0312e82.steady_leaves.tabled.dxil`; `XIAOHU_NATIVE_STEADY_INDIRECT_LIGHT=1` and `XIAOHU_NATIVE_STEADY_LEAVES=1`, off by default).
- **Tequila** 1.1.0 (`recompdev/tequila`, GPL-3.0-or-later), by **Marc Mas (Ememas07)** (`Ememas07/tequila` PR #113 / commit `9e7d92bf`, PR #114 / commit `b00bc90b`, PR #122 / commit `c7c415ac`, commit `8c3f5407`): Ray Reconstruction Preset D default switch, live glass-ray decimation disable, and raw-glass / water-guide opt-out switches (`render/rr.rs`, `render/rr/filters.rs`, `render/rr/own.rs`, `xiaohu-native-game/src/lib.rs`).
- **Tequila** 1.1.0 (`recompdev/tequila`, GPL-3.0-or-later), by **Kole** (`Ememas07/tequila` PR #73 / commit `27b97f59`), **r3d** (commit `be52c671`), `tequila-dev` PR #349 (commit `eb283cfa`), and **zadyma** (`Ememas07/tequila` PR #83 / commit `089f6440`): Radeon local-lamp shadow deterministic `SV_GroupIndex` wave IDs without a new pack, Radeon `rt_local_shadows` cap, and RX 6000 foliage outline fix unlock (`render/renewed.rs`, `shaders/programs/07c93bfb77fecebb.radeon.{compute.hlsl,dxil}`, `settings/mod.rs`, `xiaohu-native-shader/src/emit/radeon.rs`).
- **Tequila** 1.1.0 (`recompdev/tequila`, GPL-3.0-or-later), written anew here:
  - **napfkuchen1** (pull requests #472 and #475): vehicle wheel contact double-free guard (`engine/title_ends/veh_contacts.rs`) and unloaded road-junction null-read guard (`engine/title_ends/junction_guard.rs`).
  - **Tequila** (pull request #514): default-on wheel contact-surface unload guard (`engine/title_ends/wheel_ground.rs`, promoted from our 4-site guard in `engine/extra_guards.rs`).
  - **Elinchi** (pull request #455): missing child-part null guard (`engine/title_ends/child_part.rs`).
  - **Marc Mas (Ememas07)** (`Ememas07#124`, `Ememas07#116`, the latter alongside **LarpSandwich Native** by **MochaMishu**, GPL-3.0-or-later): deferring `ClearArea` during teleports (`scene/hold.rs`, `scene/mod.rs`) and smoothed sharper-texture glide with calm backoff and VRAM headroom gating (`engine/finer.rs`, opt-in).
  - **BadmanMassive** (pull request #465), after **Darner** (`trustno1-coder`, commit `210767a8`, GPL-3.0-or-later): visibility-heap clean-up compute shader guard (`xiaohu-native-shader` `emit/by_hash.rs`, `emit/mod.rs`).
  - **ranyery** (pull request #482), after **Darner** (`trustno1-coder`, commit `fdfb78aa`, GPL-3.0-or-later): retired-texture check in Ray Reconstruction (`render/textures.rs`, `render/rr.rs`, `render/rr/{glass,water,energy}.rs`).
  - **Kole** (`Ememas07#81`): stopping shader preparation cleanly when the driver refuses all pipelines while RAM is free (`render/prepare.rs`, `render/compiled.rs`, `render/pipelines.rs`, `render/filling.rs`, opt-in).
  - **Suspect** (`DKSus17/Suspect`, pull request #152, GPL-3.0-or-later), by way of Tequila 1.1.0: read-only fallback when `pipelines.bin` is locked by another process or virus scanner (`render/compiled.rs`, `render/start.rs`, `render/prepare.rs`, opt-in).
  - **Prosecco** v6.5.0 (GPL-3.0-or-later) and **Tequila** (pull request #453): calm 4 GB and 6 GB card tiers and WDDM-driven distance-band mip thinning (`render/pressure.rs`, `render/limit.rs`, `engine/small.rs`, `render/card.rs`, opt-in).
  - **Tequila** (pull request #513): unused-texture cache sized to free card memory (`render/files.rs`, opt-in).
  - **johnshepherdxyz** (pull request #463): stray GPU upload-heap demotion detector (`render/astray.rs`, `render/crawl.rs`, `render/card.rs`, opt-in).
- **Tequila** 1.1.0 (`recompdev/tequila`, GPL-3.0-or-later):
  - **recompdev** and contributors: a Series S's own texture bias rests under DLSS and FSR (`settings/level_bias.rs`, `XIAOHU_NATIVE_LEVEL_BIAS_RESTS=1`, off by default).
  - **Sebastiannnnnnnnnnnnnnnn** (PRs #398, #399, #404, #406): direct O(1) draw-binding slot lookups and inlined hash integer writers (`render/plan.rs`, `render/fast.rs`), sharded live texture table locks (`render/textures.rs`), and AVX-512F/AVX2 buffer comparison (`render/changed.rs`).
  - **freshdyn0** (**LarpSandwich Native**, via Tequila Ememas07 PR #91): preloading creation-order sibling shaders from disk before first draw (`render/kin.rs`, `render/programs.rs`).
  - **albiiced** (Tequila PR #425, `e08ac30a`): depth of field cutscenes-only option (`engine/effects.rs`, `settings/mod.rs`, `panels/f1/extra.rs`).
  - **kole07139** (Tequila Ememas07 PR #86, #112, #115): rebindable feature hotkeys (F5–F8, F3/F7 game-control priority, `Screenshot` in `bindings.ini`).
  - **recompdev** (Tequila `eb283cfa`, `c7c415ac`, PRs #121, #124, #125): camera FOV call-hook chaining (`callhook.rs`, `engine/view_angle.rs`), dated settings and controls exports (`panels/f1/share.rs`), and Benchmark V2 with 10 scenes, `summary.json`, `streamed()` readiness, and `benchmark`/`wanted`/`invincible`/`glide` verbs (`scene/report.rs`, `scene/mod.rs`, `native/docs/scenes/`).
- **EngineHook** 3.3 by SavageCore and the EngineHook contributors (GPL-3.0-or-later), `crates/enginehook-adapter/src/bvh_memory/{held.rs,scene.rs}` and `sites/bvh-memory.toml`: holding freed bottom-level ray structures until every living top-level scene has rebuilt and rebuilding empty scenes whose top-level structures still hold instances, with the scene-test call site and scene-header offsets (`render/rays.rs`, `render/structures.rs`, `render/hooks_rays.rs`). Written anew here.
- **Peacerabbit** (`Peacerabbit/lmb-sun-shadow-fix`, GPL-3.0-or-later) and **LarpSandwich Native** by **MochaMishu** (`engine/sun.rs`, GPL-3.0-or-later): cascade-0 near-bubble removal (`+0x98_142E`), every-second-pixel checkerboard sun-shadow removal (`+0x97_EDE9`), High-tier 3072/4096 sun shadow map sizing (`+0x63D_EFF8`), and pairing with `shadow_soft_shadows = low` for Native's F1 > Shadows > Crisp shadows (`engine/crisp_shadows.rs`, `settings/mod.rs`, written anew here with card-memory and ray-tracing tiering).

And to every tester who sent logs and reports.
