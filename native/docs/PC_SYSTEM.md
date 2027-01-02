# The game's side of the system on a PC

The renderer (`docs/PC_RENDER.md`) replaced what the game asks of the graphics card. This is about everything else it asked of the console:
how it is started, memory, files, saves, the player, work in the background, sound, input. It is a PC program: Windows starts the
game's own exe, what Windows has is asked of Windows, and what only a console has is code of ours (`crates/xiaohu-native-pc/src/system/`,
`crates/xiaohu-native-input`, `crates/xiaohu-native-sound`). Nothing of the layer that ran the game before is compiled any more.

Nothing here translates calls. A console function that has a meaning on a PC is replaced by a PC function that does it; one that has none
goes away where the game calls it.

## The program

`xiaohu-native-maker pc-program <the game's exe> <out> [<the version's name>]` (`system/program.rs`) writes a copy of the exe with two sections added at its end.
No byte of the game's code moves.

- `.pcdata`: what our library needs of the original (its hash, its headers' values), what this version is called, a new import table, exports. The name
  is there so that no two versions have the same file: what is new in one is in our library, and launchers tell programs apart by their files.
- `.pctext`: one jump, to our beginning.

The new import table begins with our library (`xiaohu_native.dll`, function `xiaohu_native_start`) and goes on with every function of the original's
that this Windows has: 437 of 587, asked of Windows when the program is made. Their addresses go straight into the game's own slots, before
any code of the game's runs. That matters: Windows calls the program's thread callbacks for every new thread, ours included, and they call
plain functions of the C library.

Three things that are easy to get wrong:

- Windows passes over a library whose first address slot is empty. Our own row's slot therefore holds the name's address in the file.
- The name of a library has to lie in a section of the file like any other text; ours are written into `.pcdata`.
- Libraries whose names Windows knows but that mean something else on the console (`ws2_32`, `winhttp`, `gameinput`) are never asked of Windows:
  the game stays off the network.

Windows starts it; our library sets everything up on the program's first thread and jumps to the game's own beginning. The process *is* the
game's program, so its thread-local storage, its exception tables and its handle are the real ones: 53,246 rewritten reads of the thread's
storage, which mapping the exe like a library needed, are gone.

The program needs beside it: `xiaohu_native.dll` (`apps/game`) and `render.pack` with its list `render.pipelines` (PC_RENDER.md). The game's folder is
the program's own or `XIAOHU_NATIVE_GAME_DIR`.

## The start

`src/start.rs`, from Windows' first call to the engine's own beginning, about two seconds, all of it on the program's first thread:

Before it, `xiaohu-native.exe` writes the monitor's size into the settings of a player who never chose one, if it is smaller than the game's own 3840x2160 (once, as before a classic start).

1. A game that begins anew waits for the one before it to be gone.
2. The program says which original it was made from. Another build ends here.
3. Folders: the game's, the player's (`<data>/7952987A/`: `saves`, `storage`, `temp`, `settings.ini`, `crashes.log`), and what can be made again
   (`<cache>/`: `pipelines`, `dstorage`, `images`). In `crashes.log` a crash is written down in two steps: what and where it is first, then the
   stack and what the registers point at, so a second fault meanwhile loses only the rest. A process has one filter for crashes nobody handled, and
   a library that sets its own takes our place: it is taken back whenever the status lines are written, and the log names the library. The program's own log has the same report behind its line `the game ends here: …`, and says why if `crashes.log` could not be written; that line comes with the reason where the engine stops itself for one that is
   known (`system/ending.rs`); after an end at the start, `xiaohu-native.exe` says the same. What can be made again leaves the last 4 GiB of its disk alone: they are the saves'.
   (The process that only compiles pipelines goes no further than this: PC_RENDER.md, "Pipelines before play".)
4. Nobody else plays with the same saves (`system/alone.rs`): two would write over each other's. A file in the player's folder is held open that nobody can
   open meanwhile. If another game has it, that one's window comes to the front and this one ends; if it is just about to end, it is waited for.
5. Libraries of others are not loaded, from no folder, but what the player has switched on: mods and their own VISE, behind all of this (`mods.rs`, MODS.md, VISE.md). Whether one that came all the same (an overlay) changes what is read from files is looked at.
6. The settings, for the next steps ask for them.
7. The engine's recording threads: that step aims the engine's instructions at larger arrays, so it comes before everything that copies instructions.
8. The card and its device; the size the game draws in; the sound; the changes in the engine; the settings' hook; the renderer.
9. The system: its services, memory, files, and the last free places of what the program asks others for. One that nobody fills ends the start by name.
10. Input; it leaves the game alone while our menu is open (or VISE's, where that was loaded), and never else: whoever watches a test can take over at any time.

Whatever goes wrong is said in the log, and in a window if there is nobody to read one. What tests ask for (`XIAOHU_NATIVE_SCENE`, `XIAOHU_NATIVE_PC_CENSUS`) comes in
between and does nothing otherwise.

## Settings

`src/settings/`. One file, `settings.ini` beside the saves, with the keys and meanings it has always had, so other programs that share the saves
read it too: a key we do not know is said in the log and left as it is, and a change replaces one line. Xiaohu Native's file is read as it stands: options have its
names (former ones are read and written again under those), and what only Xiaohu Native has something for stays without a warning. `resolution` counts from the next start on. An editor may write it in any of the usual ways.
Whoever has it open just then is waited for, up to three seconds; if it cannot be read at the start, the panel says so.

**What a player set in Classic counts here at once.** Classic's two files, its `settings.ini` and `victory-settings.txt`, are read at each start and never
written (`xiaohu-native-core/src/classic.rs`). `shared/classic-settings.txt` says for every row of Classic's where it goes here and by which word; the
launcher reads the same table. The order: a variable `XIAOHU_NATIVE_...`; what was changed in this program's menu, which goes to its own files;
`victory-settings.txt`; Classic's `settings.ini`; the launcher's Play page; what Classic does by itself where this program would do something else (ray
tracing on with an RTX 50 alone, the first film left out once there is a save). So `default` in this file means "as in
Classic", and `own` means the game's (or ours) whatever Classic has. Words nobody knows are left out and named in the log.

| Variable | |
|---|---|
| `XIAOHU_NATIVE_CLASSIC=0` | nothing of Classic's is read (for tests and measures) |
| `XIAOHU_NATIVE_CLASSIC_INI`, `XIAOHU_NATIVE_CLASSIC_LINES` | where the two files are; else where Classic has them |
| `XIAOHU_NATIVE_CLASSIC_PLAY` | `row=word;row=word` in Classic's names: what only the launcher's Play page knows |
Most options are fields of the engine's own settings, for which the console's version has no menu. They go into every block of settings the engine is
about to make current, the first one included. Some are ours: `frame_rate`, the engine's own too, also sets how long a frame takes from then on (`render/frames.rs`), `display_mode` the
window, `texture_detail` (with live per-zone overrides `texture_nearest` / `XIAOHU_NATIVE_TEXTURE_NEAREST` and `texture_near` / `XIAOHU_NATIVE_TEXTURE_NEAR` in `engine/small.rs`), `sharper_textures`, `first_person` (F7), the people and cars in the streets, `reflex`, `hdr` (from the next start), frame generation, and the four effects of the screen that the engine has no setting
for. The log names those that are set and that this program has nothing for yet.

**While the game runs** the player changes them in the menu (F1 or F10, `src/panels/`). Ours change by themselves. For the engine's own, the function its
keeper of settings is asked by once a frame, whether there is anything to do (+0x4F6C90), gets a step before it: a copy of what is current with the
new values in it goes to the keeper's own function for that, the way the console's menus would do it, and it makes them current when it is time. It is
given one change at a time: while a former one still waits, the next one does too. A row that counts from the next start on (reflection quality, shadows of
lamps by rays) keeps what it began with until then, whatever else is changed meanwhile (`XIAOHU_NATIVE_PC_START_ROWS_WAIT=0`: it goes along with the next change, as before).

**Sharper textures** (`sharper_textures`, `engine/finer.rs`, off unless the player turns it on). The engine loads the levels of a texture by how large the
thing is in the picture as it draws it, which under an upscaler is smaller than the screen, while its samplers read finer levels then: those are not
there. It has a scale for that and takes 1 for it at every quality of its streaming. On, that 1 is how much wider the screen is than what is drawn, at most 2
(one level). And from 28 m/s on the engine holds back every texture that would get finer; on, that comparison reads a speed nobody reaches. Both are one
instruction each that reads a number of ours. It has not been measured in the game yet: what it costs in memory and reads is to be seen there.
The rule for speed holds in cars and on motorbikes only, so never on the bench, which moves a person on foot. A texture that would get finer gets the second finest
level at the most where it stands in the middle of the picture, and falls back to what came with it anywhere else. The log says after each fast drive how long
that was so. `XIAOHU_NATIVE_FINER_AT_SPEED=1` (off by itself) lifts that rule alone, on cards of 10 GiB and more, while the card has 384 MiB left (768 to begin), the budget for textures 64 (192), and no read has waited longer than 400 ms (150).

**Sooner where it was prepared** (`XIAOHU_NATIVE_PREPARED_SOONER=1`, `settings/sooner.rs`, off by itself, not run yet). The engine's own number of textures that get finer in a
frame (`texture_upgrades_a_frame`, 5) is the same with prepared textures as without. With this it is 10 while a quarter of the pieces asked for were prepared, and 20 with half of
them, as long as the room is there that `FINER_AT_SPEED` asks for, nothing in use lies outside the card and frames do not take longer; else it is 5 again at once, for 10 seconds and
more. A card with less than 10 GiB, and a number the player chose, stay as they are. At 100 km/h and more it needs the rule for speed lifted, too.

**The effects** (`engine/effects.rs`) are left out at their source, so that no work is done for them and no program of the game's is another one:

| | |
|---|---|
| dark edges | after the engine has worked out the colours and strengths of the darkening towards the top and the bottom of the picture (+0x25F2A60), they are white and nought |
| vignette | the same for the darkening of the corners (+0x67E110), except the one while aiming, which has an option of its own |
| edges and overlay by a part (`darkening_strength`) | the colours go so far towards white, and the strengths of the edges and of the overlay are multiplied; it has the say over their own two options |
| overlay | how much there is of the texture the composite lays over the picture (+0x1FB4190) is nought, and its program skips it |
| lens flare | every frame, where the engine goes through what changes its picture (+0x494DCB), it is handed its own set of numbers without flares |
| heat haze | the engine asks itself whether a frame has any (+0xAA1290): it has none, and the engine skips that part |
| depth of field | the object that has it knows a way to be off; it is that at the beginning of every frame |

## What is changed in the engine

`src/engine/`, apart from the functions that reached for the console. Each change compares the bytes it replaces.

| | |
|---|---|
| `threads` | eight recording threads instead of five |
| `jobs` | workers look a moment longer for the next job before they sleep (below) |
| `ranges`, `tables` | two races between recording threads that a PC's speed brings out |
| `textures` | streaming of textures names files and levels instead of memory |
| `small` | the upscaler there is only on the console; a limit on how far the camera turns in a frame; how far reflected light reaches at the finest quality; the limit on how far apart the light's probes are, which the engine overwrote (after "ultra" every other quality was dark, dotted and slow); probes twice as far apart at "ultra" in pictures so large that a ray's 16 bits cannot name them all (above 2560x1440 the lower part had no light but that of lamps); the dark edges when aiming |
| `requests` | a crash (`+0x1EC8C3D`, reading at 0x28): a request of an object that is emptied while the engine works on it is left alone |
| `cutscene_question` | a crash (`+0x1d7b3b0`): whether a cutscene plays, asked by a mod while the world loads, is answered with no |
| `shared_shader` | a crash (`+0x5387667`): a shader that a frame on its way still draws with stays when a setting has the engine make its pictures anew |
| `title_ends`, `wait_events`, `save_wait`, `stale_job`, `full_pool`, `bare_vehicle` | the game's own ends that players met (below) |
| `budget` | room for the back buffers of this output |
| `rain_range` | the ground's fog jumped in the rain |
| `first_person`, `view_angle`, `crowds`, `effects` | what the player's settings ask for |
| `weather` | by itself: a weather that began in a mission and still stands after three minutes of free roam is let go, by the title's own function (`XIAOHU_NATIVE_WEATHER_FIX=0`: not; `=1`: the whole of the community fix, in missions too). Nothing else of the title's weather is changed, and what a script, a mod or Photo Mode sets in free roam stays. Not with "Varied" |
| `rain` | only when asked for |
| `ray_scene`, `ray_ahead`, `ray_gather`, `bedside`, `one_shot`, `queue_turn`, `lock_loop`, `console_only` | less work for the processor (below) |

### The game's own ends

Places where the game's own code ends the game or stands still for good, brought out by more frames a second, more in the world and threads that lose their processor.
All are on by themselves; `0` leaves the game as it is. Each says in the log that it is in place, and each time it was needed (the 1st, 2nd, 4th ... time).
None changes what happens while the game's code goes well.

| Switch | What it keeps from happening |
|---|---|
| `XIAOHU_NATIVE_TITLE_ENDS` | several, by name: a value such as `vehicles,phases` puts only those in |
| ... `vehicles` | a pause beside a vehicle writes past the end of a list (`+0x314BC94`) |
| ... `phases` | a frame with more recording jobs than the ring's 128 places waits for one that was left out (`+0x43C3B46`) |
| ... `lookup` | a search for a thing that is gone goes round for good (`+0x50EB9D1`) |
| ... `model`, `interior`, `page`, `child` | something is read that is not there, or not any more |
| ... `part` | a question about a part of an entity that does not have it (`+0x69AF23`, `+0x44F41A4`) |
| ... `size` | an entry of a game file is in none of the tables that say how large it is (`+0x28CDEBD`) |
| `XIAOHU_NATIVE_WAIT_EVENTS` | places for events and table locks are lost for good, or handed out though none is free (`+0x55D43A0`, `+0xAD5DB0`) |
| `XIAOHU_NATIVE_SAVE_WAIT` | a save gives up after 100 frames, in 0.8 s at 120 frames a second; now also not before the console's 3.3 s (`+0x25967D0`) |
| `XIAOHU_NATIVE_STALE_JOB_GUARD` | a job runs on an object that is gone (`+0x27EFBE`) |
| `XIAOHU_NATIVE_FULL_POOL_GUARD` | a copy of a thing finds no room (`+0xC32642`); it is left out |
| `XIAOHU_NATIVE_BARE_VEHICLE_GUARD` | a script asks for a vehicle near a place and one there is not finished (`+0x4BEBB60`, `+0x4D4F66`); it is passed over |
| `XIAOHU_NATIVE_ENTRY_TYPE_GUARD` | an entry of a game file has no type (`+0x56EDAB`; in the loader, by the exception) |
| `XIAOHU_NATIVE_CLOCK_GUARD=0` | on without it, since 4.3.0. The script command that stops the clock or lets it go (PAUSE_CLOCK) marks the script that runs, so that the clock goes on when that script ends, and does not look whether that script has a handler (`+0x29974E8`, reached from `+0x3CE0480`; in the loader, by the exception, with the game's other known faults, so `XIAOHU_NATIVE_FAULT_GUARD=0` leaves it out too). The clock does as asked and no script is marked; the log counts it (`fault guard: the clock was stopped ...`). The loss: a clock stopped so stands until a script lets it go or a game is loaded. A handler that is there but bad still ends the game |
| `XIAOHU_NATIVE_STREAM_STOP_GUARD` | the game stops over a full pool of streamed memory (`+0x2279DAA`; in the loader): it gets 128 MiB more at a time, up to 512, and goes on all the same when there is no more; the log says so once a minute |

### Its mistakes that end nothing

`engine/mends.rs`. Each compares the game's code first and says in the log what it does. `0` leaves the game as it is, `1` asks for those that are off.

| Switch | By itself | What it mends |
|---|---|---|
| `XIAOHU_NATIVE_SCRIPT_RATE` | on | without a limit for the frame rate scripts are told 1,000 frames a second and wait too long; they are told 60 (`+0x3E87E6E`) |
| `XIAOHU_NATIVE_SCRIPT_RATE_REAL` | off | part of the one above: with a limit above 60, or none, scripts are told how many frames there really are, never more than the limit. Told 120 where 60 are drawn, one that counts frames waits twice as long |
| `XIAOHU_NATIVE_HAIR_SUN_SHADOWS` | on | hair with the sun behind it glows through at the light quality the game starts with (`+0x3B10A5`). On in Classic, too |
| `XIAOHU_NATIVE_CULL_AREA` | off | flowers beside the player are gone for single frames: the far corners of the area for near things are worked out in 64 bits (`+0x55CA220`, eight calls a frame). Asked for in Classic |
| `XIAOHU_NATIVE_WATER_GLASS` | on | windows are black when they are seen from under water (`+0x205046`). Asked for in Classic |
| `XIAOHU_NATIVE_FIRST_MOVE` | on | a thing just made counts as moved from the middle of the map, and its shadow with ray tracing is dots (`+0x8FBD8`). On in Classic |
| `XIAOHU_NATIVE_PHONE_LIGHT` | off | the eye forgets the light it had got used to when the phone is opened or closed (`+0x3C23680`, `+0x3C35F40`). Asked for in Classic, too |
| `XIAOHU_NATIVE_TREE_GAP` | on where the trees' quality is above Medium at the start | with `tree_quality` at High or Ultra the title has the flat pictures of far trees begin 1.5 or 2 times as far as at Medium and leaves the real trees where they are, so between the two a tree is gone (coming nearer: the picture goes, the tree comes in later). The one multiplication that does it takes the title's own 1.0 (`+0xDC576F`; `engine/tree_quality.rs`): the pictures begin where the real trees end. No hook. With Medium or Low nothing is changed; `=1` puts it in all the same (for who raises the quality in the menu while playing), `=0` never. Not beside `TREE_REACH` or `TREE_DISTANCE`, which set the place themselves. Not seen in the game yet. The place is the one of EngineHook 3.4.0's fix "Trees at every distance" |
| `XIAOHU_NATIVE_TREE_FADE` | off | trees go over from their flat picture to the real one within 5 m more, so they jump less beside a fast car (`+0x35A40CE`). Found by Tequila |
| `XIAOHU_NATIVE_WHOLE_SUN_RAYS` | off | with ray-traced sun shadows above Low there is a ray for two to eight pixels, and beside moving cars the soft edge of a shadow may show a grid of dots; with this there is a ray for each pixel (`+0x15CD691` and five places more). It takes more of the card. At Low, and with ray tracing off, nothing changes; Medium is as High here. Not tried yet: a drawn size above 1920x1080, and a Radeon. Asked for in Classic (`XIAOHU_SUN_SHADOW_RATE=1`) |
| `XIAOHU_NATIVE_TIMER_CARRY` | off | whole-millisecond timer steps drop each frame's fraction and run 4 to 6 % slow at 120 fps; what is left counts in the next step (`+0x22260F7`). On in Classic |
| `XIAOHU_NATIVE_SHORT_STEPS` | off | nine movements (turning on foot, pace, water) never step by less than a 30th to a 120th of a second and run too fast above 60 fps; above 60 they keep the pace they have at 60 now, and up to 60 nothing changes (`+0x22268F2`, 18 reads). Off in Classic, too |
| `XIAOHU_NATIVE_REAL_GAME_TIME` | off | a frame that is shorter than the limit's own length, as after a late one, moves the game on by the whole length, so the game runs somewhat fast; it goes by the real length now (`+0x222605A`, `+0x2226854`). On in Classic |
| `XIAOHU_NATIVE_SCRIPT_TIME` | off | above 30 frames a second, scripts that count their own updates wait too short or go too fast: 38 places of 21 scripts keep the time they take at 30 (`+0x29ED097`, `+0x2994ACF`; "Scripts that count their updates" below). Not tried in play yet |
| `XIAOHU_NATIVE_SCRIPT_TIME_WITHOUT` | nothing | words of the places that the one above leaves alone, with commas between them |
| `XIAOHU_NATIVE_LAMP_MAPS` | off | with more than eight small lamps that throw shadows in view (the consoles have 8 small, 10 middle and 2 large shadow maps for lamps), the ninth draws into the map the first middle lamp has, and one of the two is lit through the other's shadows; which one changes as lamps come and go, as beside a car at night. Now such a lamp takes a middle map from the other end, which no lamp of a frame's 17 reaches (`+0x15199DD`, `+0x3281864`; `engine/mends/lamp_maps.rs`). Only where the lamps' shadows come from maps, so not with ray-traced local shadows. The log says the 1st, 2nd, 4th ... time it was needed. Found by EngineHook 3.4.0; read again in the game here, not seen in play yet |

**More than 60 real frames a second** (`XIAOHU_NATIVE_OVER_60=1`, off by itself): asks for `TIMER_CARRY`, `SHORT_STEPS`, `REAL_GAME_TIME` and `SCRIPT_RATE_REAL` at once, and where nobody
chose a frame rate the limit by the screen goes up to 120 and not 60. A switch of its own (`0`, or another word of `XIAOHU_NATIVE_FRAME_RATE_BY_SCREEN`) goes first. Not above 120: the
engine has two places for a frame's sound commands, and the mixer reads one no earlier than 16 ms later, so from about 125 on each frame waits for it. `XIAOHU_NATIVE_RATE_PROBE=1` (for a test) says in the
log how fast the player turns on foot, how the game's time goes against the wall's, and how much too long a wait counted in frames takes (`rate_probe.rs`).

**Scripts that count their updates** (`XIAOHU_NATIVE_SCRIPT_TIME=1`, off by itself; `engine/mends/script_time.rs`). The game runs each script once a frame, and its scripts were made
at 30 a second. 38 places are known, by EngineHook, that count updates or move something by a fixed bit with each. With this they take as long at any rate as at 30. Up to 33 frames
a second (31.5 on the way down) every number is the script's own.

- Nothing in the game's files is changed. When the game has unpacked a script, its number, its length, a sum over the whole function and the instructions are compared; a script of a
  mod, or of another version, is left alone and the log says so.
- Ten places are waits (`cf48-wait` 10 updates, `ab00-wait` 100, `4dfb-wait` 50, `c7f6-wait` 500, `17ca-wait-a` and `-b` 180, `ee31-wait` 50, `6c65-wait` 10, `359b-wait-a` 15,
  `359b-wait-b` 21 and 30), at 60 frames a second half as long as meant. The others go a fixed step or a share of the way with each update (`9742-step`, `0fd9-step-a` and `-b`,
  `d8ea-step`, `fedf-step`, `cf48-fade`, `73e0-ease-a` to `-c`, `7937-ease-a` to `-c`, `e991-ease-a` to `-d`, `b4a1-ease-a` to `-c`, `fedf-ease`, `d8fd-ease-a` to `-c`, `d5ef-ease-a` and
  `-b`, `2327-ease`, `0b49-ease`, `22b0-ease`), at 60 twice as fast as meant. A word begins with half the script's number.
- What each of them is in the game is not known here: the scripts lie locked in the game's files. By a sum over likely names `73e0` is the end of the bank robbery, `9742` that of
  the airport robbery, `e991` the airboat at the beginning, `d8ea` the fight challenge and `17ca` the script of the game's modes; that is a guess.
- Nor is it proven that each runs once in every update. The log helps with that: a place that was read says in how many frames of how many, and how often in one at the most
  ("script time:"). "Once" and nearly all frames is right; a place that is read now and then, or several times in a frame, belongs in `XIAOHU_NATIVE_SCRIPT_TIME_WITHOUT`.
- Four more that EngineHook has on by itself are not in: three wait until a count is equal to a number, which can pass each other when the frame rate falls, and one makes a number a
  tenth larger in the prompts of a fight, probably with each prompt and not with each update. Nor are the 17 it has off by itself.
For AMD's cards there is `XIAOHU_NATIVE_PC_PIECES_STAY=<MiB>` (`1`: all; off by itself; `system/pieces.rs`): so much of the game's memory stays in reach of the card
from when it is new, up to 1.8 GB of the PC's memory. For a Radeon that is lost while things are loaded.
`XIAOHU_NATIVE_PC_PIECES_AFTER_LOSS=1` (off by itself) does that by itself on any Radeon that was lost while pieces were out of its reach, from the next start on and
as long as the version is the same (`lost-pieces.txt` beside `settings.ini`); `XIAOHU_NATIVE_PC_PIECES_STAY=0` goes before it.

### More detail far away

`XIAOHU_NATIVE_FAR_DETAIL=1` (off by itself; F1's row "More detail far away (beta)", from the next start on; `engine/far_detail.rs`) turns on what follows together.
What a switch of its own says goes first (`=0` leaves the part out). Each part compares the title's code first and leaves it alone when a byte differs. The parts were
taken over and read, not measured: nobody has seen them in the game yet, and all but the softer ones give the card more to draw.

| Switch | With the row | What it does |
|---|---|---|
| `XIAOHU_NATIVE_TREE_CHANGE` | off | by its own switch alone (`=1`), for it writes to the stack of a function of the game's and it is not shown that there is room for that: a tree's flat picture stays until the real tree has faded in (12 frames), small things in one batch fade each for itself, and flat pictures of large trees stay a little nearer (`engine/tree_change.rs`) |
| `XIAOHU_NATIVE_LOD_GRADIENT` | on | a model goes over to a finer or coarser one within 400 ms, in 16 steps in place of 5, and does not jump to and fro at the border (`engine/gradient.rs`) |
| `XIAOHU_NATIVE_FADE_IN`, `XIAOHU_NATIVE_TREE_FADE` | on | as with "Sharper while driving fast" |
| `XIAOHU_NATIVE_TREE_REACH=1.5` or `2` | 1.5 | trees are real ones so many times as far, and their flat pictures begin where those end (`engine/tree_quality.rs`) |
| `XIAOHU_NATIVE_TREE_DISTANCE=1.5` or `2` | off; 1.5 where `XIAOHU_NATIVE_MODEL_DETAIL=0` stands | real trees keep their finer models so many times as far; `auto`: by the game's own quality of trees |
| `XIAOHU_NATIVE_MODEL_DETAIL=1` to `2` | 1.25 to 1.5, by the lines of the picture | the same for all things, trees among them (beside `TREE_DISTANCE` one multiplies the other); `auto`: the lines divided by 1080 (`engine/model_detail.rs`) |
| `XIAOHU_NATIVE_PEOPLE_DETAIL=1` to `2` | the same | the same for people; not beside `XIAOHU_NATIVE_BODY_DETAIL` and its like, which stand in the same place (`engine/people.rs`) |
| `XIAOHU_NATIVE_NEAR_BUILDINGS=1` to `3` | off | the same for the finest models of buildings; by its own switch alone |

Those that reach farther rest on a card with less than 7 GiB, beside `XIAOHU_NATIVE_OPTIMISED`, which "60 fps" may turn on, beside `XIAOHU_NATIVE_FARTHER=1`, and where the
player has the draw distance or the object detail distance above 100 % at the start; the log says so. `1` for `MODEL_DETAIL` and `PEOPLE_DETAIL` is `auto`. A card that runs
full makes far textures coarser as without the row (`XIAOHU_NATIVE_CARD_LINE`, `docs/PC_RENDER.md`).

Whoever has it by the row, and whose run is cut short (`runs-beside.txt` is still beside `settings.ini`, and names it), has the row off from the next start on until it is
turned on again: the log and the text of the row say so. An end for want of memory counts too.

### Less work for the processor

`XIAOHU_NATIVE_RT_FASTER=1` (off by itself; F1's row "More fps with ray tracing (beta)", from the next start on) turns on `probe_rest`, `gather_rest` and
`mirror_rest` together. What a switch of their own says goes first; beside `XIAOHU_NATIVE_CALM_REFLECTIONS=1` the reflections stay as they are, and with Ray
Reconstruction only `probe_rest` does anything.

`XIAOHU_NATIVE_PC_DRAW_FAST`, `XIAOHU_NATIVE_PC_RECORDER_V2` and `XIAOHU_NATIVE_RENDER_APART` are on by themselves (`=0` turns each off). `XIAOHU_NATIVE_LESS_WORK=0` does not turn them off.
`XIAOHU_NATIVE_LESS_WORK=1` (off by itself) turns on, on every PC, the remaining two parts together: `PC_HOT_LOOPS` and `PC_USED_COUNTS`
(`xiaohu-native-core`, `switch.rs`). `PC_WORLD_JOBS`, `PC_FRAME_HEAP_FAST` (closed) and `PC_FRAME_HEAP_PLAIN` (`=1`: exact division-free `+0x31E30` without pieces/epochs; `=check`: compares 1 in 16 against the title and logs `frame heap:`) come by their own switches alone.
A part's own switch goes first, so `XIAOHU_NATIVE_PC_HOT_LOOPS=0` beside it leaves that one out.

Where this process may use twelve processors or fewer (slow ones counted, `xiaohu-native-core`, `processors::usable`) and does not run under Wine,
four switches come on by themselves (`=0` turns each off): `XIAOHU_NATIVE_PC_JOB_SLEEP_SMALL`, `XIAOHU_NATIVE_PC_SHORT_JOBS_FIRST`,
`XIAOHU_NATIVE_PC_KEEP_YIELD` and `XIAOHU_NATIVE_SOUND_APART`. One `processors:` line in the log names which of them are on because of the few processors.
With `XIAOHU_NATIVE_FEW_BY_FAST=1` (off by itself) those rules and the recording-thread count go by the fast processors (`processors::fast`) on processors
with two kinds of core (`fast < usable`), and change nothing where all cores are alike.
(`XIAOHU_NATIVE_PC_PACE_SLEEPS` stays off by itself until a run with a frame-rate limit has shown it.)

### What is said on the standard outputs

- **Lines for whoever started the program (`crates/xiaohu-native-core/src/aloud.rs`)**: `println!` and `eprintln!` end a program once the other end of its pipe is closed, so nothing the player's programs run through uses them: the game's own lines go by `aloud`, and in `apps/start` two macros of the same names take their place. The text of every panic goes into the log's file (`logging.rs`, the first 50 of a run: "a panic on the thread ..."), and a start that ended with one says why in its last line.

### Feature hotkeys and benchmark scenes

- **Feature hotkeys (`bindings.ini` and F1 > Controls)**: `ToggleOnFoot` (F5), `ToggleCursorLock` (F6), `ToggleFirstPerson` (F7), and `CycleAutoCenter` (F8) can be rebound or disabled (`none`), and `Screenshot` in `bindings.ini` overrides `controls.ini` (default F12). Game controls bound to F3 or F7 take priority and reach the game.
- **Benchmark scenes (`XIAOHU_NATIVE_SCENE`)**: ten benchmark scenes live under `native/docs/scenes/` (`flicker-test.txt` and nine scenes in `suite/`). Scenes starting with `benchmark NAME` support `wanted`, `invincible`, and `glide`, wait for texture streaming to settle (`render::files::streamed()`), write atomic `summary.json` reports, ignore controller drift, and cancel cleanly on Escape. Run them on a copy of the data folder (`docs/FLICKER_BENCHMARK.md`).
- **Tune my PC (F1 > Tools, `panels/f1/tune.rs`, `scene/bench/tune.rs`)**: one button, no switch: nothing runs until it is pressed. The player picks a goal (60 fps, the screen's rate, or the best picture at 40 fps or more; real frames, frame generation off and no limit while it measures). The game restarts into the benchmark's copy of the saves (`XIAOHU_NATIVE_BENCHMARK=tune <fps> <0|1>`), measures the player's settings twice at the benchmark's first place (the difference is the noise; a step that gains no more than that is put back), once with fewer pixels (no gain: the processor is the limit, and neither the drawn size nor the textures are lowered), then at most seven steps down, what costs the picture least first (crowd and traffic, draw distance, texture detail, upscaler mode), all of them settings that change while the game runs, none ever turned on or raised; what the player chose is left alone unless they tick it, what a variable holds always. At most 2 min 59 s of measuring; about five minutes with both starts. The result is written into the copy only; the player's game takes it at its next start, writes what the settings were to `tune-before.txt` first, and shows one card with a button that puts the old settings back and one that saves the card as a PNG and as a text file of the same name (only the card's rows: no name, no folder). Its last rows are the list "What each change brought": every change that was measured, in its order, with the frame rate and the 1% low before it and with it, and whether it was kept (`step` in the results). Each came on top of those kept before it, so the gains are not what a setting brings alone. "Too small to tell" stands where the difference is within the error: that of the card for the frame rate, and for the 1% low 1.5 times what the two equal rounds differed by (`low_spread`), 15 hundredths at the least; in a run with hitches (one frame in 300 or more took over twice as long as the middle one of its round, `hitches`) or with a frame rate that moved by itself no change of the 1% low counts. Both files leave out folders that the words of an error name. The card's first row says what came of it with the frame rate before and after; then comes each setting that was changed, old value to new, with what its steps brought (`won` in the results) where that is more than the error. The error is 1.5 times as far as the two equal rounds were apart, by their middle parts (`noise`) or their means (`spread`; they count as 8 hundredths apart at the least where the frame rate moved by itself), and never less than 4 hundredths: within it the card says "No real change" and names no gain. Where nothing was changed it says so, why, and the next step if there is one. The card is kept in `GraphicsProfiles\last-tune.txt`, apart from the benchmark's results; F1 > Tune my PC shows its result on the row "Last result" and, while `tune-before.txt` has something to put back, the row that does so (at the second press), also after a later run that changed nothing. A run that did not finish has a card too, unless the player ended it. `tune-job.txt` says how far it is: a run that never came back changes nothing, and one cut off while the settings were put on has them put back at the next start.
- **Tune my PC at a start (`XIAOHU_NATIVE_TUNE_AT_START=<fps> <0|1> [<stamp>]`, `panels/f1/tune.rs`)**: off unless the variable is there; the launcher's page "Before you play" sets it (`Start-NativeTune` in `scripts/launcher-native.ps1`). The player's game looks at it once, as the menu first looks at its keys: with a save there it makes the copy and begins anew into the run as the button in F1 does (the game that begins anew, and all after it, are without the variable), and the game that comes back has the set on and the card open once the world is drawn. Without a save nothing is begun and the game is played as it is. A stamp is taken up once (`asked` in `tune-state.txt`), so a launcher that stays open tunes once. `tune-state.txt` beside the settings has what the last run came to, as lines `key = value` for the launcher to read (`Get-NativeTuneState`): `asked`, `when`, `goal`, `result` (reached, already, offered, nearest, nothing, processor, held, cut, back, no-save, failed), `before`, `after` (frames a second and the 1% low), `changed`, `rough`. A round of the search counts by the middle one of its eight parts of equal length, not by its mean, the two first rounds are 10 s long, and a step is held against the middle one of all rounds of the settings that count (the two equal ones and every step that was put back), which goes with a street that fills and empties.
- **Tune my PC knows more (`scene/bench/tune/knows.rs`; on by itself, `XIAOHU_NATIVE_TUNE_KNOWS=0`: the search without all three)**: three parts that belong together. *What holds the frames* is read off, where one round with fewer pixels let it be guessed: the time the card worked for a frame of each round by its own clock (`render/work.rs`), the time a frame was held back before it began, and the most frames the game lets itself have. A card that works 85 hundredths of a frame is the limit, and then the people and the cars are never lowered and the view only after the card's own steps; with three tenths of each frame to spare it is the processor; between the two the card's steps go first where it alone needs longer for a frame than the goal allows, else the processor's; and where something lets no more frames through (a limit, a sync of the driver's, a window put away) nothing is lowered and the card says so. The results get `why =`, `card =`, `other =` (another program has a good part of the card's memory) and `battery = yes`. *The card's memory* has to last for play: 8 hundredths more than a round saw, half a GB at the least (two drives held to 8,192 MiB grew by 8 and 10 hundredths from their first half minute on, and a player's RTX 3060 Ti at 3840x2160 was over its limit from the third second). Where it will be short, "Texture detail" goes first and counts by what it frees, even where the goal is reached; where it will do, it is not tried (it wins no frames). The results get `memory = short <MiB>` or `fits`, and `advise eight_gb` (F1's "8 GB mode", which nobody has measured) where no set that saves memory is on; F1's card has a row only where it will be short. *Fewer runs give up* though the goal can be reached: where the card is the limit the size that will do is reckoned from the round with fewer pixels and tried at once, a check that misses the goal goes one step on (twice at the most), and where no single step is left two go together. `XIAOHU_NATIVE_TUNE_STEPS=1` (off by itself, never tried in the game): four more steps (DLSS model K in the place of M or L, far lights without shadows by rays, "Sharper textures" off, Ray Reconstruction off), and where the goal is not reached with 40 real frames a second or more, frame generation as an offer on the card (`offer frame_generation = 2x`): nothing of it is put on. Both are read by the start that measures, so they belong into what starts the game. Whatever is on, "Stay under the screen's rate" is off while a run measures, the memory of its results leaves out textures that only stay for later, what "60 fps" or a variable holds is named apart from what the player chose (`held <key>`), and no round begins later than would be over, with its check, 2 min 30 s after the first one. The search is tried on forty PCs that are only arithmetic in the tests (`scene/bench/tune/paper.rs`). Neither variable can take turns in a run (`engine/parts.rs`): they decide what a run of the tuning tries, and draw nothing.

`XIAOHU_NATIVE_FEW_CORES=1` turns on what is marked "for few cores", on a PC with twelve fast processors or fewer
(`xiaohu-native-core`, `few.rs`; the log's line `processors:` says which kind of PC it is). With more it does nothing. (`few_look`'s own switch works there too, for trying.)

`XIAOHU_NATIVE_FEW_CORES_SET=1` (off by itself) turns on `world_jobs` and `ray_ahead` together, on a PC with twelve fast processors or fewer
and no slow ones beside them. A part's own switch goes first, and `XIAOHU_NATIVE_FEW_CORES=0` before all. The log's line "the set for few cores is" says whether it is on.

`XIAOHU_NATIVE_FAR_RATES=1` (off by itself; `engine/fast_sim/entity_rates`): people and cars that are far away or that no view shows move less often: whoever
has been out of sight for 24 frames every 0.2 seconds, far cars 15 to 30 times a second, and of a parked car what comes out the same while it stands every 16th frame. Who is near, aimed at or in
a fight goes on as before, and in missions, in cutscenes, under a fade and for 30 frames behind a cut everything does. (`2`, for a test, goes as far as it can: also in missions, people 0.2 to 0.8 seconds apart by the distance, all a parked car does every 4th to 16th
frame, and the effects of a car no view shows every 4th, though what counts time there runs too slowly then.) It is `XIAOHU_NATIVE_FAST_SIM=1` without the title's own jobs
(`PC_WORLD_JOBS`), sound and loading. The log's lines "far things:" have the title's own numbers and how many slept or waited.
It is a player's choice, for one can see it: from 16 m on people and cars in the picture move 20 times a second, from 40 m on 12 times, from 100 m on 7.5 times
(a lens that brings them nearer moves these distances out), where the title has everybody up to its first distance move in every frame. It is also the part `far_rates`
of the table below, so one run can hold it off and let it go. With `far_beat` beside it, that one has the frames this leaves to the title: missions, a fade, the frames behind a cut, a turn held off.

`parts.rs` has a list of parts, each with a switch of its own (`1`, `0`). None of them but `far_beat` and `far_rates` changes what the game works out. "Few" is twelve fast processors or fewer,
counted by what the process may use, by its affinity and its processor sets (`xiaohu-native-core`, `processors.rs`: Rust's own count goes by the whole PC on Windows).
Slow cores beside fast ones do not count for that, but they do for how many threads there are.

| Part | Switch | By itself | What it does |
|---|---|---|---|
| `ray_rest` | `XIAOHU_NATIVE_PC_RAY_REST` | on | without ray tracing the engine does not prepare its scene for the rays in every frame |
| `backdrop_near` | `XIAOHU_NATIVE_PC_BACKDROP_NEAR` | off until it is measured and looked at | what the interface shows blurred behind the radar is blurred only there (`render/backdrop.rs`) |
| `history_rest` | `XIAOHU_NATIVE_PC_HISTORY_REST` | off until it is measured and looked at | with DLSS or FSR the engine does not look for what was hidden a frame ago, which only its half-size picture for haze and blur asks for (`render/history_rest.rs`) |
| `far_lit` | `XIAOHU_NATIVE_PC_FAR_LIT` | off until it is measured and looked at | without ray tracing, the far lights' five ray-traced shadow passes (`CS_RTDistantShadow*`, `CS_RTDistantShadowCopyDepthHalfRes`) are replaced by filling their 16-bit mask with 255 (`render/far_lit.rs`, `Views::fill`) |
| `hits_rest` | `XIAOHU_NATIVE_PC_HITS_REST` | off until a run has shown the same pictures | without ray tracing the programs that shade what a ray hit (`CS_RaytracingResolve`, some hundreds of dispatches a frame over nothing) are not recorded; the log counts them as left out |
| `estimate_shared` | `XIAOHU_NATIVE_ESTIMATE_SHARED` | off until the pictures were compared | without ray tracing our own light around is worked out once for four pixels at one depth, not for each (`shaders/estimate.hlsl`, `raise_shared`); not in cutscenes |
| `sorts_rest` | `XIAOHU_NATIVE_PC_SORTS_REST` | off until a run has shown the same pictures | beside `hits_rest`, without ray tracing: what sorts the hits of the light caches' rays by their programs (nine dispatches a frame) is not recorded, for nothing else reads it (`render/light.rs`, `SORTS`). Does nothing while `hits_rest` is off |
| `shine_once` | `XIAOHU_NATIVE_SHINE_ONCE` | off until its programs have run | without ray tracing, for `room_shine`: what the whole picture is like is worked out once, not in each of the 51,000 groups of a frame (`shaders/estimate_shine.hlsl`, `tell_picture` and `hold_shine_once`). The same picture |
| `estimate_half` | `XIAOHU_NATIVE_ESTIMATE_HALF` | off until the pictures were compared | without ray tracing our own light around is gathered at half of its 160x90 points in a frame and at the others in the next (`shaders/estimate.hlsl`, `gather_half`): light that moves may come a frame late at every other point. Not in cutscenes, and with `gather_rest` in place not for two seconds behind a cut or a load |
| `estimate_quick` | `XIAOHU_NATIVE_ESTIMATE_QUICK` | on with NVIDIA's cards, off with others, which nobody has measured | without ray tracing our own light around is gathered by four threads for each point, which read its cells as constants: the same light but for the last bits, at all of the points or, with `estimate_half`, at half of them (`render/estimate_quick.rs`; needs four programs compiled) |
| `estimate_hier` | `XIAOHU_NATIVE_ESTIMATE_HIER` | off until the pictures were compared | without ray tracing each point of our own light around goes by 16x9 coarse cells, each in two depths where near and far lie in one, and by the 64x36 fine ones only near it, without an edge between the two (`render/estimate_hier.rs`, `shaders/estimate_hier.hlsl`; before `estimate_quick`; needs five programs compiled). Nearly the same light: reckoned 3 to 4 % off at the worst, for a lamp just outside the near part. Wrong would be: steps in the light on a flat wall, or light that jumps as a lamp or the view moves |
| `estimate_raise_fast` | `XIAOHU_NATIVE_ESTIMATE_RAISE_FAST` | off until a run has shown less time | beside `estimate_shared`: the program that writes our own light reads each depth once, and leaves the sky out. The same picture (`shaders/estimate_raise_fast.hlsl`; needs one program compiled) |
| `half_gather_rayless` | `XIAOHU_NATIVE_GI_HALF_GATHER_RAYLESS` | off until a run has shown the same shine | without ray tracing, NVIDIA, with a pack that has the words of `XIAOHU_NATIVE_GI_HALF_GATHER`: the two programs that give each point the probes' light do it for every other point, and the one that mixes it with the frames before gives the rest that of the four beside them, as with rays; in one frame of eight every point is lit, and our `tell_rooms`, which reads that light at any point before it is mixed, runs in those frames alone. The light itself is written over by `raise` of ours in every frame as before, so what can differ is what rough paint, skin and cloth reflect. The two took 0.9 to 1.0 ms of 22 on an RTX 4070 at 2560x1440 without an upscaler's smaller picture (`opus-hitsrest-gpu`): reckoned 0.25 ms of the card there, 0.2 on an RTX 3060 Ti at 1920x1080 drawn. Not in cutscenes. `XIAOHU_NATIVE_PC_PARTS=half_gather_rayless,nothing:60` in a run without rays says what it is worth; wrong would be: door frames, doors or people in a room that glow blue or white or in grains, or shine that crawls on rough paint (`render/half_gather.rs`) |
| `reflect_room` | `XIAOHU_NATIVE_REFLECT_ROOM` | off until the pictures were compared | without ray tracing opaque surfaces reflect the light around where the screen has nothing for them, not black (`render/estimate.rs`, `over_misses`) |
| `reflect_sky` | `XIAOHU_NATIVE_REFLECT_SKY` | off until the pictures were compared | without ray tracing the sky is reflected where it reaches and the light around in rooms, where the screen has nothing; else black (`render/estimate.rs`, `tells_the_sky`; brings `sky_light` with it, needs four programs compiled) |
| `glass_sees` | `XIAOHU_NATIVE_GLASS_SEES` | off until the pictures were compared | without ray tracing windows reflect what the screen shows, not nothing (`render/light.rs`, `GLASS`) |
| `light_behind` | `XIAOHU_NATIVE_LIGHT_BEHIND` | off until the pictures were compared | without ray tracing people and things with the light behind them are not as dark on the side one sees (`render/estimate.rs`, `makes_up_behind`; needs the same four programs as `reflect_sky`) |
| `room_contrast` | `XIAOHU_NATIVE_ROOM_CONTRAST` | off until the pictures were compared | without ray tracing the light around goes more by what is near a surface and less by the whole picture, without a shade of ours in creases (`render/estimate.rs`, `contrasts`) |
| `sky_guard` | `XIAOHU_NATIVE_SKY_GUARD` | off until the pictures were compared | without ray tracing, where `sky_light` or `reflect_sky` runs: under a roof, a bridge or a house on stilts the sky's light and its reflection are held down, by how much of the sky above a place the picture shows to be covered (`render/estimate.rs`, `guards_the_sky`; one more small program, `estimate_sky_cover.dxil`) |
| `sky_light` | `XIAOHU_NATIVE_SKY_LIGHT` | off until the pictures were compared | without ray tracing shade under the open sky keeps the sky's light, and rooms are lit by what is near (`render/estimate.rs`, `keeps_the_sky`; needs four programs compiled) |
| `room_shine` | `XIAOHU_NATIVE_ROOM_SHINE` | on | without ray tracing doors and people in rooms do not reflect a sky that is not there (`render/estimate.rs`, `hold_shine`) |
| `room_by_sight` | `XIAOHU_NATIVE_ROOM_BY_SIGHT` | off until the pictures were compared | without ray tracing `room_shine` knows a room by what the picture shows too, where the engine takes it for outdoors (`render/estimate.rs`, `knows_by_sight`; needs three programs compiled; asks once what the picture is like, so `shine_once` is worth nothing more beside it) |
| `room_grains` | `XIAOHU_NATIVE_ROOM_GRAINS` | off until the pictures were compared | without ray tracing `room_shine` holds the sky by night too, and single points of a sky (`render/estimate.rs`, `holds_grains`; needs two programs compiled; rests beside `room_by_sight`) |
| `local_cover` | `XIAOHU_NATIVE_LOCAL_COVER` | off until the pictures were compared | without ray tracing what rough things reflect of the sky goes by what lies over each of them, not by one number for the picture (`render/cover.rs`; needs `room_shine`, goes before `room_by_sight`; its five programs are compiled from `shaders/estimate_cover.hlsl`) |
| `air_lamps` | `XIAOHU_NATIVE_AIR_LAMPS` | off until the pictures were compared | without ray tracing the light in the air is held to the light around before the lamps' light is added, not after (`render/estimate.rs`, `hold_air`) |
| `ray_ahead` | `XIAOHU_NATIVE_PC_RAY_AHEAD` | off | with it, what the engine goes through for the rays is fetched into the cache before |
| `ray_gather` | `XIAOHU_NATIVE_PC_RAY_GATHER` | on | a walk of our own (after EngineHook) gathers what rays can hit, several things at once and with a helper thread; `2`: the engine gathers and each of its calls is held against ours, `3`: ours without the helper (`engine/ray_gather.rs`). `ray_ahead` is left out beside it |
| `wakes` | `XIAOHU_NATIVE_PC_WAKES` | no | a worker on its way to sleep is woken without a call into the system, and looks into both pools before it sleeps |
| `few_awake` | `XIAOHU_NATIVE_PC_FEW_AWAKE` | off | with twelve processors or fewer, at most so many of the engine's thirteen workers are awake at once as there are processors, less two, and three at the least (10 with twelve, 6 with eight, 4 with six, 3 with four); a pool has what the other leaves, and always two. `XIAOHU_NATIVE_PC_FEW_AWAKE_MOST=<2 to 12>`: so many, on any PC. Where somebody was held back and jobs lay 2 ms untaken, all are woken (the log's line "few awake:" says how often; `engine/jobs/few_awake.rs` has why no job is left lying). Not beside `XIAOHU_NATIVE_PC_WARM_WAKES` or `XIAOHU_NATIVE_PC_JOB_WAKE_GRADED` |
| `look_free` | `XIAOHU_NATIVE_PC_LOOK_FREE` | off | with more than twelve processors, where workers look on for 30 us before they sleep: with each frame it is asked how many processors stood idle over the last twenty or so, of those this program may use (the one reading of `render/meanwhile.rs`, which `full_pc` asks too with numbers of its own); under 1.5 the workers sleep at once, as with twelve or fewer, and from 4 on they look on again (the log's line "look free:"; `engine/jobs/look_free.rs`). Not where `XIAOHU_NATIVE_PC_JOB_LOOK` says how they look |
| `gap_awake` | `XIAOHU_NATIVE_PC_GAP_AWAKE` | off | while the 112-job serial graph between two frames runs (`engine/gap.rs`, `engine/jobs.rs`), all recording threads stand idle, so the engine's workers look on for 250 us before sleeping (also on twelve processors or fewer) to cut kernel wake-ups between interdependent jobs |
| `few_look` | `XIAOHU_NATIVE_PC_FEW_LOOK` | on under Wine with four threads or fewer, else off | one worker for each four fast processors, not all thirteen, looks on for a job before it sleeps, and for 15 us, not 30 (the log's lines "jobs:" have both); with twelve processors or fewer, and not on Wine, workers already sleep at once by themselves (`XIAOHU_NATIVE_PC_JOB_SLEEP_SMALL=0`: look on for 30 us) |
| `fast_cores` | `XIAOHU_NATIVE_PC_FAST_CORES` | off | beside slow cores, with six fast ones or more, a recording job of 3 ms or more is done on a fast one (the log's line "recording:" says where the lighting was) |
| `short_first` | `XIAOHU_NATIVE_PC_SHORT_FIRST` | off | on a PC where `XIAOHU_NATIVE_PC_SHORT_JOBS_FIRST` is not on (more than twelve processors): whoever records a short job stands as high as the engine's workers, a step below a long job's, all the time and whoever fills the processors; elsewhere it has nothing to do and says so (`engine/order.rs`). Against the slowest hundredth of the frames, so judge it by `99 of 100 within` of its `parts:` line and by `99 of 100` of `recording:`, not by the average |
| `full_pc` | `XIAOHU_NATIVE_PC_FULL_PC` | off | on a PC where `XIAOHU_NATIVE_PC_SHORT_JOBS_FIRST` is not on (more than twelve processors, or `=0`): while other programs leave no processor free (less than one idle over some twenty frames, and others have one or more), short recording jobs go before them too, not only the long ones; elsewhere it has nothing to do and says so (`engine/order.rs`, `render/meanwhile.rs`). Against frames that take twice as long now and then; the line `long frame` says how many processors were free before it and how much of the last job its thread ran |
| `world_jobs` | `XIAOHU_NATIVE_PC_WORLD_JOBS` | off | the world's own jobs (things, people, cars, what is to be loaded) take fewer steps to the same result (`engine/fast_sim/simulation`); nothing moves less often, for which `XIAOHU_NATIVE_FAST_SIM=1` is |
| `far_rates` | `XIAOHU_NATIVE_FAR_RATES` | off | a player's choice: people and cars far away or out of sight move less often than the title would have them (above; `2` goes further). As a part it can be held off, and then everything moves at the title's own rate, as in a mission. Its turns should be long, for people fall asleep only 24 frames after it is let go: `XIAOHU_NATIVE_PC_PARTS=far_rates,nothing:300`. Not this part where `XIAOHU_NATIVE_FAST_SIM=1` has brought the rates |
| `keep_yield` | `XIAOHU_NATIVE_PC_KEEP_YIELD` | on with twelve usable processors or fewer (not on Wine) | two threads the frame waits for do not give their processor away in the middle of it |
| `queue_turn` | `XIAOHU_NATIVE_PC_QUEUE_TURN` | off | who waits for his turn in one of the engine's queues lets the thread run that he waits for |
| `scribe` | `XIAOHU_NATIVE_PC_SCRIBE` | off | a second thread makes the driver's calls of long recording jobs (`render/scribe.rs`). `XIAOHU_NATIVE_PC_SCRIBE_LIGHT=1` (off): one of them is kept for the lighting, and without `XIAOHU_NATIVE_PC_SCRIBE=1` there is that one alone |
| `porter` | `XIAOHU_NATIVE_PC_PORTER` | off | buffers of 256 KiB and more go to the card beside the engine's threads (`render/porter.rs`) |
| `changed_bytes` | `XIAOHU_NATIVE_PC_CHANGED_BYTES` | off | of a buffer that is filled again and again only the bytes that changed go to the card (`render/changed.rs`) |
| `noted_slots` | `XIAOHU_NATIVE_PC_NOTED_SLOTS` | off | of the bones' and the vehicles' buffers (3.2 MiB a frame), of which the engine fills a few entries, only these go to the card: four calls of the title's note what is written (`render/noted.rs`). `check`: looks at every unlock whether anything else had changed (slow) |
| `lasting_watch` | `XIAOHU_NATIVE_CACHED_LASTING_WATCH` | off | of the lasting data only the pages somebody wrote to since the frame before go to the card, as Windows names them (`render/cached.rs`; not on Wine). A page it names costs the thread that writes it first a fault (0.43 microseconds on a 9800X3D, a page copied as ever 0.24), so it is worth it while fewer than a third of the pages are written in a frame: the log's `lasting watch` says how many |
| `writes_through` | `XIAOHU_NATIVE_PC_WRITES_THROUGH` | on | eight places of the engine's fill their buffers straight on the card, without a copy in its own memory (`render/through.rs`; Resizable BAR alone). `check`: both ways, and compared |
| `body_detail` | `XIAOHU_NATIVE_BODY_DETAIL` | off | **is seen**: people a few steps away have fewer joints and a simpler look, `XIAOHU_NATIVE_BODY_DETAIL_SHARE` percent of the engine's own distances and numbers (60) |
| `body_by_screen` | `XIAOHU_NATIVE_BODY_BY_SCREEN` | off | people change to fewer joints and a simpler look where they are as many lines high as on a console with 2160: with 1440 lines at two thirds of the engine's distances, with 1080 at half, with 2160 or more nothing is changed; how many may have each level stays (`engine/body_detail.rs`) |
| `body_crowd` | `XIAOHU_NATIVE_BODY_CROWD` | off | **is seen**, in a crowd alone: behind the nearest people, whose number with the best joints and look stays the engine's, no more than 24, 32 and 48 have the second, third and fourth level, and the farthest beyond that have the simplest; `XIAOHU_NATIVE_BODY_CROWD=16,24,40` for three numbers of one's own. Where the engine allows fewer, or few people are about, nothing changes (`engine/body_detail.rs`; not run yet) |
| `body_joints`, `body_looks`, `body_counts` | `XIAOHU_NATIVE_BODY_JOINTS`, `XIAOHU_NATIVE_BODY_LOOKS`, `XIAOHU_NATIVE_BODY_COUNTS` | off | for measuring: each third of `body_detail` alone, with its share |
| `crowd_bodies` | `XIAOHU_NATIVE_CROWD_BODIES` | off | **is seen**, in crowds alone: while a frame has 3,500 dispatches or more (`XIAOHU_NATIVE_CROWD_BODIES_FROM`; a street has 1,900 to 2,800), people a few steps away have fewer joints and a simpler look, in four steps down to `XIAOHU_NATIVE_BODY_DETAIL_SHARE` percent of the engine's own distances and numbers (60), and back again behind it; nobody nearer than 6 m, and not in cutscenes (`engine/body_detail.rs`) |
| `fight_cars` | `XIAOHU_NATIVE_FIGHT_CARS` | off | **is seen**, on wrecks: while a frame has 8,000 draws or more (`XIAOHU_NATIVE_FIGHT_CARS_DRAWS`), cars keep their full detail half as far; a chosen car detail distance stays (`engine/car_detail.rs`) |
| `cars_by_drawn` | `XIAOHU_NATIVE_CARS_BY_DRAWN` | off | cars change to simpler models where they are as many drawn lines high as on a Series X (1440 drawn lines): two thirds of the engine's distance at 1440p DLSS Quality (960 lines), down to half at 720 lines or fewer, unchanged at 1440 or more; a chosen car detail distance ("Optimised" chooses one) and cutscenes stay; where the share changes it moves by a 240th a frame, so cars do not all change at once (`engine/car_detail.rs`) |
| `models_by_pixels` | `XIAOHU_NATIVE_MODELS_BY_PIXELS` | off | dense models step to their next simpler level sooner once their mean visible triangle shrinks below `XIAOHU_NATIVE_MODELS_BY_PIXELS_AREA` drawn pixels (`0.25` to `4`, default `1.0`), never before the next level's triangles are under 16 drawn pixels, never nearer than `3 * radius + 2` m, never below 0.35 of the title's own distance, and never later than the title; checks each model's radius against its box, re-clamps group fade widths, leaves cutscenes untouched, and stays unhooked beside `MODEL_DETAIL`, `NEAR_BUILDINGS`, `FAR_DETAIL`, `LOD_GRADIENT`, `TREE_REACH`, `TREE_DISTANCE` or `TREE_CHANGE` (`engine/models_by_pixels.rs`; the log's line "models by pixels:" counts picks, simpler levels, triangles left out, odd models and mismatched boxes) |
| `far_beat` | `XIAOHU_NATIVE_PC_FAR_BEAT` | off | who is far away moves as often a second as the title's own numbers say: its three far levels get their turns by the real length of a frame, where the title counts every frame as a 30th of a second and so moves them twice as often with 60 frames. Who is near moves in every frame as before, and with 30 frames or fewer nothing changes. Not while a cutscene or one of the title's scenes plays, another camera has the picture or the lens is a scope's; in missions it goes on. Beside `XIAOHU_NATIVE_FAR_RATES` it has the frames which that one leaves to the title (`engine/far_beat.rs`; the log's line "the far beat:" has the frames each level gets, how many are in it, and by how much the title multiplies its distances, which it may widen when moving takes less time) |
| `water_rest` | `XIAOHU_NATIVE_PC_WATER_REST` | off | for the card: while no water is in the picture the title works it out 30 times a second, not in every frame; not in cutscenes (`engine/water_rest.rs`; the log's line "the water:" has how many frames showed some and how many were left out) |
| `puddle_rest` | `XIAOHU_NATIVE_PC_PUDDLE_REST` | off | for the card, and a hundred draws less to record: the map of the puddles around the player, which only the processor reads, for feet and wheels, is made at each new place with water near by, every two metres on dry ground, and four times a second at least, not in every frame; nothing of it is in the picture, and a splash can come a few frames later (`engine/puddle_rest.rs`; the log's line "the puddles:" has how many frames it was left out of, and in how many no puddle was near) |
| `wave_rest` | `XIAOHU_NATIVE_PC_WAVE_REST` | off | for the card, near water one sees: the waves of the shallow water around the camera are worked out once for each of the title's own steps of a thirtieth of a second, not anew in every frame between; a grid waits up to 3 m behind the camera for its next step (`engine/wave_rest.rs`; the log's line "the shallow water:") |
| `probe_rest` | `XIAOHU_NATIVE_PC_PROBE_REST` | off | for the card: the two caches of bounced light are made anew 30 times a second, not in every frame, whole and not in part as with `XIAOHU_NATIVE_GI_CONSOLE_PACE` (which rests beside it); not under 40 frames a second, in cutscenes, for two seconds after a cut, a load or another room, or, with ray tracing, when a lamp near by comes or goes. Without ray tracing the title makes them all the same, from rays that find nothing (`engine/probe_rest.rs`; the log's line "the light caches:" says how often and why) |
| `gather_rest` | `XIAOHU_NATIVE_PC_GATHER_REST` | off | for the card, with ray tracing: the rays of the light around are traced 30 times a second; in the frames between, the last light is shown where it is now, with a program of ours. Not under 40 frames a second, in cutscenes, for two seconds after a cut or a load, with Ray Reconstruction, nor while the view turns and 16 frames after (`engine/gather_rest.rs`, `render/gather_rest.rs`; the log's line "the light the rays gather:" says how often and why). With `XIAOHU_NATIVE_PC_REST_DRIVE=1` (off) this alone keeps resting on gentle curves and slopes (0.8 % at the edge, 5 m near check, 4 frames behind a fast turn) |
| `gather_rest_rayless` | `XIAOHU_NATIVE_PC_GATHER_REST_RAYLESS` | off | **a trial, nobody has seen a frame of it.** Beside `XIAOHU_NATIVE_PC_GATHER_REST=1`, without ray tracing: the same passes rest there too, by the same rules (30 times a second, not under 40 frames, not while the view turns). Of those that rest, the gather and the filter alone take 1.2 ms of 22 there on an RTX 4070 with 2560x1440 drawn (`opus-hitsrest-gpu`); they find nothing but the sky, and `raise` of ours writes over their light in every frame, in one at rest as well; what a rest leaves a frame old is what rough things reflect. Not beside `XIAOHU_NATIVE_REFLECT_SKY` or `XIAOHU_NATIVE_SKY_LIGHT`. Reckoned, where every other frame rests: 0.6 ms a frame at that size, 0.25 with 1704x960 drawn. `XIAOHU_NATIVE_PC_GATHER_REST=1 XIAOHU_NATIVE_PC_PARTS=gather_rest_rayless,nothing:60` on a way with `look=ahead` (`docs/BENCH.md`); the line `the light the rays gather:` must say `shown again in N` and no `a frame could not rest`. Wrong would be: shine on doors, paint and people in rooms that flickers or trails, light that pulses, a dark frame now and then (`engine/gather_rest.rs`) |
| `estimate_rest` | `XIAOHU_NATIVE_ESTIMATE_REST` | off until somebody has looked at a film | beside `gather_rest` and `gather_rest_rayless` (so with `XIAOHU_NATIVE_RAYLESS_LEAN=1`), without ray tracing: our own light around is worked out 30 times a second and not in every frame. In a frame between, the title's last step shows the light of the frame before where it is now, and that is ours; today it is then worked out all the same and written over it. Not while the view turns, behind a cut, in cutscenes or under 40 frames a second. A car or a person takes its light along by its own movement, ground that comes out from behind them takes that of like ground beside it; a lamp that goes out or a door comes a frame late. Wrong would be: light that trails behind what moves, or pulses (`render/estimate.rs`, `our_light_rests`) |
| `probes_slow` | `XIAOHU_NATIVE_PC_PROBES_SLOW` | off until somebody has looked at a film | beside `gather_rest` and `gather_rest_rayless` (so with `XIAOHU_NATIVE_RAYLESS_LEAN=1`), without ray tracing: the same passes run 15 times a second (`XIAOHU_NATIVE_PC_PROBES_A_SECOND=<5 to 30>`) and not 30, and go on resting while the view turns and under 40 frames a second. At once again behind a cut, in cutscenes, and where 6 % of the picture came in new at an edge since the last time. Our own light around is written in every frame all the same. Wrong would be: shine on paint, metal, sand and wet ground that moves in steps or is drawn out at the picture's edge in a turn, hair that is lit by what lies beside it (`engine/gather_rest.rs`) |
| `rest_lean` | `XIAOHU_NATIVE_PC_REST_LEAN` | off until runs and films have shown it | beside `gather_rest` (with ray tracing or without): frames at rest run `34fb51b8a0312e82.rested.lean.compute.hlsl` in place of `34fb51b8a0312e82.rested.compute.hlsl`, with the same bindings and outputs (`render/gather_rest.rs`, `AGAIN_LEAN`). Static waves take single-texel loads; moving interior waves where all four neighbours match and rank-1 weight residual `<= 0.004` take one hardware `SampleLevel` each for light and coat instead of three `Gather4`s; wave-uniform buffer/table/hole reads, rsqrt-free normal checks, and pruned 5-ring fallback loads cut TEX and SFU cost. Wrong would be: blurry or drifting light across consecutive rested frames, or bright/dark fringes at silhouettes |
| `mirror_rest` | `XIAOHU_NATIVE_PC_MIRROR_REST` | off | the same for the reflections on solid things, not on water and glass, always with the strict turn rule (`engine/mirror_rest.rs`, `render/mirror_rest.rs`; the log's line "the reflections:") |
| `mirror_rest_rayless` | `XIAOHU_NATIVE_PC_MIRROR_REST_RAYLESS` | off | **a trial, nobody has seen a frame of it.** Beside `XIAOHU_NATIVE_PC_MIRROR_REST=1`, without ray tracing: the same passes rest there too, by the same rules. What solid things mirror is what the screen shows then, and a frame at rest has that of the last traced one. The line "the reflections:" must say `shown again in N`. Wrong would be: reflections on paint, wet ground and floors that trail, flicker or stand still while things move (`engine/mirror_rest.rs`) |
| `young_light` | `XIAOHU_NATIVE_YOUNG_LIGHT` | off until films and a run have shown it | **is seen**, with ray tracing: where a car has just been the road has no light of earlier frames, and shows the few rays of its first six as dark grain, in the shade above all. Ours in the pack evens out the first of them alone; with this the first six are, by this frame's light round the point of the same kind, in the same plane and facing the same way: 25 points in the first two frames, 9 in the next four, less and less in the last two. So is a point that a frame at rest (`gather_rest`) left without light of its own. Older light and leaves stay as they are, and so do reflections. It costs something where much of the picture is new at once (a fast turn). Not beside `XIAOHU_NATIVE_STEADY_INDIRECT_LIGHT`, which has the same place (`render/young_light.rs`, `shaders/replace/light_young.hlsli`). It needs no new pack |
| `fog_rest` | `XIAOHU_NATIVE_PC_FOG_REST` | off | for the card, with ray tracing: the fog, the smoke and the light in the air are made 30 times a second, and carried over to where everything is in the frames between, also while the view turns a little. Not under 40 frames a second, in cutscenes, or for two seconds after a cut, a load, another weather, lightning, another room or a jump of the clock. Nor where it would trail (`engine/fog_trails.rs`): while a lamp within 60 m goes further in a frame than 0.6 % of its distance, the end of its cone counted (the player's own headlights, a car at 10 m/s up to 27 m off, a torch), when one comes or goes within 40 m, and while what is 5 m off is shifted by more than 1.5 % of the picture in a frame (a quick turn, or some 9 m/s at 60 frames a second). Whether there is smoke the title does not say on the processor, so the last of these stands for it. (`engine/fog_rest.rs`, `render/fog_rest.rs`; the log's line "the fog:" says how many frames each reason took) |
| `fog_rest_rayless` | `XIAOHU_NATIVE_PC_FOG_REST_RAYLESS` | off | for the card, without ray tracing: the same as `fog_rest`, where the console makes its fog 60 times a second. For those who play without rays, as nearly everybody with a Radeon does. Each of the two is for its own case alone, and a change from rays to none or back counts as a cut. Not under 40 frames a second. No card has run it so, and its three programs of ours have run on no Radeon (`engine/fog_rest.rs`, `told`; the log's line "the fog:" ends in "of them without ray tracing"). For a tester: set the variable to 1, drive three minutes by night or in fog with ray tracing off, and send the log's lines "the fog:" and "times" |
| `beats_apart` | `XIAOHU_NATIVE_PC_BEATS_APART` | off | for even frames, with ray tracing: the light caches (`probe_rest`) and the gathering of the light around (`gather_rest`) each run 30 times a second and are meant to take turns at 60 frames. Each counts from the last frame in which it had to run, and those differ: by some 20 frames behind a load, and a turn of the view or a lamp near by makes only one of them run. So by chance they ran in the same frames, and a dear frame followed a cheap one. With this both have their places in one period that never moves, and the fog (`fog_rest`), where it rests, goes beside the gathering. In the long run nothing is left out more often; behind a frame in which one had to run its next turn comes after 17 to 50 ms, not after 33 or 50. The log's line "the beats:" counts the frames that had both, and is there without the part too (`engine/beats.rs`) |
| `hidden_wide` | `XIAOHU_NATIVE_PC_HIDDEN_WIDE` | off | what the title draws on its workers to know what is hidden (twelve tiles of 32 x 24 pixels, four samples each) is drawn sixteen samples at a time with AVX-512, eight at a time with AVX2, in place of the title's eight; every sample comes out the same (`engine/hidden_wide.rs`). `XIAOHU_NATIVE_PC_HIDDEN_CHECK=1` with it, for one run: the title's function draws beside ours, every sample is compared, and the log's line "what is hidden:" has how long each takes in a frame. `XIAOHU_NATIVE_PC_HIDDEN_EIGHT=1` with either holds a processor that has AVX-512 to the form with AVX2. Measured on 31 Dec 2026 (9800X3D, so with AVX-512, 1280x720, 12 rounds): 0.05 ms longer, give or take 0.17, so nothing |
| `empty_effects` | `XIAOHU_NATIVE_PC_EMPTY_EFFECTS` | off | for the card: while no effect has solid pieces of its own (what flies off a wall or a car) and nothing burns, the target of these is not emptied again (but every 64th frame) and nobody looks through it for tiles to shade (`engine/empty_effects.rs`; the log's line "the pieces of effects:" has how many frames had none) |
| `enlarged_rest` | `XIAOHU_NATIVE_PC_ENLARGED_REST` | off | for the card: the depth is not made as large as the output (`CS_DepthUpscale`, one dispatch over every point of the output: 0.08 ms at 2560x1440 on an RTX 4070, more at 3840x2160). No program read that depth in 23 whole frames that were written down, with depth of field and blur on (30 Dec 2026); what it wrote last stays. It is the half of `post_rest` that nobody can see, alone, and what `XIAOHU_NATIVE_DEPTH_ENLARGED=0` does from the start, as a part: it takes turns, and a scene can hold it for two pictures of one moment (`render/light.rs`, `ENLARGED`; the log's line "the enlarged depth:" says how often it was left out). Wrong would be: blur, a scope's picture, the phone's camera or photo mode that focus on the wrong depth or show an old outline. No default before somebody has looked at those four Since 1 Jan 2027 the depth's two copies around that dispatch go with it, which took back what it spared; and it rests only in plain play with DLSS, FSR or another upscaler of ours: not through a scope, at the phone's camera, in photo mode, in the title's scenes or cutscenes |
| `enlarged_whole` | `XIAOHU_NATIVE_PC_ENLARGED_WHOLE` | off until it is measured | for the card: what the depth as large as the output held is not copied to where its program writes it (`CS_DepthUpscale`), which writes every point anyway; the picture is the same in any case. The output has 3.7 million points at 2560x1440: some 0.05 ms on an RTX 4070 |
| `lamp_maps_whole` | `XIAOHU_NATIVE_PC_LAMP_MAPS_WHOLE` | off until it is measured | for the card: where the title takes a lamp's kept map of shadows into the one of this frame (`CS_DepthCopy`, some four cubes and two or three flat maps a frame), what was in that one is not copied to where the program writes it: the program writes all of it. The picture is the same in any case. Reckoned from a trace: 0.05 ms in a car park on an RTX 4070 |
| `cull_reads` | `XIAOHU_NATIVE_CULL_READS` | off until it is measured | for the card: the closer culling of mesh groups asks for its reads of the depth pyramid in sixteens and not one by one (PC_RENDER.md). The same picture; NVIDIA alone, and only where that culling runs (`closer_things`, `closer_plants`) |
| `drawn_warm` | `XIAOHU_NATIVE_PC_DRAWN_WARM` | off until it is measured and looked at | Keeps what was drawn lately among the programs made ready at the start, notes what is drawn every half minute, and makes ready more of what stands beside a program that was missing, while one thread alone does so in play. |
| `water_calm` | `XIAOHU_NATIVE_PC_WATER_CALM` | off until it is measured and looked at | While what is seen of the water stands behind buildings in the title's own depth picture its waves are worked out 30 times a second; all water is drawn as before (engine/water_rest.rs, engine/water_hidden.rs). |
| `meshlet_cull_lazy` | `XIAOHU_NATIVE_PC_MESHLET_CULL_LAZY` | off until it is measured and looked at | The title culls a second list of mesh groups in every phase in case the first overflows, which nine in ten never do: that is done only once it does (engine/meshlet_cull_lazy.rs). The same picture. |
| `grass_depth` | `XIAOHU_NATIVE_GRASS_DEPTH` | off until it is measured and looked at | Groups of grass that stand behind something are left out by the title's own depth picture, which it does not ask for grass (render/grass_depth.rs). |
| `water_hidden` | `XIAOHU_NATIVE_PC_WATER_HIDDEN` | off until it is measured and looked at | Water whose surface stands behind buildings in the title's own depth picture of this frame does not count as in the picture; it is there again in the very frame it comes into view (engine/water_hidden.rs). |
| `pipeline_keys` | `XIAOHU_NATIVE_PC_PIPELINE_KEYS` | off until it is measured and looked at | Each thread that records draws remembers which pipeline belongs to which state, in place of asking the title's shared table at every change (render/book.rs, render/engine.rs); forgotten whenever a pipeline is described anew. |
| `found_direct` | `XIAOHU_NATIVE_PC_FOUND_DIRECT` | off until it is measured and looked at | A texture that the card has already is shown at once, without an empty list for the copy queue, another thread's wake-up and a second look under the books' lock (render/files_card.rs, render/files.rs). |
| `cached_slots` | `XIAOHU_NATIVE_PC_CACHED_SLOTS` | off until it is measured and looked at | Each thread that writes small stretches of the frames' data for the card notes it in a place of its own, in place of two counters that all threads share (render/cached.rs). |
| `rank_cache` | `XIAOHU_NATIVE_PC_RANK_CACHE` | off until it is measured and looked at | With twelve threads or fewer a thread that records short jobs one after the other keeps its rank between them, in place of asking Windows for it and giving it back each time (engine/order.rs). |
| `calm_pipelines` | `XIAOHU_NATIVE_PC_CALM_PIPELINES` | off until it is measured and looked at | Programs for the card that the game draws with are not put out for mere guesses: what must be there stays, no more than 16 neighbours are asked for around one, and what has a stand-in does not push before the others (render/pipelines.rs, render/programs.rs). |
| `face_reach` | `XIAOHU_NATIVE_PC_FACE_REACH` | off until it is measured and looked at | The networks that fold faces and cloth run for who is in the picture and near enough for a fold to be seen, not for people behind the camera or far away (engine/face_reach.rs); always for the player, in staged scenes and in Photo Mode. |
| `probes_shine` | `XIAOHU_NATIVE_PC_PROBES_SHINE` | off until it is measured and looked at | Without ray tracing, while our own light writes over what the probes say of the light around, they work out only their shine, which is read (render/probes_shine.rs). The same picture. |
| `fg_fine_sleep` | `XIAOHU_NATIVE_FG_FINE_SLEEP` | off until it is measured and looked at | With twelve threads or fewer the thread that shows generated pictures sleeps to the last 150 us before each by a fine timer and is woken by the card, in place of looking on all the time (render/screen_generated.rs). |
| `alpha_gi_rest` | `XIAOHU_NATIVE_PC_ALPHA_GI_REST` | off until it is measured and looked at | Without ray tracing the bounced light that smoke and glass take is worked out in the frames in which the probes' light is, 30 times a second, and kept between them; not at cuts, fast turns or in staged scenes. |
| `water_far` | `XIAOHU_NATIVE_PC_WATER_FAR` | off until it is measured and looked at | While no water is in the picture and nobody and nothing is near any, the title does not work water out at all; it is there again in the very frame it comes into view or somebody needs it (engine/water_rest.rs). |
| `sun_prop_cull` | `XIAOHU_NATIVE_SUN_PROP_CULL` | off until it is measured and looked at | Small things that the title sends into all four of the sun's shadow maps unlooked at go through its own stricter program, which leaves out what throws no shadow into the picture (render/sun_prop_cull.rs). |
| `beats_even` | `XIAOHU_NATIVE_PC_BEATS_EVEN` | off until it is measured and looked at | What rests has a place of its own in the common period: the caches, our own light, the probes and the reflections one after the other, so that no frame bears two of them and the frames are even. The same work, spread. |
| `exposure_rest` | `XIAOHU_NATIVE_PC_EXPOSURE_REST` | off until it is measured and looked at | How bright the picture is, as a whole and place by place, is measured in two frames of four while the view is steady; what is shown goes on following it in every frame. It wakes at cuts, jumps, fast turns and below 40 frames a second. |
| `depth_copy_direct` | `XIAOHU_NATIVE_PC_DEPTH_COPY_DIRECT` | off until it is measured and looked at | Where the title copies a whole lamp map of depth with a program (CS_DepthCopy), the card copies it itself, and nothing goes to the twin and back for it (render/layouts.rs, render/recorder.rs). The same picture. |
| `lamps_hidden` | `XIAOHU_NATIVE_PC_LAMPS_HIDDEN` | off until it is measured and looked at | Lamps whose light reaches nothing but what stands behind buildings get no shadow map in that frame, and have it back in the very frame they come into view (engine/lamps_hidden.rs). |
| `rayless_refl` | `XIAOHU_NATIVE_PC_RAYLESS_REFL` | off until it is measured and looked at | Without ray tracing the chain of reflections behind glass that nobody reads, ray passes that have nothing to do and bins that nobody asks for are left out (render/rayless_refl.rs). |
| `small_meshlets` | `XIAOHU_NATIVE_SMALL_MESHLETS` | off until it is measured and looked at | NVIDIA alone: mesh groups that span less than 0.5 drawn pixels (`XIAOHU_NATIVE_SMALL_MESHLETS_PX`, 0.2 to 4.0) on both axes of the main picture are left out (PC_RENDER.md) |
| `sun_chequered` | `XIAOHU_NATIVE_FAST_SUN_CHEQUERED` | off until it is measured and looked at | where the title works the sun's shadow out for every other pixel (in the evening, in busy places, in the rain), two programs by hand run in the place of the translations `be6ce5d849d51127` and `922e1d0ee1e19a85` (`render/sun_chequered.rs`, `shaders/programs/sun_chequered.hlsli`). The same picture. NVIDIA on Windows alone; no pack is made anew, and until the two are compiled, beside the game, the pack's run |
| `lamp_squares` | `XIAOHU_NATIVE_PC_LAMP_SQUARES` | off until it is measured | the two programs that make the lamps' shadow masks (`0a5ecfee6b79e13b` for squares of 8 by 8 points with hair, `5cf00dc39042edaf` for the others) are started for every square of the picture; a group without work ends before it has written anything, but 128 registers a thread are laid aside for it first. A small program asks the same two pictures before each of them, and it is started for the rectangle from the picture's corner that holds every square with work, or not at all (`render/lamp_squares.rs`). The title's own programs, the same picture; no pack is made anew |
| `cascade_rest` | `XIAOHU_NATIVE_PC_CASCADE_REST` | off | the two far ones of the sun's four shadow maps take turns (`engine/cascade_rest.rs`): in each frame one of them is not culled and not drawn and keeps its place in the world, so that its shadows do not swim; the third map (some 11 to 40 metres) only while the camera goes less than 0.12 metres a frame, the last one (to 160) up to a metre. Never in cutscenes or behind a cut. **Seen, and so in no choice any more** (4.3.1 had it in "Extra fps", by itself on an RTX 20 to 40): in a map that rests a car stands where it was a frame ago. The sunlit rear of one that drives away from the sun then lies behind its own old rear and is dark in every other frame; filmed at 30 frames a second on 1 January 2027. What moves that far away also has its shadow 30 times a second. Reckoned from 2100 frames on an RTX 4070: 0.15 ms of the card while slow, 0.05 at speed, and about 320 or 70 draws less to record. The line `the sun's far shadow maps:` counts |
| `cascade_rest_fast` | `XIAOHU_NATIVE_PC_CASCADE_REST_FAST` | off | the same with both maps up to a metre a frame, which is 60 metres a second at 60 frames: a long shadow of the player's own car may tremble in a low sun. Where both are on, this one counts |
| `probes_16` | `XIAOHU_NATIVE_GI_PROBES_16` | off until pictures and the card's clock have spoken | with ray tracing, at "Global illumination quality" medium and high (`engine/small.rs`, `probes`): the probes that the light around is gathered with are 16 drawn pixels apart and one at a place, not 32 apart and up to four behind one another. That is as many places as before, four times as close, so shade under cars, at furniture and in corners is finer; ultra has them 8 apart and four times as many places. More rays go out. Thin things in front of far ones may lose by it. It counts from the next time the engine lays its buffers out: a start, another size of the picture or another quality; in a scene, switch the quality to low and back behind `part probes_16 on`. The line `at medium and high the light's probes are` says what is there |
| `fewer_lamp_maps` | `XIAOHU_NATIVE_PC_FEWER_LAMP_MAPS` | off | for the card, at night where many lamps meet: 12 to 16 lamps draw their shadow maps anew in a frame, where the title always has up to 16 (12 with its `local_shadow_quality = low`); the maps stay as fine as the setting has them (`engine/lamp_budget.rs`). The number is never less than it takes for every lamp that throws shadows of what moves and whose light comes within 25 m of the camera, or that reaches half its distance, or that has no kept map to fall back on (headlights, a new lamp), and for one that waits for its first map. It rises at once and falls by one in 2.2 s, longer than the title takes to fade a lamp. What may do without is a far lamp that stands still: it loses the shadows of what moves and keeps those of what stands still. All lamps' maps together are 0.94 ms of an RTX 4070 in a city night, 1.4 in crowded streets; nobody has measured this part. The log's line "the lamps' maps:" says the number, how many lamps must have theirs, and how near one came that may fade by it |
| `tables_rest` | `XIAOHU_NATIVE_PC_TABLES_REST` | off until it is measured | for the card: seven times a frame the engine writes a colour table that changes nothing (`CS_LUT3DIdentity`, 33 x 33 x 33), and six of the seven nobody reads. Each is written once and then left alone while it holds the same: its two numbers are the same, nobody else wrote the texture, and it is no older than 64 frames (`render/tables_rest.rs`; the log's line "the colour tables:") |
| `steady_sun_shadows` | `XIAOHU_NATIVE_PC_STEADY_SUN_SHADOWS` | off | against shadows that jump: the title asks in every frame anew whether the sun's maps are half as wide; the whole ones come at once, the half ones after five seconds (`engine/sun_form.rs`; the log's line "the sun's shadows:" has how often the title changed its mind and how often the picture did; skipped when `XIAOHU_NATIVE_CRISP_SHADOWS=1` holds maps at full width) |
| `shadow_sharpness` | `XIAOHU_NATIVE_SHADOW_SHARPNESS` | off | **is seen**: the sun's shadows near the eye have sharper edges, for nothing (`engine/shadow_sharpness.rs`; `5` to `50` for how much; also enabled at 30 by `XIAOHU_NATIVE_CRISP_SHADOWS=1` unless set by hand, and carried over from Classic `shadow_sharpness`) |
| (does not turn) | `XIAOHU_NATIVE_CRISP_SHADOWS` | off | **is seen**: F1 > Shadows > "Crisp shadows" (`engine/crisp_shadows.rs`, `settings/mod.rs`): coordinates High-tier sun shadow map size (2048 / 3072 / 4096 by card memory and headroom, capped at 2048 under 10 GB or when `rt_directional_shadows` > Low), cascade reach lambda (0.78 / 0.74 / 0.70), full-res maps, every-pixel CSM (`+0x97EDE9`), no cascade-0 near bubble (`+0x98142E`), `shadow_soft_shadows = low` unless chosen by hand, near edge sharpness, and 4th cascade with ray tracing off |
| (does not turn) | `XIAOHU_NATIVE_SUN_BIAS_HIGH` | off | **is seen**: against rings of shadow on cloth and round things in low sun with sun maps wider than 2048 points ("Sun shadow quality" Ultra, or Crisp shadows' 3072 and 4096): the title multiplies the maps' depth bias (slope and clamp) and what the lighting holds a surface off its map by with 1024 / the maps' width, so the first map's slope is 0.91 of a point at 2048, 0.60 at 3072 and 0.45 at 4096; with this, wider maps count as 2048 for that one number (the call at title+0x5ad0aae; `engine/sun_bias.rs`). Maps of 2048 and less are as before, and the pipelines are the ones the list has for High. Not measured, not compared yet |
| `fine_hair` | `XIAOHU_NATIVE_FINE_HAIR` | on | **is seen**, NVIDIA (pack 9+) with DLSS alone (F1 > Picture > Detail > "Finer hair", live; `=0` off): strands of hair one drawn pixel wide, as dense as before, and no blur over them close by (`render/hair.rs`) |
| `calm_reflections` | `XIAOHU_NATIVE_CALM_REFLECTIONS` | off | **is seen**, with ray tracing alone: what surfaces and windows mirror does not crawl or sparkle (`render/smooth/mirrored.rs`) |
| `report_apart` | `XIAOHU_NATIVE_PC_REPORT_APART` | off | moves periodic renderer reports (`State::say` and `State::limits`) off `frame_ends` onto the `pc-report` thread so the frame-ending thread does not stall on logging locks or disk I/O (`render/hooks.rs`) |
| `contiguous_tiles` | `XIAOHU_NATIVE_PC_CONTIGUOUS_TILES` | off | allocates contiguous tiles inside one heap for multi-granule buffers (reducing `WRITES_THROUGH` `in pieces` fallbacks and splitting fewer `UpdateTileMappings` runs) and coalesces contiguous `Space::write` copies (`render/space.rs`) |
| `ring_seen_only` | `XIAOHU_NATIVE_PC_RING_SEEN_ONLY` | off | writes transient ring views to the shader-visible descriptor heap alone, lazily backfilling the plain heap only when `run_many` copies from a ring slot (`render/views.rs`, `render/recorder.rs`) |
| `submit_batch` | `XIAOHU_NATIVE_PC_SUBMIT_BATCH` | off | coalesces back-to-back `ExecuteCommandLists` submissions on each queue until a wait, write, signal, present, idle drain, or 16-list cap (`render/submit.rs`, `render/objects.rs`) |
| `queue_more_4`, `queue_more_8`, `queue_more_200`, `queue_more_8000`, `queue_more_400` | `XIAOHU_NATIVE_SECOND_QUEUE_MORE_4`, `.._8`, `.._200`, `.._8000`, `.._400` | off | with the second queue alone (`XIAOHU_NATIVE_SECOND_QUEUE`), NVIDIA's cards (`XIAOHU_NATIVE_SECOND_QUEUE_MORE_ANY_CARD=1`: others too): one more kind of the title's passes goes to the queues of its compute, of the five that stay beside the draws by themselves (`0x860c` of `0xde4f`; `400` is the light of the water, `200` the working out of it: waves, shallow water, the sea; the title has it done by the first pass of the g-buffer, and the log says in how many frames there was water). Each is in the title's own word of what may go there and went there before `XIAOHU_NATIVE_SECOND_QUEUE_FEWER`, so nothing is read or written there that the title did not order so itself; nobody has measured them one by one. (`4` is the particles, `8` their light, `8000` the far glowing windows.) The title makes what `4`, `8`, `200` and `400` need only once, and for `4`, `8` and `200` only if the kind may go at that moment: so a part in place lets its kind go until the world is there, also in turns, and where something is missing the kind stays beside the draws and the log says `the title has not made what its passes of kind ... need`. `XIAOHU_NATIVE_PC_PARTS=queue_more_4,queue_more_8,queue_more_200,queue_more_8000,nothing:60` with rays; the line `async compute:` ends with `more kinds of passes went to the queues: 0x8 in N frames`, and the card's time line says how long the compute queue worked. Wrong would be: light, shadow or water that flickers or lags a frame in the turns of one word, or a picture that stands still (`engine/threads_async.rs`, `MORE`) |
| `rest_by_rooms` | `XIAOHU_NATIVE_PC_REST_BY_ROOMS` | off | with ray tracing, for `probe_rest` and `fog_rest`: what is another room. The title has a number for how far indoors the camera is, added up from the doors and openings in view by how much of the picture each fills, so past houses it slides for seconds on end though one is outdoors. Any other value of it used to count as another room: two seconds without a rest. With this another building or room counts as before, and so does going over the middle (in above 0.5, out under 0.4); a slide counts once for each 0.05, for that frame alone. In five drives along one street the caches were held in 12 to 18 of 100 frames for it or for a room; the log's line "the light of the place:" says which, with the part and without (`engine/probe_rest.rs`, `Rooms`). Reckoned: 0.02 to 0.09 ms in such a drive, nothing where one stands. Wrong would be: light that comes late at a tunnel's mouth or a garage door |
| `rest_turn` | `XIAOHU_NATIVE_PC_REST_TURN` | off until a run and a film have shown it | with ray tracing and `XIAOHU_NATIVE_PC_GATHER_REST` (on with `XIAOHU_NATIVE_FASTER_RAYS`): the rays of the light around go on taking turns (30 times a second) while the view turns a little, up to 1.5 % of the picture new at an edge in all frames at rest since the last traced one together, some 45 degrees a second at 60 frames; the reflections keep the strict rule. That strip has the light of the points beside it for a frame (`engine/gather_rest.rs`, `TURN`; the log's line "the light the rays gather:" says how many frames rested by a wider rule alone). `rest_walk` goes before it. Measure it with `look=ahead`: a camera that looks sideways out of a drive slides too fast past what is near, and nothing rests |
| `rest_slow` | `XIAOHU_NATIVE_PC_REST_SLOW` | off | **can be seen**, for whatever of `probe_rest`, `gather_rest` and `mirror_rest` is on (with ray tracing all three by `XIAOHU_NATIVE_FASTER_RAYS`, without it the last two by `XIAOHU_NATIVE_RAYLESS_LEAN`): by themselves these stop where a frame takes more than 25.5 ms, and it then gets some 2.5 ms longer with rays and 2560x1440 drawn. With the part they go on between 31 and 40 frames a second: the light caches and the reflections rest in every second frame, the light around in the others, so each is made 16 to 20 times a second (the console: 30). A turning view, cuts, lamps near by, cutscenes and hitches over 40 ms stop them as ever, and frames held to 30 or to 40 a second are as without it. The log then says `traced in 150 of 300 frames (150 at their turn` (`engine/beats.rs`, `Slow`). In turns only with 300 frames or more a turn: it goes by a mean of the last frames |
| `rest_slow_less` | `XIAOHU_NATIVE_PC_REST_SLOW_LESS` | off | the way between `rest_slow` and nothing, for the same frames: each of the three rests in every third frame, and in the fourth, fifth or sixth as they get slower, so that its light is made 25 times a second or more, and no two rest in the same frame. The log: `traced in 200 of 300 frames` at 38 a second, 225 at 33 to 37, 240 at 32. With both parts on `rest_slow` goes |
| `smoke_light` | `XIAOHU_NATIVE_PC_SMOKE_LIGHT` | off until a run has shown the pictures | a mend, with ray tracing beside `probe_rest` (on with `XIAOHU_NATIVE_FASTER_RAYS`): in the frames in which the light caches rest, the rays of the bounced light on glass, smoke and particles (`CS_GatherAlphaVBuffer_WithFar`) get the caches' constants, which else nobody binds there: without them they have no length and find nothing (`render/smoke_light.rs`; the log's line "the light on glass and smoke:" says how often that was so) |
| `rest_walk` | `XIAOHU_NATIVE_PC_REST_WALK` | off | **is seen**, with ray tracing and `XIAOHU_NATIVE_PC_GATHER_REST` or `XIAOHU_NATIVE_PC_MIRROR_REST` (both on with `XIAOHU_NATIVE_FASTER_RAYS`): the rays of the light around and of the reflections go on taking turns (30 times a second) while the camera moves slowly and evenly, where by themselves they rest only while the view all but stands, which in play is never (a drive on foot: traced in 300 of 300 frames). A frame may bring 0.8 % of the picture new at an edge for the light around (`XIAOHU_NATIVE_PC_REST_WALK_EDGE=<0.0025 to 0.02>`), 0.5 % for the reflections, and half of that more than the frame before; more, or a jolt, is traced at once and 4 (6) frames behind it; a cut, a jump of the clock, history the title throws away, a frame over 25 ms and Ray Reconstruction stop the rests as ever. `XIAOHU_NATIVE_PC_PARTS=rest_walk,nothing:60`; the lines `the light the rays gather:` and `the reflections:` say `shown again in N` and `N rested by a wider rule alone`, and the first how much of the picture a frame brought new at an edge. Wrong would be: bounced light that trails behind edges or pulses while walking, a dark or bright band at the edge the camera moves towards, reflections that swim, double or lag on cars and wet ground (`engine/gather_rest.rs`, `walk`; `engine/mirror_rest.rs`). No default before somebody has seen pictures |
| `rpf_often` | `XIAOHU_NATIVE_PC_RPF_OFTEN` | off | what the `.rpf` archives give again and again stays unpacked in memory, as with `XIAOHU_NATIVE_RPF_RAM_MB=auto` (which counts if it says something), and what is asked for seldom goes first. Nothing with 16 GB or less, or under 8 GiB free: the log says so. In its turns off it gives nothing out but is still filled, so the turns show what a piece from memory spares, not what filling costs (`system/hot_rpf.rs`; the log's "rpf ram:" says how much came from it) |
| `textures_again` | `XIAOHU_NATIVE_PC_TEXTURES_AGAIN` | off | a texture in the title's own memory that it writes again takes over the card's object, and its place, of one like it that nobody shows and no list names any more, instead of a new object for each write. At most 24 MiB wait so, for half a second, and none while somebody waits for memory (`render/files_card.rs`, `Spare`; the log's line of the files' textures says at its end how many did) |
| `lists_once` | `XIAOHU_NATIVE_PC_LISTS_ONCE` | off | the shift and the stride of a view are written into the card's two lists only where the slot had others before, and the slot's short word is exchanged only where it is another; the lists hold what they held without it. Costs 8 MiB of memory (`render/views.rs`, `list`) |
| `kept_views` | `XIAOHU_NATIVE_PC_KEPT_VIEWS` | off | a buffer view that a draw describes itself keeps one of 8192 slots from frame to frame, found again by what it shows, in place of a slot of the ring written for each draw; a slot goes to another view six counted frames after its last use. Not the frames' data, nor texels of twelve bytes. The ring has 32 blocks fewer with it (`render/kept_views.rs`; the log's line "views:" ends with how many were found, made and left out) |
| `ray_lengths_kept` | `XIAOHU_NATIVE_PC_RAY_LENGTHS_KEPT` | off | with ray tracing alone: how long a packed list of triangles is, is looked up at the first update of the structure built of it and kept for the next ones, where it was asked for each geometry in every frame: no search through the title's buffers, and its head and blocks are not read again. Kept only if all of that was read; forgotten when the structure is built anew or the list lies elsewhere. The log's line "structures:" counts them (`render/structures.rs`, `Lengths`). Measured on 1 Jan 2027 (RTX 4070, 9800X3D, 2560x1440 with DLSS Quality, rays, 13 rounds): 758,225 lengths kept, frames 0.04 ms shorter, give or take 0.44, so nothing where the card is the limit; not measured where the processor is |
| `ray_far_beat` | `XIAOHU_NATIVE_PC_RAY_FAR_BEAT` | off | with ray tracing alone: the ray structures of people and cars 15 m away or more (`XIAOHU_NATIVE_PC_RAY_FAR_BEAT_FROM`, 5 to 200) are brought up to date in every second frame, from twice as far on in every third, and never less than 20 times a second, so under 40 frames a second nothing is left out. Where they stand is right in every frame; an arm or a wheel moves in coarser steps, in reflections, indirect light and shadows that rays make. What is drawn is the same. Worth something in a crowd only. The log's line "structures:" counts what was left out and says whether the distances could be trusted (`render/rays_beat.rs`) |
| `cold_doubles` | `XIAOHU_NATIVE_PC_COLD_DOUBLES` | off | while the PC has less than a quarter of its memory free (4 to 8 GiB; `XIAOHU_NATIVE_PRETEND_RAM_MB=16384` has a larger PC do it), what is streamed for the card and has a copy there leaves the game's working set, 4 MiB at a time: a chunk once, and not before it has been there for 90 s. Its bytes stay; what somebody reads again comes back, from the drive once Windows wrote it down, and stays then. Not under Wine (`system/doubles.rs`; the log's line "streamed memory:" says how much went, and how much of what went before is there again: that was taken in vain) |
| (does not turn) | `XIAOHU_NATIVE_PC_PIECES_OUT` | off | new memory of the heap both processors use (0.9 to 1.7 GiB, all of it within seconds of the start) leaves the working set as soon as the card has been shown it and let it go: showing it touches every page, used or not. Nobody has written there yet: what goes is empty pages, as they are, and one that the game or the card uses later comes back, from the page file if Windows wrote it there meanwhile. Not on a Radeon, not where pieces stay in the card's reach, not under Wine. What Windows has promised does not get less. The log says after 1, 3 and 10 minutes how much of that heap is in the working set ("memory: pieces out"; `system/memory.rs`). The heaps of the engine's pools (563 and 596 MiB, which the card is shown nothing in) leave it in the same way when they are new; its general heap only with `XIAOHU_NATIVE_PC_HEAP_PARTS`, for in one piece the card holds all of it |
| (does not turn) | `XIAOHU_NATIVE_PC_HEAP_PARTS` | off | the engine's general heap (1172 MiB; from 1 GiB on) is shown to the card in parts of 16 MiB, each when something in it needs that, and not whole in the first second of every run: what the card is shown Windows holds in the PC's memory, used or not. Buffers that processor and card both use lie anywhere in that heap, and its allocator knows of no parts. So each part is opened once more with its neighbour and the heap once more whole, all while it is new: what lies in two parts is shown through the pair, which takes over what the two had; what no pair has room for (a third part, a second pair) through the whole heap, for good, as without the switch. Not on a Radeon (some keep all pieces in reach, and one was lost reading a piece that was put away), not where pieces stay, not under Wine; where the card refuses to open the same memory more than once the heap is one piece, and the log says so. The log says after 1, 3 and 10 minutes how much of the heap the card holds and how much of it is in the working set ("memory: heap parts"), and its line "system:" how many parts and pairs are shown (`system/pieces.rs`, `render/space.rs` `takes_over`) |
| `tail_first` | `XIAOHU_NATIVE_PC_TAIL_FIRST` | off | of the last quarter of a frame's recording jobs, those of 1.2 ms and more (the water, above all; never the lighting) go ahead of their turn, but not before they can go through without standing in their middle for a block of the engine's recording memory, and one keeps its turn until it is known what it takes there (`engine/order.rs`; the log's line "recording:" says what was done last, when the water begins and how long the lighting's halves take) |
| `wide_spare` | `XIAOHU_NATIVE_PC_WIDE_SPARE` | off | right behind the engine's share-out of a frame's 212 blocks for commands, half of what each place behind the first job has goes to the spare ones (46 become 105 with six recording threads; as many blocks as before). A recording job that goes ahead of its turn lives on spare ones and sleeps where none is left; a spare block does not come back when its job ends. The first place keeps its share. Reckoned from the engine's code and the times of the water job, not measured: the log's line "recording:" says how many spare blocks a frame has left and, with `XIAOHU_NATIVE_PC_JOB_WAITS=1`, who stood for one (`engine/wide_spare.rs`, `engine/blocks.rs`) |
| `menu_card_line` | `XIAOHU_NATIVE_MENU_CARD_LINE` | off | F1 says how full the card's memory is and what a choice takes of it before it is made (`panels/f1/card_line.rs`; `F1_MENU.md`, "Does it fit the card?"). It does nothing while the menu is closed, so turns can only show that it costs nothing |
| `process_priority` | `XIAOHU_NATIVE_PROCESS_PRIORITY` | off | the process stands above programs of normal priority (`system/priority.rs`, "Threads" below; after pull request 30): `auto` in front and in the world with 16 processors or more, `1`/`above` and `high` always. As a part it takes turns as `auto` on any PC, and the class is normal while it is held off; its turns should be long (`:600`), and the run beside busy programs, for else nothing stands behind the game |
| `dlss_lighter` | `XIAOHU_NATIVE_DLSS_LIGHTER` | off | **is seen**, where things move: where the player chose no DLSS model, the card has one model lighter than its own at the step that is drawn, E for K and K for M (`render/dlss.rs`; `docs/PC_RENDER.md` has NVIDIA's table). In turns both models are kept, about 100 MB more at 2560x1440, and each begins without what the frames before showed. It tells what the row "DLSS model" is worth at "Faster": `XIAOHU_NATIVE_PC_PARTS=dlss_lighter,nothing:600`. Not with Ray Reconstruction, which has a model of its own |
| `coarser_from_card` | `XIAOHU_NATIVE_COARSER_FROM_CARD` | off | a whole set of a file's texture that begins at a coarser level than one the card has of the same picture is copied from that one, and not read, unpacked or laid out again (`render/files.rs`, "The files' textures" in PC_RENDER.md); the same picture, so what it is worth shows in the reads and the unpacking of the line about streamed memory, not in the frames |
| (does not turn) | `XIAOHU_NATIVE_AIM_RANGE` | off | **is seen**, far away: a weapon aimed over the shoulder does not widen what the title loads and draws; a scope does as before. `swap` leaves every second pull of the trigger as the title has it, and after each tenth the log's line "aim range:" compares the two (`engine/aim_range.rs`) |
| (does not turn) | `XIAOHU_NATIVE_PC_LIGHT_HALVES` | on, by F1's row | `0`, `1`, `2` or `3` (which cut): two threads record the lighting, the longest recording job (`engine/light_halves.rs`; "The lighting in two" below; the log's line "recording:" has the times of both halves) |
| (does not turn) | `XIAOHU_NATIVE_PC_LONG_JOB_US` | 3000 | from how many microseconds on a recording job goes ahead of its turn and is recorded at a high rank, 500 to 10000 (`engine/order.rs`) |
| (does not turn) | `XIAOHU_NATIVE_PC_RECORDING_BLOCKS` | off | `<pages>`, 1 to 128 (0: none): the frames' data has so many pages of 128 KiB more than the title's settings say (216), added to their number just before the title lays the block out; the title shares the larger number out by its own rule, four fewer than there are, a fifth of them spare. Up to 16 MiB more of the card's memory. To find out whether a recording job that is taken ahead of its turn stands for a block (`engine/recording_blocks.rs`, `engine/order.rs`; the log says "the frames' data gets … pages", and the renderer's "the frames' data (… pages of 131072 bytes" must say the same number) |
| (does not turn) | `XIAOHU_NATIVE_PC_JOB_WAITS` | off | for measuring: the log's line "recording:" says how often and how long the recording jobs of each kind stood and slept, for a block of the engine's memory for commands or for their turn (our function in front of the engine's that sleeps for either, `+0x37A50`; only a thread about to sleep calls it). Without it the line still says how many spare blocks a frame had left at the least, in how many frames none, and which jobs take the most: two words read when a job is recorded, nothing of the engine's changed (`engine/blocks.rs`) |
| (does not turn) | `XIAOHU_NATIVE_PC_LOCK_LOOP` | off | who waits for a lock looks before it reaches |
| (does not turn) | `XIAOHU_NATIVE_PC_CONSOLE_ONLY` | on | what a processor does not know of the console's gets other code instead of an exception; nothing on AMD's |
| (does not turn) | `XIAOHU_NATIVE_SOUND_GENTLE` | off until a drive held to eight threads has shown it | the threads that decode sound are called once for a handful of orders, not once for each; and with `SOUND_APART` those for packets stand at the usual priority while 48 packets or fewer wait, a step above it when they are behind (`xiaohu-native-sound`, `crew.rs`). The same sound. Wrong would be: crackling or gaps. In the line `sound:` a packet should be under 20 ms on its way at the most, and no more blocks late than without |
| (does not turn) | `XIAOHU_NATIVE_SOUND_APART` | on with twelve usable processors or fewer (not on Wine) | one thread decodes at the mixer's priority, those for Opus packets stand a step above the usual ("Sound") |
| (does not turn) | `XIAOHU_NATIVE_PC_SHORT_JOBS_FIRST` | on with twelve usable processors or fewer (not on Wine) | short recording jobs too are raised a step below the long ones (beside the engine's workers with twelve fast processors or fewer, `engine/order.rs`) |
| (does not turn) | `XIAOHU_NATIVE_SOUND_ONCE` | off until it is measured | an Opus packet is decoded once for all streams that have had the same packets from their beginning; the others take its samples and the decoder's state, the same to the bit (`xiaohu-native-sound/src/once.rs`). The log's line "sound:" says how many there were, and how many more a stream had in the middle of what another plays, which are decoded as before |
| (does not turn) | `XIAOHU_NATIVE_OPUS_FOR_AVX2` | off; when it is **built** | libopus' common files too are compiled for AVX2, with a multiplication and an addition never made one (`xiaohu-native-opus/build.rs`). To be tried: its test `the_samples_are_the_same_to_the_bit…` prints one number for all samples, which must be the same for both builds, and `what_the_three_cost` of the sound says what a packet takes |
| (does not turn) | `XIAOHU_NATIVE_SOUND_TILES` | on | a room's echo is summed up in tiles ("Sound") |

`XIAOHU_NATIVE_PC_PARTS=<part>[,<part>...][:<frames>]` has up to eleven of them on and off by turns in one run, so that none goes with another, and the log says how
much each is worth, give or take what the rounds differ by (`parts: ...`, with every report). A part that takes turns is put in place whatever it does by itself.
`nothing` does nothing: what comes out for it is what the run cannot tell. The renderer's switches that
turn are parts too (`exact_waits`, `one_wait` and so on, "Switches that turn in one run" in PC_RENDER.md).
A round has 24 turns of 60 frames; two rounds are the least that say something, and eight are better.

For any in-world frame taking 100 ms or more, `render/frames.rs` also logs a `hang detail for frame <N>` line with the frame's stage split (`before rec`, `rec` with last-done job, `rec->end`, `end->show`), slow `list.Close()` / `list.Reset()` / `CreateHeap` peaks, GPU queue and in-flight list state, active pipeline compile queues, process bytes written, and live `D3D Background` thread count/CPU; `render/tick.rs` also reports an in-flight engine tick on such frames. Normal frames under 100 ms write nothing extra.

### The lighting in two

`XIAOHU_NATIVE_PC_LIGHT_HALVES=1`, `=2` or `=3` (from the start on; `engine/light_halves.rs`): each is one place to cut the job at. F1's row "Lighting on two threads (beta)" is on where
nobody chose, with every card (`BY_ITSELF`, the one place that says so), and stands for the cut that `OF_THE_ROW` there names: `3` (at a house with rays on 31 Dec 2026 both halves were done within 6.3 to 6.8 ms, with `1` within 9.1 to 9.6, undivided 9.9 to 10.0). `=0`: off. The log says which cut was taken. Where one thread alone records, the job stays whole. Whoever has it by the row or by itself, and whose run is cut short
(`runs-beside.txt` is still beside `settings.ini`, and names it), has the row off from the next start on until it is turned on again: the log, a notice and the row say so.
The engine records all of a frame's light in one job, which is the last one
done in nearly every frame where there are threads enough. With the switch it is queued twice, one right behind the other, so the engine gives each half a thread, a context and a list
of its own, and the card runs the two lists in that order. Both threads go through the job's function (+0x15B4AA0). The first leaves it at the cut; the second passes over the calls in
front of it that give the card work, and does the rest of what is there, which is for its own context. (None of the calls both make leads to a draw, a dispatch, a copy or a clear, as far
as calls can be followed.)

| | Cut | |
|---|---|---|
| `1` | +0x15B4DC1, where pass 0x45 begins | the second waits once, at +0x15B4E8A until the first is past +0x15B4B7B: some microseconds, if at all. The first has little to do: 0.8 to 1.0 ms of 7 in the city (12 threads, 31 Dec 2026) |
| `2` | +0x15B62DC, behind the mirrors | not run yet. The steps on both sides of it lean on each other; what is done about that is below |
| `3` | +0x15B62F5, among the hits of the rays | by day about 4.8 of 7.1 ms lie in front of it (reckoned from the stretches). The second stands once, right in front of the cut, until the first has shown its pictures, and has that much less to do. (Driven on 31 Dec 2026 one step further in front, at +0x15B62F0, and with the stand at +0x15B4F02: by day both were done within 6.7 to 6.8 ms, at night 7.6 to 7.9, and three pictures and buffers were missing in the second half.) |

Each half has a copy of the job's view (+0x780 of its phase, 0x730 bytes), made where the job makes it the current one (+0x15B4B3A). The job changes the view as it
goes: +0x15B4D83 sets its matrix for a draw, +0x15B621B, +0x15B6C63 and +0x15B6C75 take its jitter away and put it back, and +0x4FA3AE0 binds the planes it is cut at for
the calling thread's context alone and then notes in the view that it is done.

`engine/order.rs` asks of both together whether they are long, counts the first for as long as the longer of them, and records both at the rank of the whole. So both are taken at
the start of a frame. Without that the second would wait in the ring until somebody comes by the short first one. Both are one job ahead of its turn, not two, as long as a thread
is left that keeps the ring's order.

All calls are compared before the first is changed. One differs, and the job stays whole; with `3`, cut `1` is tried first. The log says which place it was. The log's line "recording:" then has how long each half took, how much
later the second began, within what time both were done, and how often and how long the second stood for the first. `XIAOHU_NATIVE_PC_LIGHT_PARTS=1` beside it adds both
up as one job.

What `2` does about the later cut. Those who found this way cut there first, without most of this, and had shadows too dark:

| Where | What would go wrong | What the second half does |
|---|---|---|
| +0x15B4E8A | the step says (+0x9DD8F64) that two pictures are there. Who first binds one of the engine's shared tables that show them fills it for all of the frame, without them if this is not said yet | stands at +0x15B4F02 until the first is past it |
| +0x15B5723, +0x15B5728 | these leave three words with their thread (+0x9A0, +0x9A4, +0x9A5) which the reflections ask for; another job has left others there | writes them |
| +0x15B5532 | a counter would go on twice, and the wrong one stand in a buffer of both | passes over it |
| two buffers of constants | bound once, by steps in front of the cut | binds them at the cut |
| +0x15B5787 | binds a table both halves have. What the table's own function leaves out it gets from the context that binds it first, and the second half's has next to nothing yet; the same goes for three more that steps behind the cut bind | stands at +0x15B5758 until the first is past +0x15B5787 |
| +0x15B64FF | asks for numbers that +0x15B57E3 counts, and overwrites what +0x15B57F2 reads of the frame before | stands until the first is past +0x15B57F2 |

It stands asleep. It can: the first half is always taken before it, and waits itself for jobs in front of it alone. Its time in the ring's reckoning is without that.

What `3` does besides:

| Where | What would go wrong | What the second half does |
|---|---|---|
| the states to draw with (depth, stencil, faces, blending) | several steps in front of the cut set them, some behind questions (+0x15B4D4A, +0x15B4D83, +0x15B4E8A, +0x15B5A10, the mirrors). Two steps behind it put back what they find, and may draw with it | takes those the first half had at the cut the last time, one frame ago; in the first frame it stands until this one's are there |
| five slots to read from | only steps in front of the cut bind them, and programs behind it read three of them for certain: a buffer (+0x15B5E4C), a picture of the reflections (+0x15B62EB), one of +0x15B5A10 or, with a mirror, +0x15B620C | binds them at +0x15B62F0 as the engine does. Which of two pictures the last one has it takes from the first half, one frame ago; the log's line says in which slot there was something else |
| +0x15B5787, +0x15B5E08 | as with `2`, the second half would fill in table 4 for all with next to nothing in its context | leaves it to the first (`engine/tables.rs` asks): no step behind the cut shows it. For the other tables it stands at +0x15B62FF, where the first is long past +0x15B5787 |
| +0x15B621B, +0x15B6C63, +0x15B6C75 | each writes six numbers of the program's own (+0x6BE8FEC and on) and reads them again | stands at the last two until the first is past the first of them, which it nearly always is |

What a shader reads that no code binds anew cannot be seen in the program, so `2` and `3` are a guess there: compare shadows, reflections, mirrors and glass with the switch and without it. None of the cuts has
been looked at with Ray Reconstruction or without rays, where the renderer hands things of its own from one pass of the lighting to a later one.

## The census

`XIAOHU_NATIVE_PC_CENSUS=<file>` (`system/census.rs`) counts every call through every import slot and every request for a service, with who asked, a line
each ten seconds. Of a tour through the city (seven minutes):

| | |
|---|---|
| Places called at all | 659 |
| Services called | 65 of 161, and 40 of those only by the online service's library |
| Decoder and reverb commands | 8,600 and 467 a second |
| Pages mapped | 53,276, all at the start |
| Files opened / read | 81 / 107,368 at the start, 4 reads a second later |
| Clock asked | 593,000 times a second |

## The services

The game reaches the console's services through 161 small functions of its own. Each asked a helper for an object by two identifiers and
called one of its methods. Eighty-odd are replaced at their first instruction by ours (`system/services.rs` has the table: where, how each
begins, what stands in its place). So no object of the console's exists any more, and no library is looked for.
Where another program's hook (a mod's, an overlay's) is at one of them already, ours goes over it, and the log says so. Only the photo service
is left to whoever was there first. The same goes for the functions for files, streams and memory.

The helper itself is replaced by one that finds nothing. A function that is not in the table then answers "not implemented" (or no, or nothing),
which the game handles everywhere, and the log says once who asked:

    the game asks for a service there is none of: +55dce7c, asked at +5a75f9e

**The online service's library is part of the exe** (+0x55EA000 to +0x5640000, with its own HTTP client). It is begun by one call (+0x55EA1B0), whose
answer the game does not look at. That call does nothing here. Everything else in the library checks whether it was begun and says that it was not;
the game takes that as "no service". With it go the calls that made up more than half of the services' traffic.

### Tasks

`system/tasks.rs`. The game has queues of callbacks with two ports, one for work and one for telling that it is done. A port's callbacks run when
asked for, on the Windows pool, on the pool one after another, or at once.

For work it does not wait for the game hands in a block of 0x38 bytes: queue, context, callback, and room for us, where the answer and the size
of the outcome stand. **The game frees the block in the callback, or as soon as it reads an answer other than "pending".** Hence:

- what is needed of the block later is copied when the work begins;
- the answer is written last, and whoever waits is woken by the address alone (`WaitOnAddress`);
- work that is called off before it began never looks at the block again.

A callback handed in is always run, also by a queue that has ended: a block is only freed by its own.

### The player

`system/user.rs`. One, signed in from the start, grown up, allowed everything a player may do; no token, because there is no service that
would want one. **Their number must stay 0009000000000001: the saves are filed under it.**

### Saves

`system/saves.rs`. The files are those the saves always had, so either way of starting reads the other's:

    <data>/7952987A/saves/0009000000000001/<configuration>/<slot>~<hash of its name>/v<n>/
        manifest   the slot's name, the name to show, the parts' names, each behind its length
        blobs      how many parts
        0, 1, …    the parts, by name

- A change is written into `v<n+1>.new`, flushed, and renamed: a version is there whole or not at all. What the change leaves alone is linked.
- Reading takes the newest version that is whole and removes nothing. If there are versions and none is whole, that is an error, not an empty slot. The
  next save into it puts them out of the way (`v<n>.broken`; nobody deletes them, and no version of the game looks at them) and begins anew.
- Once the new version is in its place and has been looked at, the ones before it go, but for two: the last one, and the one there was when the game
  started. If a whole evening's saves turn out to be of no use, those of the evening before are still there.
- **What somebody else has open** just then is waited for, up to five seconds for one thing the game asks (`system/patience.rs`): a virus scanner or a
  backup looks into every file that is a moment old, and Windows renames no folder as long as anybody has a file of it open.
- **A slot Windows keeps from being read**, all of it or a part, is an error at first and not an empty slot, or the next automatic save would go over it.
  But the game asks for the list of slots before all it does with saves, and reads a part of each; so only the first time: from then on the slot is left
  out until all of it can be read, the others can be played, and nothing is written to one whose names cannot be read.
- A file that leads elsewhere is no save's. One that OneDrive looks after is marked as well, but it is itself.
- Everybody who touches the saves waits for those who asked before, updates under way included.
- 256 MiB in all, 16 MiB in one update.
- **No save is cut off when the game ends** (`system/ending.rs`): what the game handed in is waited for, and once more after the rest is done; from
  then on nobody comes to the saves until the process is gone. All of that has a minute: behind that is a drive that does not answer, and the version
  before is whole. Whoever closes the window once more after 15 seconds does not wait. Windows that shuts down (`WM_ENDSESSION`) and Ctrl+C get no answer
  before the save is written, for with one the process is gone. After a crash or without the card a save has ten seconds, and none begins any more. (It takes some hundredths of a second.)
- A write that breaks costs that one save and no other: whoever goes without their turn leaves it to the next.
- **Never beside Classic.** From before the first look at a save until the process ends it holds the two locks Classic has in its own data folder
  (`system/classic.rs`): `.game-7952987A-in-use`, for one game alone, and `.saves-in-use`, which keeps imports and the launcher's copying out. Classic
  that runs is waited for as long as it may be closing (45 s, 20 s with a window), then the start ends with a text. Nothing else is written there, and
  a data, cache or home folder of ours that is one of Classic's, lies in one or has one in it is refused, by whatever name (`config.rs`). What Classic's
  `victory-settings.txt` names counts as well, and a link anywhere among our saves that leads there. No slot is written or removed through a link. A lock that cannot
  be had for any other reason ends the start as well, with a text.
- **Where they come from.** The launcher copies Classic's saves here once, before the first start, and nobody else does (`scripts/launcher-native.ps1`;
  `seeded-from.txt` says when and what). A start without that and without a save says so over the picture. The way back is Classic's own
  `import-save` with this folder, and only when the player asks for it.
- **A copy before each start** (`player/backup.rs`): `save-backupssaves-<day>-<time>` has `saves` and `storage` as they were. Five stay, of 2 GiB at the
  most each, and a start that finds nothing changed makes none. `XIAOHU_NATIVE_SAVE_BACKUP=0`: none are made.

### The game and its machine

`system/title.rs`. The game's number; the names of the machine (the game picks its settings by them); the screen's high range; the folder for other
files, a real path; no network; the game as a package that is there whole; no add-ons: whatever the game asks about is
not owned, and no setting changes that.

## Memory

`system/memory.rs`, `system/pieces.rs`, `system/streamed.rs`, `system/imports.rs`. The console gives a program pages of four kinds and lets it say which of them show the
same memory. Here all of it is ordinary memory from Windows, and the renderer lays the card's view over it where a draw needs one
(PC_RENDER.md, "Space").

| What | On the console | Here |
|---|---|---|
| The engine's own heaps | one range each | the same, each one piece for the card (`XIAOHU_NATIVE_PC_HEAP_PARTS=1`: the general heap in parts of 16 MiB) |
| The heap both processors use | one range, mapped piece by piece | a range of our own, given a piece of 16 MiB wherever the engine's allocator hands something out for the first time |
| The engine's pools of objects | the smaller console: 220 MiB of pages shared by all, put behind whatever part is in use | each has memory of its own, with either console's settings (as on the larger one), and the heaps they are in are as large as there |
| Render targets | aliased pages | the engine's pool with a table of our own, 3 GiB of pages that are only numbers (the engine stops where a frame needs more: 2406 MiB at 3840x2160 with every option at its most); the pictures themselves are the renderer's |
| The frames' data | written combined | the first 120 MiB on the card, the rest ordinary memory with a copy (PC_RENDER.md) |
| Streamed resources | a pool of 64 KiB pages, mapped twice | `streamed.rs` |
| `XMemAlloc` and its like | the console's library | the engine's own heap; what it wants below that, whole pages of 64 KiB, are pieces |

**Memory the card is shown where it lies.** The card writes results the processor reads, and reads what the processor writes with no window around it, in
the middle of the engine's heaps. The renderer opens that memory for it (`Space::show`). Windows can open memory by its address: then it reads the first
byte of every page and writes it back. That is not one step, and what another thread wrote to that byte in between is lost: with twelve threads counting
in the first words of 4096 pages, about 140 of the counts for each time. The engine's heap for small blocks has its books there, one word at every 16 KiB with
the first free block and how many there are. When it lost a step of them, two threads got the same block, and the game crashed some milliseconds later, wherever that
hurt first; that was one start in ten, or in three on a bad day. The other way is by the handle of a section, whose bytes nobody touches; but Windows
(11, build 26300) keeps such a section for good, whatever is closed, even when the process is gone. Every start of the game cost the PC 2 GB until its own next
start: after some 40 of them nothing was left to promise to anybody. (`nothing_stays_behind_when_the_program_ends` sees to that: it starts itself and looks.)

So a piece is opened by its address *when it is new* (`system/pieces.rs`): nobody has it yet, there is nothing in it to lose. It is let go again at once
(`Evict`), and comes into the card's reach as a whole when somebody first wants to see it there (`MakeResident`, which touches nothing). Bytes of two
pieces cannot be opened as one. So no block of the shared heap may cross from one into the next: the engine's allocator can see to that, it does it for
pages of the card's elsewhere.
Memory that came from somewhere else is still opened by its address, no more of it than somebody asks for; the log counts those, and there are none.

**Streamed resources.** The engine asks for a resource's chunks all at once and gives them back when it likes, in pieces if it likes: a chunk
of 64 KiB may come back as 13 parts of 4 KiB and later 3 more. So the pool counts parts, not chunks. What is under 61,442 bytes shares a page with others
of its side (processor or card), everything else gets pages of its own in blocks of a power of two. 256 MiB of what came back stays filled with
what was in it, for it is often asked for again.

- The renderer hears of memory that goes back **before** anybody else can get it (`render::memory_goes`).
- A place a read is still going to rests until the read has landed (`reads::into`).
- When nothing is left the engine asks again next frame. After 16 refusals in a row we wait up to a millisecond for something to come back.

How much the engine aims for (its *budget*) is the console's. A card with less than 10 GiB, or a figure of the player's, lowers it by the same ratio
for every category. The ten categories together are 1446 MiB on the smaller console (of a pool of 3977), 1029 of them for textures. Of those the engine
keeps 200 back. With a third of an 8 GiB card that was 490 MiB instead of 829, and roads and signs were blurry there with a gigabyte of the card free.
(The engine also has code that makes all textures smaller while they are over the rest, down to half in both directions, title+0x5497190. It does nothing
here: a byte switches it on, title+0x7129388, which is nought and which nobody sets. In ten runs, twenty hours, their size was always the whole.)

So a third of the card is only where it begins (`system/aim.rs`). Once a second, while the card has 128 MiB left before it is near its limit (a tenth of
it, 512 MiB at the least; textures that only stay for later count as room) and the PC has 2 GiB of memory left, a category that is at its budget gets a
sixteenth of the way to the console's. When the card is over that line all of them give back twice as much, down to where they began. A figure of the
player's stays as it is. The log's line about streamed memory says what the textures have of their budget and how large the engine makes them.
A card sold with 10 GB shows a little less than 10 GiB and is a small one here; with `XIAOHU_NATIVE_CARD10_WHOLE=1` it begins with the console's budgets.

## Memory goes back

`system/trim.rs`, from Xiaohu Native's RAM trim. When the PC has less than a tenth of its memory free (3 to 8 GB), what the graphics driver has mapped of its
files with programs leaves the game's working set, 4 MiB at a time. `XIAOHU_NATIVE_RAM_TRIM`: `driver-cache` (this), `soft` (other files that are only read as
well, and also when the game has two fifths of the PC's memory, 6 to 20 GB), `whole` (everything at once, at most every 30 s), `off`. Nothing goes while a
pipeline is wanted or the driver's threads work, nor for 60 s after that (10 s for other files when memory is short). The log says "memory went back".

For 5.1 the engine asks Windows for loudspeakers at the sides. Where the set's rear pair is at the back (channel mask 0x3F) Windows spreads them over the front
as well; `XIAOHU_NATIVE_SOUND_51_BEHIND=1` (off by itself, not heard on such a set yet) hands them over as the back (`xiaohu-native-sound/src/backs.rs`).

`XIAOHU_NATIVE_AUDIO_HEAP_LOCK=1` holds the block with the sounds' waves in memory (`xiaohu-native-sound/src/memory.rs`).

## Files

`system/files.rs`, `reads.rs`, `streams.rs`, `store.rs`. The console had a chip that read, unpacked and put in place, and a service to give it orders.
The engine has one object for that (its "device" for the game's files) and calls it through its functions only. Those functions are ours, so the service is
never asked for.

- **Paths** all go through one function of the engine's. The game knows two drives: `g:` is its folder, `t:` the folder for what it needs for a while.
  The player's own drives may have the same letters, and Xiaohu Native's data may be on one: `storage` (the game's photos and settings) is where the game was
  told, on any drive. The phone's camera lists that folder first and says "Your game hasn't saved properly" if it cannot: it is made when it went, and
  the log says why when that does not help ("the game's own folder ... could not be listed").
- **Files** stay open once opened. Any number of threads read one at once, each at its own place and with a handle of its own that is not opened for
  overlapped reads: the reading thread itself waits for the drive. Windows leaves an overlapped read of bytes it has not got in memory to a few threads
  of its own, and those get no turn while the game keeps the processor busy: a read took 1.1 ms then instead of 0.2 (i5-12400F, NVMe). Every read has
  ended when Windows answers, so another library can change what was read (`system/file_reads.rs`); with one there the unpacked textures below are neither kept
  nor used.
- **A packed file** (`RDS5`) is a table and blocks. A word of the table says where a block lies, how it is packed, and which bytes of the
  whole it has: not at all, as zlib, or as a texture packed the console's own way, by format. A packed block can only be had whole, and
  the engine never asks for less.
- **Streams**: the engine puts reads into one, hands them in, and asks now and then whether they are done. Handing in is one list appended to another.
- **Threads**: a quarter of the processor's, 2 to 6. A read has one of three degrees of urgency; the more urgent pays less of what it costs
  (1 : 4 : 16), and whoever has paid least is next. So music does not wait for scenery, and scenery is never forgotten.
  As many helpers join in while four reads or more wait for each of those threads: most of a read's time goes by waiting for the drive, and on a
  processor with few threads all of ours did that while hundreds of reads waited.
  When more reads wait than there are threads, a thread also takes those that lie right behind its own in the file, up to 256 KB, and has all of them with
  one read of the drive: the engine asks for most things in pieces of 64 KB unpacked, one behind the other, and a drive that is behind answers so many reads
  a second, large or small. Eight threads got 412 MB/s from a fast drive piece by piece and 580 with three pieces to a read, two threads 178 and 300. If
  that read fails or a piece is damaged, each is read by itself. (Not where a mod changes what is read, and not the textures kept unpacked.)
  All of them stand beside the game's threads (above normal) while they read, or a full processor would not let them go on when the drive has answered,
  and behind them while they unpack, the helpers behind everybody unless the read is urgent. Helpers take urgent reads too: the engine marks nearly all of its reads so.
- **What fails** because the file cannot be read just then (a drive wakes up, a cable was touched, Windows has no memory for the read) is tried again
  for two seconds, and for ten if the drive has gone. A handle to a drive that went stays dead though the drive is back, so the file is opened anew
  meanwhile, if it is still the same one. Bytes that make no sense are read once more, and
  then from the drive itself, past Windows' copy in memory, which may be what went bad. Then it is said with file and place, and its bytes are
  nought. Whoever waits goes on. If they make no sense or the file ends before them, and it is one of the game's archives, the player is told once which
  file is damaged (40 seconds over the picture): the engine may wait for what was in it for good, and only show black.
- **A read into a texture** goes to the renderer's memory for it (`render::landing`), which hears when it is there (`render::landed`).

`XIAOHU_NATIVE_PC_UNPACK_COST=1` (off): the line of the files says of pools, archives and others how much was unpacked, how long that took by the clock, and how much of it the threads really ran
(`system/unpack_cost.rs`). Only the latter can be won by preparing.

### Mods that change textures

`system/storage.rs`, only where mods are switched on. The game's program still asks for the console's storage service by the name `DStorageGetFactory`,
though nothing calls it, and mods for textures go by that. So with mods that name leads to a small one of ours: a factory that opens files and makes
queues, and queues that take requests, with their functions where the mods look for them. At the first `.ttpf` file the game opens we ask for the factory
as the game would have, and see whether somebody has put functions before ours. (VISE begins on a thread of its own: if its plugin and `.dgtex` files are
there, that first file waits for it, 15 s at the most.) If so, `.ttpf` files are opened through them, and what lies in such a file unpacked is read through
them, each read as the engine asks for it: that is the index of the textures, and all that a mod has added behind the file's end. What is packed is read as
always, and nothing of any other file goes that way. The mod lengthens the table of the file's object (`GameFile`), which it finds by the file at its
beginning, going through all of the process's memory; so these objects lie as low as there is room.

A mod can change the reads themselves instead, by `NtReadFile` or by the addresses of `CreateFileW` and `ReadFile` in our own library
(`system/file_reads.rs`). That is looked for when mods are in and once more before the first `.ttpf` file; then each read is done by itself and unpacked textures
are neither kept nor used. `storage::taken` says whether either of the two is so: then nothing of ours may change the same files.

**Native's own way** (`system/mod_textures.rs`) comes first and needs no mod: `.dgtex` files that replace a texture, from the folders of mods. Before any mod is
loaded, the first 512 bytes of each file and the lists of the pools they name are read and compared. A pool (`.ttpf`) is a packed file whose first block is
the list of its textures: a record of 16 bytes for each (size and format, and the page of the whole at which it begins), then the keys in order. In the
game's 46 pools the 352,000 textures lie one behind the other without a gap, and all of one size and format (there are 807) have the same number of bytes:
so a picture fits if the pool has a texture of its size and format, and that one is as long. When the game opens such a pool, its object gets a longer table,
with blocks behind the file's own end, and `File::read` gives the records that are others now and, from the end on, the bytes of the mods' files. Nobody else
has to know: the threads read such a texture like any other, and the store below keeps packed blocks only, which are the pool's own. If something was
replaced, `mods_are_in` hears it (`ours`), and no plugin gets a way in. So the packages of VISE (`vise/packages.rs`: those with a valid `vise.mod.json`, their folder
`textures` alone, by `load_order` and name) come along then, before the single files, which win over them (`Plan::made`). If no single file replaces anything and VISE's
plugin is there, they are left to it, for it adds textures, too. `XIAOHU_NATIVE_MOD_TEXTURES_PACKAGES=0`: never.

### Textures prepared in advance

`<cache>/textures-ahead` (`system/prepared.rs`), or the folder `textures-ahead` in the place `XIAOHU_NATIVE_TEXTURES_AHEAD_DIR` names (that place has to be there; a bad or missing one is said in the log and nothing prepared is used), with `XIAOHU_NATIVE_TEXTURES_AHEAD=1` alone: blocks of the pools as they are once unpacked, streams and the
console's packing alike, laid in by a command before the game is played. Parts of a gigabyte: `part-000.bin` has the pieces, `part-000.idx` their Ids, places,
lengths and sums, written whole and put in place when the data is there. The Id is a sum over the file's plain name, size and time, the place, both lengths and
the packing. `system/reads.rs` looks for a piece when the engine asks, before reads that lie one behind the other are joined; what is not there, or not right, is
read from the pool and unpacked as ever. The index has 24 bytes for a piece and is looked through beside the start. What the game asks for is counted in
`asked.bin`. `XIAOHU_NATIVE_TEXTURES_AHEAD_FILL=<GB|plan|upto:<GB>|learn:<GB>>`: the game lays in what it unpacks, too (with its own count in `filled.bin`, separate from what was prepared ahead; `plan` fills only within `plan.txt`'s `choice` + optional `world`, up to 250 GiB; `upto:<GB>` caps the whole store at `<GB>` GiB; `learn:<GB>` writes repeated `.rpf` streams on their 2nd asking into `<store>\world\` with 256 KiB coalesced writes, <= 32 MiB/s pacing, HDD refusal, and oldest-part ring rotation at start; unset or `0` is off). `XIAOHU_NATIVE_TEXTURES_AHEAD_RPF=1` (off by itself) also keeps and serves read-only `g:\*.rpf` streams, with their own timing and slow-drive cutoff so textures stay on. The log's line `files:` ends with how many pieces were there, and
what one of them costs against one that is unpacked; if they are slower by a quarter than others as long, and take over half a millisecond, they are not used
until the next start. (So that there is something to compare with where all was prepared, one in eight is unpacked for a while: the line does not say 100 % then.)
Mods go first, whenever they come: once one has put its hand into Windows' reads or ours, or a pool comes through its storage service, nothing prepared is used and
nothing laid in until the next start (`Prepared::gives_way`; asked at each piece); what Native lays over a pool itself is never packed, and so never looked for here.
20 GB of the drive stay free, whoever writes. At the end of the game what was asked for is written down and what was laid in is sealed.
`XIAOHU_NATIVE_RPF_RAM_MB=<auto|64..3072>` (off by default, `system/hot_rpf.rs`): what `g:\*.rpf` archives give again and again stays in memory unpacked, from its second reading on. The prepared store is asked first, this
next, the archive last. Not the textures' pools: a texture nobody shows stays on the card, and then as a whole one in memory (F1 > Memory), which is more than its packed blocks would be. Windows' own memory for files
has the archives' bytes too, but packed. Only where 8 GiB are free as the game starts. The thread `pc-rpf-ram` looks once a second: below 8 GiB free it gets smaller, below 6 (or 4 that Windows can still
promise) all of it goes for half a minute, and for a minute where Windows refused memory to the game, the card or us. `auto` never takes any with 16 GB or less.

`XIAOHU_NATIVE_TEXTURES_AHEAD_WHY=1` (off): the same line says which pieces were asked for and not there, by size, whether they are in a pack's pool, and names the first ones from 16 KiB on.
`XIAOHU_NATIVE_TEXTURES_AHEAD_WHOLE=1` (off, read by the command): blocks under 16 KiB go in, too (more than half of what the game asks of the pools, hardly any of its bytes), and "everything" is laid in in
the order of the game's files, so that a texture's blocks can be had with one read again. A folder prepared without it stays good: the command adds what is missing.

**The command** is `xiaohu-native textures-ahead <the game's exe> --gb <number>` or `--everything`; `xiaohu-native-maker` does it (`system/textures_ahead.rs`), for it has the
code that reads the game's files. It opens the pools as the game does, reads their tables and chooses blocks from 16 KiB on: first those the player's game has asked for, by how
often (`asked.bin`); then the other levels of the same textures but the finest; then by a table. There a block's worth is that of its pool (the map and the ground 1, things 0.9, cars and
people 0.7, interiors 0.4 ..), times its level (a texture's largest block 0.15, the next one 0.85, the others 1), times how much longer its packing takes to unpack than a stream does here,
which is measured once. Everything is the same list to its end: 1,014,000 blocks, 139 GiB. The best GiB is laid in first and each GiB in the order of the pools, so one that was stopped has
the best of it and neighbours stay neighbours. All threads but one unpack, one lays in and seals every five seconds.

It runs at idle rank for the processor and for memory, and ends within a second when the file `stop` is put beside the parts, when the game's program runs (`xiaohu-native run` puts
that file there itself and waits), when whoever started it is gone, and when only 20 GB of the drive would stay free. The next one goes on there. `plan.txt` says for which files of the
game's it was (`data\ttdb` and `pack\*\data\ttdb`): when pools are added or partly changed it keeps what still fits and prepares only what is new, as long as no more than a tenth of what lies there is of no use any more; else it begins anew. With a size, what is of no use any more takes its room from what is needed least. `--state` with a choice then has `"changed":true` and how many bytes are still `"good"`. Everything is refused on a hard disk. `--state` says what is there and what is missing, `--check` unpacks some pieces of every pool once more
and compares them, `--delete` takes all of it away. It says what it does in lines of JSON (`{"ahead":"step", ..}`), and at its end what a texture costs from this drive as it is and prepared.

**Less room** (`XIAOHU_NATIVE_TEXTURES_AHEAD_PACKED=1`, off by itself, in the environment of the command and of the game alike; `system/packed.rs`): the same pieces, textures and the world, packed once
more with LZ4's block format (`xiaohu-native-deflate` `quick.rs`, our own code after the public description). They lie in a store of their own, `<cache>/textures-ahead/packed`, with the same files and Ids and a
`plan.txt` of its own; its parts begin with another number. A version that does not know them does not look into that folder, and would take such a part for one of another way to unpack if it lay beside its own.
A piece begins with four letters that say how it is packed and with how many bytes come of it; what would not get an eighth smaller lies there as it is. The sum in the index is over the bytes that come of it,
and is looked at when it is unpacked; each length in it is looked at before it is used. The game asks the first store, then this one, and unpacks on the threads that read; the comparison with the drive counts that in.
`--gb`, `--world` and all that is said count bytes as they lie there. What a piece will take is a guess until it is packed (`packed::guess`), so the command chooses again while there is room left, and stops where
the room ends. When all of it is there, what lies in the first store goes; before that only as much of it as the drive needs room for. Without the switch the command does the same the other way round. The state says
under `beside` how many bytes lie there of the other kind; `--check` looks at both, and `--delete` takes both. `asked.bin`, `archives` and `stop` are in the folder above for both. The ignored test `what_packing_gives`
measures on the game's own files how much is left of them and how long unpacking takes.

### The archives' pieces

With everything of the pools prepared most of what is unpacked while playing is left: the packed pieces of the `.rpf` archives (models, collision, the map). An archive begins with a list
of what is in it, which is locked on the drive. The game unlocks it when it opens the archive, and looks into it for as long as it runs. With `XIAOHU_NATIVE_ARCHIVES_LIST=1` (off by itself)
`system/archives.rs` notes where in the game's memory the threads that read have put each list, copies it from there some seconds later at low rank (through Windows, so a list that is gone
is an error and not the end of the game), and writes down where each packed piece lies in the file and how many bytes it has stored and unpacked: `<cache>/textures-ahead/archives/lists.bin`.
Not the list itself, no names of what is in it, nothing of how it is locked. The numbers are made by the function that reads the engine's words when it asks for a piece (`system/streams.rs`), so
they are the ones it asks with. If the game unlocks a list elsewhere, it is found round the words the game asks with. What does not add up (the pieces of a thing are together as long as the thing,
and lie in the file) is left out, and if that is more than one entry in a hundred, all of the list. Each list is written once; a file with another size or time gets another one. (What the game asks for is
counted beside it: `XIAOHU_NATIVE_ARCHIVES_ASKED=1`, `system/asked_archives.rs`.) The log's line `archives:` has how many pieces there are, and how large.
**The command prepares them, too**, with `--world <GiB>` beside `--gb` or `--everything` (never by itself): so much of the archives behind the textures, in the same store, and with the textures 250 GiB at the
most. It takes what the game asked for while it was played (`archives/asked-rpf.bin`: of each thing how often, where it lies, and its pieces as the engine describes them when it asks, so
these numbers are right by themselves), then what the archives say of themselves, if that was written down; of archives that are still the files they were, and whole things, their small pieces included. What the player's game has asked for goes first, by how often
(`XIAOHU_NATIVE_ARCHIVES_ASKED=1`); then things of the same kind out of the same archives; then by kind: pieces of the map, models, the rest, plain files. Among equals the smaller ones. If the launcher laid the list that comes with the program beside these notes
(`archives/given-rpf.bin`, laid out like them, the count a rank), that stands behind what was asked for and before all others; the game never touches it, and it never touches the notes. `plan.txt` says how much of the
world was part of the choice; the next one without `--world` takes it out again. A piece that does not unpack (the list was wrong, or the file is damaged) is left out. `--check` compares some of every archive
to the byte. While playing they are used with `XIAOHU_NATIVE_TEXTURES_AHEAD_RPF=1` (off by itself).
### Textures kept unpacked

Unpacking a texture takes longer than reading it. `<cache>/dstorage/data.bin` and `index.bin` keep them as they are once unpacked, by file (name, size,
time), place and format; both files begin with a sum over the unpacking code, and another sum empties them. The layout is that of the versions
before, so their folders are still good. Data goes first and the entry behind it, each with a sum: a run that ends in the middle costs at most what it
was writing. Off unless the player gives it room (F1 > Memory > Unpacked textures on disk, or `XIAOHU_NATIVE_DSTORAGE_CACHE_GB`); while it is off, what
lies there from before is deleted at the start.

**Prepared textures and memory:** `XIAOHU_NATIVE_TEXTURES_AHEAD_PAST=1` (off): the prepared pieces are read past Windows' memory for files (`File::past_the_cache`), so that they push nothing out of it where memory is short.

## The window

`system/window.rs`. The engine makes one window and asks for its messages once a frame, on the same thread. The window is made here: over the whole
screen it is on, or an ordinary one with an edge; Alt+Enter changes that, and it follows to another screen, or to another size of its own, also if that
changed while it was minimised. A wish to close it ends the game. Keys and the mouse go to the input side first.

The player's input method (Chinese, Japanese, Korean) is off in it while the game has the keys: with it every letter comes as "in the making" and not as its
key. It is on while a box of the menu takes text (F1's search, a row that needs words), and what it has finished goes there.

Another thread of the engine's ends the game when the first one has not come by for half a minute. Windows holds that thread for as long as a menu of the
window is open or somebody holds its title or an edge. So none of the ways to such a menu opens one, and while the window is moved a timer says for the
thread that it goes on.

Its title bar is as dark as Windows' own, or as `dark_title` says; the screen stays on while the game runs unless `keep_awake` is off (`system/comfort.rs`).
Its icon is made from the pictures in the game's folder (`system/icon.rs`).

Before the game's window there may be a small one, while graphics programs are compiled (PC_RENDER.md, "Pipelines before play"). It stays until the game's
is in front.

## The player's things

`src/player/`, for the menu's rows. **Profiles**: `profiles.txt` in the player's folder lists them; the first has its saves where they always were, each
other one in `profiles/<id>`. `XIAOHU_NATIVE_PROFILE` names the one that plays; with more than one, `xiaohu-native.exe` asks before it starts this program and sets it (`profile_pick.rs`). Settings are everybody's. **Saves to share**: a zip in `Saves` beside the game's
program, or one put there; it waits in `import-pending` and is put in place at the next start, before the game asks for saves. What it replaces is zipped
first, nothing that is there is written over, and if a step fails everything is as it was. (Windows gives no folder another name while anybody has a
file in it open, as a virus scanner has new ones for a moment: each step waits up to three seconds for that.) A notice over the picture says how it
went. The game's own settings are in no such zip. **Logs**: the
logs, `settings.ini`, `crashes.log` and `bindings.ini` in a new zip in Xiaohu Native's `logs`, without the player's name in paths.
The last 24 logs stay. `XIAOHU_NATIVE_LOGS_MB=<n>` (off by itself; `apps/start/src/host.rs`): of the older ones no more than have so many MB together; the last four stay however large.

**Trophies** (`achievements.rs`; off until `XIAOHU_NATIVE_TROPHIES=1` or the menu's row): `achievements.txt` in the player's folder, line for line and under
the same lock as Classic's, so the launcher's page reads it and what Classic had counts on (`achievements/kept.rs`). Who is told of what is Classic's too
(`achievements/desk.rs`): in silence until somebody has played 90 s with the file for the first time, nothing when more than three come together, and no
card over a menu, the map, a camera, a cutscene or a load. `XIAOHU_NATIVE_TROPHY_NOTICE`, `_SIZE` (small, normal, large), `_PLACE` (top, top-left, top-right,
left, right), `_VOLUME` (0 to 100); `XIAOHU_NATIVE_TROPHY_SAMPLE=1` shows a few and keeps nothing.

**Photos**: the picture of the game's own camera is taken before anything of ours is laid over it, and goes to `Pictures\Grand Theft Auto VI`
(`screenshot.rs`; the key's pictures show what the window shows). `XIAOHU_NATIVE_PHONE_PHOTOS=1` or the menu's row writes the phone's photos there as well, into
`Phone photos` (`phone_photos.rs`). The phone's photo is taken once its white flash has faded (`engine/photos.rs`; `XIAOHU_NATIVE_PHOTO_FLASH=0`: not).

**Photo Mode** (`scene/photo.rs`; `XIAOHU_NATIVE_PHOTO_MODE=1` or the menu's row "Photo Mode", from the next start; off by itself, and then nothing of it is
in the title and nothing runs). The End key stops the world and frees the camera; End or Esc puts everything back
(`XIAOHU_NATIVE_PHOTO_KEY` names another: end, home, insert, pause, scrolllock, f5, f6, f8, f11; F1 to F4, F9, F10 and F12 are the panels', F5 to F8 the
keyboard's feature hotkeys, F8 and F11 the tools of TrueKeys, so no F key is free in both kinds of controls). It is made of what the bench's scenes are made of:
the title's own script natives on its script thread (`scene/natives.rs`) and one of its script cameras (`scene/camera.rs`), every byte compared first, for
build b99f876b alone; on another build, or beside a scene of the bench, the key says that Photo Mode is not there and the log says why. The world stands
by the time scale at 0 and the wind at 0, never by the title's pause or `PAUSE_CLOCK`. Keys: WASD, Q/E fly (Shift fast, Ctrl slow), mouse or arrows look,
Z/C lean, R/F angle of view, X straight again, T/G hour, V/B weather, H character hidden, U the line with the keys, Enter or the screenshot key a PNG
without our panels into `Pictures\Grand Theft Auto VI`; on a pad the sticks, LT/RT down and up, LB/RB lean, the cross for angle and hour, Y weather, X
character, A picture, B back. While it is open no key, mouse or pad reaches the game (`Host::held_out`). What goes back, and how: the camera to the title's;
time and wind to the title's; the calendar, kept whole when it opens, written back whole when it closes (the clock creeps on at a time scale of 0, about
a second of the game's for each of ours, seen on the bench); everything the title's weather natives
write, kept whole before the first change, written back whole (as Classic's Replay Editor gives the weather back); the character shown again until it is
seen, and only if we hid it. Place, health, wanted level and mission state are never written. It does not open, and closes by itself, while the world
loads, in a cutscene, while the title has its scripts paused (its own menus), with the character dead, while the game saves, behind another window, when
a mission begins or ends, and when the title stops showing our camera three times; it does not open in first-person view or while somebody else's script
camera has the picture (`XIAOHU_NATIVE_PHOTO_CAMERA_CHECK=0` leaves both looks at the cameras out). The camera stays within 60 m of the character. A key
pressed in the game's pause menu is forgotten after 0.7 s: no script tick runs there. Where the script tick stops under an open Photo Mode (the title goes
to its pause menu by itself when its window is left) nothing of ours could close it: after 0.6 s without a tick the keys and pads are the game's again, and
the hour and the weather are written back at once, from the thread that noticed, so that a save made there has the game's own; the first tick afterwards
closes it. After it closes the input is kept 0.3 s more, and as long as the key that closed it is down: the Esc is not the game's.
The game's own interface (radar, weapon, hints) is out of the picture while it is open, J brings it in and takes it out again (`scene/hud.rs`): the
title's second picture, the interface's, is not laid over the world's, and the title's function that runs its list of interface draws (`+0x4FC67A0`, the
one the Replay Editor leaves out; sixteen bytes compared before the detour goes in, before the title runs) returns at once; while nothing is hidden it runs
as it was, and nothing of the title's is written while the game runs. `XIAOHU_NATIVE_PHOTO_TEST` has steps for a run nobody plays (`seconds:step`, parted
by commas; the steps are named above `TEST` in `scene/photo.rs`), also beside a scene of the bench's drive.
After a change of the hour or the weather the world runs for three seconds and stands again: the title fits its exposure to the light by the game's
time, and with time standing a night came out black (seen on the bench, 1 Jan 2027, runs `fable-photo-a1` to `a3`: it opens and closes, flies, keeps
within 60 m, hides the character and shows it again, writes pictures without the game's interface on Series X and Series S, closes by itself with
another window in front; with the shipped build, run `fable-photo-a4`: a night and a noon set from dusk are lit as the game lights them, and hour and
minute are back on closing, the seconds within half a minute, since the title counts them from a clock of its own. The weather keys go by the kinds the
title has: a name that stands for the kind that is (its "sunny" on the bench was one) is passed over. Not seen: a weather that stays and goes back, as
the bench's drive holds the weather itself; any key or the mouse by a hand, as the bench's window is never in front). It opens with the angle of view
the game's own camera had last (`engine/view_angle.rs` keeps it), and X goes back to that.
Not there yet: pictures larger than the window, a pad's combination to open it (F1's "Open now" does). The time
scale is put back to 1: what a script had it at before cannot be asked.

What would replace or delete something says so and does nothing until it is called again with a yes.

## The end

`system/ending.rs`. However the game ends, three things happen in this order: the engine is told that it is put aside (it has a routine for that,
which gets a second), saves on their way go to disk (see "Saves"), gamepads stop shaking. Then the process goes at once, with all threads as they
are. Nothing is taken down, for everything runs until the last moment. A game that begins anew starts the same program with the new arguments.
The player can have it begin again as it is, or with another profile (`system::again`).

If the card stops answering, what is known of it is written down and the game ends (`render/crash.rs`). The game's own reporter of crashes would send
them away; it is kept and never called.

A crash is written down first (`crashes.log`); then the same is done as far as it goes, the saves before all else, and only then the log hears what is
known of it. Another thread does all this and is waited for a few seconds each time, for whoever crashed may hold what is needed; it is there from the
start on, as a new thread comes to nothing while somebody has the lock of Windows' loader. When the game has made no progress for half a minute, a thread of the engine's ends it by a crash on purpose (it writes to address
nought at `+0x23CF683`, or without that routine at `+0x2215C35` or `+0x2215DA9`). Of such a crash the log says how far the card has come with what each
queue was given, and where every thread is, a line to each stack (`xiaohu_native_loader::dump_stacks`).

### A safe start

`XIAOHU_NATIVE_SAFE_START=1` (off by itself; `safe_start.rs`). `last-start.txt` beside `settings.ini` says that the game runs, and a good end takes it
away. After two runs in a row of one version that did not end well the next start asks whether to go once without ray tracing, Ray Reconstruction, frame
generation, Neural Rendering, the water reflections filter, finer hair, mods, the second queue, more detail far away, "60 fps", the four betas that are on by themselves (`docs/F1_MENU.md`) and the switches for memory that are off by themselves. Nothing of that is written into the player's
files: the start after it, and a restart from the menu, are as before. What the card was lost with (`lost-with.txt`, and `lost-sixty.txt` for "60 fps") is turned off at that next start, not in
the safe one. F1 still shows Neural Rendering as the player has it, though it is off for this run. After "No", and after a safe start that ended badly
too, the count begins anew.
`now` in place of `1`: this start is a safe one, without a question. A start that says why it cannot begin does not count.

### Choices being tried

`XIAOHU_NATIVE_TRY_CHOICES=1` (off by itself: nothing is read or written; `settings/tries.rs`). A row of F1 that brings in somebody else's library or changes the
size of the picture can end the game at every start, and who chose it never gets back to the menu. So `choices-tried.txt` beside `settings.ini` has the values with
which a start came into the world and stayed there for 20 seconds without a break. These rows are watched: `upscaler`, `dlss_preset`, `fsr4_int8`, `ray_reconstruction`,
`rr_preset`, `rr_raw`, `frame_generation`, `frame_generator` (XeSS too), `hdr`, `neural_rendering`, `resolution`, `aspect_ratio`, `supersampling` and `upscaler_mode`. Another value
than the one that worked is marked as tried, on the disk, before anybody hears of it: when it is chosen in F1, or at the next start where it counts only from
there on. The mark goes after those 20 seconds and at any good end.

- A mark that is still there at the next start: the values that worked are put back, in `settings.ini` too, and a notice in the game names the rows once. Only
  what was new goes back. The same choice made again is a new one.
- Where no start has worked yet (the first with this switch) one bad end changes nothing. After two in a row the upscaler is off, the other libraries' rows
  are at their default, and the size of the picture stays as it is.
- Live choices count as working only once a start has begun with them: Ray Reconstruction, for one, leaves the engine's own filters out only from the start on.
  Frame generation has to have made pictures in the second before; else the next start tries it again.
- The upscalers' libraries are looked for at every start, whatever is chosen. If the game ends just there, they stay out with this version (the engine's own
  upscaler draws) until an upscaler is chosen in F1; that counts from the next start on. Where the player's own FSR (`fsr4_int8`) was new, that goes instead.
- Any bad end while the mark stands counts, for nobody can tell them apart: the Task Manager, a power cut, a lost card. Not a crash in a mod's own code: mods
  have a question of their own at the next start (`docs/MODS.md`). A row that a variable holds ("60 fps", a line of the launcher's) is neither marked nor put
  back, and a file that cannot be written is left as it is.
- In a safe start all of this rests. Ray tracing is not watched: what the card was lost with has `lost-with.txt`.

## Threads

`system/threads.rs`. The engine lays its threads out for fourteen processors of the console. Here Windows says where they run; only their importance is
passed on, a little lower where there are few processors, and never below "below normal": what asks for "idle", as the thread that loads the streamed
world does, would wait for seconds behind other programs and the driver's compiler (`XIAOHU_NATIVE_TITLE_PRIORITIES=0`: as it asks). What the engine's arithmetic counts on is kept on every thread: numbers next to nothing are
nothing. The process asks for waits as short as a millisecond, for its own pixels, and for full speed behind other windows. With `record_side` the
engine's threads that record and send the drawing are as important as those of its jobs.

`system/cores.rs`. A processor may be made of pieces with a cache each (a Ryzen 9's two chiplets), and Windows spreads the threads over all of them. The
menu's row `cores` (`XIAOHU_NATIVE_CORES=ccd`; `free`, the default: Windows decides) keeps the process to one piece, that with the largest cache, the first where they are
alike: a wish with `SetProcessDefaultCpuSets`, not a mask, taken back at once when the row is off. The threads that make pipelines and read files are
excepted. It is offered where two pieces have six cores or more. Nothing of the kind happens by itself: on processors of the same kind some players
had fewer long frames with it, others more.

`system/priority.rs` (after pull request 30). The process's priority class, `XIAOHU_NATIVE_PROCESS_PRIORITY`, off by itself: `auto` is above normal on a PC
with 16 processors or more, while the game's window is in front and once the world is drawn (before that the threads that make pipelines fill every
processor, and raised they would stand before a voice chat or a recorder); `1` or `above` is above normal and `high` the high class, from the first frame
shown and on any PC; there is no word for realtime. Only a process at the normal class is raised, so one the launcher put behind everything, or whose class
the player chose, stays. The class is looked at once a second from the frame that is shown: put back when Windows gave it back to normal (60 times, then it is
left), lowered when `auto` no longer wants it. It is the part `process_priority`: `XIAOHU_NATIVE_PC_PARTS=process_priority,nothing:600` has it take turns
in one run, as `auto` without the count of processors where no word names a class, and the class is normal while it is held off. Not measured in this
engine. Classic's `XIAOHU_PROCESS_PRIORITY` had, on 16 processors beside 14 busy programs, one frame in a hundred over 28 ms with the class kept against 78
without, the longest 33 against 219; beside nothing else a raised class has nothing to go before.
What is on by itself with twelve processors or fewer ("Less work for the processor" above) is chosen once, when the engine is put in place. So on two pieces
of six cores (a Ryzen 9 5900X, 7900X, 9900X) the row counts fully from the start after it: set there, the game begins with twelve processors and everything
for few of them; changed in play it has twelve and the rules for twenty-four, thirteen workers that look on for jobs as high as ever among them, and the
log says so ("threads: the game began with 24 processors and has 12 now"). With two pieces of eight nothing changes sides.

On a processor with two pieces or more that have a cache each, the log says with its lines of every few seconds which pieces there are and which of them
Windows rests ("parked"), when the frames begin and whenever that changes, twelve times at the most (`system/cores/parked.rs`): "threads: the processor has
2 pieces with a cache each: 96 MiB with processors 0 to 15 (0 of 16 parked), 32 MiB with processors 16 to 31 (16 of 16 parked); Windows rests 1 of them
now; ..". For a game it knows, Windows is said to rest one piece of a Ryzen 9 with the large cache on one of them (7900X3D, 7950X3D, 9900X3D, 9950X3D) and of
a 9900X and 9950X; whether it takes this program for one, only such a line can tell. Where a piece rests, the game is on one already; where none does and the
row is off, its threads are on all of them, and on a 7950X3D first on the piece with the small cache (reckoned: outside of games AMD's driver is said to
have Windows prefer the cores with the higher clock).

`XIAOHU_NATIVE_PC_BEHIND_ELSEWHERE=1` (off by itself; nobody has measured it): the threads that make pipelines and read files keep to the pieces that are not
the game's, where without it they may be anywhere, the game's piece too. Meant beside the row `cores`. A wish like the row's: where Windows rests those
pieces it puts the threads elsewhere. The log says "threads: what works behind the game .. keeps to the N processors that are not of the game's piece".

`XIAOHU_NATIVE_HYBRID_CORES` (Windows only, requires at least 6 fast physical cores and 4 slow threads): soft `SetThreadSelectedCpuSets`
placement for hybrid processors (2-tier P+E and 3-tier P+E+LPE). Keeps the game's main tick thread, draw thread, list-submission threads (`runs`,
`pc-landed`, `pc-mapping`), scribes, and long recording jobs (`>= 3 ms`, unless `XIAOHU_NATIVE_PC_FAST_CORES=0`) on the fast cores, while steering
background file reading/decompression, texture staging, background pipeline compilation/prefetch, D3D background compiler threads (unless
`XIAOHU_NATIVE_DRIVER_THREADS=0`), and separated Opus packet decoding (unless `XIAOHU_NATIVE_SOUND_APART=0`) to the slow cores. Foreground waits
(`Turn::Now` and `Turn::LeftOut` pipelines, plus `render/lend.rs`) clear the slow-core wish until the wait ends; short recording jobs and the engine's
job workers stay free across all cores.

`XIAOHU_NATIVE_INTEL_TRY`: unset = **on by itself** on Windows Intel hybrid processors (`GenuineIntel` with fast and slow cores, `fast < usable`,
not on Wine/Proton), off everywhere else (AMD, Intel with all-alike cores such as i5-12400 or i9-10850K, Wine/Proton); `=0` turns all pieces off;
`=1` turns it on anywhere. Turns on `XIAOHU_NATIVE_HYBRID_CORES` and `XIAOHU_NATIVE_SUBRENDER_BY_FAST` together (`XIAOHU_NATIVE_DRIVER_EFFICIENCY` is now on by itself on all Windows PCs, off on Wine)
(any individual switch set to `=0` overrides that piece; `XIAOHU_NATIVE_FEW_BY_FAST` stays opt-in alone because dividing fast threads by 2 cuts 8-P-core
Arrow Lake recording threads from 8 to 6 and forces `SLEEP_AT_ONCE` despite E-cores). Protected by `safe_start` (`WITHOUT`) and a 5-minute probation
safety net (`runs-beside.txt` / `lost-intel.txt`): if a run ends badly, hangs, or loses the card within its first 5 minutes, it stays off for this
version and logs/notifies in F1.

`XIAOHU_NATIVE_SECOND_QUEUE_SIX_CORES` (unset/`1`/`all`: any processor with 6+ fast physical cores and 12+ usable threads, such as i5-12400/13400F/14600K,
Core Ultra 5 245K, Core Ultra 7 285H, Ryzen 5 5600/7600; `hybrid`: 6+ fast cores with slow cores beside alone; `0`: off): lets six-fast-core processors use the
title's async compute queue (`engine/parts.rs`).

`XIAOHU_NATIVE_SECOND_QUEUE_CPU_GUARD` (unset: on by itself only for processors admitted by `XIAOHU_NATIVE_SECOND_QUEUE_SIX_CORES`, leaving 8+ fast-core
processors untouched; `0`: off; `1`: force on): live CPU-limit guard in `engine/threads_async.rs` that steps async compute back to the graphics queue when
recording finishes late, with widened hysteresis (`5.0 ms` Reflex hold / `7.0 ms` rest) and latching after repeated re-trips.

## The network

`system/network.rs`. None. What the game would send are reports about crashes and about how it is played. Sockets, connections and requests answer with an
error; names are answered only as far as this computer knows them by itself.

## Layouts of textures

`system/layouts.rs`. The textures in the game's files, and those its processor writes, lie in the order they were made in. The engine asks a library
for that order: which one, how large, where each level begins. That is arithmetic about the game's data (`xiaohu_native_formats::texture`), answered in the form
the engine reads. The card's own textures have nothing to do with it.

It goes both ways: the game lays rows into a texture (`laid_out`), and takes a level out of one (`taken_out`). It does that when the card has worked out
where the water of a river goes, for whatever swims in it: 64 by 64 texels at a time. (Until 12-23 it was told that there was no such function, and what
swims in a river heard of no current.) The four questions it was never seen to ask have no answer yet; the log says which one if it does.

## Films

`system/movies.rs`. A library that comes with the game plays them. It is the processor's code alone. It is mapped beside the program and gets what it
asks for from Windows, its memory from the engine's heap, and its threads from us.

`skip_intro` has the first film of a run, the one before the menu, end as it begins, and with `all` the menu's moving pictures too (`system/skip.rs`). No other: the
televisions of a saved game open theirs before the world is drawn, and stayed green where those were left out. `skip_start` presses A until the world is there.

## Input

`crates/xiaohu-native-input`. Ten functions of the engine's, one level above the console's library, are ours: they give it one pad, which all pads, keys and
the mouse are together, and the keyboard, all read once as a frame begins. Pads come through XInput, Sony's directly (triggers, light bar, touch pad,
feel). A report to one of those that did not go out is sent again: it may be the one that stops the motors. Keys and mouse follow `bindings.ini`; where
the game can take them as they are (the camera, menus, the map, driving), it gets them so.

What the player wrote into `bindings.ini` is theirs. A line that is not understood is left out by itself, and the panel (F1) says which. A file that
cannot be read is played without, never written to, and counts as soon as it can be. Another text takes its place only as a whole and once it is on
disk. "All as it was in the beginning" keeps what was there as `bindings.ini.old`.

The library for Xbox pads is Windows' own. A wrapper such as x360ce 3 is an `xinput1_4.dll` beside `nxiaohu.exe`: where one lies there it is used in place
of Windows', as up to 4.1.2, and `play.log` says so. It is a program of somebody else's that then runs in the game; `XIAOHU_NATIVE_XINPUT_BESIDE=0` leaves it
alone. Only a 64 bit file of exactly this name counts. VISE's file of the same name is refused, and where the file cannot be used Windows' own is taken.

`XIAOHU_NATIVE_STICKS=1` (off by itself) lets the player set how a controller answers: each stick's dead zone, sensitivity and curve, and a dead zone for both
triggers, as Classic's Controller page does (`sticks.rs`; rows in F1 > Controls > Controller, kept in `controls.ini`). Only what the game gets is shaped, before
the camera's foretelling reads it; the game's own dead zone comes on top. At the usual values a reading passes bit for bit.

### External controls

A library in this process that brings its own keyboard and mouse is found by itself at the start (none is loaded by us). `XIAOHU_NATIVE_PC_CONTROLS=external`, set before the start, is for
one that is not: a mod that comes later, or a program beside the game. It wins over `XIAOHU_NATIVE_MNK` and over the choice in F1, which still shows the kept
one. TrueKeys, Xiaohu Native's own controls, the keys as a pad, raw mouse input, the mouse's camera and the key pictures stay off then, and Frame Warp has no
turning of the camera to go by. The engine's keyboard, F1 and the other panels, and controllers stay as they are; if F1 keeps controllers off, choose
Auto there first.

It loads nothing. If nobody has the keyboard and the mouse then, take the variable away and start again. The log says `input: external keyboard and
mouse`.

## Sound

`crates/xiaohu-native-sound`. The engine mixes on the processor and plays through Windows by itself. Three things it had left to hardware are ours, on three
threads at the mixer's importance: its waves (XMA2), its streams (Opus), its reverb. The mixer never waits for a decoder; when a voice is about to fall
silent it decodes a frame itself. Every ten seconds the log says how many voices began, and how often something was late.
`XIAOHU_NATIVE_OPUS_FAST=1` (off by itself) does the last step of the Opus decoder eight numbers at a time (`xiaohu-native-opus/src/inverse.c`); the samples are the same but for the
last bits of a float.

Is Windows' usual output a DualSense on a cable, its grips shake with the game's sound; the log says so, and `XIAOHU_NATIVE_SOUND_NOT_ON_PAD=1` (off by itself)
takes another output in its place.
`XIAOHU_NATIVE_SOUND_QUIET_COUNT=1` (off by itself, log only, no skipping) appends to the `sound:` line how many decoded Opus packets a second came out silent (below 16-bit LSB) or under -60 dB.
The engine plays on the output Windows names, if that has spatial sound (`endpoint.rs`). If it has none, or another program has it for itself, the others
are tried, each also in plain stereo. The engine looks again only when Windows reports another output, so somebody here tells it to, every two seconds
while there is no sound at all, and when the right output can be had again.
`XIAOHU_NATIVE_SOUND_BACK=1` (off by itself, not heard with a wireless headset yet) does that also for an output that was left because it had no spatial sound
for a moment, and compares once, two seconds after each beginning, whether Windows still names the same output: the engine passes over such a report while it
is beginning one.
How many loudspeakers there are the engine asks Windows itself, and picks its layout by that. The log says both ("Windows mixes for … channels").
On headphones it takes two channels or eight, so an output that says it is headphones and is set to 5.1 (some sound cards) counts as loudspeakers.

## What nobody has

`system/absent.rs`. A few functions the program names and never needs, or only for tools and reports: the console's library for requests over the
network, AMD's for its upscaler on the console, the console's memory by its pages. Each has a stand-in that answers with an error, and the log says
once which was called:

    the game calls <name>, which there is none of

## Memory written after it was given back

`XIAOHU_NATIVE_PC_HEAP_CHECK=1` (`system/heap_check.rs`) sets a trap for a mistake that shows only much later, elsewhere: blocks the game gives back to its main
heap are filled with a pattern and kept for a while. One that is not as it was filled when its time is over was written to by somebody who had no
business there any more; the log says what was written, when, and who had given the block back. It costs some speed.

`XIAOHU_NATIVE_PC_HEAP_CHECK=2` (`system/heap_watch.rs`) is the other trap, one that changes nothing of what the game does: it writes down who took each small
block of the heaps and who gave it back, and looks at a block whenever it changes hands. A free block's first word says where the next free one is; a
single write into a block that was given back therefore breaks the list, and what crashes is whoever comes two blocks later. The watch tells a block
that was written to after it had been given back, one that is given back twice and one that is handed out twice, each with everybody who had to do with
it (`+…` in the game, `ours+…` in our library) and with the block before it. (It found what "Memory the card is shown where it lies" tells: a block that two
threads had though nobody had given it back.) It is for the mistakes that need the memory to be used again at once, which the first trap prevents.
When the program crashes, the report shows the words the registers point at (addresses in the program by their place, which names an object's class),
and with this trap whose the memory is.

## What the launcher reads

When a session has ended, the player's launcher goes through its log and shows which version ran, as which console, how fast it was, where it was held up
and whether the card was lost. It looks for the words of the programs it was made for, so some lines are there for it (`src/session.rs`): the console,
the folder of the saves, the sum of the program's file, the settings and the driver's room for programs at the start, each without a time in front; and
every five seconds how long frames took, how many draws they had and how much of the card's memory is in use, under the name `xiaohu_native_gpu::host`. Their words
have to stay as they are. Everything else in the log says it in its own.

## Checks

| | |
|---|---|
| Unit tests | All: `cargo test --release --locked -p xiaohu-native-pc --lib -- --test-threads=1` (some measure time or the processor's work, and fail now and then beside others or on a busy PC). Parts: `cargo test -p xiaohu-native-pc --lib system::`, `settings::`, `engine::`, `start::`; `cargo test -p xiaohu-native-input -p xiaohu-native-sound` |
| Input's places against the exe | `XIAOHU_NATIVE_TEST_PROGRAM=<exe>`, `cargo test -p xiaohu-native-input program_tests -- --ignored` |
| The table against the exe | `XIAOHU_NATIVE_TEST_PROGRAM=<exe>`, `--ignored the_table_is_the_programs` |
| The program made from the exe | the same, `--ignored the_games_exe_becomes` |
| The saves' files | `XIAOHU_NATIVE_TEST_SAVES=<a copy of a configuration's folder>`, `--ignored the_saves_there_are` |
| The imports against the exe | `XIAOHU_NATIVE_TEST_PROGRAM=<exe>`, `--ignored the_program_asks_for` |
| Descriptors against the engine's own function | the same, `--ignored the_engine_reads_a_word` |
| Every file of the game's | `XIAOHU_NATIVE_TEST_GAME=<its folder>`, `--ignored the_games_own_files` |
| Textures kept by earlier versions | also `XIAOHU_NATIVE_TEST_UNPACKED=<cache>/dstorage`, `--ignored earlier_versions_kept` |
| What is in the program | `cargo tree -p xiaohu-native-maker`: no `xiaohu-native-gpu`, `xiaohu-native-hle`, `xiaohu-native-shader` |
| In the game | `build_own.sh <branch> <tag>`, `render_run.ps1 -Own -More 'XIAOHU_NATIVE_PC_HEAP_CHECK=1'`, on a copy of the saves |

## A build that knows how it is played

The compiler can lay out and inline a program by what really runs often (profile-guided optimization). That takes two builds of `xiaohu_native.dll`:

1. One that counts: `XIAOHU_NATIVE_PROFILE_TRAIN=1`, `-Cprofile-generate` in `RUSTFLAGS` and `--target x86_64-pc-windows-msvc` (so that build scripts do not
   count). It is slower. Whoever plays it gets `profile/play-<process>.profraw` in Xiaohu Native's folder, written once a minute and at the end
   (`system/training.rs`).
2. `llvm-profdata merge` makes one `.profdata` of those files (`rustup component add llvm-tools`), and `-Cprofile-use=<file>` builds with it.

What was counted fits the source it was counted with. A function that changed since is built as without it; after larger changes somebody plays again.
