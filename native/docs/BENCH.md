# The bench: this engine against Classic

Both engines take the same line, `XIAOHU_TEST_SCENE=city-day,seat=foot,for=150`, and do the same with it: load the save, put the player on a road,
hold the clock and the weather, wait until the place is there, say `test scene: READY`, and move the player along the road by the clock, so that a slow
run is at the same place at the same second as a fast one. `test drive: END` is the end. The code of the way, the scenes and the sky is Classic's own
(`apps/xiaohu/src/test_drive/{course,route,scenes,sky}.rs`), taken in by path; `crates/xiaohu-native-pc/src/test_drive` has only what asks this
engine's title. So **the `native/` folder does not compile without `apps/xiaohu/src/test_drive` beside it.**

| Switch | What it does |
|---|---|
| `XIAOHU_TEST_SCENE=<name>,seat=foot[,name=value..]` | the scene: `parking`, `city-day`, `city-night`, `rain`, `bridge`, `forest`, and Classic's fields after it (`route`, `speed`, `for`, `stand`, `after`, `time`, `weather`, `clock`, `heading`, `start`, `wanted`: 1 to 5 stars behind the way's end, for a gunfight at one place, after `peace` seconds there, 45, to hold it against), and two of this engine's own: `look=ahead` (off by itself: the camera is put behind the player again once behind every bend of more than 3 degrees, so on the stretches between it looks where they go; each time is a cut to the title, after which nothing rests for two seconds, and the log says `test drive: the camera is put behind the player` with their number; without it the camera keeps the heading of the first stretch, looks across the way wherever that goes elsewhere, and every frame brings 3 to 5 % of the picture in at one edge, so that what rests while the view does not turn hardly ever rests: `the light the rays gather: ... shown again in 0`, `the reflections:` the same. A way with it is another way: hold its numbers only against runs with it) and `speed` from 1 m/s, a walk (Classic: from 5). On foot only; cars, weapons and slow motion are refused. Refused without `XIAOHU_NATIVE_DATA_DIR` and `XIAOHU_NATIVE_INPUT_SCRIPT`. **No save of the game is written or deleted in such a run** |
| `XIAOHU_NATIVE_BENCH_PART=<0.2 to 1>` | with a scene: how much of the output's width and height is drawn for DLSS or FSR, any number |
| `XIAOHU_NATIVE_BENCH_DRIVING=<1 to 80>` | with a scene and `XIAOHU_NATIVE_TEXTURES_AT_SPEED`: the rule for textures at speed sees a car of so many m/s, for the bench has none; set the scene's `speed` to the same |
| `XIAOHU_NATIVE_LOG_FRAME_TIMES=1` | the frame lines below without a scene (a scene has them by itself) |
| `XIAOHU_NATIVE_CAPTURE=<folder>` | a file `now` moved into the folder asks for the window's picture: `frame-<n>.png` there |

Lines in Classic's form, beside this engine's own, every five seconds:

    ... INFO xiaohu_native::host: title present intervals: frame_us=[20123, 19876, ...]
    ... INFO xiaohu_native::host: 49.8 fps, 20.1 ms/frame (the native engine), 4028 draws/frame; pipelines asked for and not there yet (0 being made)
    ... INFO xiaohu_native::host: hitch: frame 4191 took 142.8 ms (1/200)

As in Classic a frame goes from one return of the present to the next, the list has all frames of the five seconds, and the rate and the draws are those
of the last second before the line.

## The size drawn

Classic draws in steps of 16 pixels, this engine in steps of 8, each side for itself. The same scale is therefore **not** the same size. 1113x626, what a
calculator says of 0.58, is drawn by neither.

| Output | Classic `XIAOHU_UPSCALER_SCALE` | Native `XIAOHU_NATIVE_BENCH_PART` | Both draw |
|---|---|---|---|
| 1920x1080 | 0.58 | **0.5813** (with 0.58 it would be 1112x624) | 1120x624 |
| 1920x1080 | 0.6667 | 0.6667 | 1280x720 |
| 3840x2160 | 0.6667 | 0.6667 | 2560x1440 |
| 2560x1440 | 1.0 | 1.0 | 2560x1440 |

Both say it in the log when DLSS is made: `DLSS: feature made render=1120x624 output=1920x1080` and `DLSS: made for [1120, 624] to [1920, 1080]`.

## Running it

`E:\vt\post\native\run-native.ps1` (`-Setup <build>` once a build, then runs), `E:\vt\post\native\cmp.ps1` (Classic, Native, Native, Classic at one place, read out),
`E:\vt\post\native\cmpread.py` (the reader). Everything this engine writes there is under `E:\vt\native-run`.

## Comparing settings

(After pull request 23 by JuanFrancisco-Mateo. **Not run against the game yet, by them or by us**: its tests and `-DryRun` pass, a real
run is still owed. Until one is done, take its first table as a trial of the script, not as numbers.)

`scripts\bench-settings.ps1` runs Native once per configuration of a manifest and reads the same numbers out of every run, so
that two settings (60 fps on and off, the DLSS presets, the rows of the F1 menu) can be put side by side at one place.

    pwsh -NoProfile -File scripts\bench-settings.ps1 -Config scripts\bench-settings.example.json [-Scene <name>] [-DryRun]

The manifest is a JSON list of `{ "name", "env", "ini" }`: `env` are the variables Native gets for that run (the
`XIAOHU_NATIVE_*` ones), `ini` are rows of a settings file, e.g. `{ "file": "7952987A/settings.ini", "key": "tree_quality",
"value": "low" }`. The file is an `.ini` inside Native's data folder, `%LOCALAPPDATA%\victory\data-native`, named from there:
a full path, or one that leaves the folder, is refused, so that a manifest from somebody else cannot write anywhere else. The
scene is `XIAOHU_TEST_SCENE` (default `city-day,seat=foot,for=150`).

For each configuration: every file it touches is kept as its exact bytes, with a copy beside it (`<file>.before-bench`), and put
back afterwards, whatever happens; a run that was cut short finds the copy at the next start and puts it back first. **These are
the player's own settings files**, changed for the length of a run: do not play meanwhile. Native is started with
`target\native\xiaohu-native.exe run "<game exe>" --execute`, with the scene and an input script that presses A while the menu
shows; the game's own window is brought to the front and gets SPACE while the profile screen is up (it asks for the keyboard,
the pad does not pass it), so leave the keyboard alone until the drive begins. Only programs this run started are ever ended,
and the script refuses to run while the game is open. The game's folder comes from `-GameDir`, else from `game_dir.txt` of this
folder. The start is a short form of the launcher's (nothing of its Settings page, no folder of FSR or XeSS): compare the rows
of one table with each other, not with a game started from the launcher.

What it reads, from `test scene: READY` to the end of the drive, in the 5-second lines of `render::frames` and `host`: the mean
of the windows' fps, the median / p95 / p99 of their ms a frame (nearest rank), the mean draws/frame, the highest card memory in
use, and how many lines say `hitch: frame ... took ... ms`. The result is a table on the console and one CSV row per
configuration in `bench-results\<UTC>\results.csv`; `-DryRun` prints what each configuration would change and launch. A row
is `ok` only when its run reached `test scene: READY` and ended; a run left in the menu has the menu's numbers and is `no scene`.

`scripts\bench-settings.example.json` holds the default and the six groups of rows tagged UNTESTED in `F1_MENU.md` (shadows,
water, textures and LOD, volumetrics, light, the rest), each group with every one of its rows at its cheapest value.
`scripts\tests\bench-settings.ps1` tests the manifest, the rows and the reader of the log without starting anything.

## What is not the same, whatever is set

- **Draws** are counted where each engine hands them to the card. They say how full a place was within one engine, and nothing between the two; so nothing
  is evened out by them across the engines.
- **People and cars** come as the title likes: like runs lie apart by them. That is what the two runs of each engine are for.
- **The window**: Classic makes a swap chain as large as the screen and stretches the picture into it itself; this engine gives a borderless window the
  picture's own size and Windows stretches it. Both cover the screen.
- **What only one of them has**: Classic holds ray-traced reflections calm (`XIAOHU_REFL_CALM`, about a millisecond) and fills holes in the traced light; this
  engine samples slanted surfaces 16 times (`XIAOHU_NATIVE_ANISO`). `cmp.ps1` switches the first and the last off and leaves the filling, for which there is
  no switch that keeps Classic's picture. `-Shipped` leaves all as players get it.
- **Shaders**: Classic runs its replaced programs, this engine those of its pack.
- **The card's time**: this engine says it in every run (`the card worked N ms for a frame`), from the beginning and end of each list on the graphics queue. Classic
  says only how busy the card was; its milliseconds need `XIAOHU_CARD_TIMES`, which costs time itself. With `-CardTimes` both name what took it.
