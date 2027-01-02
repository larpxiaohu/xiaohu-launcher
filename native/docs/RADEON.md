# What a Radeon's programs have that no other card's have

Everything here is on by itself for AMD's cards and does nothing for any other: `emit::radeon()` is asked first, everywhere. NVIDIA's and Intel's
programs are byte for byte what they are without this file. (To see it again: `crates/xiaohu-native-pack/tests/forms.rs`, once before and once after.)

## Groups, each with a switch
`0`, `off`, `false` or `no` turns one off, `1` and the like on. All but `TEST`, `NO_BOXES`, `PEOPLE`, `KILLS_GO_ON` and `QUICK` are on everywhere: they are what Radeons run with in our classic engine. What is
otherwise stands in the word for the kind of card (`amd-64-later-other4`), so the pack is made again with it.

| Switch `XIAOHU_NATIVE_RADEON_...` | What | Where |
|---|---|---|
| `CURES` | Against lost cards and wrong pictures, below | |
| `JOINS` | The pass that starts the probes' rays: values worked out in several branches once, joins inside one another. Without it 2 KB of memory a lane | `emit/bitcode/opt/{place,nests}.rs` |
| `TAILS` | Inside loops, a join entered from the side copied for each way in: fewer registers | `emit/bitcode/opt/tails.rs` |
| `MESH` | A mesh program writes each output in one place: 1 KB of the group's memory for 15 to 30 | `emit/bitcode/mesh_once.rs` |
| `WRAPS` | The check of an address that wraps as one maximum | `emit/bitcode/opt/lean/forms.rs` |
| `WAVES` | RX 9000 alone: waves of 64 lanes for 23 compute programs | `emit/radeon.rs` |
| `OWN` | The probes' light and the mask of the reflections, by hand for a Radeon | `pack/build_radeon.rs` |
| `LONGER` | The converter's where the program by hand is longer in a Radeon's code | `pack/src/radeon.rs` |
| `QUICK` (on with an RX 9000, off with the others) | Seven compute programs by hand of the Coroq contributors: the sky, the reflections over the frames, the filter of the sun's shadows, the light of the frames before, and which groups of triangles are drawn (three). Below | `shaders/radeon`, `pack/src/radeon.rs`, `quick` |
| `TEST` (off) | What no Radeon has run: four more programs with rays by the converter, and the light of the frames before by hand | `pack/src/radeon.rs` |
| `NO_BOXES` (off) | The rays of the programs by hand are told that there are only triangles (`RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES`), as the converter's always are: 53 of the 64 looked for boxes, too. Needs `CURES`; `TEST` goes before it for its four | `pack/build_radeon.rs`, `boxless` |
| `PEOPLE` (off) | RX 7000 and 9000: in `dd24ff46af3ae6ee` (how people's bodies moved, with rays) a test made twice is made once. AMD's compiler for the RX 7000 is reported to take the wrong side of the second | `emit/bitcode/opt/people.rs` |
| `KILLS_GO_ON` (on with an RX 9000, off with an RX 7000) | Killed lanes of a pixel program go on to its end, but for the seven programs cards were lost over. Off, they leave at the kill as on an RX 6000. An RX 9060 XT ran 36,000 frames with it on | `emit/radeon.rs`, `kills_go_on` |

## The quick programs (`shaders/radeon`)
They take their views from the registers the translation has them in, which the `.tabled` beside each lists (`shaders/replace/README.md` has its lines). Where the
translation shows something else at one of them, the translation runs. `asks unordered` is a view the translation takes out of its table's list, for it writes to one
of two there; the program has both at registers. Four have other registers than in Coroq's text, and two of those differ in more:
- `191ecaed66eea3b1` reads the column of a tile from 9 bits, as all programs here write it. With 8 the sun's light comes in stripes.
- `71883e40620a567a` keeps what its group looks at in 64 places. That is enough while two pixels or more share a reflection; with one for each
  ("Global illumination quality" at Ultra) 144 are wanted, and there each pixel reads its own.

On an RX 9060 XT (driver 32.0.32031.5009, Ryzen 5 9600X, an output of 2560x1440), over the same 2,445 frames of a fixed way through the city, twice each, in turns:

| | Frames a second | 1 % low | 0.1 % low |
|---|---|---|---|
| Without | 62.5, 62.5 | 37.3, 38.0 | 32.9, 34.6 |
| With | 64.1, 64.0 | 38.1, 38.0 | 34.6, 35.3 |

The mean gains 2.5 %; the lows are within what two runs differ by. No other card has been tried.

## The cures
- No ray with an infinity or a NaN in it, without a direction, or that ends before it begins, reaches the card: `emit_ray_sound` in `emit/rayquery.rs` for the converter's,
  `shaders/replace/careful_rays.hlsli` for those by hand.
- `3592426e3e9142d8` is always the converter's: by hand its last loop goes on for as long as a ray has candidates.
- In every pixel program the killed lanes leave at the kill on an RX 6000 and 7000. (With `KILLS_GO_ON` the glass and six more still do: `LEAVING` in `emit/mod.rs`, three in `emit/radeon.rs`.)
- The rain says that its places in the heap differ between lanes (`emit/radeon.rs`), and on an RX 6000 so does the program that cuts out decals (`DECALS_CUT` in
  `emit/shader.rs`). Not on the later cards: there that brought the driver down (NOTICE#04). It is no fault to leave it out: the pack shows that all its lanes
  go through the decals by one count, and take the same place at each.
- A lane at a loop's limit takes the loop's own way out (`emit/lower/radeon.rs`).
- RX 9000: a scalar read through a root view, which has no end for the card, is held to where a buffer can be (there too). So is a computed row of a constant buffer, and a
  half is widened without a mask (two faults of the compiler, below).
- An instance left out of a scene for rays has no mask, and none lies flat in the world (`shaders/rays.hlsl` with `RADEON`).
- A walk along a ray by hand ends after 65,536 hits where the title lets it go on for 4,294,967,295 (six programs).

## Around the programs
- `XIAOHU_NATIVE_ANY_CARD=1` lets a Radeon in. `XIAOHU_NATIVE_SMALL_CARD=1` lets one be named with `XIAOHU_NATIVE_ADAPTER` that has less than 2 GB of its own
  beside a real one: for our own tries on the one in a processor, in no player's file.
- NVIDIA's libraries are not looked for with a Radeon, and the places of samplers are not asked for (`render/sampler_places.rs`;
  `XIAOHU_NATIVE_SAMPLER_PLACES=1` asks all the same).
- One inside a processor counts as a card with half the PC's memory, 8 GB at the most.

## In the renderer
What the renderer does otherwise on a Radeon, whatever pack it has. Each has a switch, on by itself: `0` turns it off. All are after our classic engine;
none has been seen on a card with this renderer yet.

| Switch `XIAOHU_NATIVE_RADEON_...` | What | Where |
|---|---|---|
| `NEIGHBOURS` | With rays: a structure built where one given back began stays in the list of places when a piece is dealt out over the old one's end. Without it the thing is missing from reflections until it is built again. (`1` turns it on for another maker's card, too.) | `render/rays.rs`, `piece` |
| `KEEPS_HEAPS` | Under Windows: heaps with nothing in them stay, and what showed them goes on showing them until their places are dealt out again. Only as many go back as bring 896 MiB of the card's memory free (short of memory is one below 768), or all but 48 MiB when Windows refused somebody memory lately | `render/space.rs`, `heaps_go` |
| `CABLES` | RX 7000 under Windows: the cables' mesh pipeline without conservative rasterization. Lines far away get a little thinner | `render/pipelines.rs`, `not_conservative` |
| `PLANTS` | RX 7000 under Windows: each draw of the plants a car throws up in the fields waits for those before it | `render/recorder.rs`, `in_turn` |
| `COMPILER_GUARD` | Under Windows: a crash in AMD's compiler in play costs the pipeline and a thread, not the game. The pipeline is left out from then on and tried once more, alone, before the next play. After five such crashes, or when another thread is at one pipeline for two minutes after one, the saves are written, a message says why, and the game ends; what was in hand then is tried alone, too. The driver gets pipelines from the threads for them alone in play, so it is not woken by a program of ours either | `render/parked.rs` |
| `UNBOUND` (off) | What stands for bytes nobody bound has memory as far as 32 bits reach, one tile of noughts over and over, and another for what is written there. It goes before `RX9000_NOTHING`. No Radeon has run it | `render/unbound.rs` |
| `BROKEN_POINTS` | With rays: corners that are no numbers yet, because their file is still loading, lie at one point and not nowhere | `shaders/rays.hlsl`, `corners` |
| `UNBUILT` | Under Windows, with rays: a pass that names a structure the engine has not had built yet is left out, and does not run over the one with nothing in it. A few while a world loads | `render/structures.rs`, `asks_too_early` |
| `GATHERS` | Under Windows, with rays and without them (`RADEON_RAYS_OFF.md`): the two programs that gather light along rays wait for all that was written before them, and what follows waits for them | `render/recorder.rs`, `gathers` |
| `KEPT` | Under Windows, in the first setup: a process of its own has the driver make its files for finished code, and when all is compiled another one has it make all once more, which finds what the driver has not kept (`driver-kept.txt` beside the pipelines; the exit code 0x80000b5e is no crash) | `render/prepare.rs`, `Proof` |
| `FILES_WATCH` (off) | Under Windows: AMD's driver keeps the code the card runs in files of its own (`AMD\DxcCache\<the program's name ...>.parc`), and nothing of ours was bound to them. When all is made, how many bytes it has there for this program is written down (`amds-files-<number>.bin` beside the pipelines). A start that finds less than half of it (Adrenalin's "Reset Shader Cache") takes no pipeline for finished, before play: all are asked for once more, and only what is gone is compiled. Twice for one driver at the most. Without it six slow pipelines in play find that out, it is mended at the start after, and once for a driver (`finished.rs`). No Radeon has run it | `render/amds_files.rs` |
| `BUILDS` (`<n>`, off) | With rays: at most so many structures are built beside each other, on any Radeon. An RX 6000 has 4 by itself, later cards no limit | `render/rays.rs`, `builds_at_once` |
| `CARRY_QUEUE` (`1` or `2`, off) | Where the processor cannot write the card's memory in place (Windows 10, no Resizable BAR; the log warns of it): what it writes is copied by a queue of our own that computes (`1`) or draws (`2`), not by one that only copies. Expected to help where the driver keeps `UPLOAD` memory in the card's (AMD's guide for Smart Access Memory), and to cost where it does not. No Radeon has run it; any card takes it. To try it where the processor can write in place: with `XIAOHU_NATIVE_PC_RENDER_GPU_UPLOAD=0` | `render/carry.rs`, `By` |
| `HOLD_FREED` | Under Windows, with rays: freed bottom-level structures wait until every living top-level scene has rebuilt (and empty scenes whose top-level structure still holds instances are rebuilt to empty). `0` turns it off, `1` turns it on for any card | `render/rays.rs`, `render/hooks_rays.rs` |
| `SINGLE_TARGET` (off) | Under Windows: the G-buffer's single-target form (the meshlet flush's) is compiled before play for the pairs something was drawn with, as an NVIDIA card has it since 4.2.3, but never for all. The first start takes longer; without it each such pair is compiled in play while the frame waits. `XIAOHU_NATIVE_PC_RENDER_SINGLE_TARGET=0` goes first. No Radeon has run it. The line `single-target form is compiled before play for what was drawn with (a Radeon` says that it is on | `render/ahead.rs`, `of_a_radeon` |
| `PLACES` | Under Windows, with rays: the list of structure places lives in a default-heap Enhanced-Barriers buffer updated on the card with `WriteBufferImmediate` (`MARKER_OUT`) and pre/post `COPY_DEST` barriers instead of a legacy `COMMON` CPU-mapped buffer, gated on DIRECT+COMPUTE support. `0` turns it off | `render/rays.rs`, `render/structures.rs` |

Without a switch: every root view the ray-structure builder reads (packed triangle blocks and 16-bit corner numbers, small corners, kept positions/normals, and instance descriptions) is bounded to the contiguous backed span shown to the card (`render/rays.rs`, `render/structures.rs`, `shaders/rays.hlsl`), the pass for glass (`cad3ecfdcdcf2a7d`) is left out on every Radeon under Windows (`left_out`), and a program that asks for a ray structure in a table nobody set gets one with nothing in it, not address nought (`Rays::of_no_table`).

Additional ray-structure diagnostic switches (off by default on every card):
- `XIAOHU_NATIVE_RT_EXACT_BARRIERS=1`: emits explicit Enhanced Barriers (including `SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO` and `ALL_SHADING` `AS_READ <-> AS_WRITE`) around acceleration-structure builds, copies, and every shader pass that binds a ray-tracing structure (`render/rays.rs`, `render/structures.rs`, `render/recorder.rs`).
- `XIAOHU_NATIVE_RT_PLACED=1` (640 MiB) or `<MiB>` (64 to 2048): backs ray structures with a single placed buffer in one default heap instead of the 2 GiB reserved tiled resource (`render/field.rs`, `render/rays.rs`).

### An RX 9000 with rays
Three of three RX 9000 cards were lost with ray tracing on (29 Dec 2026: two RX 9070 XT runs, one RX 9060 XT), none without. Twice the card could not read an
address where only a heap was. One cause is proven since, on an RX 9060 XT (next heading). Whether the RX 9070 XT runs died of it too is not known, but likely: in all
three losses on record of that card the first program that had not ended was one of the two named there, and in the one of an RX 9060 XT a third with the same reads
(`dbdf9f9df42b2c69`). What follows is for such a card alone (device 0x7500 to 0x75ff), under Windows and while ray tracing is
on (`render/careful.rs`, with a test over all numbers of cards). No other pack is needed.

**By themselves only `PIECES` and `RECORD` are on; `1` turns another on.** In 4.1.2 `NOTHING`, `PLACES`, `INPUTS` and `HITS` were on as well, and an RX 9070 XT hung 26 s
after the start, as the world appeared. With those four off it went on (30 Dec 2026). One run of each: which of them it was, or whether it was one, is not known.

| Switch `XIAOHU_NATIVE_RX9000_...`, `0` off, `1` on | What | Where |
|---|---|---|
| `PIECES` | The game's memory stays in reach of the card from when it is new. Else each piece is opened as a heap and put away until it is shown; Classic opens none. **It hides a read that strays there and does not mend it.** All of it, some 1.8 GB, from 24 GB of the PC's memory on; below that a quarter of it, which is all as well with 16 GB. Windows cannot put that on the disk. `XIAOHU_NATIVE_PC_PIECES_STAY` goes first | `system/pieces.rs`, `stay_by_themselves` |
| `NOTHING` | What stands for bytes nobody bound has 4 GiB of addresses and no memory, so it reads as noughts wherever a program looks. It had 1 MiB, and the converter sends an offset out of all bounds to 64 bytes less than 2 GiB behind the beginning | `render/recorder.rs`, `nothing_without_end` |
| `PLACES` | A structure is noted in the list of places by the card, in the list of commands that builds it, and not by the processor when that is recorded. So no list takes a structure for built that a later one builds. Classic gives each list a table of its own | `render/rays.rs`, `noted` |
| `INPUTS` | What a structure is built of counts as missing where it goes over the end of the piece of the game's memory that the card is shown; the builder read on behind it | `render/structures.rs`, `lies_whole` |
| `RECORD` | A lost card's report says what of ours lies at the address, before it and behind it (the game's memory shown or not, windows, heaps, structures, what builds work in, textures), what a read out of all bounds began in, and names all pieces begun, not 38 | `render/careful.rs`, `render/crash.rs`, `around_it` |
| `UNBUILT` | Of the passes before a first build only `3592426e3e9142d8` is left out, as in Classic; the others write that nothing was hit. Radeons were reported to stop there, and no loss of an RX 9000 on record came while a world was loading | `render/structures.rs`, `runs_unbuilt` |
| `HITS` | The programs that shade hits wait for what is before them, sixteen at a time, and what is computed behind waits for them | `render/recorder.rs`, `turn_of_hits` |

### Two faults of AMD's compiler on an RX 9000
Found on an RX 9060 XT (gfx1200, driver 32.0.32031.5009, 1 Jan 2027). Both are cured in the translation, with `CURES`, for RX 9000 cards
alone, whose pack is made again (15). Every other card's programs are byte for byte what they were, and its pack stays. (Found and cured by Luislariosss, pull request 37.)

- **The card stops with rays on.** `0926a680fc26dcba` and `9a6eb0b35e956927` read a root constant buffer at the row `((c << 4) - 16) >> 4`. The compiler makes that
  `((c & 0xfffffff) + 0xfffffff) << 4` in 64 bits and keeps the carry, so the scalar read goes 4 GiB past the buffer (`s_add_nc_u64 s[28:29], s[28:29], 0xfffffff0`).
  Every computed row is held to the 4096 there are (`lower/radeon.rs`, `row_within`). With the mask taken out of three programs alone the card stops again.
  Not on an RX 6000 or 7000: nobody has seen the fault there, and nobody has run their programs with the mask. A row past the end of a whole buffer, which
  reads nought through a view, would be another row of it with the mask.
- **Lamps and windows tremble as the camera moves.** `00ae3e9b98a0ae26` hands the movement of all glass to the upscaler: `f16tof32(v & 0xffff)` and
  `f16tof32((v >> 16) & 0xffff)` to a target of two halves. The compiler writes `v >> 16`, that is (high, 0). The masks say nothing and are left out (`bitcode/opt/halves.rs`, RX 9000
  alone); 22 programs had them so. Counted in the game: 11 of 104,286 pixels of glass right before, 56,592 of 56,592 after.

With both an RX 9060 XT (1002:7590) draws `3f1c61d954b46f31` (the glass of lamps, which "sparkled") again. Every other RX 9000 leaves it out as before, for nobody has
seen one draw it since. `06a8af4c912176a2`, over which such cards were lost, stays left out on all of them: an RX 9060 XT drew it in a few runs without a fault, but neither it
nor the three pixel programs drawn with it read a computed row, so the first cure does nothing for it, and why it lost cards is not known.
`XIAOHU_NATIVE_RADEON_LEAVE_OUT=0` draws both on any RX 9000, `1` leaves both out on an RX 9060 XT too, and with `RADEON_CURES=0` both are always left out. The log says which it
was (`an RX 9000: the glass of lamps`). `cad3ecfdcdcf2a7d` stays left out: its pipelines are made without a complaint, but it was never seen to draw. `XIAOHU_NATIVE_RADEON_GLASS=1` draws it on an RX 9000.

**For somebody with an RX 9000:** the line `XIAOHU_NATIVE_RADEON_LEAVE_OUT=0` in `victory-settings.txt`, ray tracing on, ten minutes. Look at the lamps of cars at
night while the camera moves (do they tremble or sparkle?), and blow up a car or two (`06a8af4c912176a2` belongs to explosions, by another project's name for it; the game may stop there). Back: take the line out. No pack is made
again for it.

F1 says beside Ray tracing on every RX 9000 that it is experimental there, with rays or without: that is the one thing such a card has otherwise without them.

## Layouts
What is known, reckoned and guessed about what our layouts cost a Radeon (1 Jan 2027; no such card here, so nothing of it is measured by us).

- **Known, from players' logs** (`29dec-g`, `29dec-f`, `29dec-h`): "back to the layouts between lists" took an RX 6950 XT 0.57 to 0.58 ms a frame in 43 to 50 lists
  (11 to 14 us each, drawn at 1280x720), an RX 9060 XT and an RX 9070 XT 0.10 to 0.15 ms in 43 to 66 lists (2 to 3 us each).
- **Known, from AMD's open layer under its drivers** (PAL, `gfx9Image.cpp`, `InitLayoutStateMasks`; `gfx9Barrier.cpp`): up to the RX 7000 a colour target (DCC) and depth (HTILE)
  stay packed only in layouts of the graphics and the compute engine, never of the engine that only copies; leaving those is one pass over the whole texture
  (`DccDecompress`, `ExpandDepthStencil`), and depth that came home to a layout one may copy into is summed up anew before it is drawn into again. For the RX 9000
  (`gfx12Image.cpp`) colour has no such states at all, and depth only loses what it knows of far and near. That fits the logs: the RX 9000 pays a fifth.
- **Known, from the makers' words**: Microsoft's description of the barriers says of `DIRECT_QUEUE_COMMON` "reduced decompress operations" and "strongly recommended whenever
  possible"; AMD's guide for its cards says "Avoid GENERAL / COMMON layouts unless required".
- **Known, from our code**: every texture is in `COMMON` at both ends of every list and whenever a target is no longer bound (`render/layouts.rs`, `Layout::api`). A Radeon has
  the title on one queue unless the player chose F1's row (`engine/threads_async.rs`, `is_for`), so `XIAOHU_NATIVE_PC_RENDER_NEAR=1` counts there as it is.
- **Reckoned**: that AMD's driver for Direct3D unpacks for `COMMON` as PAL's open part would. With `RENDER_NEAR=1` an RX 6000 or 7000 is expected to save most of the 0.45 ms
  between its lists and the RX 9000's, and what the same changes cost inside a list, which no log has apart (`XIAOHU_NATIVE_PC_LAYOUT_LEDGER=1` counts them); more with more pixels.
  An RX 9000 is expected to gain next to nothing.
- **Guessed, and left**: depth at rest in a layout for reading alone, so that an RX 9000 keeps what it knows of far and near. It needs a change of layout in front of every copy
  into a depth texture, which is a new kind of barrier for a driver that has stopped cards at barriers before (`render/orderly.rs`), for a gain nobody can name.

For a tester with an RX 6000 or 7000, rays off, the same drive twice: once with `XIAOHU_NATIVE_PC_LAYOUT_LEDGER=1` alone, once with `XIAOHU_NATIVE_PC_RENDER_NEAR=1` besides.
Look in the game's log (`REPORT.cmd` gathers it) for `targets and depth rest in DIRECT_QUEUE_COMMON` (it is on) and the lines `PC renderer: layouts (`; send both logs and the fps of both.

## What an NVIDIA card has by itself and a Radeon has not

Read from the code on 1 Jan 2027 (every place that asks for the card's maker). We have no Radeon: "expected" is reckoned from the logs of four players'
cards (RX 6700 XT, 6950 XT, 9060 XT, 9070 XT; versions 4.0.1 to 4.1.1) and from what an RTX 4070 gained, and no run on a Radeon stands behind it.
What is off for every card alike is not here.

**Off only because nobody tried it.** Nothing known speaks against these, and none has AMD's compiler make anything in play. One at a time:

| What | With an NVIDIA card | To try on a Radeon | Expected, and why | What could go wrong |
|---|---|---|---|---|
| Shorter shader waits: a draw takes the other form of its pipeline while its own is not there (`render/relative.rs`) | on where nobody chose | `XIAOHU_NATIVE_PC_RENDER_RELATIVES=1` (F1 has no row there). The lines `a draw takes the other form` and `a draw wanted it, which took` | Fewer long frames, no more frames a second. On an RX 6950 XT the ten seconds with a compile in them had a longest frame of 165 ms (median) against 20 ms, and of 79 pipelines compiled in play 12 were another form of a pair compiled before in the same run | What fades is whole for a moment. Its third part, pipelines no list has, stays off with AMD's compiler (`render/start.rs`) |
| Load more shaders at the start (`render/programs.rs`, `complete_at_start`) | on where nobody chose, above 16 GB | `XIAOHU_NATIVE_PC_RENDER_AHEAD_COMPLETE=1`. The line `a start fills the pipeline room` | Fewer pipelines made in play: a start fills the room for them from this PC's list and the usual one, and a draw that misses fetches its neighbours. How many of that card's 33 and 46 it would have had ready is not known | A longer start, 0.3 to 0.5 MB of memory a pipeline. It rests with 16 GB or less |
| The G-buffer's single-target form before play (`render/ahead.rs`) | on under Windows | `XIAOHU_NATIVE_RADEON_SINGLE_TARGET=1`, above | Fewer long frames where the meshlet flush meets a pair for the first time (an RTX: four in one frame, 1.9 s). The Radeon logs are older than that and say nothing | A longer first start |
| "More fps with ray tracing": the probes' caches, the gather's rays and the reflections rest between the console's frames (`engine/parts.rs`, `RT_FASTER`) | on where nobody chose, through "Faster ray tracing on NVIDIA" | F1's row, or `XIAOHU_NATIVE_RT_FASTER=1`; RX 6000 and 7000 only | With rays and above 30 frames a second: compute programs took an RX 6950 XT 4.18 ms with rays and 2.35 without, and at 50 frames two in five rest: up to 0.7 ms of 19.2 | `gather_rest` stops by itself where the pack's program binds otherwise, which a Radeon's may. Not on an RX 9000, where rays lose the card as it is |

**Off for a reason that holds in part: work first.**

- *The pack's clean-up* (`xiaohu_native_pack::set_card`, `emit::set_lean(card.nvidia)`): "compared with a ready pack's on this kind of card alone". It would make
  all of a Radeon's programs shorter (200 of a kind, before and after the step that brought it: pixel 3,836 to 3,517 instructions, compute 8,650 to 8,095,
  mesh 1,861 to 1,774), and it is the widest thing in this list. But two things ride on the same word that a Radeon must not get: the number of a view in
  the heap goes without its bound (`emit/shader.rs`, `heap_handle`; `emit/lower.rs`, `ResourceHeap`), which is how RX 6000 cards were lost, and the class
  cone, which is the fast floats of "The cures". It needs a group of its own here (`LEAN`) that keeps both, a new pack, and a player with patience: every
  program is another then, in a compiler that has crashed over patterns before.
- *Our own programs for the ground's plants, things on bones and leaves* (`render/nvidia.rs`, forms 5 and 6; -0.18 ms in the city, -1.2 in a meadow, leaves
  -0.21 on an RTX 4070 in the other engine). They read views out of the heap by a number, in HLSL by hand, and the cure for that (`views_of_the_first_lane`)
  is the converter's. Built with the care of `build_radeon.rs` they could come; as they are, not.
- *The second queue by itself* (`engine/threads_async.rs`, `is_for`): "the class it was measured on, and no other". `XIAOHU_NATIVE_SECOND_QUEUE=1` works on any
  card. On every Radeon in the logs the compute queue did 0.00 ms and compute was the largest cost; all four lost cards stood inside runs of compute.
- *The set for full cards by itself* (`render/limit.rs`, `by_itself`): "nobody has tried it on other makers' cards". `XIAOHU_NATIVE_CARD_SET=1` works on any. Some of
  its parts give memory back, which `KEEPS_HEAPS` above is there to keep.
- *The other four of "Faster ray tracing on NVIDIA"*: the sun's program traces without the care of "The cures"; the closer test, the light's forms and the
  probes' every other point are forms only an NVIDIA card's pack has.

**Off for a reason that holds: leave.** The wide builds (a table over the whole heap without an end: the kind of address RX 6000 cards were lost at; not
worth their 0.35 to 0.5 ms). A structure of instances brought up to date, more than four builds at once on an RX 6000, the glass pass, the fast floats,
normals in the place of corners, a barrier between copies on the copy queue, pipelines no list has made in play, play before all is compiled, more than 8
compile threads, the driver woken in play: each stands in this file or in PC_RENDER.md with the card that was lost or the picture that was wrong. The
narrower waits (`XIAOHU_NATIVE_PC_WAITS_BUT_TARGETS`, `XIAOHU_NATIVE_PC_COMPUTE_WAITS`) count with an NVIDIA card alone for a stated reason, and are off by
themselves there too.

**Nothing in it.** NVIDIA's own things (DLSS, Reflex, Streamline, its driver's heaps and places of samplers). Heaps of 1 MiB against 4
(`XIAOHU_NATIVE_PC_RENDER_BUFFER_HEAP=1`: memory, no time). F1's auto-detect holds a Radeon to the careful settings for want of players' data
(`panels/f1/base/rig.rs`): lifting that costs frames and gains none.

## Card memory
The sets that give memory of a full card back (`EIGHT_GB_PACK`, `CARD_SET`, what a full card of 10 to 12 GB gets; `PC_RENDER.md`, "A full card") are for
NVIDIA's cards alone. No Radeon of 8 or 12 GB has sent a record of this renderer with its memory in it. Two of 16 GB have (29 Dec 2026, 4.0.1): an
RX 6950 XT at 1920x1080 with FSR Quality and rays off held 14,000 to 14,250 of 14,750 MiB from the 15th minute on, with 250 to 1,250 MiB more beside the
card than at the start, and an RX 9060 XT at 2560x1440 11,834 of 13,282 after 17 minutes, still rising. What held it the records do not say.

`XIAOHU_NATIVE_RADEON_SAVINGS` (off by itself, under Windows; `panels/f1/base/radeon_saves.rs`) gives a Radeon the parts that are reckoned safe, in steps.
Nothing here has run on one.

| Part | On a Radeon | Step |
|---|---|---|
| `LAZY_COPIES` | 32 MiB are not taken until the first copy of constants is made; then by the same call as at the start | `1` |
| `RAY_LIST_SHORT` | rays off: 64 KiB in place of 32 MiB. With rays on the list is whole, and so is the one the card writes (`RADEON_PLACES`) | `1` |
| `VRAM_RESERVE` | Windows takes from other programs first (DXGI, no maker's own); nothing on a card of more than 12 GB | `1` |
| `DEAD_BY_PAGES=watch` | lets nothing go; says how many MiB of old targets the second step could give, and warns if one is read later | `watch` |
| `KEPT_BY_ROOM`, `VRAM_HEADROOM` | fewer textures nobody shows are kept and more stays free: they leave as on every card at its last gigabyte, only sooner. More of them come back from the PC's memory | `2` |
| `FREE_DEAD_TARGETS`, `DEAD_BY_PAGES` | old targets go while the card is short, 12 GB and less. Slots show nothing first, as for a texture never made | `2` |
| `RAY_NORMALS` | does nothing: a Radeon's pack has its own six programs, and corners stay | none |
| `FIXED_ROOM_SMALL` | sized from an RTX 4070's logs. Its part for heaps is left out by `KEEPS_HEAPS`; the rest leaves 8 MiB for copies of constants, which are made once the second addresses are all taken, and an RX 6700 XT had 14,978 of 15,360 taken after ten minutes | none |
| `SPACE_TIGHT_HEAPS` | what it gives back sooner stays all the same (`KEEPS_HEAPS`); the rest makes 16 MiB of heaps ahead and not 32, so more while a frame is drawn | none |
| `FREE_DEAD_PROACTIVE`, `LAZY_UAV_BIRTH` | give targets back on a card with room, every 150 frames: after the second step has run | none |
| `FG_SPARE_BACK`, `CARD_LINE`, `VRAM_PRESSURE` | frees in play what frame generation set aside; the other two are seen | none |

An RX 9000 with ray tracing asked for at the start, and a Radeon inside a processor, have the first step alone whatever is asked for. (Rays turned on in
F1 later do not take the second step back: it is chosen at the start.)

For a tester: set `XIAOHU_NATIVE_RADEON_SAVINGS=watch` (then `2` at the next start), play 15 minutes in the city, and send the log's lines with
`RADEON_SAVINGS`, `card memory breakdown:`, `no page is left`, `a dead target is read by` and `lazy constant copies`, and the last line with `limits:`.

## "60 fps" and "Tune my PC" on a Radeon and an Arc
Read from the code on 1 January 2027; neither has run on such a card.

- **An Arc** is not let in by the launcher (`Get-NativeClosed`, `pc_no_nvidia`): the player gets Classic. With `XIAOHU_NATIVE_ANY_CARD=1` by hand it has
  Tune, and the row "60 fps" is dim and says for which cards it is. No Arc has sent a record, so it has no row in the table.
- **An RX 5000** has no mesh shaders, which the renderer cannot do without (`render/card.rs`, `lacks`): neither matters there.
- **"60 fps" on an RX 6000, 7000, 9000** (`panels/f1/base/sixty.rs`): rays off, also where they are off already; Quality, Balanced or Performance by the
  card and the picture; FSR 3.1 in the place of 4 on an RX 6000 and 7000 alone; no DLSS model and no lead of ours, which are NVIDIA's.
- **Tune** lowers people, view, textures and the drawn size: no maker's own. Its memory numbers are DXGI's, which every card has. DLSS's two rows are
  never a step on another maker's card or beside FSR, and the size is none where the title's own upscaler is chosen by name (`scene/bench/tune.rs`,
  `counts_here`).
- **Tune on an RX 9000 with rays on**: the page says first that they may stop the game. A run takes minutes, and four records with rays there ended 27 to
  61 seconds after the start. Rays count from a start on, so the run cannot turn them off.
- **Memory**: neither of the two gives a Radeon of 8 GB any of the sets above. `XIAOHU_NATIVE_RADEON_SAVINGS` counts beside "60 fps", too.

## The driver's processor time
Looked at on 1 January 2027, against AMD's RDNA performance guide (gpuopen.com) and the code of its open layer under the drivers (PAL, github.com/GPUOpen-Drivers/pal).
**Nothing of it is measured on a Radeon**: no log of a player says what the processor spends inside the driver. `XIAOHU_NATIVE_PC_CALL_COST=1` is there to find out
(`PC_RENDER.md`, "What the driver's calls cost").

| What AMD's guide says | What we do | Where |
|---|---|---|
| "The driver does not do redundant state tracking" | known: the recorder sets no pipeline, root signature, root value, block of words, buffer, viewport or target that is set already | `render/recorder.rs`, `arguments`, `set`, `fixed_state` |
| "The fast path for ExecuteIndirect is to use only a draw/dispatch in the command signature" | known: each of our four has one argument, and one command a call | `render/recorder.rs`, `Renderer::new`, `indirect` |
| "Avoid copying descriptors", but from a heap the card does not see; `CopyDescriptorsSimple` | known: views are copied from the plain heap to the seen one so | `render/views.rs` |
| "at least 10 draws" a list | known: 2271 and 3102 draws a frame (RX 9070 XT, RX 9060 XT) in 43 to 66 lists | the players' logs of 29 Dec 2026 |
| "Try to stay below 13 DWORDs" of a root signature, "to avoid spilling user data to memory" | **not so**, known from the pack: every draw with a mesh program has more, 53 words on average and 56 to 63 for four in five; two thirds of the dispatches too. The words of `b0` come first (some 37 of them), so the addresses and tables of a draw all lie behind the 13th | `render/rootsig.rs` |

What the last one costs is reckoned, not known. PAL keeps what is behind the registers in one table and copies all of it (51 words at the most) to new memory at each draw
or dispatch for which any of it changed; nothing else. At 3000 draws that is under 0.1 ms of a frame's recording, spread over its threads. (PAL itself gives a stage of
a draw 30 registers and a dispatch 13; whether AMD's driver for Direct3D 12 does the same is not public.) The two ways round it were thrown away:
- The words behind an address (two words for a block; `rootsig.rs` does it where 64 do not hold all): then we make the copy the driver made, 256 bytes of the tables'
  ring for each stage of each draw, and a draw that finds no room there is left out. Every pipeline is another one and compiles anew (20 minutes on an RX 9060 XT), and
  the guide says of reads through root addresses that one out of bounds can hang the card.
- Another order cannot help: what changes with each draw is first already.

Also known: a record (`XIAOHU_NATIVE_RECORD`) has the card write a mark at every draw for the first minutes, later at each change of targets. The guide: "Don't ship with a
buffer marker per draw call. It can limit the amount of work in flight." Players have none; but every number we have from a Radeon is from a record, so a Radeon's frames
a second in a record are a lower bound, and only records compare with records.

Still to try on a Radeon, in this order, one at a time: `XIAOHU_NATIVE_PC_CALL_COST=1` (costs next to nothing, changes nothing that is drawn); then
`XIAOHU_NATIVE_PC_SUBMIT_BATCH=1` (the guide: "Try to batch command buffers together into a single submission", each costs a call into Windows; off for every card until
measured, and no Radeon has run it).

## What was not taken from Classic, and why
- Its program by hand for the light of the frames before (`34fb51b8a0312e82`): a third shorter, but only because it has neither the light leaves borrow
  at night nor the test for whose colour a history holds. With `TEST` there is the base's, in strict floats and with what is no number kept out of
  its pictures; without, the converter's.
- Its translator for fifteen programs that trace rays: up to four tenths shorter, but where that is most it makes up the corners of the triangle a ray
  hit, with a face that looks back along the ray. The programs by hand read the true ones.
- Its translation of the two filters of the lamps' shadows and of the water under lamps (`LONGER` in `pack/src/radeon.rs` says why).
- Fences between the atomics of the console's builder of structures, and limits for its reads by address: no such program runs here, the renderer
  builds structures itself.
- Classic's lists' words in the user data: views come through the root signature here.

## Shadows: what the players' records say (1 Jan 2027)
Read from the `times` lines of seven records of three Radeons (29 Dec 2026; RX 6950 XT at 1920x1080, RX 9060 XT at 2560x1440, RX 9070 XT at 1920x1080), each
draw and dispatch added up by its program's name. Such a line names about half of the card's time, so these are the least the shadows take; nothing here
was measured by us on a Radeon.

- All shadow work that is named: 0.4 to 0.85 ms in the middle sample of a record, 1.3 ms at the most, of 12 to 34 ms the queue works: at most 5 to 8 %.
  No piece of it is slow on a Radeon alone: an RTX 5060 Ti's log has the same draws at the same size (0.62 ms for the solid things in the sun's maps).
- The sun's maps, solid things (`MS_VS_CascadeShadows_draw`): 0.2 to 0.7 ms on the RX 6950 XT, in every sample by day.
- The sun's maps, leaves and fences (`.._drawskinnedTexture` with `PS_CascadeShadows_texture`): up to 0.34 ms there, up to 0.57 ms on the RX 9060 XT.
  `XIAOHU_NATIVE_CUTOUT_SHADOWS_NEAR=1` leaves them out of the two far maps; with the three maps a profile has, that is all past 11 metres, and is seen.
- The sun's maps, the far pictures of trees (`VS_Octa..Ortho`): on the RX 9060 XT alone, in four of nine samples, 0.17 to 0.92 ms for one to three draws.
  `XIAOHU_NATIVE_IMPOSTER_SHADOWS_NEAR=1` and `XIAOHU_NATIVE_NO_IMPOSTER_SHADOWS=1` (`PC_RENDER.md`) leave them out; neither has run on any card.
- The filter that makes the sun's shadow of the maps, in tiles: the plain one 0.07 to 0.42 ms, the one for tiles with casters that let coloured light
  through (`CS_ShadowRenderTiledCascadesAlpha..`) up to 0.82 ms on the RX 9060 XT, 0.41 in the middle of the six samples that have it. The title's own
  "Tinted see-through shadows" (`shadow_alpha_tinted_shadows`, from the next start) is what should end it; nobody has looked at what the picture loses.
- Lamps: 8 to 70 dispatches a frame that cull for their maps, 0.05 to 0.29 ms together. Their draws have no name that tells them apart.
- The title draws the sun's maps at half their width by itself at night and about sunrise and sunset (`engine/sun_form.rs`); by day the maps are whole.
  Maps of fewer points (`directional_shadow_quality`) save little of this: the draws are bound by their triangles, not by the maps' points. (Reckoned.)

For a tester, one run: `XIAOHU_NATIVE_PC_PARTS=no_imposter_shadows,cutout_shadows_near,nothing:40`, a drive through woods by day, and the lines that
begin `parts:` and `the sun's shadows: .. draws of trees' far pictures` of the log. (`imposter_shadows_near` in a run of its own: beside the part that
leaves all of them out it does nothing for half of its turns.)
