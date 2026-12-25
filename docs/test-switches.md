# Test switches (v3.1.11)

**The easy way: double-click `TEST-FOR-US.cmd`.** It picks the one or two tests that help most on your PC, starts the game
with and without the change, asks a few questions, puts your settings back and makes one zip to send. (For a release:
the list of its tests is `scripts\tester-tests.psd1`.) What follows is for doing it by hand.

All of these are OFF unless you set them. Set one (or a pair, where said) at a time, play the same scene as
without it, and send REPORT.cmd output for both. Value to turn one on: `1` unless written otherwise.

## Memory on 8 GB graphics cards (RTX 3070, 3060 Ti, 4060 and similar)
- `XIAOHU_SMALL_TEXTURE_HEAPS=1`: streamed textures are cut from 32 MB video-memory blocks instead of 64 MB, so less
  memory sits reserved but unused. Try it if video memory runs over budget (stutter, frame-generation resets).
- `XIAOHU_SMALL_PC_HEAPS=1`: the layer's upload / readback / shared heaps (system-RAM side) are made in 32 MB blocks
  instead of the larger default. Same players as above; can be combined with the one before.
- `XIAOHU_PLACED_TARGET_PRIORITY=1`: asks Windows to keep render targets (the screen-size pictures drawn every frame)
  in video memory first when memory runs short, paging out other textures instead. 8 GB cards that hitch hard when
  memory is full.
- `XIAOHU_LIVE_STREAM_BUDGET=1`: when Windows reports the card over its memory budget, the game is allowed to stream
  in less world data until it is back under (never below half the start budget). 8 GB cards that go over budget in
  long sessions.
- `XIAOHU_PRESSURE_STEP_TIME=1`: near textures come back to full detail sooner after a loading screen. 8 GB cards on
  which walls, roads and clothes look blurred for a minute or more after a load.
- `XIAOHU_CARD_STAGING_32MB=auto`: 128 to 160 MB more of the card for textures; the fps say whether the way over the slot
  costs more. Cards with 6 or 8 GB, those in a PCIe 3 slot or of a laptop first of all.
- `XIAOHU_FG_COME_BACK=1`: frame generation goes on longer on a full card, gives its memory back, and comes back by
  itself. Cards with 6 or 8 GB on which frame generation stops and stays off.

## Hitches (short freezes) while textures stream in
- `XIAOHU_LOADED_TEX_AHEAD=1`: textures that finished loading are fully created on the loading thread before the
  game first uses them, instead of during drawing. Anyone with hitches when driving into new areas.
- `XIAOHU_LOADED_TEX_BG=1`: textures that come with a new piece of the world are made on a background thread, not by the
  one that sends the frame. Cards with 6 or 8 GB; larger cards have it already.
- `XIAOHU_TEX_AHEAD_EARLY=1`: the place for a texture on the card is made while it is still read from the drive.
  Anyone with hitches when driving fast, with video memory to spare.
- `XIAOHU_STREAM_RING_WAIT=1`: the game rests for half a millisecond where it asks again and again whether a read has
  ended. PCs with 4 to 6 cores or a slow drive.
- `XIAOHU_DSTORAGE_JOIN_PACKED=1`: packed textures that lie close together are read in one piece. The game on a hard
  disk first of all; SATA SSDs and PCs with few readers, when textures come late on a fast drive.
- `XIAOHU_MIP_TEX_WAIT=1`: a texture the card has no room for as it is read is asked for again for a third of a
  second instead of staying coarse. Cards with 6 or 8 GB.
- `XIAOHU_PRESSURE_NEW_SPELL=1`: near textures come back sooner after the card's memory was short. Cards with 6 or 8 GB.
- `XIAOHU_DSTORAGE_CACHE_HDD=read` or `=0`: with the cache folder on a hard disk, nothing is written to the cache of
  unpacked textures while playing, or it is not used at all. Please say which of the two, and none, streams best.
- `XIAOHU_PAGER_WARM_SMALL=1`: keeps up to 128 MB of memory ready for the streaming world. PCs with 16 GB of RAM.
- `XIAOHU_TRIM_BUDGET_ON_DEMAND=1`: skips a video-memory query while trimming textures when nothing needs trimming.
  Anyone with small regular hitches; very small CPU saving otherwise.
- `XIAOHU_KEPT_TRIM_BOUND=1`: with video memory full, textures the game may ask for again are kept in space that stays
  reserved anyway, instead of being thrown away and loaded again. Cards whose log says "past its budget".
- `XIAOHU_UPLOAD_HEAP_AHEAD=1`: keeps one spare block for uploads ready in the PC's memory instead of making it in the
  middle of a frame. Cards with 6 or 8 GB, in PCs with 16 GB of RAM or more, whose log has "heaps made on a frame
  thread" with `upload=1`.

## Frame generation
- `XIAOHU_FG_RECOVERY=1`: if frame generation fails several frames in a row after it had been working, it tries the
  same mode again instead of switching off for the rest of the session. Anyone whose frame generation stops working
  partway through a session (generated frames disappear).
- `XIAOHU_MVFG_EXACT_SPLAT=1` (MVFG generator only): a more exact motion footprint in generated frames; can reduce
  thin ghost edges on the right / bottom of moving objects, may show small holes instead. MVFG users with ghosting;
  please send screenshots with and without.

## Frame-rate cap
- `XIAOHU_SKIP_MISSED_CAP_WAIT=0` (only matters with an FPS cap set): when a frame is already late for the cap, it waits
  one more cap interval, as it did before. By default it is now shown at once. Only for a comparison.

## Async compute experiments (CPU-limited PCs; advanced)
- `XIAOHU_COMPUTE_QUEUE_TYPE=compute`: runs the game's async compute on a separate compute queue on the card (same as
  the older `XIAOHU_COMPUTE_QUEUE=compute`; `direct` forces it off even if the older switch is set). Only takes effect
  with async compute on (`XIAOHU_SUBRENDER_WORKERS=5`, or 8 workers plus `XIAOHU_TITLE_ASYNC_COMPUTE=1`).
- `XIAOHU_COMPUTE_SKIP_ORDERED=1`: skips some CPU bookkeeping between the two GPU queues when the order is already
  guaranteed. Try together with the switch above, 8 workers and `XIAOHU_TITLE_ASYNC_COMPUTE=1`; compare against the
  same set without it.

## Processor placement
- `XIAOHU_FRAME_CACHE=1`: keeps the game's recording threads and the layer's frame threads on cores that share one L3
  cache (one CCX on a Ryzen 3000 such as the 3600; the P-cores under one cache on Intel 12th-14th gen). Ryzen 3000 and
  Intel hybrid players. No effect on CPUs whose cores already share one cache (for example the Ryzen 5 5600X).

- `XIAOHU_HYBRID_JOB_ROOM=1` (Intel laptops with two or four fast cores: 1235U, 12450H, 13420H, 1240P, 125H; Core Ultra
  200: 245K, 255H, 265K, 285K, 275HX; only while frame generation is off): lets the game's job threads use the slow
  cores too; everything else stays on the fast ones. Compare fps and smoothness with and without it.
- `XIAOHU_HYBRID_POOLS=wide` (Intel with fast and slow cores, above all Core Ultra 200 and laptops with four or six
  fast cores): lets the game's own threads use the slow cores too instead of crowding on the fast ones. Compare fps
  and smoothness with and without it, with frame generation as you normally play.
- `XIAOHU_HYBRID_POOL_ROOM=halves` (Intel with exactly four slow cores: 12600K, 12700K, 13400, 14400, 12450H, 12650H;
  only while frame generation is on): the game's recording threads also get the second halves of the fast cores.
  Compare fps and the evenness of the generated frames with and without it.

## Slow-frame log (for reports)
- `XIAOHU_SLOW_FRAME_TRACE=1`: for every frame that takes over 50 ms, one log line says what that frame and the one
  before it spent their time on. Turn it on when you see hitches, play, then send the REPORT.cmd output and the log.

## Changed defaults in this build (no switch needed)
- `XIAOHU_SUBRENDER_WORKERS_AUTO` is OFF again (3.1.9 had it on): every PC uses 8 recording threads, as in 3.1.8.
  `=1` brings back the 3.1.9 behaviour (5 threads on CPUs with 6 or fewer fast cores).
- MFG Unlocker: with FSR or MVFG chosen as the frame generator, the unlocker and Streamline are no longer loaded.
  `XIAOHU_MFG_ANY_GENERATOR=1` brings back the old behaviour (only to compare).

## Changed defaults in 3.1.13 (no switch needed; `=0` turns each off to compare)
- `XIAOHU_TARGETED_FENCE_WAIT`: a wait for a GPU signal that is already queued no longer waits for all late work first.
  Fewer long frames while streaming.
- `XIAOHU_MIP_READ_ALLOC_AHEAD`: texture-streaming read buffers are allocated before the shared streaming lock is taken.
- `XIAOHU_TEXTURE_RANGE_BOUNDS`: a texture state change for "the rest of the mips / slices" is clamped to the texture,
  fixing a source of texture flicker.
- Graphics cards with less than 10 GB: streamed textures use 32 MB blocks automatically (as `XIAOHU_SMALL_TEXTURE_HEAPS=1`
  does on any card).

## Changed defaults in 3.2.0 (no switch needed; `=0` turns each off to compare)
- `XIAOHU_HEAP_PASS_AT_SUBMIT`: the frame's refresh of streamed geometry and other picked buffers goes up with the first
  submission that needs it, not with the list that made it. Fixes a GPU hang (device removed) seen on 4-core settings.
  A WARN line `heap pass: a submission holds lists ...` counts how often the order would have been wrong.
- `XIAOHU_SL_OVERLAY_HUDLESS` (Streamline frame generation only): the layer's own menus and panels stay out of
  generated frames, so they no longer jitter while the camera moves.

## Multi-threaded list translation (CPU-limited PCs; test)
- `XIAOHU_THIN_LISTS`: the title's command lists are recorded on threads of ours and replayed in order. Off by default
  at every processor count: in the city (10-11k draws a frame) our threads fall behind (a bench of an on-from-12-processors
  default: +10.9 % fps but six hitch windows against one). `=1` turns it on. The log's start line says which and why.
- `XIAOHU_THIN_LISTS=lighting` (test): only the lists of the lighting, which the frame waits for, with 5 threads
  from 16 processors on, 3 from 12, else 1. The log line `deferred lists` must show `recordings` above 0.
- `XIAOHU_THIN_SELF` (test; only with the above on): while our threads are behind, the game's own recording thread
  translates its list itself, as without the switch. Unset: on with `lighting` below 12 processors.
- `XIAOHU_THIN_BIND` (test): apply frame-thread placement and request above-normal Windows priority for thin
  translators. Placement follows the configured frame-core policy. Unset: on with `lighting`.
- `XIAOHU_THIN_CHECK=1` (test, default off): counts what a late translation could have read too late. The line
  `deferred lists check` must say `stale=0` at the end of the run; it names what it does not look at. With `XIAOHU_TEST_THIN_STALL_MS=4` in the process
  environment our threads begin late on purpose.
- `XIAOHU_THIN_LOAD=1` (test, default off): prefer half the pool (rounded up) for isolated lists. Reserve
  workers take queued recordings when those outnumber the sleeping regular workers. All workers start with the pool.
