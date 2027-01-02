# The PC renderer

The game's own renderer decides what to draw; on the console it wrote packets for the console's graphics chip. Here the engine's functions that wrote
those packets are ours, and they make ordinary Direct3D 12 calls on Windows: `crates/xiaohu-native-pc/src/render`. The device the engine asks for everything,
its queues, lists and fences, the loading of the game's textures and the picture on the screen are ours as well. Nothing stands between the engine and
Direct3D, and nothing is translated while the game runs: its shaders were rebuilt once, as PC programs, and lie finished in a pack.

The rest of the system is in `docs/PC_SYSTEM.md`.

## The engine's functions

`hooks.rs` has the table, with `hooks_rays.rs` for ray tracing: 85 functions. A place is compared with what this build of the game has there before the first one is changed; one
difference and nothing is changed, and the start stops with an error.

* **Ours**: draws (five kinds), dispatches (graphics and compute contexts), clears, copies, queries, barriers, structures for rays and their memory.
  The engine's code does not run.
* **Passed on**: waits for other queues, writes behind the work, segment ends. The engine's code runs and puts them into its own list, which is an
  object of ours; our list ends before them (see "Submission"), but for two the engine itself does not wait for: a list closed for another one of the same segment, and a word that says how far the card came.
* **Listened to**: lists taken, a texture's first use in a segment, the writing of a view's record, entries of its ready tables, the arena, buffers made, unlocked and released, the end
  of a query segment, the end of the frame.

Calls are entered with every argument register and the vector registers kept. Nothing unwinds into the engine: a panic is counted, the call
returns. A hook of a context that comes from inside another of the same context is refused and counted (`busy`).

A yes or no among the engine's arguments is one byte; the rest of its register is whatever was in it (`hooks::yes`).

## The engine's state

`engine.rs` has the places in the engine's context that passes write and the flushes read: targets, viewport, scissor, topology, vertex and
index buffers, root tables and constants, the pipeline or the program, and the mask of what changed. The mask is used for the engine's tables
only; everything else is compared with what our list has.

There is one main graphics context (`+0x75DEFE8` points at it) which other code of the engine borrows, one graphics and one compute context for each
recording thread, and more for async compute: 11 in all, 9 without async compute. A recorder belongs to a context, not to a thread.

Constants with nothing bound have a record of their own at `+0x75E7540` (views at `+0x75E7570` and `+0x75E7598`): an empty slot is named by
these, never by nought.

## The card

`card.rs`. A console has one graphics chip and its game never asks what that can do. A PC has any card, or several, so this is asked first: shader model
6.6, a million views (binding tier 3), memory filled in piece by piece (tiled resources tier 2), mesh shaders and
enhanced barriers. The first card that has all of it, in Windows' order for games, is the one; if there is none, the game does not start
and the message says what each card lacks. Memory of the card's that the processor writes in place (resizable BAR) makes it faster, and is asked for too;
without it what the processor writes goes to the card by copies ("Memory", "Without Resizable BAR"). Ray tracing out of ordinary programs (DXR 1.1) is asked
for as well: without it the game runs with ray tracing off ("Light without rays"). `xiaohu-native.exe` then makes programs in which every ray hits nothing
(`nvidia-32-without-rays`), as such a card refuses one that traces, whatever else the program does.

Where Windows or the driver has no such heaps, NVIDIA's driver may still make them through NVAPI (`cvv.rs`, setting `nvapi_cvv = on`, `XIAOHU_NATIVE_CVV=1`; from the
next start). It is asked only if the setting is on, and is good enough if it shows the processor more than 256 MiB, which is what a card without resizable
BAR shows. Those heaps then are what the renderer's memory for the processor is placed in. The log's `space:` line says how much of the
card's memory the driver shows, and how much of that is free: a card can show less than it has.

The device and the queue for graphics are made here, before anything asks for one, with the debug layer (`XIAOHU_NATIVE_D3D12_DEBUG=1`) or the record of
what the card is at (`XIAOHU_NATIVE_D3D12_DRED=1`) in front of it if they are wanted.

## The device

`device.rs`. The engine asks one object for everything it draws with, by the places of its methods in the console's table (160 of them). It was found
to call 45 of those; it calls them through twelve copies it keeps of the device's address (`+0x75DEFF8` to `+0x75DF048`, and `+0x8759D00`), so
the object itself is ours and not a few of its methods. Everything else in the table answers "not there" and is said once in the log, with who
called it (`objects::missing`). Methods that give back a structure get the place for it first and the device second.

What it hands out is what the engine's own code goes on with. Nothing on the card is made for it:

| asked for | is |
|---|---|
| a buffer or a texture | an object that says what it was described as and where it lies in the title's memory (`resources.rs`): in memory the engine has, at a handle of our loader's (see "The files' textures"), or in memory of its own from the title's allocator |
| how large something is | the console's answer, by its way to lay out textures (`sizes.rs`): the engine checks its files against it |
| a view's record | ours, see "Records"; a sampler's is a number in 16 bytes (`samplers.rs`), a target's says object and view (`targets.rs`) |
| a pipeline | the description in the words of the list on disk (`created.rs`) |
| a queue, a list, memory for lists, a fence | see "Submission" |
| a root signature, a heap for queries, a signature for indirect commands | an object that is only there: ours do without theirs |
| what it can do, its screens | what the engine's data and programs are made for |
| the beginning of a frame | see "Pace" |

**An object's place is never memory of something else later.** The engine's code (and ours) looks at objects it may have let go of; the places are ours
for good, the first thing in one says whether an object is there, and a place rests until 1,024 others were used. So a texture of ours goes when the
engine lets go of its object (`Hears::gone`), and no thread has to look for those that went.

### Pace

`pace.rs`. The engine tells its device how long a frame is to be and waits for events: the beginning of a frame, which it only looks at, and the
turn of the picture, for which it does wait before each present. One clock stands for both. It ticks once in the length of a frame, counted from
its start, so being late once does not add up; an event happens once a tick; and what has happened since the last wait is not waited for again. The
length is what the limit in the engine's settings says (`frame_rate`, `XIAOHU_NATIVE_FRAME_RATE`), from the moment they become current, and not what the engine
asks for: that is whole refreshes of a screen of 60, and for the limit before the last change, because it asks before it takes over new settings.

`stay_under_screen` (`frames.rs`) lowers that rate where the finished frames, generated ones too, would be more than the window's screen shows: a little
under its rate (116 for 120 Hz, 138 for 144), divided by how many pictures there are to each of the engine's frames now, and never under 30. The screen's
rate is what Windows says of the one the window is on, asked again when that changes. Off unless the player turns it on.

`refresh.rs` counts by the screen instead: `sync_interval` has every present wait for so many of its refreshes, and `pace` keeps each frame of the world
for the same number of them. Its `auto` begins near 30 frames a second and goes down by a refresh every 48 frames while nearly all of them have the time
for it; after the first one that does not hold it tries only now and then. Where the screen has a variable rate its next refresh comes only with the
frame that waits for it, or after 20 ms and more (a laptop stood at 21.5 frames a second that way, its card half idle): after a few such waits the
clock says when a frame is due. The wait lies in the present, so the figures (F3) show it as PRESENT with a
card that has little to do. Menus are not paced: frames of fewer than 200 draws, if thirty in a row are, as the open map has about that many. `idle.rs`: with `pause_idle`, a game that is paused and untouched for that long makes five frames a second until somebody
touches something. That is a longer wait in our own clock; the card's clocks and power are not touched.

## Memory

`space.rs`. The engine has one address for processor and card, does arithmetic on it and stores it in views. So the card has the same space:
reserved buffers of 4 GiB, one every 2 GiB; card memory stands behind the 64 KiB granules that hold buffers, from the first buffer there until
six frames after the last one went (frames that count, see below). It is card memory the processor writes in place (`GPU_UPLOAD`, resizable BAR).

* **What the engine only writes lies in the card's memory. What it reads back lies in ordinary memory, with a copy on the card.** The processor
  needs 649 ns to read a word of the card's memory and 10 ns for one of its own; with the whole block of the frames' data (220 MiB: arena, frame
  heaps, the pool of materials' constants) on the card the game ran at 12 frames a second. So the first 120 MiB, which the engine only writes, are
  the card's, mapped, and the last 100 MiB behind them (three frame heaps, pools of transforms, the lasting data of what is placed in the world) are
  ordinary memory: one stretch for the processor, for the engine takes one address from another to get the card's.
  The card never sees the ordinary part, so Windows is asked for it at the very address where the card's ends. (Until 12-26 both were heaps and lay so by
  luck: in 16 of 94 players' logs of v2026.12.26.01 none of thirteen pairs did, and all 220 MiB were ordinary memory. One PC measured 2 to 3 frames a second
  less in such starts.) If something lies there,
  such a stretch is found by making some of both kinds in turn until two of them lie in a row. Windows gives rising addresses, Linux falling ones, where it is
  the *next* memory of the card that lies before the ordinary one: all pairs are looked at. (Until v2026.12.26.01 only the two of one try were. So under
  Wine all 220 MiB were ordinary memory, in every log there was, and the sizes of dispatches with them; an RTX 3080 read some of its pages as they had been
  before, and hung in the first scene, three times with a size from there.) Where none is found and the card is seen to read ordinary memory wrong (`alike.rs`),
  or is an NVIDIA card under Wine (one read none wrong in one start of six), all of it is the card's.
  Windows gives the engine the block anywhere, over the beginning of a window too. Then what lies behind that is shown in both windows, as with buffers.
  (It was refused at first, and one PC, where it lay so in ten starts of twelve, had a sky and no world.)
* **The engine says when the card is to see the copied part** (`cached.rs`). On the console it is memory the processor keeps in its caches, which the
  card does not look into, so the engine has them written back over each stretch it is done with (`+0x4E4B670`, a loop of `clwb`, called from 33
  places: the frame heaps and the lasting data once a frame in a job (`+0x2678250`) the card waits for, single draws as they are described). That is
  where the bytes go to the card's copy: 17 MiB a frame on the street, nothing watched or guessed. Reading them over the bus instead cost the card 1.5 ms
  of a frame at 2560x1440 (lists of culled things, cables).
  The engine forgets one thing: `+0x35A3B80` says a draw's block is done and then writes the draw's record of 92 bytes behind it. The function that puts
  the draw into a batch says so again; the record of a draw that goes into none stays in the caches, from where it reaches the console's memory by itself,
  for the caches are small. We say it at the call (`draw_described`). `XIAOHU_NATIVE_PC_RENDER_CACHED_CHECK=1` finds such things: it keeps what was said, and
  at each turn of the frame heaps looks whether what was written by the turn before has been said since, by whom how much, and now and then
  at all of the memory. What is left there are the links between the free pieces of the transforms' pools, which are the processor's own.
  Of the lasting data hardly anything changes from one frame to the next (a contributor counted 0.3% on the street). With `XIAOHU_NATIVE_CACHED_LASTING_DIFF=1` the
  processor keeps what the card was given last and sends the lines that are others now. A block of 64 KiB that somebody was done with a piece of since then goes whole: his bytes went
  to the card without the processor's note of them. That is off: it sent 73% less, but to
  look for the changes took 0.3 ms a frame longer than to send all of it (the contributor's measurement, 0, 1, 1, 0 in one build). `=2` sends all and counts.
* **The frame heaps' turn does not overtake the copying** (`turns.rs`). With each frame the engine counts on (`+0x302810`), starts that job, and soon
  after turns the heaps (`+0x26784B0`: its variables name the memory of the frame after). The job reads the variables as it comes to each heap, and
  nothing keeps the turn from being first; on the console the job was over in time. Copying takes longer: 0.7 ms a frame, and 34 ms in a build with
  counters in every loop. There a job copied heaps that had just begun anew, the frame's own data never reached the card, and it drew with what two
  or three frames before had left: arms without skin for single frames, and in the strand hair's programs numbers of descriptors that are none, which
  lost the device (an MMU fault, always at the same instruction). So what is to be copied is written down at the count, a job takes the oldest frame
  that is left, the counts reach the card's queue in their order, and a turn that would use a heap again before it was copied waits for that or does
  it. `XIAOHU_NATIVE_PC_RENDER_LATE_FRAMES=<ms>` has every job come so much later, to see that it does no harm.
* **The newest bytes win.** Of two that write a line back from a cache none can put old bytes over new ones; of two that copy, one can. The job copies the
  lasting data whole while threads go on with it, so it looks behind every 64 KiB whether somebody said meanwhile that a piece there is done, and
  copies those again.
* **Without Resizable BAR** (`carry.rs`): the memory behind the engine's buffers is the card's alone, and what the engine writes for it is copied there by a
  queue of our own. Nearly all of it goes through one function (`Space::write`), when the engine says that it is done with a buffer: some 70 writes with
  10 MiB a frame. Whoever submits lists lets their queue wait for what was written before, and a word the engine's processor says for a queue
  follows the copies too. What the processor writes all the time (the frames' data, tables of views, constants) lies in ordinary memory that the card
  reads over the bus. What it reads of a buffer it reads in the engine's own memory, where the copy came from; the log counts writes that came from
  elsewhere. `XIAOHU_NATIVE_PC_RENDER_GPU_UPLOAD=0` without `nvapi_cvv` does the same on any card.
  An NVIDIA card shows the processor some 200 to 256 MiB even so. With `XIAOHU_NATIVE_PC_NOREBAR_WINDOW=1` (off until measured) the first 120 MiB of the
  frames' data lie there, which the engine only writes and never says it is done with: constants, and the heap in which the card's programs count
  and list what is to be drawn. The log says what was free before and after ("in what the driver shows of the card's memory"); if a small window
  does not absorb the heap it falls back to ordinary memory, and `crawl.rs` watches it when active.
  Where one copy lies over another a barrier stands between them, but not on AMD's cards under Windows: their driver stops the card for good at a
  global barrier on a queue that only copies. There the list ends, and another goes on with a call of its own (`orderly.rs`; the files' textures are
  copied so, too). `XIAOHU_NATIVE_COPY_BARRIERS`: `1` a barrier on every card, `0` on none.
  `XIAOHU_NATIVE_RADEON_CARRY_QUEUE` (off; for a Radeon that goes by copies, and taken by any card): `1` that queue of our own is one that computes, `2`
  one that draws, and not one that only copies. Nothing else changes: its fence, who waits for it, the order of the copies. AMD's guide for Smart Access
  Memory says a queue that draws or computes copies up to five times as fast out of `UPLOAD` memory the driver has put into the card's, and that otherwise
  the one that only copies is the fastest by a little; and these bytes are wanted at once. Not measured on any card: the log's line "copies in place of
  Resizable BAR" ends with the kind of queue, and says how often a queue waited.
* **Crawling** (`crawl.rs`): on a few PCs the card reads what the processor wrote into its memory in place hundreds of times too slowly: half a frame a second,
  1.9 s of the card's time a frame, nearly all of it in programs that read buffers. By copies the same PC had 54 frames a second. Nothing the card, its
  driver or Windows says tells such a PC apart, and why it is so is not known. So where the frames looked at (`clock.rs`) take the card 180 ms or more, and it is not more than a tenth over its memory, a
  note goes into `card-by-copies.txt` beside the settings, the player is asked to restart, and the next starts go by copies. If the card crawls by copies
  too, the note says so and they are not tried again. It counts for this card, driver and Windows; `XIAOHU_NATIVE_PC_RENDER_GPU_UPLOAD` goes before it.
* **Under Wine** Direct3D 12 is somebody else's, and tiles of a reserved buffer go another way through the driver than buffers of their own. Whether the
  card reads there what the processor wrote is looked at (`alike.rs`): once as the first frame is over, with memory that nobody else has, by each of a
  tile's 16 pages, through a window and as a buffer of its own ("at the start the card ..."); and later now and then in the memory in use. The log
  has both. (Two players on Linux with NVIDIA cards had broken pictures from the first scene on, and lost the card as the world began; in one the card read
  a size from the frames' data that the engine had never written.)
* **The title's own memory is shown to the card only where somebody needs it** (`Space::show`, `Wants`). Some buffers are the processor's and the
  card's at once, without a word when one of them has written; those lie in the title's own memory, which the card reaches over the bus. So do the rows
  of a texture that the processor reads in place (`InPlace`), for as long as the engine has the texture. (Where the card has memory of its own from a
  buffer that is just gone, the rows wait for a later frame's end, 60 of them at the most: `rows for the processor lie where the card has memory of its
  own` in the log is what never got there.) And so does what is named by an address of
  which nobody said what lies there, or until when: rows for one copy, results of queries and clocks. The piece of 16 MiB around it is opened as a
  whole, but only the granules asked for are shown, and it is kept who needs them and which bytes were named.
* **Streamed memory is not.** Windows opens memory for the card by its address, and then reads the first byte of every page and writes it back (`pieces.rs`):
  what another thread wrote there in between is lost, and the page never goes back to Windows. So only pieces that were opened when they were new are
  shown. In streamed memory lie the dents of cars: the engine makes a mesh's vertices anew, in memory both processors use, when something hits it. They get
  a copy when the engine has filled them, like any other vertices (`Buffers::filled`). And a view of streamed memory that no buffer was announced for yet
  shows the place on the card where that will be. (Until 12-23 each such page was opened by its address. In the log that was "did not go back".)
  What still is says so in the log ("OpenExistingHeapFromAddress1"), with who asked and what came of it; memory that does not go back to
  Windows names those of them that lie over it.
* **A buffer of the card's alone takes their place** (`Space::hold`) unless a buffer that both use, or something named beside its bytes, lies in the same
  64 KiB. What was named within its bytes was this buffer, before the engine said so, or is gone: no two things lie at one address. The engine writes a
  buffer's views before it says that it made it; a view nobody has said anything about for 0.2 ms shows the title's memory until then
  (`Views::settle`), and when a buffer takes the place the views written before are written again (`Views::moved`).
* Until 12-23 the whole piece stayed shown for good: after a few changes of the lighting's settings its work buffers lay behind the bus, or partly nowhere,
  and the picture was blurred, dark, and took up to five times as long. The log's `space:` line counts what is named and which buffers lie with
  others; `XIAOHU_NATIVE_PC_RENDER_SPACE=1` writes down each (`vtest\named_memory.py` reads that).
* **Memory goes back.** Granules are dealt out of 1 MiB heaps, or of 4 MiB under Wine and on cards that are not NVIDIA's
  (`XIAOHU_NATIVE_PC_RENDER_BUFFER_HEAP=1` or `4` says which, `0.5` is a trial), the first heaps first. Up to 48 MiB of empty heaps stay for reuse. The rest
  go back to the card after 300 empty frames or five seconds, or at once when the card's memory is short. Places in the windows still show a
  heap's tiles after their buffers went, so before a heap goes those are pointed at
  nothing: they read as noughts, and no stray read finds memory that is somebody else's or nobody's. The field that structures for rays lie in
  does the same with blocks of 2 MiB (`field.rs`). (Until 12-22 nothing went back: at 2560x1440 a trip from the street to the beach left 3.5 GB of
  heaps for 1.4 GB of buffers and 1.6 GB for 0.2 GB of structures, the card's 12 GB ran over, and the game went at 3 to 5 frames a second.)
  A Radeon under Windows keeps its empty heaps, and gives back only as many as bring 896 MiB free (`RADEON.md`, "In the renderer").
* **What there is only so much of is counted** (`room_left.rs`): once a minute the log has a line "limits:" with each as `name now/there are (most)`, and behind
  that what happened when one was full. "nearly full" warns from eight of ten on. Blocks of the views' ring and pieces of the tables' buffer that the card still
  reads are never handed out again: a frame whose follower would not have enough waits at its end, 100 ms at the most, until the card is through with older
  ones (`Blocks::makes_room`), and a draw that still gets none is left out (`Recorder::had_room`). The engine's allocators are all taken after a while, as each page of the frames' memory
  keeps its own until it is used again: that is no fault. `allocators_twice_on_a_page` above nought is one ("Submission"). Its things by name reach 27,000 of 60,000 on the way into the world and fall to 16,000 to 18,000.
* **A frame counts only when the card is through with the older ones** (`ends.rs`). What lists used goes to others six frames after nobody wants it any
  more: granules, textures, views and their places, structures for rays, memory for the processor's copies. That is long enough while the engine waits
  for the card, which it lets fall two frames behind. But a loading screen goes by at four milliseconds a frame while another thread still fills a
  list; lists there took up to 58 ms, and six such frames are over in 25. So all these counters go on together (`Renderer::frame`), and only when the
  card is through with every list that was begun before the last three frames that counted (`Submission::through`, which pipelines go by as well). Until
  then a frame of the engine's changes nothing. After ten seconds they go on all the same, and the log warns: there is a list that does not
  end. The log's line with the frames says how many did not count.
* **When there is not enough**, Windows puts some of it away into ordinary memory, and what it put away stays there for a while after there is
  room again. It begins with what counts least, and by itself Direct3D counts only textures that are drawn to for more than the rest: structures
  for rays in a heap of ours went first, and the light then read them from there, at 3 frames a second. So those come above everything, the
  engine's buffers beside the drawn textures (`card::stays`), and the textures of the files are the first to go. Every five seconds the
  log says what lies on the card and beside it.
* **The old pictures go before the new ones come.** After a change of some settings the engine gives up 2 GB of pictures and makes as much in one
  frame. A texture that is given up otherwise waits for six frames to pass; both sets were more than the card had, and who went through such
  settings quickly had one more with each, until there was no memory at all. The engine puts the new ones into the memory of the old ones: so when it
  makes their *objects*, neither the card nor anybody who records for it uses the old ones. That is the moment (`Textures::make_room`, from
  `Hears::made`): when 256 MiB are waiting, the renderer sees to it that no list of its own is begun that the card is not through with
  (`Submission::still`; none can be begun meanwhile), takes the old ones out of every view (the engine's tables have records of them for longer) and
  lets them go. It takes a millisecond to come to that. If it does not in 20, the frames pass as before. A texture somebody still holds waits too.
  The log tells of both (`pictures anew: …`). When a list first *uses* a new one it is too late for this: others are begun by then, and may have
  copies of views of the old. Doing it there lost the card after eighteen changes.
* **One change at a time.** The next change of a setting goes to the engine when less than 512 MiB of the pictures before are left to go
  (`settings::asked`).
* **Nobody waits for memory.** Memory of the card that the processor sees takes 0.35 ms for each MiB to make and 0.25 ms to give back, whatever
  the size of the heap (a heap only the card sees: 0.2 ms). So a thread keeps 32 MiB ready and gives back what is not needed (`Space::work`).
  Putting tiles behind addresses is work of a queue, done 0.1 ms later (`mapper.rs`). The processor needs none of it: it writes through the
  heap's own address. The card's queues wait for it before the next list, on the card, if it is not done yet (`Submission::run`).
* **What is to be mapped goes to that queue in one go.** One call and its signal take 40 to 60 us, for one tile or a hundred, and until 12-23 each buffer had
  its own, under the lock all others wait at: when a street came into sight, 283 of them took 12 ms of a frame of 38. Now it is only written down, and a thread
  that does nothing else takes it to the queue a moment later, or whoever submits lists before that. Of a place that was asked for twice the last counts.
* A buffer the processor fills is copied there when it is made and at each unlock (`buffers.rs`).
* Memory both read and write at any time is shown to the card where it lies (a placed cross-adapter buffer over it). That takes whole granules of
  64 KiB that Windows gave in one piece. The title commits its heap for both processors page by page, so for this mode it is laid out larger and
  committed in granules, and those the card sees are not given back (`system/memory.rs`).

**Never ask Windows about memory (`VirtualQuery`) on a path that runs in every frame.** It walks to the end of the region of the same kind: 136 us for
64 MiB, 2.1 ms for the title's gigabyte. One such question for each word a queue waits for, under a lock, brought the game from 50 to 10 frames a
second. `files::word` reads one without asking.

The programs name constants by an address below 2 GiB. Constants above get a second, short address that shows the same memory. The stretch for those is
taken as the program begins (`space::keep_low`): where Windows deals addresses out from the lowest on, a PC on which its randomizing of them is switched
off, the drivers and the engine fill it while the game starts. If there is none, the log says what lies there.

The stretch is 1 GiB, and a granule keeps its second address as long as it has memory, so in a long game all of them are given out (in the logs of 36
players after 2 minutes to 98). Constants that get none are copied (`kept.rs`), once until they are written again. The copies need low addresses too:
64 MiB of the stretch are for memory of ours alone (`ASIDE`). Without that the constants were read back from the card for every draw: in one log 17 MB in
the few seconds in which a frame took 44 ms instead of 33.

So with less than a quarter of them left, second addresses nobody has asked for in 600 frames and no view shows go to others, 512 at a time and first those
left alone for longest (`Space::seconds_go`; `XIAOHU_NATIVE_PC_SECONDS_BACK=0`: not). Each says in which frame it was asked for last. Whoever has one: a view
of the engine's, which is looked for among the slots (now and 128 frames ago); the arena, which keeps its own for good; memory of ours, which has them from
`Space::near` and is not in these books; or a list, and frames do not count while one that is older is open or on its way (`ends.rs`). Where frames count all
the same because a list does not end, none goes. `XIAOHU_NATIVE_PC_SECONDS_LOW=1000000` has it happen from the start on. The log's line "limits" says once a
minute how many are taken, how many were asked for lately (those cannot go), how many went back and how many constants got none.

A slow PC can run out all the same: one with 4 threads and 20 frames a second asked for 12,212 in a minute, had 11,335 asked for within 600 frames (30
seconds there), and 532 times there was none. `XIAOHU_NATIVE_PC_SECONDS_HURRY=1` (off until a run has shown it): with less than an eighth left they are looked
at every 32 frames and go after 200. `the_longest_row_without` and `second_addresses_free_then` in the line "limits" say how many in a row were wanted when
there was none, and how many were free then: many free means that only their order was in the way.

The space spans 47 bits; only stretches that hold something are reserved. A view must begin at a multiple of its element, counted from its buffer's
beginning. That is given by where the buffers begin for all elements but one: **texels of 12 bytes** (three floats). For those there are more windows
over the same memory, which begin one and two granules earlier (a granule is 4 more than a multiple of 12), so that one of the three fits any
address (`Space::on_twelve`). They are made on demand; the log counts their granules.

### What lies in the buffers' memory

The line "card memory breakdown" says "buffers 2119 to 2504 MiB (dealt 1800 to 2184, fixed 320)" on a card of 12 GB and on one held to 8 GB alike. What
the dealt part holds, from the lists of all buffers that six standing frames of a test's scenes left on 1 January (`scene/*-buffers.txt`, 1,100 to
1,340 MiB each; a drive has 1,670 to 1,860):

| what | MiB | what a frame names of it |
| --- | --- | --- |
| buffers the card writes itself (the engine's own, made at the start: some 375, about 40 of them of 4 MiB and more) | about 600 | 470; 110 MiB in 8 buffers of 4 MiB and more were named in none of the six scenes (without ray tracing) |
| vertices of the game's files (bind 9, memory flags 0x1601) | 320 to 500 | 40 to 80, by a root address in 99 of 100 cases |
| lists and tables that programs read (bind 8) | about 150 | about 30, by views in tables |
| lost inside the pieces of 64 KiB | about 40 | |
| lost between them: heaps of 1 MiB with holes, and empty ones kept | 70 to 100 in the mean of a drive, 330 and more for moments; 205 to 249 all the time in the log of a player with 8 GB | |

Nothing is there twice on the card: two objects over the same bytes are one copy (4 MiB in all). The heap for both processors (1264 MiB) is the PC's
memory, which the card reads where it lies: it is not in this sum. `XIAOHU_NATIVE_BUFFERS_CENSUS=1` writes the same census with the log's other lines
("buffers' census": by kind, how much in buffers of 1 MiB and more, the different bytes, the memory in pieces of 64 KiB, the eight largest), for a
drive and for an 8 GB card.

### Vertices that rest

`XIAOHU_NATIVE_VERTICES_REST=1` (off by itself until a run has shown it; `render/rests.rs`): vertex buffers of the game's files of 64 KiB and more that
no draw has reached for 600 frames give their memory back to the card while less than 1.5 GiB of what Windows gives us is free (`2`: always). The
title keeps their bytes, and never writes them again, so they come back as they were.

* **Who asks.** A draw's root addresses and vertex buffers, a copy, a build for rays (`Recorder::reach`), and a view a draw makes for itself
  (`Recorder::cell`, `Views::kept_view`, `Views::buffer_ring`, `Views::stands` for a place of the ring) ask `Rests::reached` before they name bytes
  for the card. With nothing to do that is one word loaded, for every 4 KiB one; it notes the frame there.
* **Coming back.** If the bytes rest, `buffers::wakes` holds memory for them as for a new buffer and copies the title's bytes, before the draw is
  written down; the queue that runs the list waits for the memory as it does for a new buffer's. A view's place on the card does not change: the
  card's address of a title address is the same with memory and without.
* **What never rests.** Whatever a view that lasts shows (`Rests::viewed`): a draw names such a view by a table nobody looks into. It is kept for the
  bytes, since the engine writes some views before it says that it made the buffer, until the streamed memory goes. And whatever the engine locks or
  fills again (`Buffers::stays`) or the card writes, by a copy or a view (`Space::card_writes`): the card's bytes may be newer than the title's then.
* **What guarantees that nothing reads memory that went.** One goes to rest only after 600 frames in which nothing asked; a list is on its way for two
  or three. Its memory goes through `Space::let_go`, which keeps it six frames more, as for a buffer the engine gives up. The mark is set before the
  frames are looked at a second time, so a draw that comes between either sees the mark or has left its frame, and that one stays.
* **What it costs.** Coming back: a copy of the buffer (0.2 MiB on the average) and its memory's mapping, on the thread that records the draw. The line
  `buffers:` ends in "vertices that rest": how many may, how many a lasting view keeps, how many rest with how many MiB, how often they came back, in
  how many milliseconds, and the longest.

Reckoned from the six scenes, not measured in play: of 320 to 500 MiB of vertices, 186 to 327 MiB lay in pieces of 64 KiB that nothing else was in and
that the frame did not reach (162 to 286 MiB in buffers of 64 KiB and more); at sea 53 to 66 MiB. A drive reaches more in ten seconds than a standing
frame does.

### Constants

A PC card takes constant buffers on multiples of 256 bytes, the console's on 16. So: constant buffers get memory on 256 when they are made
(`hooks.rs::constants_memory`); the pool of materials' constants hands out blocks on 256 (`pool.rs`, and see Sizes); where the engine asks its allocators for room
for constants of a frame, the number in its code that said 16 says 256 (`on256.rs`, 18 places); constants inside the files' memory are copied once and kept until their 64 KiB are written again (`kept.rs`, which tells by
`Space::stamp`). Whatever is left is copied for the list that uses it and counted (`beside`). Copies of constants that the card itself writes would go
stale; no such constants are copied since they lie on 256 from the start.

### Sizes

The engine has fixed sizes for what it keeps constants in, measured with 16 bytes from one to the next. With 256 they fill up faster, and nothing
of the engine's says so. **Whatever has a fixed size and holds constants has to be watched.**

* **The pool of materials' constants** had 18 MiB, of which the old path used 3 to 13. With blocks on 256 it ran full within four minutes, in
  one burst of 18,000 blocks as the camera came close to the player. The engine's own way of taking a block then answers with the address 16
  bytes before the pool and marks everything up to its cursor as taken for good. Now it has 64 MiB: the engine reads how large the parts of
  the frames' data are to be at one place (`+0xA943918`) and how they are shared out from a list of numbers in KiB (the eighth of the first
  argument of `+0xCC8170`); both are raised before it reads them, and the block, the pool, its map and the views of all that come out right by
  themselves. When it is full all the same, everybody gets the same spare piece at its beginning: a wrong colour, not a wrong write. (Another project makes
  do with 32 MiB, by the bytes in use: 7.7 MiB there, and up to 13.0 in a player's log of ours. But a block of 48 bytes takes 256. The log has both numbers
  now, and the second one decides how small the pool may be.)
* **Pages of the frames' memory** (216 of 128 KiB): a thread that finds none sleeps a millisecond at a time until the card is done with the oldest
  one. A street takes 65 a frame. The log says how long threads waited.
* **The frame heaps** (draw records, transforms, lists of instances) stop the game when they run over; they hold no constants. The log has the
  most a frame used of each.
  At the start the thread that draws may ask for room before the first thread has given them a size (nothing of the engine's keeps it from that, and
  two players' games stopped there a second after they began): it waits until they have one, 15 seconds at the most (`heap_room`).
* **Memory for lists**: one object for a page, see Submission.

## Textures

`textures.rs`. A target, a depth texture or one that shaders write is a texture of ours, made from the engine's description in the PC's own layout
**when something is first done with it**: it is bound as a target, copied into, or a barrier of the engine's says that shaders write it next. The
engine makes 1,190 of them while it starts, 4 GB at 2560x1440 (on the console, too, their memory is dealt out up front); a frame works in 380 to 540, about half
of that. Views written before show nothing; `Views` notes them by the object, and `Views::born` writes them anew when the texture is made. A use
that is missed shows as something missing in the picture, never as a card that stops. The log counts the textures nothing was done with yet and
those of them that have a view for shaders to write. One of the game's files that is copied into becomes ours at its first copy, and begins as the
file's: what is not copied over stays.

A depth texture cannot be written by shaders on a PC. One the engine writes so has a twin for each plane (`Tex::twins`) in a plain format; it is copied
there before and back behind. The engine's formats 118, 119 and 120 are depth formats that are read as 32-bit, 16-bit and packed ones.
(The light classes depend on it: a program writes each block's class into a depth texture, and the lighting's draws test for "equal". Without the
twin whole blocks of 128 pixels stayed dark.)

### What the processor reads

The game's code reads a few textures the card draws (the exposure, what lies under the crosshair, a map's tiles). It lays exactly those out in plain rows
(word 11 of the description is `0x100`), one level and one slice; 68 at the beach. At the end of a frame in which the card wrote one, its rows
are copied to where the title expects them, over the bus into its own memory (`Tex::in_place`, `Recorder::rows_in_place`): 9 MB and 0.38 ms a frame. Items
of the engine's that read a level of any other texture are copied into a block of the title's when the engine asks (`copy_item`). The title reads
either a frame or more later, without a fence. The phone's photo is read by its item's pitch (`read_back.rs`, `photo_rows`): the engine took its rows to
lie as close as their pixels, which slants a photo whose rows do not end on 256 bytes.

Most of those rows nobody reads (the working textures of the water's simulation). Who reads needs the address, and the title has it only if it gave the
memory, wrote it down, or asked the object, which is ours. With `XIAOHU_NATIVE_PC_ROWS_ASKED` (on by itself, `=0` turns it off; `asked.rs`) what nobody has
the address of is left out after its first 64 copies (tiny targets of 4 KiB or less stay copied), and comes at the next frame's end once somebody asks. The textures' line
counts what was left out; among the parts that take turns it is `rows_asked`. The log names each of them once, and says when somebody asks for one later. With
`XIAOHU_NATIVE_PC_ROWS_NET=<frames>` besides, they come all the same once in so many frames: who had a way to them that nobody knows of would find rows
that old at the most.

What is left (12 to 17 textures with some 2.2 MiB a frame by the sea) stays, for nobody knows who reads it: where the memory was given to the engine, its
giver reads there without asking anybody. `XIAOHU_NATIVE_PC_ROWS_LEDGER=1` has the textures' line name these, with how often each was copied since the line before, how its
address got out, and how often the object was asked for it since then. It changes no copy.

Buffers it reads come in rings of three: the card writes one, the engine notes the frame (`+0x53f1950`), and looks into it some frames later. Where the
title's own memory is shown to the card there is nothing to do, but the card's programs work over the bus then. With `XIAOHU_NATIVE_PC_RINGS=1` (off until it
is measured; `rings.rs`) the bounds of the particles' emitters, which take seven atomic operations for every particle, lie in the card's memory. They
are copied right behind the engine's note, and are in the title's memory when the card is through with that list. The line of the buffers counts them.

### Programs newer than the player's pack

A pack is made once by each player. Where a fix in `shaders/replace` leaves a compute program's bindings as they were, its new code is also in the
program (`shaders/programs`, `render/renewed.rs`) and takes the place of the pack's; the pipelines of just those programs are made anew.

One of them, `0aa7934094794dbf` (animation graphs, worked out in rounds), does so on AMD cards under Wine and Proton alone (`renewed.rs`,
`ROUNDS_ON_RADV`; `card.rs` says which card it is). It is in no pack: a pack knows the card, but not Wine.
`renewed/rounds.rs` runs it on this PC's card and on WARP against the same sums done by the processor.

The sun's ray traced shadows (`RTShadowTrace32*`, twenty programs of `shaders/replace`) cut leaves out of their cards: `sun_uv_alpha.hlsli` tests the
leaf's texture at a hit, as the lamps' pass does. They come with the pack, not from here: the lists of lighting tiles they read have another word since
then, and a copy with the old one would undo that. `renewed/leaves.rs` runs the test itself on this PC's card.

### Leaves at night

The program that gathers the indirect light over the frames (`34fb51b8a0312e82`) takes a point's light from the four texels of the frame before that it
came from, by depth, kind and direction. The title's own shows this frame's few rays as they are where none fits, and keeps a light for one frame only where
that of the nearest probe is unsteady: the program that gathers the probes leaves a number from 0 to 15 for it with each point. Leaves in the wind have both
all the time. At night, by the light of a few lamps, they flicker (issue 1216).

Ours (`shaders/replace/light_nearby.hlsli`; after a description of what another port, NOTICE#05, does there, written anew) changes the diffuse light, most of all of leaves (the stencil's kind 3):

* leaves keep a light that fits for 8 frames whatever that number says;
* where none of the four fits, leaves take the light of the frame before from a texel or two further on, by the same tests, counting for 8 frames at most (4 where the point
  mirrors: its reflections go by the same number and have no light from nearby). For leaves a direction up to a right angle off will do;
* all else, and leaves for which that finds nothing either, take the mean of this frame's light round the point, of its kind and at its depth.

In v2026.12.26.01 the second was for every point. Ground that comes out from behind a wheel finds light within two texels only along the wheel's edge as
it was, so a thin ring stood there. pixzl found the same cause, and saw in the game that
the ring is gone with the light from nearby for leaves alone and the mean for all else.

`renewed/nearby.rs` runs it on this PC's card with a made-up picture, and, given a player's pack, beside the title's own program: where a light is found and it is not
on leaves, all eleven things written are the same. At 2560x1440 a run took 0.77 ms where the translated program took 0.85; with a fifth of the points without a
light 1.16, with none at all 1.21, against 0.85 for both. NVIDIA's cards had the translated program in their pack until version 5; it has a form with its views
at registers now (`.compute.tabled`). Nobody has yet looked at leaves with it in the game.

### Textures nobody writes

The engine gives up few of the textures it draws into: what the map, a photograph or a lamp in some room once needed keeps its memory. In long sessions of
players their number grows (1268 MiB after five minutes, 1794 after 95 on a card with 6 GB). The log's line of the textures says how many nobody wrote for
3,600 frames and which sizes have most of it (`stale.rs`), and how much is surely over with: another one was written since in the same memory of the engine's,
or it is as large as the pictures of a frame and none of them. The others may be read without being written, as maps of shadows are.

Some starts keep a second set of the frame's pictures that was drawn into in one frame of loading: 250 MiB at 2560x1440, 500 at 3840x2160 (measured by
Baphomet's agent, six short starts; at 3840x2160 the three starts that had it were the slow ones).

What is surely over with counts least for Windows (`SetResidencyPriority`), so it leaves a full card before the files' textures do; a picture of the frame's
size after 1,200 frames, others after 3,600. (Sizes are compared rounded up to 32: the second set is 3840x2176 beside a frame of 3840x2160.) It counts as before as soon as something is done with it. With room on the card nothing changes. What it gives in
the game is not measured.

## The files' textures

`files.rs` (the books), `files_card.rs` (memory, textures, the queue that copies), `files_tiles.rs` (how a texture lies in its bytes).

The engine streams a texture's levels by itself: it decides which it wants, asks its storage queue for their bytes, and writes the views. The
functions in which it took, grew and gave back their memory are replaced for good (`engine/textures.rs`), so there is no console memory for
them on the PC: where the engine kept an address it has a **handle** (`handles.rs`), which they put where the engine's own
streaming put an address.

| | |
|---|---|
| whole | all levels from one on, read as one piece; a texture that gets finer gets a new handle |
| in place | grows and shrinks under the same handle, one read for the new levels, or one for each level and slice |
| loaded | came whole with its resource; the title's memory is free as soon as the handle is there |

A handle has a row of **changes**: the levels it is to have next. The way of one:

1. Its reads land in ordinary memory of ours (`Blocks`). Requests come in any order and may overlap; bytes are counted once.
2. The thread that brings a read's last byte finds the levels that lie whole in it and lays their tiles out in rows (`Read::lay`, about 2 GB/s for
   each thread), in buffers the card can read.
3. When all reads of a change are there, and it is the handle's oldest, it is completed: a texture for exactly these levels, filled with the rows
   and with the levels the older texture has. If a read failed, or levels in between never came, the older one stays. What is whole is never given
   up for something that is not.
4. The thread `pc-files` makes the texture and sends the copies to a **copy queue** of its own. When that has passed its fence, the slots that show
   the handle are written anew (`Shows::arrived`). No list of the frame waits for it, and no slot shows a texture that is not finished.

Such a texture is written by nobody once it can be seen. It lies in the layout COMMON for good: no barriers.

**Work that is done only once** must not find a texture that is still on its way. The engine copies tiles of a map out of a texture it has just
loaded, once, and lets go of it; on the console the bytes are there by then. A tile copied from nothing stays empty (a patch of the sea was
missing at the beach, in two visits of ten). So a slot says that something is coming (`Views::is_coming`), and a draw or dispatch that is about to
read it waits (`Views::bring`), up to 50 ms, for one that is on its way; never for one that is not there at all.
`XIAOHU_NATIVE_PC_RENDER_LATE_FILES=<ms>` makes all of them late, to see what depends on it.

What somebody waits for goes before everything that is not on its way to the card yet (`Card::first`), with what it builds on: whatever comes before it
for the same handle, and whatever fills a texture it takes levels from. A list takes 16 MiB or 256 textures at most, and no textures move together
while somebody waits. A player's log had a frame of 51 ms with 25.7 of them in one such wait, where 432 textures came at once and others moved. In a
test like that (`how_long_one_is_waited_for_in_a_burst`) the last of 430 textures was waited for 8 ms, and 15 to 18 while others moved, 25 at the most;
now 2 and 3.5, 5 at the most. All of them together take no longer.

Those who bring it stand under the engine's threads otherwise (`render/lend.rs`): with every processor busy such a thread may not run for a while, and
whoever waits stands still for it. So he lends them a rank above the engine's as long as he waits. In players' logs of these versions 569 waits ended
at the limit of 50 ms, most of them for a map of 128x72 the title writes anew in every frame.
Such a one is no work that is done only once: when the title has written a texture 16 times since the slot shows it, it is waited for 8 ms
at the most (`BRING_AGAIN`), and the slot shows the one before.

Whole textures nobody shows any more are kept by their name in the files and their first level, for as long as Windows says the card has room (1 GB is left
to everybody else, and with more than 12 GB a third of what is beyond them), the oldest go first. When the engine wants one again nothing is read.

`XIAOHU_NATIVE_COARSER_FROM_CARD=1` (off by itself: no run has shown it yet; `coarser_from_card` among the parts that take turns). A whole texture that gets
coarser gets a new handle as well, and the engine reads that set from the file although every level of it lies on the card in the finer one it has just
shown. Kept textures answer that only for a set that was there under its own first level before, and on a card of 8 GB, where 320 MiB or nothing is kept,
that is seldom so. With this, a whole set that no kept texture answers is copied by the card from the nearest finer set of the same picture, shown or kept
(`Store::finer`, `Files::open`): no read, nothing unpacked or laid out, the same texels. The job that copies holds its source as one that takes levels of
the texture before it does, so the memory stays until the card is through with that list. The line of the files' textures ends with how many there were.

What the textures on the card are made of no line said. `XIAOHU_NATIVE_FILES_CENSUS=1` (off by itself, `files_census.rs`) counts it at each report: by size,
kind and format, the share of first levels, the kept ones, and the pictures that went back to the level they had within ten seconds (to and fro), with
what of that was read again. It is the number to hold `COARSER_FROM_CARD`, the size of what is kept and a coarser first level against.

`XIAOHU_NATIVE_KEPT_COMES_BACK=1` (off by itself: no run has shown it yet). The kept go in the order they were let go in, whatever became of them before. In a
player's log of 1 January 2027 (RTX 3060 Ti, 8 GB, 3840x2160 with DLSS Performance, the card full, so nothing could be kept) the engine let go of some 180
textures a second and asked for them again while the player stood still: 922 went in five seconds, 878 were brought back from the PC's memory, 2,278 textures
were made and 70 MiB copied, always the same 479 textures of 67 MiB. With this a texture that was asked for again after somebody had let go of it (found
among the kept, or brought back from the PC's memory) stands 8,192 places later among the kept for each time it was, four times at the most, and 96 MiB stay
while the next to go is such a one, although the card's line would let nothing be kept. That floor is not there while anybody asks for room
(`want_free`, `makes_room`), while Windows has moved some out for want of it, or where it hardly promises memory; the kept count least for Windows as ever.

When such a texture is evicted from the card, its detiled rows may be copied to a snapshot in GPU-visible system memory (`CUSTOM / WRITE_BACK / L0`,
one copy queue per texture) and restored by the copy queue without reading the file again, unpacking it, or laying its rows out on the processor.
Snapshots exist only for evicted textures; while a texture lies in VRAM there is no duplicate. A snapshot stays for 30 seconds from its eviction and
is not renewed by restoring the texture into VRAM; evicting the same texture again within that time keeps and renews it. Admission only snapshots
when the card is really short of memory (`room - used < 3/4` of the reserve) or the texture has a live snapshot to renew, so an 11–16 GB card that
fits its working set does not copy cold evictions caused only by the reserve. Captures in flight hold their source VRAM until the copy fence and are
bounded in bytes; failed copies never publish a texture or enter the cache. F1 > Memory > `host_cache` picks `auto` (default, a quarter of the PC's memory at the most, from free RAM and
commit headroom up to 16 GiB), off or a fixed size; F3 shows `RAM CACHE`, `CACHE SAVED` and `CACHE KEPT`.

Memory comes in heaps of 64 MiB, dealt out in steps of 64 KiB; textures whose finest level has at most 64 KiB come from heaps of 4 MiB in steps of 4 KiB. The
first heap with room is taken, so that the last ones run empty and go. When the card is short of memory, and when many heaps have holes, the textures that are
left in the emptiest move together: each is copied into a new place, its slots change over, and the old one goes when the last list that read it
is done. (A trip into the rain went 824 MB over the card's memory before, 52 MB with it.)

On a full card one heap that became empty stays for five seconds, for the next texture that needs one: given back at once it had to be made again a
moment later. A heap is only chosen for that when the others have a stretch for each of its textures, and what moves together never gets a heap made for it. (That much
is free in all of them together was enough before. Where one texture of 5 MiB lay alone in a heap and the others had holes of one or two, it went into a
new heap, which was the emptiest then and the next to go: in the log of a PC with 8 GB up to four times a second, 22,961 heaps and 137 GiB of copies in
one session.) A heap that has to stay is looked at again after 20 seconds. The line of the files' textures counts those ("left as they are for want of room
elsewhere"), and has how many heaps were made and how long that took.

**Nobody hands a slot what it is to show.** A slot hears "look again" and looks itself, under its own lock (`Shows::arrived`, `awaited`: they get a
function to ask, not an answer). Two threads that each carry an answer of their own time to a slot may arrive in the wrong order: the older one stood
there for good, and draws waited 50 ms for something that had come.

Textures of the game's that lie in its own memory at a plain address (about ten in a frame) are read from there by the same books: when the engine makes
an object there, when it closes a lock it wrote through, when its film player has a picture ready, and now and then, for what nobody says.

### What Windows moved out comes back

When the programs of a PC want more of the card for a moment than it has, Windows puts some of it into ordinary memory, and leaves it there when there is room
again. The card reads it there over the bus. `QueryVideoMemoryInfo` goes on counting it as the card's; the counter `GPU Process Memory\Shared Usage`, which
Task Manager shows, grows by it (`strayed.rs`). In a player's session of two and a half hours (12 GB card, 1920x1080 with DLAA) nothing was outside for the
first 45 minutes. Later up to 860 MiB were, with about 2 GB free on the card, and the surfaces of the same place took 12 ms of the card instead of 3.

Graphics inside a processor has no memory but the PC's, and all of it would pass for moved out: nothing of this runs there.

By itself nothing is moved back since 4.1.1: what follows is for `XIAOHU_NATIVE_FETCH_BACK=always`.

Windows does not say what it took. So when 192 MiB or more are outside, and 384 MiB of the budget (1,280 as long as textures nobody shows can make the room) have been free for ten seconds, all textures of the
files move into new heaps, one heap of each kind at a time (`Card::fetch_back`). What is outside after that is something else, and only more than that
starts it again. The log says when it begins and what is left; the line of the files' textures and those
about the card's memory say how much is outside now, and the F3 panel shows it as MOVED OUT from 64 MiB on. Not under Wine, which has no
such counter.

Textures nobody shows give way for it as well ("A full card"), and what those two do together is told there.
With `=1` it is done seldom: only after the card was nearly full (less than 384 MiB left of what Windows gives, whatever limit the player set) and five minutes
apart. While a player's game started, 400 to 656 MiB counted as outside with a quarter of the card in use, and hardly any of it came back.

By itself it is no sure cure. The logs of 12 players of the project this comes from, where nothing gives way for it, have 37 such moves that came to an end.
About a third of those in play brought most of it back, but the frames afterwards were no shorter (many of those players had a limit of 30 fps, where a gain
would not show), and some moves came with a pause of half a second or more. One player's frames went from 33 to 65 to 75 ms within a second of a move's
beginning, and stayed long for 45 seconds.

## A limit for the card's memory

By itself the renderer goes by what Windows gives the game of the card's memory, and keeps a part of that free (`SHORT`, `RESERVE`). `limit.rs` takes
less than that as the whole: `XIAOHU_NATIVE_CARD_BUDGET_MB`, or the menu's "Video memory limit" while the game runs. Everything that asks how much there is goes
by it: whether a card counts as a small one (at the start only), when textures of the files are taken away, the figures, the log.

`XIAOHU_NATIVE_RRB=1` (the menu's "Reverse ReBAR") is for a card that is too small for the textures of the files: when there is no more room, further heaps for
them are made in the PC's memory, where the card reads them over the bus, instead of taking textures away. Only these textures go there: the card
only samples them, and they are far more than anything else. As soon as there is room on the card for a heap, and 512 MiB beside it, one of those outside
gives its textures back and they come again into the card. 2 GiB of the PC's memory stay free. The log's line of the files' textures ends with
"N MiB of heaps beside the card". What it costs in frames is not measured.

F3 names what nobody shows any more and only stays while there is room "KEPT FOR LATER", beside the files' textures. It fills a card up to 1 GiB below what
Windows gives (one of 24 GB up to 3.3 GiB below), and goes first when anything needs the room; so it does not count where F3 decides whether to write the card's memory in red.

## A full card

**A change of size.** At a change of the resolution, the upscaler or a preset the engine gives up all its pictures and makes others in one frame. The first time the
renderer waits for the card in that (`textures.rs`, `make_room`), so that the old ones go before the new ones come, everything else of the old size goes with them
(`reset.rs`): DLSS's features and the pictures made for them, what generated pictures have, and all textures nobody shows. Before that they lay beside the new ones for five
seconds, and 16.6 GB were on a card of 16. The log says what went, how much the card had before and after, and how long it took ("a change of size: ...").
`XIAOHU_NATIVE_PC_RENDER_RESET_ROOM=0`: as before.

Each such change stops the game for 1 to 1.6 seconds. `XIAOHU_NATIVE_PC_RESET_GATHERS=1` (off by itself; `settings/mod.rs`, `upscaler.rs`): while F1 is open a
choice that needs it goes to the engine 2.5 seconds after the last one, and the upscaler and its size go with the others, so several choices make one stop.
With the menu closed it goes as soon as ever. The log: "settings: 3 choices go to the engine together: ...".

When there is more on the card than Windows gives us, Windows moves some of it into ordinary memory, and a frame that needs that takes many times as long. So the
game gives some back before that (`guard.rs`; `XIAOHU_NATIVE_CARD_GUARD=0` turns off what is new in it), in the order below.
What Windows takes first goes by rank. Buffers, tables, pictures and structures for rays count much. While the card is short of memory, the heaps of the files' textures
count by how much of their used bytes is in view (`files_card.rs`, `rank`; a quarter of them is looked at every 250 ms): nothing, and they are the first to go; anything in
view never ranks below normal (and comes back to normal at once when shown again). On a card with room nothing is ranked at all. `XIAOHU_NATIVE_TEXTURES_RANK=0`: all of
them alike, as before. When what lies outside changes by 64 MiB the log says of which rank it is, by Windows' own count (`strayed.rs`, loaded from `gdi32.dll` at run time). The order in which the game gives back:

1. What is only kept for later: the files' textures nobody shows, empty heaps. (Short of memory is a card with less than 768 MiB free; it is so until 832 are.
   With `XIAOHU_NATIVE_FG_ROOM=1` the line also counts what frame generation has yet to take of the budget, half the budget at the most, so that the kept go
   back before it takes it: the card's own look does so as the file textures' did already, `guard::short_line`. Not run in the game yet.)
   These textures also give way when Windows has had 64 MiB more outside for four seconds than while the card had room, whatever it says is free
   (`unseen.rs`). From then on they leave 512 MiB and what went out free beyond what they always do, 256 MiB more every ten seconds while it is still out (every
   thirty once that much is free), and 3 GiB or a quarter of the card at the most. As long as some are left to go, textures move into new heaps to bring
   back what went only with 1,280 MiB free, else with 384 as ever; and while something is out for them they do so from 64 MiB outside on. What is still out after
   that is something else, and does not count any more; but where nothing came back and more can give way they move once more, with 512 MiB more free. Then they
   rest for three minutes, unless 192 MiB more go out. `XIAOHU_NATIVE_KEPT_GIVE_WAY=0`: neither.
2. Detail of textures. A card with less than 10 GiB begins with less and gets more while it has room (`system/aim.rs`). One with more has all the console has, and
   gives some back, down to five eighths, only after three seconds with less than 256 MiB free, an eighth of the way each second. Once
   there has been room for ten seconds it comes back, half as fast.
3. Generated pictures: after ten seconds with 128 MiB more in use than Windows gives. They take 270 to 530 MiB up to 2560x1440, some 860 at 3840x2160, and with 6x there
   up to 1.4 GiB. They come back by themselves when what they took and 128 MiB more have been free for five seconds (a minute, while more than 64 MiB of ours lie
   outside), after a rest of 30 s that doubles, up to 8 minutes, when they had to go again soon; textures kept for later give way to make that room. Our generators
   and Streamline keep the window's buffers and queue meanwhile; Intel XeSS tears down and rebuilds its swap chain to give its memory back.

What Windows gives goes up and down by some 50 MiB all the time; the mean of the last 32 frames counts, and a step of more than a sixteenth at once.

**What goes first when the card is full.** Windows puts what is drawn into above all other textures, the larger the higher (the number for "high", and its size in steps of
10 MB behind it). Our heaps for the engine's buffers get that number too, those of the structures for rays the last one of that range: `MAXIMUM`, which they had, is not
for every program, and a heap that is refused it counts as little as a texture of the files. A picture that counted least for a while gets its size back
(`XIAOHU_NATIVE_RESIDENCY_RANK=0`: the plain numbers). What NVIDIA's library makes for DLSS counts as the files' textures do, though every frame reads it: with
`XIAOHU_NATIVE_NGX_PRIORITY=1` we make it, and it counts as pictures do (`ngx_memory.rs`; off until it has run).

**What is there twice or for nothing.** The card has no depth texture that shaders write, so there is another one beside each that they may write. That
is made when the engine first says that shaders write it (`XIAOHU_NATIVE_LATE_TWINS=0`: with the texture); until then a slot for that shows
nothing. Whoever needs it makes it with no lock held, and waits as for any texture where there is no memory; is that in vain, shaders write nothing there for 30 frames. And what is surely over with ("Textures nobody writes"), was not written for 3,600 frames and is in no list and no view, goes when the card or the PC is short of memory
(`XIAOHU_NATIVE_FREE_OLD_TARGETS=0`: it stays); the log's line of the textures says how much went. That is nothing as a rule, for the engine keeps its views of them.
With `XIAOHU_NATIVE_FREE_DEAD_TARGETS=1` (off by itself: no run has shown it yet) those that were written over in the engine's memory go although views show them, once less than 768 MiB
are free or Windows has moved some out: the views show nothing and wait, as for a texture nothing was done with yet, the memory goes when the card is through with all lists begun
before that, and the engine gets another texture when it does something with the object again (`Textures::dead_go`, `Views::wait_again`). They must have been left alone for 3,600
frames (`XIAOHU_NATIVE_FREE_DEAD_FRAMES`, 600 at the least), and four times as long after they came back once. `=all`: so do pictures of the frame's size that are none of the
frame's. Those may still be read by somebody who has not written them, and a whole set of them comes back in one frame: for measuring only.
On a card with less than 10 GiB, where the budgets of textures follow the room ("Streamed resources" in PC_SYSTEM.md), the dead go already with 192 MiB left before
that limit: else textures would be cut first, and as that keeps the room free, no dead one would ever go on a card of 10 GB.
`XIAOHU_NATIVE_DEAD_BY_PAGES=1` (off by itself) finds more of them. The rule above compares addresses, and the engine lays the same page of its pool behind several. Who has none of its
pages left because others were written on every one since is dead for certain (`stale::buried`). The pause menu is the plain case: when it opens, four pictures of 3840x2160 and a depth
texture as large are made in one frame, 167 MiB, and in a player's log with a card of 8 GB nobody wrote them for the 19 minutes until it was opened again. It goes alone or beside
`XIAOHU_NATIVE_FREE_DEAD_TARGETS`; the log names the first of them ("no page is left"). `=watch` lets none of these go: it says what would, card full or not, and warns
("a dead target is read by") if a copy or a barrier of the engine's reads one that nobody wrote since. That is the check before the other values. If the engine lays other pages
behind its addresses while it runs, only what was written after that counts.

**Accounting and further opt-in VRAM savings.** The periodic log (`card memory breakdown: ...`) and F3 card-memory panel break down all major GPU pools by name: drawn textures,
buffers' heaps (split into dealt heaps vs fixed card allocations vs host-RAM arena tail), file textures, ray structures (BVH, triangles, build benches, places), upscaler & FG
(DLSS/RR/FSR features, NGX allocator callbacks, sharpen intermediates, FG picture buffers), screen & views (swap chain, descriptor heaps, shift/stride buffers, transfer upload chunks),
and residual driver/shader/PSO allocations. Opt-in switches (all off by default, each logging MiB saved) allow measuring: `XIAOHU_NATIVE_TEXTURE_CENSUS=1` (top-40 drawn textures and
never-written totals), `XIAOHU_NATIVE_FREE_DEAD_PROACTIVE=1` (proactive dead & pool-buried target reclamation every 150 frames after 300 idle frames without waiting for `< 768 MiB` free),
`XIAOHU_NATIVE_LAZY_UAV_BIRTH=1` (reclaim allocated-but-never-written targets after 120 idle frames), `XIAOHU_NATIVE_TARGET_ALIASING=1` (placed-heap aliasing with Enhanced Barriers for
non-overlapping console-pool targets on Tier-2 single-queue cards), `XIAOHU_NATIVE_LAZY_COPIES=1` (defer the 32 / 8 MiB constant-copy upload buffer), `XIAOHU_NATIVE_SPACE_TIGHT_HEAPS=1`
(fullest-heap-first packing, 60-frame empty-heap retention, 16 MiB headroom), and `XIAOHU_NATIVE_EIGHT_GB_PACK=1` (test `CARD_SET` without `CARD_LINE` plus `FIXED_ROOM_SMALL`,
`KEPT_BY_ROOM`, `VRAM_HEADROOM`, and `VRAM_PRESSURE` on NVIDIA cards under 9 GiB without frame generation, including `XIAOHU_NATIVE_CARD_BUDGET_MB=8192`).


### Which card has which set

One rule for all of them, in one place (`panels/f1/base/card_sets.rs`, `sets_for`). Three columns say what is on by itself: "today" without a word of
anybody's; "rule 1" with `XIAOHU_NATIVE_CARD_RULE=1`, which is to become the rule once runs on a full card have shown it (`BY_ITSELF` in that file is the one
number to change); `XIAOHU_NATIVE_CARD_RULE=2` adds the newest parts on the cards marked with a star. NVIDIA's cards alone: a Radeon has `RADEON_SAVINGS`, off
by itself, and an Intel card has nothing. The size is what the card shows, or the limit `XIAOHU_NATIVE_CARD_BUDGET_MB` says.

| card | start | today | rule 1 |
| --- | --- | --- | --- |
| 6 and 8 GB (under 9 GiB) * | neither of the two below | package, small | the same, `LAZY_COPIES` and its like being in it |
| | "60 fps" | nothing | package, small |
| | generated pictures, with "60 fps" or without | `CARD_SET` (with `CARD_LINE`) | that and small |
| 10 and 11 GB (9 to 11.5 GiB) * | neither, or generated pictures | full, from 4.5 million points with rays on | full, at every size, with rays and without |
| | "60 fps" | nothing | wider |
| 12 GB (to 12.5 GiB) | from 4.5 million points with rays on | full | full |
| | everything else, also "60 fps", generated pictures, rays off | nothing | wider |
| 16 GB and more | | nothing | nothing |

* **package**: `CARD_SET` without `CARD_LINE`, `FIXED_ROOM_SMALL`, `VRAM_HEADROOM`, `KEPT_BY_ROOM`. **full**: the same four by the parts for a larger card
  (`render/limit.rs`, `TWELVE`). **small**: `FREE_DEAD_PROACTIVE`, `LAZY_UAV_BIRTH`, `SPACE_TIGHT_HEAPS`, `LAZY_COPIES`. **wider**: `FIXED_ROOM_SMALL`,
  `RAY_NORMALS`, `RAY_LIST_SHORT`, `LAZY_COPIES`. The package and "full" go with "small" always.
* **newest** (`=2`, cards with a star): `VERTICES_REST`, `COARSER_FROM_CARD`, `KEPT_COMES_BACK`, without rays `RAYLESS_SMALL` with `PC_HITS_REST`, and the guard `VRAM_PRESSURE_STEADY` with
  `VRAM_PRESSURE_NEAR_STAYS`. `CARD_LINE` rests beside that guard: both make far textures coarser for the same shortage, by two measures. The guard is the one
  thing in all of this that can be seen.
* **Without rays** the normals do nothing, and the short list of places for rays gives 32 MiB, which are there for nothing then. `RAYLESS_SMALL` has the same 32
  among its 176: the two are not to be added up.
* A part's own switch goes before the rule, and so does the switch of each way in which it goes further: `PACK_WITH_SIXTY`, `TEN_GB_SAVES`,
  `SAVINGS_WITH_GENERATED`, `SAVINGS_WIDER` (`=0` with the rule on: not that one). `EIGHT_GB_PACK=0` and `CARD_SET=0` go before the sets that have them.
* `RAY_NORMALS` chooses six programs. With the rule on the process that only compiles goes by it too, so they are made before play.
* The log says `menu: the rule for full cards (XIAOHU_NATIVE_CARD_RULE=…) … Sets { … }` and then each switch it gave.

What is known, one run each: the package gave 630 MiB at 2560x1440 with rays on a card held to 8,192 MiB, 435 of it textures that were only kept and go by
themselves on a card that is really full, so some 270 are real; "full" gave 1,011 MiB at 3440x1440 with rays. Everything else here is reckoned, and no run so
far was on a card that was full in earnest (`XIAOHU_NATIVE_CARD_BALLAST_MB`). `VERTICES_REST` gives back pieces of 64 KiB out of heaps of 1 MiB: what leaves
the card of its 160 to 290 MiB is what the line `space:` says of the heaps, and not that sum.

## A PC with little memory

* **Asked again.** What lies on the card counts in Windows' promise byte for byte. When a heap, a texture or a buffer is refused for want of memory, those who keep
  some give it back, and it is asked for four more times in half a second (`promise.rs`, `again`; `XIAOHU_NATIVE_MEMORY_AGAIN=0`: once). After that was in vain nobody waits for
  20 seconds. Nobody sleeps meanwhile with the books that those who give back need.
* **Pieces for what the processor writes** (without Resizable BAR): those of a burst stay for 5 s, for the next; one is made at the start and kept for when there is none to be had.
* **16 GB or less** (`XIAOHU_NATIVE_SMALL_PC=0`: as any other): 64 MiB of streamed memory stay filled instead of 256, 128 MiB of rows for textures are on their way instead of
  256, the cache of textures in memory takes 1 GiB at the most by itself, and what the driver has mapped of its files goes back from 5 GB free on instead of 3.
* **Textures nobody shows** are kept as long as the card, and Windows' promise with a grown page file, have room (3.9 GB after 15 minutes in the city).
  `XIAOHU_NATIVE_KEPT_TEXTURES_MB=auto`: with 16 GB or less a gigabyte at the most, and down to a quarter while Windows could promise less than 4 GB
  without them; `<n>`: so many on any PC. `XIAOHU_NATIVE_KEPT_TIGHT=1` (off by itself): caps them at 256 MiB under a card budget below 9 GiB (8 GB cards and
  the 8 GB video memory limit, with RAM snapshot capture on >= 20 GB PCs), counts compaction-floor holes on all cards so 12 GB+ heaps do not deadlock near the
  reserve, and on 16 GB or less follows free physical RAM (with 512 MiB hysteresis) as well as commit when `XIAOHU_NATIVE_KEPT_TEXTURES_MB` is unset.
* `XIAOHU_NATIVE_PRETEND_RAM_MB=<n>`: a larger PC takes itself for one with so many (`system/ram.rs`): for trying all of this. `XIAOHU_NATIVE_CARD_BUDGET_MB` does it for the card.

## Views

`views.rs`. The engine names a view by its number in one heap of its own; slot `n` of the card's heap is view `n`, written when the engine writes
the view's record. Programs read a table of words, one for each entry: the slot, or the short address of constants. The words of all persistent
views lie in the engine's order, so its ready tables need no copy at all. A table the engine puts together for a draw is a run of words of ours.

| slots | what |
|---|---|
| 0 .. 606,781 | the engine's persistent views |
| 606,782 | nothing (null) |
| 606,783 | the arena, raw |
| 606,784 .. +3 | tables, shifts, null, strides: the table every root signature has |
| behind | a ring for the views made for one draw |

A raw view on the PC begins at a multiple of 16 bytes; the rest is a shift, which stands in the word of a table and in `t253`.

### Records

The engine keeps a record of 32 bytes for each view and has its device write it (`Writer`). Ours (`records.rs`) are a tag, the kind of view, and all
that a view needs, with nothing to look up elsewhere. Copies of a record are as good as the record. The functions in place of the title's
streaming write views of handles without a device; they come to the same `Writer` (`pc_interop::own_views`).

**A record outlives what it is of.** The engine keeps copies in its ready tables and never says that one is old. On the console such a record shows whatever
is in the memory by then, which does no harm. Ours name the object, whose address is used again, so a record says which of the objects at that address it
means (`resources::Name`: 16 bits that count them). One that is gone shows nothing. (When a setting makes the engine set up its pictures anew, some
2,300 records of that kind are read in a second. Before they had the count, one of a stencil came upon a buffer, and the card's device was gone.)

**No view reaches the card that it could not make**, for it answers with the loss of the device: a texture is asked for its dimensions, levels, slices and
formats first (`Tex::view`, `Tex::target_view`, for the files' textures `files_card.rs`), and the card for the formats it reads buffers in.

**Places of single views go back late** (`given_back.rs`). The engine takes them from a list of free places and gives one back while lists that read it are
still on their way; on the console a counter of the queue holds it. Ours keeps what was given back for as many frames as the card may be behind and
then puts it on the engine's list: 1.3 million in five and a half minutes of driving between two places, at most 38,330 held at a time.

### Copies of records

**A persistent view is always in the slot with its place's number.** Many programs index the heap by such numbers out of the game's data, so nothing may
stand elsewhere, and nothing else may stand there.

The engine fills its ready tables with copies of persistent records. A place of a table need not have a view of its own then: it may **borrow** the slot of
the place it was copied from (`places.rs`). But the engine also makes views in one scratch place, copies them and uses the scratch place again. So a
borrower keeps to the slot only for as long as the view in it is made from the very words the borrower holds; it gets a view of its own before the
lender's slot is written with other words. Nobody borrows from a place that changed within the last 120 frames. (Without this rule a table named
whatever the scratch place held last: the sky's light came out orange.)

## Barriers

`layouts.rs`. Every texture is in the layout `COMMON` at both ends of every list of ours. In a list, three things leave it: what shaders write
(the engine says so by its barriers and by first uses), targets while they are bound, and depth. A barrier of memory waits for everything before it.
A texture's change of layout names exactly what is done in the layout it is written in (`Layout::uses`): with "anything by anybody" on both
sides such a change costs the card 2.6 us, with the use named 0.5 us, whatever else is in the call (`barriers_cost.rs` measures it). With 2,000 to
3,000 changes a frame that was 1 to 1.6 ms. In the lists for a compute queue the programs that draw are not named among them (`for_compute`).

* **The engine's waits as it says them** (`exact_waits`, off; `waits.rs`). A wait for everything between two dispatches is always right, but then the card does
  nothing side by side, and the engine says exactly what waits for what: stages, and what they did to memory. With the switch that is given to the card
  as it is, for all memory (a buffer of the engine's is a piece of one of ours). Everything it is still: on compute queues, in front of and behind commands of our
  own, at the end of every list, at every end of a list of the engine's inside one of ours, for "nothing before", and for a stage or an access nobody here
  knows or Direct3D does not take together. The engine forgets waits itself: for the windows far away, and around the exposure's histogram. Those are put
  in by name; who sees something flash with the switch on and not with it off has found another.
* **Textures that stay where they are** (`TEXTURE_WAITS`, off). What is read and what is copied into are both at home here, so where the engine says "read, then copied into"
  no layout changes and, in the usual form, nothing waits: the copy may write while the program before it still reads. The same goes for a target or a depth
  texture that stays one. The exact form waits there; with this switch the usual one does too, by everything.
* **One wait between two lists** (`ONE_WAIT`, on). Every list for the graphics queue ends with a wait for everything, so the next one begins without one.
  (Lists of compute queues copy rows for the processor behind theirs, and keep both.)
* **One change for each part** (`FEWER_CHANGES`, on). Before a command only the way from a part's first layout to its last counts, for no command has seen
  the ones between. What overlapped before took another call each, and levels that changed one by one a barrier each; now they are parts that have
  nothing in common, joined where neighbours do the same, in one call (`Tracker::settle`). A part that went to and fro leaves a wait for everything. Where a
  depth texture's twins take over, texels are copied on the way, and every step stays.

* **What shaders write leaves home late** (`WRITTEN_LATE`, off until it is measured; `Tracker::writes_late`). What the engine has said shaders write stays so
  over the ends of our lists, and every list for the graphics queue took all of it out of home at its beginning and back at its end, whether anything in
  it wrote it or not: in a drive through the city (4.3.0, 1 Jan 2027) 650 of a frame's 2,250 changes of a layout were those at a beginning, with as many
  back, in 88 lists. (Without the title's compute on queues of its own, 4.2.3 on 31 Dec: 73 of 1,200, in 48 lists. With those queues our lists end at
  every change of kind, as somebody may wait for that, and the draws between two runs of dispatches took everything there and back.) With the switch such a list begins with them at home. A draw or a clear without views that shaders write through, a copy of
  bytes, a dispatch that writes buffers or other textures (`Recorder::written_by`), and a list of our own leave them there; the first command that may
  write one of them, or of which nobody says anything, takes all of them in the one call the beginning had. So a list has no more calls with barriers
  than before, a list that writes none of them has two changes less for each, and a depth texture with twins is not copied there and back for nothing.
  (`COMMON` is read and copied from without a barrier, and written by shaders only in `UNORDERED_ACCESS`: Microsoft's "Enhanced Barriers", "Barrier-Free
  Access" and "Layout Access Compatibility".) The recorder's line counts them: "stayed at home for a list".
* **And by what a command names** (`WRITTEN_NAMED`, off until it is measured; brings `WRITTEN_LATE` with it; `may_write` in `recorder.rs`). Nearly every draw and
  many a dispatch take the title's files out of the view heap, by views of memory without an object of the engine's. By `WRITTEN_LATE` alone such a command may
  write anything, and takes all that shaders write out of home. With this switch each view is asked what it is: one for reading alone that is taken by its place in
  the heap writes nothing, for our slot is made as a view for reading by the same word, and one of a buffer writes no texture; and draws are asked by their
  views as dispatches are. A texture without an object that is there to be written, and what cannot be read, may still be any, and then all goes as before.
  Reckoned from 13 frames written down with the second queue (1 Jan 2027): of the changes at the lists' beginnings `WRITTEN_LATE` alone leaves a little over half,
  this about a quarter.
* **What is not needed any more** (`DISCARDS`, off by itself). The card has no depth texture that shaders write, so the texels go to a twin and come back. Where the
  engine says that what was there is not needed any more (`DISCARD`, as it does in front of two of the three programs that write the scene's depth), nothing
  is copied there; what the program leaves comes back as ever.
* **Only what differs goes to a twin and back** (`TWIN_PLANES`, off until it is measured; `layouts.rs`, `Twin`). The scene's depth with a stencil (the engine's
  format 118, the size of the picture before it is enlarged) went there and back twice in a frame, both planes each time: 0.235 ms in a trace of an RTX 4070 (1 Jan 2027).
  `CS_GenerateMaterialMasks` writes both planes, the reflections read them, `CS_MaterialTilesInitial` writes the stencil alone, and the lights are drawn against both.
  So before the second program the twins have all of it still, and behind it the depth is as it was: with the switch the second way there is left out, and the
  second way back has the stencil alone. That takes nobody's word for anything. A plane counts as the same on both sides from the copy on until something may be
  drawn there, a copy of ours has the texture, or a command may write the twin, which the views it has say (`Recorder::planes_written_by`; a command nobody says
  this of may write both). It holds within one segment of the engine's, whose lists run one behind the other, for textures of one level and one slice, and for none that a
  compute queue ever handed over. Depth without a stencil that a list takes there and back and writes nothing of stays as well. (Our classic engine has the same as `XIAOHU_TWIN_ONE_PLANE`.) The recorder's line counts the planes that stayed.
* **And the engine at its word for both planes** (`TWIN_ANEW`, off until it is measured; brings `TWIN_PLANES` with it). `DISCARDS` copies depth with a stencil there
  whatever the engine says, for a program that writes one plane would bring the other's old texels back. Where it is counted which plane was written that does not
  happen, so here the first way there is left out too, if the engine says `UNDEFINED` and `DISCARD` of both planes, as far as is known in front of
  `CS_GenerateMaterialMasks`, which writes both planes of each pixel. What a program leaves out of a plane it does write is as old as the twin is: look for holes.

All of these are parts of `engine/parts.rs`: `XIAOHU_NATIVE_PC_PARTS=exact_waits,one_wait,fewer_changes,discards,twin_planes,twin_anew,written_late,written_named,nothing` has them take turns in one run and says what each is
worth.

## The recorder

`recorder.rs`: one for each context of the engine. It opens a list at the first command, compares the context with what the list has, and sets
what differs. A draw waits for a pipeline that is not made yet, up to five seconds (`XIAOHU_NATIVE_PC_RENDER_WAIT=0` leaves it out instead): the engine draws
many things once and keeps the result, and a draw that is left out is missing for good. The engine's own small object for a pipeline is made there and
then as well: for nearly all it draws the engine would put that on a list for a thread of its own, and leave the draw out meanwhile. Where the driver has been at one pipeline for more than half a
minute, no draw waits for that one any more: it may never be done with it, and every frame would wait its five seconds. What cannot be drawn is counted
by reason, and the first of each reason is logged.

The recorders of the engine's threads share no counts: each has its own and hands them in when a list ends. Adding to a shared one from eight threads
at each draw cost a third of the frame.

With `XIAOHU_NATIVE_PC_FEWER_LOCKS=1` (off until it is measured; the part `fewer_locks`) a draw or a dispatch has up to five locked instructions less: two for
each of the two times it takes the list from its keeper, and the one that asks whether the engine said something. The words of tables, views and most of what a
driver records are written to memory for which the processor gathers what it sends, and the first locked instruction behind that waits until all is sent
(EngineHook's sources say about 85 ns on a Zen 4; not measured here).

With `XIAOHU_NATIVE_PC_RENDER_RELATIVES=1` (`relative.rs`; by F1's row on where nobody chose, but for a Radeon and Wine) fewer draws wait. A pipeline has a usual form and one that leaves out pixels of
each four, for what fades. Where the second is not there yet and the first is, that draws the world's colours, whole, until it is; where only the second is there it draws
in any pass and leaves nothing out. Everything else waits as before, and nothing is left out for it: a thing whose depth was drawn first and whose colours were left out
would be a hole.

With `XIAOHU_NATIVE_PC_RENDER_DEFER=1` (`defer.rs`; off by itself, and not yet seen in the game) such a hole is the price for a frame that does not stand. A draw whose pipeline is
not there waits for what lies on disk, all draws of a frame together no longer than 4 ms. For anything longer it is left out, and its pipeline is made before all that nobody stands
still for, on all threads for pipelines but one. That goes only for draws whose result lasts for one frame: the G-buffer with the depth before it (the engine's phases 65, 67 to 71
and 73 to 77), the sun's four shadow maps (23 to 26) and what is seen through (13 and 14), and there only for what has a depth test, writes nothing but its targets, is no picture
over the whole screen, and whose pixels the engine does not count. `defer.rs` says how that was found out, and why lamps' shadows (21) are not among them. Dispatches and all other draws
stand as ever; so does everything until the world has been drawn for 3 seconds and 90 frames without a load or a menu, and as long as 64 pipelines or more are missing at once.

What is to be seen of it: a thing nobody drew before comes a moment late, usually by the 100 to 400 ms its compile takes. Where its depth was drawn before its colours, there is a
dark shape of it for that long; where that was not, what is behind it, be it the sky under a piece of road. (One still drives on it: only the picture is missing.) A shadow of the sun is
missing alone. Nothing is missing for longer than 3 seconds without a pause; then the draw stands for the rest, as without the switch.

For a second after a frame that took much longer than usual nothing is made ahead (one pipeline every 5 seconds goes through). Non-deferrable pipelines (compute dispatches,
graphics pipelines without a depth test, and UAV-writing graphics pipelines) are preloaded ahead of deferrable ones, extra kept compute pipelines from the usual list are
preloaded after the world is drawn, and eviction drops idle deferrable pipelines before any non-deferrable one. Background preloading (`Ahead`/`Beside`) pauses while any
foreground or deferred pipeline is queued or in flight, caps to one worker during play to avoid Windows' `D3DSCache` lock contention, and has its thread priority raised back
to normal if a waiting draw needs a pipeline it has already started. The log has a line each minute: "pipelines that were not
there, in the last minute", with how many draws were left out, in how many frames and passes, the longest time something was missing, and the waits; and one for each of the first 64
pipelines draws went without.

Corner cases that are the console's: rectangles are three corners (`Rectangles`), fans and quads use the engine's own index buffers, a part of
each quad of pixels is drawn by the program's own form for it (stage `Quad`).

### A second thread for long jobs

`scribe.rs`, off until it is measured (`XIAOHU_NATIVE_PC_SCRIBE=1`). In a job that usually takes 2 ms or more (`engine/order.rs` knows) the recorder has a stand-in
for its list: an object with the API's own table of functions, of which some forty only write the call down in a ring. A thread of ours makes the calls on the real list
meanwhile. All other functions have the ring done first and go to the real list, and so does the end of the list, so nothing outside `Recorder` knows of it. Where the
second thread has no processor the recorder makes the calls itself, a few at a time. There are one, two or four of them, by the processors. No list has one while the
card's time is taken, its commands are written down, or the runtime keeps them for a lost device.

### What the driver's calls cost

`call_cost.rs`, a measurement, off by itself (`XIAOHU_NATIVE_PC_CALL_COST=1`). The card's time for each piece of a frame is in the records; what the processor spends inside
the driver was in none. With the switch the recorder reads the processor's counter before and behind each call of ten kinds (a pipeline, a root signature, a block of
words, an address, a table, vertex and index buffers, a draw, a draw the card counts, a dispatch, a dispatch the card counts), and every thirty seconds the log says for
a frame how many there were of each, what they took together and what one took: `PC renderer: the driver's calls, for a frame over 1800 frames (...): 0.620 ms in 7500
calls; 1500 pipelines 0.300 ms (200 ns each); ...; of 2271 draws 2268 with a root signature of more than 13 words (53.0 words on average)`. The clock's own part of each call
is measured at the start and taken off. Off, each place asks one flag. Each thread counts for itself and hands its numbers in after 2048 calls. With a second thread for
the driver's calls (above) what is timed in the long jobs is the writing down: leave that one off. It is there for cards we do not have: the same line from an NVIDIA and
from a Radeon card, at the same place of the game, says what is AMD's driver's ("The driver's processor time" in `RADEON.md`).

### Big buffers beside the engine's threads

`porter.rs`, off until it is measured (`XIAOHU_NATIVE_PC_PORTER=1`). The copy of an unlocked buffer of 256 KiB and more is left to a thread, in pieces. Before lists go to
the card, before a word is written that it waits for, before other bytes go to the same place and before the memory goes back, whoever does that sees to what is left,
and copies along.

### Additional measured CPU/recording switches (`engine/parts.rs`)

All four below default to off until measured and can take turns in one run via `XIAOHU_NATIVE_PC_PARTS`:

- **Direct draw-binding slot lookups** (`XIAOHU_NATIVE_PC_SLOT_INDEX=1`, part `slot_index`): replaces binary search over shader binding slot ranges with an O(1) `u64` bitmask + `popcnt` lookup in `render/plan.rs`, alongside inlined hash integer writers in `render/fast.rs`.
- **Sharded live texture table** (`XIAOHU_NATIVE_PC_TEX_SHARD=1`, part `tex_shards`): spreads `render/textures.rs` live-object lookups across 32 cache-line-padded `RwLock` shards to cut lock contention across recording threads.
- **Sibling shader preloading from disk** (`XIAOHU_NATIVE_SHADER_KIN=1`, part `shader_kin`): on the first draw of a pipeline, queues nearby creation-order siblings with the same fixed-function state (`render/kin.rs`, `pc-kin` background thread) from the disk cache only (`Missing::Nothing`), bounded by 2 GiB free RAM headroom.
- **Pipelines by place** (`XIAOHU_NATIVE_PC_PIPELINES_BY_PLACE=1`, part `pipelines_by_place`; off until two drives have shown it): what draws came to want while the camera was in a square of the map (64 m; what no draw had wanted for 60 s, so that its state may have gone) is written down in `squares.bin` beside `drawn.bin` (every half minute), and asked for from disk when the camera comes near that square again or is three seconds from it, at most 48 a second, behind all that draws wait for (`render/by_place.rs`, the thread `pc-by-place`; the camera's place from `engine/camera_place.rs`, read only where the title's code names it as expected). Nothing is compiled for it, and only what this PC's own list has is asked for. Why: where the driver keeps 512 MiB only 4,096 states may stay, so states go and come all through a trip, and a draw whose state is away stands for it; in the drives of 31 Dec 2026 (1,017 s in the world, RTX 4070, 60 frames a second) that was 25 of the 31 frames over 33 ms and all 6 over 50, up to 154 ms when the pipeline stood at the lock of Windows' file. The log's line `pipelines by place:` has how many came and how many were asked for; the line `pipelines:` ends with how often a draw stood, which is what should fall.
- **What is made ahead makes way** (`XIAOHU_NATIVE_PC_BESIDE_YIELDS=1`, part `beside_yields`; off until it is measured): a draw that stands for a pipeline has those asked for that earlier runs met beside it, some 50, and all but two of the threads make them at once. The next draw that stands then shares the driver's lock and Windows' file with them: on 1 Jan 2027 such threads ran 17 to 35 % of the 35 to 67 ms one took from disk, and frames of 75 and 84 ms had 6 and 8 that stood still together. With it none is begun ahead while a draw stands, and while somebody plays one at a time; one begun already that a draw comes to want goes at the usual priority. It is the order of `XIAOHU_NATIVE_PC_RENDER_DEFER=1` alone: no draw is left out. Look at how often a draw stood (`pipelines:`) too, for its neighbours come later.
- **SIMD changed-buffer comparison** (`XIAOHU_NATIVE_PC_AVX512=1`, part `changed_avx512`): compares 4 KiB upload-buffer chunks in `render/changed.rs` using AVX-512F (256 bytes/iter, 4×64B) or AVX2 (128 bytes/iter, 4×32B) with scalar tail fallback.

### Buffers the engine fills straight on the card

`through.rs`, on by itself (`XIAOHU_NATIVE_PC_WRITES_THROUGH=0`: not). The engine fills a buffer in its own memory, and at the unlock all of it is copied to the card.
Eight places do nothing between the lock and the unlock but fill it, and nobody reads the title's memory of these buffers afterwards. Theirs go straight to the card:

| the title's code | its ring | bytes of a buffer | what it does |
|---|---|---|---|
| `+0xB5C84F` | `0x983C140` | 1.46 MiB, all of them every time | one `memcpy` |
| `+0x27B0478` | `0x78A99C0` | 512 for each entry | one `memcpy` |
| `+0x16F0537` | `0x8406410` | 0.33 or 0.53 MiB | one `memcpy` (rays) |
| `+0x16F0638` | `0x8406418` | 1.13 or 3 MiB | one `memcpy` (rays) |
| `+0x16F07F8` | `0x8406428` | 20 for each entry | one `memcpy` (rays) |
| `+0x16F1E29` | `0x8406370` | 1.03 or 2.75 MiB | one `memcpy` (rays) |
| `+0x550D12B` | `0x8527C30` | 0.26 MiB, all of them every time | one `memcpy` |
| `+0x757C9` | one for each scene for rays | 64 for each instance | a loop from the first entry to the last, two stores each |

* **`memcpy`**: that one call is ours, and copies to the card what it would have copied to the title's memory. How much it is is known, the card's memory may lie in any
  number of pieces, and nobody gets a pointer to it.
* **The loop** gets the card's memory as the lock's pointer, as EngineHook does it for every buffer; only where that is one piece. (The memory behind buffers is dealt
  out by 64 KiB, on NVIDIA's cards from heaps of 1 MiB.)
* **As ever** where the processor does not see the card's memory (no Resizable BAR), in memory both see, in the frames' data, and where two buffers share bytes.
* **The title's memory is old from then on.** So before the engine fills such a buffer as ever again (the part takes turns), what is behind the new bytes comes back from
  the card, once. Should anybody else unlock one of them, the log says so (`by strangers`).
* **What is not among them, and why**: the materials for rays (`+0x16EF8F1`, 0.91 MiB): the lock's pointer is kept in a variable (`0x84063D8`), and other functions write
  there, in any order. `0x7BE0328` (2.5 MiB) and `0xA92D460` (0.69 MiB): locked in one function and unlocked in another, with the lock in a variable in between.

`XIAOHU_NATIVE_PC_WRITES_THROUGH=check` writes both ways and compares: the first and the last page written, and 32 KiB more, further on each time. It does not see
whether somebody reads the title's old memory: that is known from the title's code alone. The log's line "buffers:" has how many buffers and MiB a frame went there,
what was not copied at the unlock, and what that is in milliseconds, by how long our own copies there took.

## Pipelines before play

The engine creates every pipeline it has while it starts, some 84,000, and never says which it will draw with; it draws with a few thousand. The first
compile of a pipeline takes the driver 100 to 400 ms, and with `XIAOHU_NATIVE_PC_RENDER_WAIT` a draw stands still that long: the first visit to a place
stuttered for half a minute. So, as other games of the PC do it, everything is compiled before play and kept:

* **`compiled.rs`: what the driver made** (its "cached blob") is kept in `pipelines/pc/` of the cache folder: `pipelines.bin` with the blobs one
  behind the other, `pipelines.list` with a line of 48 bytes for each. Both only grow, a blob first and its line behind it, so breaking off costs one
  pipeline at the most. They begin with the card, the driver's version and the build of Direct3D (the program's own, `D3D12\D3D12Core.dll`; what
  one build kept another refuses, Windows' own too): with another one both begin anew. The name of a blob is made of the
  pipeline's description, its root signature and the digests of both programs, so a changed program makes only its own pipelines compile again.
  A blob the driver refuses is counted and made anew. From disk a pipeline takes about a millisecond, but only if its other half is there, too:
* **The other half is with Windows.** The blob has the first half of the compiler's work, five sixths of it. The code the card runs is the second. The driver
  gives that to Windows, which keeps it in a folder that belongs to the path of the program (`D3DSCache\<number>` in the user's `AppData\Local`), and
  no call says whether it has one. Where it is missing, a pipeline with a blob takes 14 ms in the middle and up to 660, and for each the driver's own threads
  ("D3D Background Thread") go on for 0.28 s behind the game's back. So `finished.rs` writes down the names of those that were made in a program at this
  path (`finished-<number>.bin`, beside the blobs). It begins with the time Windows' file was made: if somebody empties the folder, as Windows
  offers when it tidies up, there is another file afterwards, and nothing counts as finished.
  Where that folder is not among the files of the process that compiles, a list of our own stands in for it (`finished-own-<number>.bin`, one for each path of
  the program): all is made before play, once for a driver, and the log says so. Until 4.1.3 everything with a blob counted as finished there. The game says it,
  too, once it waited for six such pipelines, and then all are asked for once more at the next start, and not again.
* **And Windows' file is not always at hand.** It is a database that every lookup of the driver's goes through. While the game runs the driver compiles some
  programs again by what it saw of them, and puts them in there; once a minute or so Windows works 4 MB of its journal into the file, which takes 60 to 90 ms on
  this PC's disk, and whoever looks for a program meanwhile waits that long (`D3DSCache.dll` holds a lock; seen in the stacks of the long frames of 12-23). In
  22 minutes of driving this made nearly all of the longest frames. Seven of ten programs made in that time had been drawn with before and were only not
  there. So all of those are made at the start, and stay (below). For one a draw waited 20 ms and more for, the log says how much of that its thread was at
  work: next to nothing means that it stood at that lock.

  What was tried with 568 pipelines that had been drawn with, on one thread, each time in a program at a path the driver had never seen
  (`trial.rs`, 12-23, driver 621.47):

  | | made in | the driver's own threads |
  |---|---|---|
  | with our blobs | 27.5 s | 160 s |
  | the same program started again | 0.9 s | 1.4 s |
  | with blobs taken anew when the driver was through | 26.9 s | 157 s |
  | from a library of Direct3D's (`ID3D12PipelineLibrary`) | 26.9 s | 157 s |
  | started again without the driver's own file (`NVIDIA\DXCache`) | 0.9 s | 1.4 s |
  | started again without Windows' folder | 27.3 s | 158 s |
  | started again without blobs | 118.5 s | 1.3 s |
* **`ahead.rs`: what was drawn with** is written down in `drawn.bin` when a draw first wants it, and every two minutes which of them were drawn with
  since. The next start makes them, three quarters of what may stay (below), behind what draws wait for: what was drawn with last first, because that is
  where the player goes on.
  (The lists of the last minutes begin so that a version that does not know them passes over them. When there is too much of them, a start writes the
  file anew in the order they say.)
  What is drawn with for the first time where a player comes into a shop stands together in that list, too. With `XIAOHU_NATIVE_PC_RENDER_BESIDE=1` a draw that has to wait for one of its
  pipelines has the 64 or 128 beside it made as well (`Beside`, at most once a minute for each piece of the list, and only what is on disk). A draw asks
  for its pipeline when it needs it, so without this they come one behind the other: 64 of them from disk took 76 ms in the middle of twelve groups and
  134 at the longest, asked for together 23 and 48 (12-28, the test `what_draws_wait_for_pipelines_that_are_wanted_together`).
* **`usual.rs`: what runs usually draw with.** What a run draws with for the first time comes from disk in the middle of play, and may stand at the lock
  of Windows' file: up to 976 ms for one in a run of 12-24. In two walks of 150 s through the city (12-28, RTX 4070, Ryzen 7 9800X3D) 43 of the 45 frames of
  35 ms and more that the log names stood still for such pipelines. But other runs were there before. So this program carries what those drew with, 8,449
  pipelines with the engine's descriptions (`render/usual.bin`, in the form of `drawn.bin`, first what was drawn with in most stretches of two minutes of native runs, then what most lists have). A start makes these, too, behind what
  this PC drew with and within the same room, as far as they are on disk; with less than 9.5 GB of memory free (or left for Windows to promise) only the first 3,072, with less than 8 GB 2,560, with less than 6 GB 1,024, with less than 4 GB 256. The step before play
  compiles them first, also where no list of the engine's pipelines is there yet. Of the 3,476 the native engine had drawn with by then, our classic engine's
  lists alone have 3,468. `XIAOHU_NATIVE_USUAL_LIST=0`: without the list.
  The file is made by a script from the lists of our classic engine and those of native runs. It has hashes of the game's programs and the states they draw with.
  The log says when everything is there (`what was to be made ahead is there ... s after it was begun`), and the line `pipelines:` ends with how often a draw stood
  before one that was not.
  Where this PC's own list leaves no room at all, the carried list is not looked up on disk (`Programs::usual`; after pull request 24): a player's log of
  4.2.1 had 136 ms of a start for 2,856 recipes of which none came in (`made ahead: ... (136 ms); of those 0 are not on disk and 2856 find no room`). The
  line then counts the whole list as finding no room, and says nothing of what is on disk. Not measured here; the same log gives 3.96 ms of a thread for a
  pipeline from disk with six at once, against 1.6 ms alone, so a start is as long as the number it makes times what the driver takes, not the reading.
* **Not all stay.** The driver has 0.3 to 0.5 MB of ordinary memory for a state, none of the card's. The engine's 84,000 are out of the question, and all
  that was ever drawn with grows with every hour of play. So 4,096 stay at the most, 8,192 on a PC with 32 GB, or with 16 GB of which 10 are free as the
  game starts, and 16,384 on one with more, but 4,096 wherever NVIDIA's driver has less than 1 GiB for the game's programs (its usual 512 MiB, without the
  launcher's tool), and with 16 GB also where it does not say
  (`XIAOHU_NATIVE_PC_RENDER_PIPELINES=<n>`): once a second
  (`Pipelines::turn`, the thread `pc-pipelines`) those nobody wanted for longest go, but none that a draw wanted within the last minute. When a
  draw wants one again it is made from disk, in two thousandths of a second. The driver does not give the memory back to Windows, but takes it for the
  next ones: 4,454 pipelines made one after the other took 1.1 GB when 1,000 could stay, and all of them together 2.0 (`ahead.rs` has the test that
  measures it).
  * A draw first notes the turn in the pipeline and then looks for its state; who takes the state away takes it first and looks at the note then. So one
    of the two always sees the other. A draw that finds none asks for it behind the same lock the state is taken away under.
  * A list does not hold on to the states set in it. One that was taken away goes when the card is through with all lists begun before that
    (`Submission::through`).
* **`prepare.rs`: the step before play.** What is kept is of use to one driver only, so a first start and every new driver leave nothing. The start then has
  everything compiled that the engine is known to create, and shows a window (`panels/waiting.rs`): how far it is, how long that takes, and "Play now" for
  whoever does not want to wait. What is done by then stays, and the next start goes on there.
  * Whether something is missing takes two seconds to find out (the lists have 111,000 pipelines, and each asks for its programs in the pack). From a hard
    disk it was 36, so the pack is read ahead there, in order: 6. Once nothing is missing, `ready-<number>.bin` says so (a number for each path the program
    was started from), with a name made of the card, its driver, the build of Direct3D, the pack and the lists, how long the list of what is kept was, and
    which file Windows had its half in. With that a start looks at six files.
  * Another process compiles: this program once more, from the same place, because of Windows' half. So what the compiler takes of memory goes with it. It
    runs below normal priority, on all of the processor's threads but two. The two share a page of memory: how many are done of how many, whether the game
    wants to begin, and at the end which files the driver and Windows have something of it in. If the game goes, the other one does, too, and one that
    gives no sign of life for two minutes before it has said how much there is to do is ended. Its log is a file of its own beside the game's
    (`...-pipelines.log`), and each one that follows a crash has another.
  * **When the driver's compiler crashes** it takes that process with it (`broken.rs`). What is written by then stays. In the shared page each thread also
    notes the name of what it compiles, and that outlives the process; so whoever started it starts another, which first makes what was in hand then,
    one at a time. A pipeline it crashes on alone, too, goes on a list, `broken.txt` beside the blobs, with its name and programs, and the log says so: first `for now`,
    and then it is made alone once more, for a compiler that found no memory crashes as well; if that crashes, too, `for good`. A line with neither word is of 4.0.0,
    which left out for good after one crash alone, and is tried again once. What is on the list
    is not compiled, here or in play: what draws or computes with it is left out, as with one the driver refuses. The names are those of the
    blobs and the list begins with the same card, driver and build of Direct3D, so with another driver or another program everything is tried again.
    One the driver refuses after more than a minute goes on the list, too: a driver took all of the PC's memory and minutes over a program of ours, at
    every start again. And where it is one of ours that runs in the place of the pack's (`renewed.rs`), the pack's own runs again.
    Some older NVIDIA drivers refuse the 32 forms of one program at once, on RTX 30 and 40 cards, at every start: the pass that gathers the light of lamps. The pack
    has those in a second, plain form (MAKING_THE_PACK.md, form 3). When the driver refuses the usual form, that one goes on the list and the plain one is made in
    its place, in the same start; whoever has a driver that takes the usual form never sees the other.
    **A form for NVIDIA's cards the driver does not take** (`nvidia.rs`) has the usual one behind it. Where both bind the same, that is made in the same
    pipeline. The others find their views another way, so the usual one is a pipeline of its own (`Shared::usual_for`), and draws go on with that and its plan
    (`Made::instead`); it is made after the other was refused, so what draws with it may be missing for those frames. The refused one goes on the list, and
    from the next start on only the usual one is asked for. So it is with one the compiler crashes on, from the start after. A usual one that is refused
    as well does not go on the list, unless there is a plain form behind it, nor does any that is not what was written in the pack (`Pack::came_to_harm`). The log says `FORM NOT TAKEN` with
    the programs, and `THE PACK LACKS PROGRAMS` with the switches that are on while `render.pack` has nothing for them; REPORT has both.
    So that no PC stands still over such a program even once, the process looks at its own memory ten times a second (`filling.rs`). With 16 GB, or with
    half of the PC's while less than an eighth of that is free (or Windows has less than 2 GB left to give), it ends itself with Windows' error for no memory.
    That counts as a crash: what was in hand is made alone, and what takes as much again alone goes on the list. (4,000 pipelines on 14 threads: 1.2 GB at
    the most, no more at the end than after the first thousand.)
    In play it is another question, for the game has 10 GB and more of its own there. So the game looks once a second at what the driver has been compiling
    for longest. When that is one pipeline for a minute, and since it began 4 GB have come to the process with little left as above (or 16 GB, whatever is
    left), the pipeline goes on the list and the game begins again without it, with its saves on disk. If the list cannot be written, the game only ends.
    **No pipeline stays on the list because the PC was short of memory** (`XIAOHU_NATIVE_MEMORY_BLAME=0`: as it was before). In play nobody can tell the
    compiler from the rest of the game that grew meanwhile, so that one stands there "for now": the game begins again without it, and before the next play it is
    made alone. If it is made, it is off the list; if it takes 4 GB for itself, it stays. When the process that compiles ends over one that is made alone
    while the PC has less than 2.5 GB free (or Windows less than that to give), and that one had not taken 4 GB itself, this round goes on without it, the game leaves it out for now, and the next start tries again
    (the slot's `SHORT` and `ASIDE`). That is asked right before the driver gets it, ten times a second while it is at it, and by the next process once more; and where there
    is no memory for one that is to be made alone, it is waited for, twenty seconds in all, and with less than a sixteenth free it is set aside without a try. What the driver refuses at such a moment is not put down either, and in play it is asked again three times.
    So many threads compile as there is memory for: all with 5.75 GB free (14 of them), one less for each 256 MB below that, one always. The maker of the
    pack does the same, from 5 GB on (`XIAOHU_NATIVE_MEMORY_WORKERS=0`: all, always).
    (The longest of 1,043 pipelines that players' draws waited for was there after 3.3 seconds.)
    What takes too long is measured by a clock that stands while the PC sleeps (`xiaohu_native_core::Awake`).
    After 30 crashes, or three in a row that brought nothing, it is over, and the next start goes on there. Only an end by an error of
    Windows' (0xc...) is a crash; one that was ended from outside is none.
  * With AMD's compiler (a Radeon under Windows) some of this is otherwise. It takes 400 to 600 MB a thread and is known to crash under load, so 8 threads compile at the most,
    6 on a PC with 16 GB and 4 with less than 12, one less for each 600 MB that are missing; in play 6, or 4 with 16 GB and less. (A number the player chose counts.) An end by a warning of
    Windows' (0x8...) or by a library that gives up (3) is a crash there, too. A pipeline it has been at for five minutes among others, or for two alone, it does
    not come back from: the process ends itself then as one that crashed (twice as long while the PC has no memory left; what was made alone then is left out "for now", and
    for good if it is so again). One that is found so does not use up the patience: only after four such ends in a row that found nothing out, forty minutes for all of them, or
    fifteen in which nothing came at all, the game begins, and the next start goes on. One it refuses goes on the list as well, for this build of ours, or every start would ask again.
    And in play what it has in hand stands in `in-hand.bin`, a file that is memory: if the game crashes (not if somebody closes it, or the card stops), the next start leaves that out "for now", and the step before the
    play after that makes it alone. None of this has run on such a card yet.
    In play such a crash ends the game, but for AMD's compiler under Windows (`parked.rs`; `RADEON.md`, "In the renderer").
    AMD's driver has the other half in files of its own, not in Windows' folder. With `XIAOHU_NATIVE_RADEON_FILES_WATCH=1` (`amds_files.rs`; off by itself) a start that finds
    less than half of what it had there when all was made has every pipeline asked for once more before play; the log says `AMD's own files of finished code` and what it found.
  * How far it is goes by what is left to do and not by how many: a pipeline whose two programs the driver has just had takes it 3 ms, the first of a pair
    220 on average and one of the large programs of compute 15 seconds. The driver's time goes with the length of a program's code
    (`Pipelines::work`: so many milliseconds for each KiB, by kind), and what is expected this way was within 5 % of what it took.
  * Where there is no list at all (a build of `xiaohu-native.exe` without one, below), the pipelines of compute are compiled, for each is a program of the pack and nothing else (`alone`): 2,682, the very
    ones the engine creates. By `Pipelines::work` that is 2,909 s of a thread, 860 of them take more than a second each and have 83 % of it; on 14 threads
    some three and a half minutes. In a first session up to the world (12-23) they were 85 % of what was drawn with. What draws has a state besides its
    programs, which only the engine says: that is still compiled when it is first drawn with. Such a step never says that nothing is missing.
  * With less than a minute of one thread's work missing there is no window, unless it takes longer than six seconds. What this PC's own list has (below)
    is compiled beside the game, a few after each run. With `XIAOHU_NATIVE_PC_RENDER_MET_AHEAD=1` what no list had when the engine creates it is made at once, behind what draws wait
    for, the first 256 of a run (`met.rs`): in a session of another project's one of those held a frame up for 442 ms, compiled only when it was drawn with.
  * The window stays until the game's own is in front: otherwise Windows gives the foreground to another program, and the game begins behind that one.
  * `XIAOHU_NATIVE_PC_RENDER_COMPILE=<threads>` (1: all of the processor's but two) starts a process that only does this and ends, by hand as well.
    `XIAOHU_NATIVE_PC_RENDER_PREPARE=0`: the start does not look. `later: <why>` is xiaohu-native.exe's: it looked just before, so this start and those the menu
    makes after it do not, and the log says why; Preload shaders and Clear shaders do not heed it.

  `render.pipelines` is made on the player's PC at a start (`xiaohu-native pipeline-list <out>` by hand): from the list `xiaohu-native.exe` carries and those the runs
  here wrote. The one it carries is handed in when it is built (`XIAOHU_NATIVE_LIST`) and has the hashes of the programs and the states the engine draws
  with, no program. `xiaohu-native pipeline-list <out> --carry --from <list>` makes it: each pipeline once, sorted, all padding nought. It has 99,168, and all of
  the 83,498 that the engine created in a run here (12-24). In a build without it the game has to have been in its world once; until then only the
  pipelines of compute are compiled before play. A run lists the shadow maps' pipelines of one map size alone. The
  engine multiplies the clamp and slope of their depth bias, four values each, by 1024 / the size, and the command makes the other sizes' pipelines with
  the values and sizes it reads from the player's `game_scarlett_master.exe` (one known build). Measured on 12-23: one run's list of 83,506 became one with
  98,506 of the ready file's 99,168 (`--against <list>` counts them), and 5,000 for maps of 4096 that the ready file does not have.

  Known is what this PC saw (`created-pipelines.bin`, which grows with every run) and what any run saw (`<name of the pack>.pipelines` beside
  the pack, in the same format). It takes both: the engine makes nearly all of its pipelines while it starts, but some only where it needs
  them. A trip over the whole map met seven that a list of 83,600 did not have; the lists of four caches together have 99,168. In order of how much
  they are wanted: what was drawn with, what shares its programs, the rest, and at last the forms with the quad mask (what fades in or out is drawn with
  those) of every kind that was ever drawn with it, and of the world's passes (`ahead::WORLD`) also when nothing was drawn yet. Among those that are wanted alike, first one of each pair of programs, the largest first, and then all
  the others, which cost next to nothing by then; so no long one is left for the end, when only a few threads would have something to do. All 99,162 took
  8.5 minutes with 14 threads (on a Ryzen 7800X3D, 12-23), 3.2 GB of memory at the most and 2.2 GB on disk; breaking off and beginning again is fine.
  Six cannot be made: a pixel program without a plain form. Where the blobs are there and only Windows' half is missing (the program lies somewhere else
  now, or the folder was emptied), 111,426 took 2.9 minutes and 1.0 GB in Windows' folder.

  Making only what is likely to be drawn with is no way out: of 368 pipelines that a drive through the city met for the first time, 120 stood among the
  first 16,000 of that order and 139 among the first 64,000.

The driver keeps something of its own besides, in files that belong to the path of the program, too (`NVIDIA\DXCache`). Where Windows is
set up for developers a program can switch that off (`ShaderCacheControl`), but with it goes Windows' half, by which a pipeline from disk is fast: v2026.12.23.01
did so, and each took 33 to 72 ms there. So both are switched on (`driver.rs`), and names that version wrote down as finished count only if Windows' file is
large enough for them (`finished.rs`). The driver opens its file at the first pipeline it has
to compile itself, and reads it whole. With one of 4 GB, which is what compiling everything once left, the game stood still for 2.3 seconds in the
middle of play and had 3.6 GB less memory from then on; and it is of no use to us, as the table says. Hence:

* the process that compiles says at its end which files these are, and the game deletes them before the driver has opened them there;
* at every start the driver gets a small program to compile that it cannot know (`driver::wake`; not AMD's in play), so what it loads and opens, it does then.

`XIAOHU_NATIVE_PC_RENDER_KEEP=0` does without all of this.

**What a start costs can be tried** (`trial.rs`): with `XIAOHU_NATIVE_PC_RENDER_TRY=<folder>` the process of `XIAOHU_NATIVE_PC_RENDER_COMPILE` makes pipelines as a run does
instead, and writes how long each took into `trial.csv` there, and what it could keep of them into `trial.kept`. `_MOST=<n>`: so many of those drawn with
(1,000); `_PART=<from>-<to>`: of the step's whole order, on all threads; `_FROM=<trial.kept>`: with the blobs of another trial (an empty file: with none);
`_LIBRARY=write` or a file: with a library of Direct3D's; `_WAITS=0`: ends without waiting for the driver's own threads. It says nothing true about a first
time in a program at a path that was there before.

### Samplers in programs

Most of the game's programs have samplers of their own ("static" ones, in the root signature). NVIDIA's driver has a table of all different ones, in the
order it hears of them, and what it compiles has their places in that table in it. So has what we keep, and the driver takes it in the next run
whatever the places are then: the pipeline reads through other samplers, and neither an error nor the log says so. (Seen as few colours and
blotches on faces: the table the last pass looks colours up in was read without mixing. The driver's own files do not have this mistake.)

Hence `sampler_places.rs`: the 27 samplers of the game's 27,649 programs are named to the driver before anything else is made with the device, always in
one order, and stay. **The list may only grow at its end.** A pipeline with a sampler that is not in it is not kept. And because somebody else may
have been first, an overlay or a mod, one program is kept with the others (`places.bin`) that reads through all 27 and has to read what it should;
if it does not, the kept pipelines are left alone in this run, and the log says why. That takes 5 ms. It is kept twelve times, for one that read wrong is
found in the driver's own files the next time and reads right, whatever is kept.

Under Wine what we keep is only a reference into the driver's own files, and there a signature does not name its samplers to the driver where that has
`VK_EXT_descriptor_heap`: vkd3d-proton hands them over with each pipeline. Then the places are given in the order our threads compile, another one in
every run, and every start compiles again. So with NVIDIA under Wine each sampler of the list also gets a small pipeline of its own first (`meet`).
Not tried there by us; `VKD3D_CONFIG=no_descriptor_heap` does the same from outside.

### For NVIDIA's cards

`nvidia.rs` takes other forms of some programs than the usual ones, which the pack for such a card has beside them ([MAKING_THE_PACK.md](MAKING_THE_PACK.md), "Forms for NVIDIA's
cards"). All were measured in the translating engine on an RTX 4070. In this one, two groups were held against the translation by the card's clock, a draw
at a time, at a place full of plants (31 Dec 2026, seven runs): ours for trees and bushes are faster (2.26 to 2.34 us a draw against 2.63), ours for the
ground's plants slower (4.7 to 5.1 against 4.35 to 4.37, 0.12 to 0.17 ms of 1.2 to 1.3), so the ground's plants are the translation's by themselves (`XIAOHU_NATIVE_GROUND_PLANTS=1`: ours).
Things on bones, cars among them, were never held against it here. The choice is made whole before the root signature is, since the forms bind
different things: a pair (never with a wide build, which was not compared there), else one of ours or a wide build, else the usual form, which also stands in where one of
ours does not fit the program beside it. A switch changes nothing but the pipelines of its own programs. It is part of the notes that say that everything is
compiled, so what is missing then is compiled before play. Two codes of a pair that the driver refuses go on the list, and the pipeline is made of the forms without a pair. Under Wine
the wide builds have to be asked for.

## Structures for rays

On the console the engine builds these with programs of its own, in the console's format. Ours are the card's: `rays.rs` (memory and what is in it),
`structures.rs` (the builds), `hooks_rays.rs` (the engine's fifteen places: memory, sizes, release, files' structures, and the build, copy and unpack
functions of both kinds of contexts), `shaders/rays.hlsl`.

* **Memory.** The engine asks for memory for a structure and gets an address of a reserved buffer of ours (2 GiB, filled as it is dealt out). It is
  the card's own address, so the engine's instance descriptions and views name the right structure without any translation. Sizes come from the
  driver. The same numbers are reserved among the processor's addresses, with nothing behind them (`apart`): the engine names a file's structure by
  where the file lies until there is one of ours, and a file at a structure's number would pass for ours and never be built.
* **The engine's arena.** Structures that change each frame lie in one stretch the engine deals out itself; it gets a stretch of the same buffer.
* **Structures of the game's files** are in the console's format. What we build comes from the geometry the file's record names, at the time the
  engine asks for the copy.
* **Packed geometry.** Triangles packed by the console's tool and positions of 8 bytes are unpacked on the card before the build
  (`triangles`, `corners` of `rays.hlsl`).
* **Corners.** One program (reflections) also looks up where the corners of the triangle lie that a ray hit. Each structure of triangles has them
  in a pool (`u254`), and a top level has a list, one word for each instance, of where (`u248`, `u249`). The word is `all ones` where there is
  none: the program has a path for it.
* **Normals in the place of corners** (`XIAOHU_NATIVE_RAY_NORMALS=1`, off by itself). The six programs that look a triangle up make its normal of the three
  corners and nothing else, so 4 bytes do for the 36 (`normals` of `rays.hlsl`; the angle is off by 0.004 degrees at the most). They run in a newer form
  then, which is in the program (`shaders/programs`, `render/renewed.rs`) and binds what the pack's own binds, so no pack is made anew. The switch does
  nothing where one of the six is another: in a pack for a Radeon or for a card without rays. A program that knows corners alone finds "no geometries" in
  front and no triangle. The line `structures:` ends in "beside them are normals alone" where it is on.
* **Smaller copies.** A finished size is written into the engine's own buffer for it; nought there means "not yet, ask again". On NVIDIA cards an update
  neither carries the flag for this nor asks for a size: the driver may hang.
* **AMD's cards and cards with 10 GiB or more keep the memory** (`field.rs`, `keeps`): under Windows none is taken from behind the structures and their triangles while the game
  runs, though nothing uses it any more (on AMD because three of four runs on an RX 9060 XT ended with the card stopped otherwise, and on cards with 10 GiB or more of effective memory to avoid long-session heap release stalls).
  `XIAOHU_NATIVE_RT_STAYS_MAPPED`: `1` on every card, `0` on none. Where blocks are unmapped (`=0` or under 10 GiB), opt-in `XIAOHU_NATIVE_FIELD_PACED_FREE=1` (off by default) caps empty block unmaps to 4 and heap drops to 1 per frame.
* **AMD's cards** (`Rays::may_be_updated`, `at_once`): a structure of instances is always built anew, never brought up to date, and so is one whose
  flag for a smaller copy is another than at its build; both can stop the card for good. On RX 6000 cards at most four builds run beside each other, and
  nothing of ours beside them.
* **What cannot be built** becomes an empty structure and is counted, so that rays come through.
* **An entry's address says nothing about which structure it is.** The engine keeps its entries (one a structure) in two pairs of hash tables and
  carries those in use over from one half to the other each frame, so the place an entry stood in belongs to somebody else soon after. What was not
  carried over goes on a list, and the function that works that list off is the only one that gives a structure of a file back. Ours are given back
  there and nowhere else (`hooks_rays.rs`). (Until 12-22 a structure was also given back when a new one came to the same entry: other builds
  got its memory while instances still named it, and in some runs a piece of far scenery stood over the street and kept the sky's light out.)
* **As many materials as on the larger console.** The engine has a list of the materials of all that rays may hit in a frame: 16384 on the larger
  console, 8192 on the smaller one. What finds no room there is left out of the frame, and its structure is given back; a frame later it may have
  room again, and is built anew. In some places runs with the smaller console's settings built some 7000 structures of files a second for minutes
  (with the other's hardly ever, and then for seconds), while something behind glass came and went from frame to frame. That this list was the
  reason is likely, not proven. One function says how many fit (the tables are made by it as well); it says 16384 for both now. The log's line on
  structures tells how full the lists were (`State::how_full`).
* **Lists of instances are cleaned** all the same, as a guard: a card's builder may never come back from an instance whose address is no structure.
  The build takes a copy of the list, in which `instances` of `rays.hlsl` has struck out (address 0) every instance whose structure is not a
  built one of ours or that lies nowhere. The list of places tells: `all ones` is "no structure here", one less is "a structure without
  corners". It is marked when the memory of a structure that was given back goes, six frames later: the engine gives one back a frame or two after
  its last use, and the card may not have built that frame's list yet. (Until 12-24 it was marked at once: what the structure belonged to could be
  missing from that frame's reflections.) With the crash record on (`XIAOHU_NATIVE_D3D12_DRED=1`) each such instance is counted with its reason:
  there should be none.
* **Addresses as numbers.** The 13 programs that trace also read their structure's address (they compare it to tell what a hit is in). The word
  comes out of the same view (`Source::Address`).

A program names a structure by a view in a table; it is bound as a root view (`t248` and on). `rt_pack.py` of the notes puts these rows into the
binding data. The setting `ray_tracing` = off (`XIAOHU_NATIVE_RAY_TRACING`; `XIAOHU_NATIVE_PC_RENDER_RAYS=0` does the same) builds nothing: every structure is an empty one,
and the engine is told that one of geometry takes no memory, so it keeps none for them. It counts from the start of the program.

**Programs written by hand take a table's word as a view's number** wherever they do not read constants with it. The binding data has to
name those entries (`slot_views`), or the recorder hands out the short address the other programs understand as well, the program looks up
an empty view and reads zeros. Six of the 13 are such programs. (Until render-3.pack those rows were missing: every ray of the reflections and of the shadows that go with
them began at "not a number", which looks like glass that reflects nothing but sky.)
Which entries those are is read out of the compiled program (`table_reads.py` beside the pack's tool): every load from t252 is followed back to the word of `b0` and the entry it belongs to, and
an entry counts as "a number only" when nothing asks for its top bit. All 64 programs of the game that trace rays are written by hand or converted and in the pack since render-4.pack, with them
the six that do not convert at all (their data comes from their `.interface` files), so no program of the game is missing.

What to look at when rays go wrong: `XIAOHU_NATIVE_PC_RENDER_LOOK=rays` with a `shot` keeps all structures of the frame, each one's life (`-past.txt`), the lists of
instances and the corners.

## Light the player leaves out

`light.rs`. Some of the engine's passes are known by the sums of their programs, and a draw or dispatch with one is not recorded while the player wants it so:
shadows of far lights by rays (`distant_rt_shadows`), the light in the depth of water (`water_light`), and the heap's defragmentation with the shimmering air
(`leave_out`). What they write stays as it was. Without rays the memory of the layer one sees through is left out as well: glasses glowed indoors with it. Windows then reflect nothing at all, for
that program writes the picture their reflections are taken from; `XIAOHU_NATIVE_GLASS_SEES=1` keeps it.
A left-out draw counts as `left out` in the log's line of counts.

## Light without rays

`estimate.rs`, `shaders/estimate.hlsl` (from Xiaohu Native's `ambient.rs`, `mirror.rs` and `light_records.rs`). With `ray_tracing` off the engine's rays find
nothing, and its programs leave the sky's light or none where walls, floors and lamps should give some. Programs are known by the sums of their code, and
passes of ours follow right behind them in the same list; with rays on none of this runs.

| Behind the engine's program that | Ours | Setting |
| --- | --- | --- |
| keeps the light surfaces send out | adds it up in 64x36 cells, and their slow mean | |
| gives surfaces the light of its probes | where a room's door or a person has the sky's, what they reflect of it is the light around (`shaders/estimate_shine.hlsl`; `XIAOHU_NATIVE_ROOM_SHINE=0`: not) | |
| resolves the light from others | gathers the cells at 160x90 points and writes the light of each pixel in place of the engine's | `light_estimate` (0.8) |
| the same | writes one grey light everywhere instead | `neutral_probe` (off) |
| lights the air, and the layer one sees through | no brighter than a multiple of the light around (the air before that program with `XIAOHU_NATIVE_AIR_LAMPS=1`, so the lamps' light in it stays whole) | `fog_cap` (1; for the second always 1) |
| gives reflections without a hit the sky | the sky is left out; with the setting, the gathered light along the reflected ray | `reflection_estimate` (off) |
| measures light at places (a phone's screen has its light from there) | no less than three times the light around | |
| makes a mirror's mask, then draws the sky into the mirror's view | the light around on the colours of what the mirror shows | `mirror_light` (1) |

As the light of the engine's probes is written over whole, `XIAOHU_NATIVE_RAYLESS_PROBES=1` starts the game with `global_illumination_quality = low` where rays are off,
the estimate is on and nobody chose a quality. Off until a run has shown the same shine on rough things and the same reflections, and that the log still says of
every program above that the estimate follows it.

`XIAOHU_NATIVE_RT_OFF_LOOK=1` (off by itself) turns on `ROOM_CONTRAST`, `REFLECT_ROOM`, `GLASS_SEES` and `AIR_LAMPS` together without ray tracing,
for rooms with more contrast, reflections on opaque things and windows, and whole lamp haze by night. It makes no buffer or texture of its own and needs no
new shader pack; two small programs of ours are made at first use, and two of the engine's run that rest without it. Not tried on a Radeon yet.
`SKY_LIGHT` and `REFLECT_SKY` stay off so roofs and bridges do not take the open sky's light; each part's own switch goes first, and with ray tracing
on none of the four runs.

`XIAOHU_NATIVE_RAYLESS_LIGHT=1` (the row "Better light without ray tracing" of F1; off by itself) is the other word, for the open air: `GLASS_SEES`,
`REFLECT_SKY`, `SKY_LIGHT` and `SKY_GUARD` together. By day in the open the first three come close to rays (shade on streets, houses and trees; 1 Jan 2027,
RTX 4070, no cost seen), but under a house on stilts they were too bright and too blue: the engine's own light has the sky's under a roof as in the open.
`SKY_GUARD` is for that. Before the light is written, `sky_cover` asks for each of the 160x90 points whether the picture shows a broad cover over it.
Seven places stand three metres apart beside the point, along the ground or along its wall. Over each, the sight lines show a cover's underside beyond
the place low in the picture and before it high in it; a place has a cover if two things at it or before it have something at it or beyond about as
high, 0.3 to 14 m up. What counts is solid (two texels to either side it goes on at the same distance: not a wire, a post, a palm's leaf or a tree's
leaves), and the place itself is in the picture (a bus, a trunk or a wall in front of it hides it, and is no cover). It need not be flat: under a bridge
the sight lines meet the girders' sides, and the form that asked for flat undersides left the road there 6 times as bright as rays. The point
is covered by how far more than two thirds of its places are; with fewer than four that can tell (near the eye they are beside the picture, and what is
over them above it) it cannot tell. What faces steeply down (a ceiling, the roof of a car from inside) is covered by itself. `sky_cover_wide` then makes
this wide among the points that are about as far away (nine by nine), gives a point that cannot tell what those around it have, and holds it over the
frames. `raise_open` keeps so much less of the engine's light (a tenth under a full cover, and with the guard four fifths in the open, where it was a fifth
to a third brighter than rays), and `reflect_open` reflects so much less of the sky on what is opaque; a window keeps its sky, for the depth there is that
of what is behind it, and a car's window is in the open though its seats are under a roof. The engine blends its next light into what we wrote, about a
twenty-fifth new in each frame, so the factor is the one that comes to the wanted share; a plain one is taken again and again. It knows the picture alone: what covers
a place from beside the picture or from behind the eye is not seen, and a roof narrower than 12 m or deeper under it than the picture shows does nothing.
The first form (lines up the picture, anything above counting) stamped shapes: a palm's crown lay on the road as a dark palm. Nobody has seen a
picture with the last form of the column's test yet (the two before it: no shapes in six pictures, a street's shade 1.07 and 1.15 of rays). Reckoned at 0.03 ms on an
RTX 4070 (two million depth reads and as many of the points, four more reads a pixel in `raise_open`); 230 KiB more in the points' buffer.

The settings count from the next frame on; their variables are `XIAOHU_NATIVE_AMBIENT`, `XIAOHU_NATIVE_PROBE_NEUTRAL`, `XIAOHU_NATIVE_AMBIENT_AIR`, `XIAOHU_NATIVE_AMBIENT_SPECULAR` and
`XIAOHU_NATIVE_MIRROR_AMBIENT`, with any number. Water keeps the sky it reflects. The log says once for each program
`light estimate: follows the engine's program that Resolves, 2560x1440, at 0.8`; if a program takes the depth from the heap by its number instead of
at a register, as ours for AMD's cards does, it is looked for among those numbers too; if something is not where it is looked for, the reason is among those
of the line of counts and the engine's light stays.

## Filters of our own

`smooth.rs`, after NOTICE#08's filters. Two of the engine's steps make a picture of a few rays a frame and lean on the frames before for the rest. Ours run
right behind them, over what they wrote, in a list by itself (`Recorder::aside`). Whatever is not as it has to be (a texture that is not found, another
size or format, a camera that is none) leaves the engine's picture as it is, and the log says once why. Fog is off until the player asks (F1); water is
on by itself (`XIAOHU_NATIVE_WATER_FILTER=0` turns it off). Both count at once.

* **Fog and smoke** (`smooth/fog.rs`, `fog_even.hlsl`). The engine traces one point in four of them in a frame. Where the light in them moves, new points
  and old ones differ in a pattern that comes again every four points. Five points in a row with the shares 1, 2, 2, 2, 1 of 8 have it no more, along rows
  and then along columns; points far before or behind count for nothing. Only the picture the engine goes on with is changed, not the one it keeps for the
  next frame. The program is found by its hash: `db967f7b25eba39a` and `e1a4af1d3785a7ab` for the whole picture, `982f3cccd5c04294` for tiles, which runs
  behind `d9978c76c746d809` (the tiles where something hides part of the fog). For tiles all textures are one entry further in the table.
* **What water mirrors** (`smooth/water.rs`, `water_gather.hlsl`). The engine sends one ray for each four points of water and blends the frames before over
  them (`9a33a94e28209a2f`). Ours takes for each point the rays around it that fit the slope of its own wave, and its own light of the frames before from
  where that wave was, held to what the rays around it say. The camera of the frame before stands in the engine's constants (at 0x1a0). Two pictures of 8
  bytes a point are kept for it. Not with Ray Reconstruction, which wants the rays as they are. With a ray for each point the engine uses another step
  (`441c0b3940ddfa2d`); that one is left alone.

What they take of the card at 2560x1440 (`what_the_filters_cost`, a measurement to run by name): 0.04 ms for fog, 0.05 ms for a picture without water, 1.1 ms
where all of it is water; in play on an open bay at 2560x1440, water takes 0.26–0.27 ms (about 1 fps where much water is in view).

## Copies

`transfer.rs`: clears with the values the engine keeps for them, copies between textures, buffers and rows of texels in memory, and queries with
heaps of ours whose answers go where the engine reads them.

## Submission

`objects.rs` (what the engine takes for the console's queues, lists and fences) and `submit.rs` (what goes to the card).

The engine's lists are the order. A list of the engine's is an object of ours with a row of orders in it: run this list of ours, wait until a word is at
least so much, write a word, tell when the card is here. Our recorder's lists are filed there as they end; the waits and writes come from the
engine's own code, which calls the list's methods for them. When the engine gives a list to its queue the row is taken out at once: it uses the list
again right after the call.

The queues: one for graphics and four for computing, each a queue of the card's. `Submission::go` works the rows off: what follows one another without a
wait goes to the card in one call (110 calls a frame before, about 5 now).

* **Words.** The engine's waits compare for "at least", and its values only rise; each word is a place in the title's memory. A write behind work of ours
  becomes a signal of the queue's fence, and a wait for that word a wait for the signal, on the card. A wait for a word the processor writes
  (one a frame) holds that queue's row back until the word is there.
* **Whoever sleeps on a word has to be woken.** On the console the engine's threads watch the memory of a word; here they sleep on it (`Word::wait`, in
  place of the engine's `+0x4FB0A90`), so `Word::reached` stores and wakes. Without the call they woke by their time-out: 40 frames a second
  instead of 47. The log says how many waits ended which way; "not woken" has to stay at nought.
* **Allocators.** The engine has an object "memory for lists" for each page of its arena (216 for each kind) and nobody there checks for an empty
  pool (`+0x188430`: with none left it calls nothing at all). A page gives its own back as it is used again (`+0x4E9B480`), and only then does the context take one:
  with one a page there is always one, also with all 216 taken. Two on one page are one too many, so `tokens.rs` has a context keep its own over a segment's end
  without an open list. Whatever else gives a page a second one is counted and warned of, and with none left just then the page's own is taken again
  (`Left::takes`). Ours are only there to be asked for: the allocators of our lists are the recorders'.

What this brought: the frames of a still camera follow each other within 0.1 ms (2.3 to 2.8 ms before), and computing beside the graphics works
(50 frames a second at the beach against 47 without, with five recording threads instead of eight).

## Present

`present.rs` knows when a frame ends, `screen.rs` shows it. When the engine calls its queue's present, on the thread that feeds the queues, one small list
draws a triangle into the next buffer of the window: the engine's picture, its interface over it, the panels, and for a test scene a copy to read back.
Then the window's present (`screen.rs`; the window itself is `system/window.rs`). The picture's
buffers are ours, three of them. HDR is the player's setting and changes the buffers' format and the last step of the shader (`shaders/screen.hlsl`).

`canvas.rs` says where the picture lies in them. If the window has another shape there is black beside it (`stretch`: it is stretched instead). If
the engine draws a larger picture than the window is for (`supersampling`), or than the screen the window is on, a pixel is the mean of what is under it, as
light: the buffers are never larger than the screen, so that neither Windows nor the display's own hardware has to make them smaller. Beside an interface that
is narrower than the picture all is black while a menu stops the game (`pause_bars`), and the engine's bars of its scenes go on there. A picture of a
size the engine does not have gets into its list of sizes (`engine/shapes.rs`).

### HDR

`render/hdr.rs`. The engine asks once, as it starts, whether its picture goes out in high dynamic range. With the setting `hdr` (`XIAOHU_NATIVE_HDR`; off by
itself) and HDR on in Windows for the screen the window is on, it is told so, with the screen's darkest and brightest. Then the window's buffers are
HDR10 (ten bits a colour, PQ, BT.2020) until the program ends. Otherwise nothing changes, and the log says why. Windows' own switch is never touched.
`XIAOHU_NATIVE_HDR_PAPER_WHITE` (80 to 500 nits, 150 by itself; the menu changes it at once) is how bright the interface's white is, `XIAOHU_NATIVE_HDR_MAX_NITS` stands for the screen's brightest,
`XIAOHU_NATIVE_HDR_MIN_NITS` (0.0001 to 10) for its darkest.

### Reflex

`render/reflex.rs`. On an NVIDIA card the driver may hold the engine's thread before each tick of the game until the card can take the frame the tick
makes, and it is told where a frame's simulation, its lists and its present begin and end. The frame's number goes from the tick over the turn of the
frame heaps and the thread that draws to the one that feeds the card. The setting `reflex` (off, on, boost; `XIAOHU_NATIVE_REFLEX`) counts at once, and is off by itself since 4.3.1, which also turned it off once in every player's file (`reflex_off_once` in `settings.ini`; `settings/mod.rs`, `reflex_goes_off_once`); what Classic has of it counts only with `reflex` among `XIAOHU_NATIVE_CHOSEN`. The log says
how often and how long a tick waited, and how many presents had a tick's number.

With `XIAOHU_NATIVE_CARD_AWAKE=1` (`render/awake.rs`, off until it is measured) the mode "on" goes with boost while the frames are as light as a menu's, so that the
card's clocks are up when the world comes back.

While we make pictures between the engine's, the driver takes each present of the window for a frame: it reckons with half of one and never holds a tick.
(Telling it of the window's queue, or marking the presents on it, does not help: v2026.12.24.04, driver of an RTX 5070.) How long a tick waits is our own
reckoning then (`render/lead.rs`), and the driver's low latency mode is off for as long, and `boost` with it (a player's RTX 40 held
pictures back at 3x when it was asked for boost alone). A tick begins sooner than the card is through with the frame
before, by a lead that follows how early the lists were and how much that varies; a frame takes no longer than 1.75 times what lies between two frames; and
ticks are kept as far apart as the card works on a frame. A frame the card is through with before it is handed over counts as well: left out, the next
tick waited for one frame too many, and the card stood, again and again. At 2560x1440 (RTX 5070, DLAA, 2x) over the city: 74.0 to 45.7 ms from the tick until the card is
through, for 38.2 to 36.5 frames of the engine's a second. While Streamline makes the pictures its own sleep is asked. On a card that is not NVIDIA's
there is no wait, as before.

What the player wants of the finished picture stands in `laid.rs`, and the same draw does it. `exposure` multiplies the light of the engine's picture, on a
screen in HDR in nits, on another one with a gamma of 2.2; the interface and the panels stay as they are. `color_temperature` multiplies
red and blue of the same light, one up and one down, so that grey stays as bright as it was. `hud_scale` and `hud_placement` are for the radar: the
lower left corner of the interface's picture (a fifth of its width, a quarter of its height) is laid down larger, smaller or further left than the rest.
A menu may have something in that corner, so this is done only while the engine draws into the texture its radar has for itself. On a picture wider than
the interface, that lies in the middle in its own shape. At 3840x2160 the engine by itself gives the interface no picture of its own; `engine/budget.rs` has it do so there too (with `XIAOHU_NATIVE_UI_PLANE_4K=0` it does not, and neither option does anything).

On an output more than 1 % wider or narrower than 16:9 the interface's picture takes the output's own shape (`engine/budget.rs`: 7680x2160 for 5120x1440,
64 MiB more; 3840x2400 for 16:10, 6 to 8 MiB more; if the player changed `hud_scale` or `hud_placement` from its default, or set `XIAOHU_NATIVE_NARROW_INTERFACE=0`, Auto keeps narrow outputs on the old squeezed 3840x2160 plane while
Enabled still reshapes them), and `engine/wide_interface.rs` has the engine use all of it (and letterboxes full-screen 16:9 films inside a narrow plane).
Until then what stands beside something in the world was too close to the middle on wide screens, and menus and HUD were squeezed horizontally on 16:10, 3:2
and 4:3. The radar is where the game puts it then, at the left end, and its two options are left out.

### When generated pictures are shown

`screen.rs` (`Front`), `screen_generated.rs`, `Pace` in `generate.rs`. While we make the pictures ourselves, the window's buffers belong to a queue of their
own with a high priority. On the engine's queue a picture whose time has come would wait for all the engine has sent since, and with a card that has all it
can do, that is a frame or two. A thread of ours shows a frame's pictures at even steps from when the card has made them; the steps are as long as the
card takes for a frame lately. A high priority does not break off what the card is at: a long piece of work (a large effect, neural rendering) keeps a
picture waiting for what is left of it, and at 6x a step is only 7 ms. So each picture is drawn into the window's next buffer as soon as the one before is
shown (`draws_ahead`), and only handed over at its time. If another one is due by then, that one is drawn over it. Up to three frames wait, each with textures of its own. What is not generated (a menu, a film) goes by the same queue, behind
the engine's drawing and before what it draws next. Without generated pictures, and with Streamline, there is no such queue. The buffers are made anew when
that changes, but not for a cutscene.

The test `generated_pictures_come_evenly_on_a_busy_card` measures it: with 26 ms of work a frame and the processor two frames ahead, half of the pictures
came right behind the one before when all went by one queue, and none do now. (Copies are its work, not the game's own drawing.) Half of the work is
programs of 5 ms each, or of `XIAOHU_NATIVE_DLSSG_LONG`. On an NVIDIA card at 6x with 38 ms a frame, the middle eight of ten pictures came so far apart:

| pieces of | drawn at their time | drawn ahead |
|---|---|---|
| 2 ms | 4.2 to 9.1 ms | 6.7 to 7.5 ms |
| 5 ms | 0.0 to 12.3 ms, a fifth right behind the one before | 6.8 to 7.6 ms, none |
| 10 ms | 0.0 to 17.6 ms, a third | 4.7 to 10.0 ms, one in twelve |

The log says it every ten seconds (`even.rs`), and for how many pictures the card was not through when their time came.

### Frame generation through Streamline

`render/streamline.rs`. DLSS's pictures come from our own path (`dlssg.rs`, shown by a thread of ours: `screen_generated.rs`) or from NVIDIA's Streamline, which
makes them and sees to their times at the window's present. F1's row "Frame generation pacing" (`fg_backend`, `XIAOHU_NATIVE_FG_BACKEND`) says which, from the next
start on. It is settled once, before the card is opened, because Streamline has to be there by then; never do both make pictures.

* Automatic, and `xiaohu-native`: ours, and nothing of Streamline is loaded. Ours makes pictures behind other windows too; Streamline makes none there.
* `streamline`: tried on any NVIDIA card, if DLSS frame generation is on and the upscaler is not off at the start, and `sl.interposer.dll`, `sl.common.dll`,
  `sl.dlss_g.dll`, `sl.reflex.dll`, `sl.pcl.dll` and `nvngx_dlssg.dll` are there, Streamline's five signed. They are looked for where `XIAOHU_NATIVE_STREAMLINE_DIR`
  says or in `streamline` beside `xiaohu-native.exe`, then where DLSS's libraries are (`nvidia_files.rs`). Else ours.
* Turned on in F1 after a start without it, frame generation is ours until the next start.

When the engine makes its pictures anew (another resolution or quality of the upscaler, and many other settings, in the same size too), it goes off with all it
has and comes when the world has been calm for three seconds, as at the start: NVIDIA wants it off meanwhile, and with it on some players lost the card then.

The queue for graphics is then the one behind Streamline's, and the window has four buffers, made by its factory. Before each present it is told the frame's
constants (camera, jitter, scale of the movements) and given depth, movements and the picture without interface and panels, if there are any over it. Reflex and its
markers go through it, and Reflex is on while it generates, whatever the setting says. It rests while another window is in front, in menus, films and loads.

What fails at the start leaves all of it to ours. A failed present, buffers that are refused, or 60 frames one after the other that should have had pictures and
got none, do so while the game runs: the window's buffers are made anew without it. So does a Streamline that stands still again and again: five times in a minute
it said that it had waited half a second for the card, for which the window shows nothing (`Late`). And one that shows nothing though it should (`Silent`): five seconds without a generated picture by its own count, or ten
behind another window while the game goes on. A start that does not come to its 60th present, or to 60 frames with
pictures, is counted in `streamline-tries.txt` beside the pipelines; after two before its first pictures, or one at them, it is ours until `streamline` is picked anew in the menu and goes well (the player's own end is none).
Frame Warp turns the picture first and names its field (a tag as well) on either way. With black beside the picture in the window (1440 lines on
a screen of 1600) the window's buffer has a tag of its own that names the picture's part: pictures are made of that part, and the rest is copied as it is. With
Frame Warp on as well it gives up as above, because the field is for a picture that fills the window. "Out of VRAM" is a warning of its own that comes with every
answer while Windows gives this program no more of the card's memory than it has: its pictures go on, and the log says it once. The log says `Streamline:` for
all of this, and has a line with the other figures. `files of others in the game` (`strangers.rs`) names every
library that is neither Windows' nor NVIDIA's own as it signed it: overlays, and mods that make the pictures in Streamline's place.

### Neural rendering

`render/neural.rs`, the options `neural_rendering` and `neural_rendering_scale` (off unless chosen, changed while the game runs). NVIDIA's model works on
the engine's picture before the interface and the panels are laid over it; its answer lies in a texture of ours, which the present draws in the picture's
place. It needs the frame's depth and movements: they are copied where the engine calls its upscaler (`neural::copied`, `neural::recorded`), so there is
nothing for it while the engine's own upscaler makes the picture. NVIDIA's `nvngx_dlssnr.dll` is the player's: it is looked for (`render/nvidia_files.rs`)
where `XIAOHU_NATIVE_DLSS_PATH` says, in `dlss` beside the program, and beside the program; a signed one goes first.
With frame generation on, it comes first: the pictures between are made of its answer (`screen_generated.rs`), and both use one copy of depth and movements.
If the card's device is lost after the model has worked, the next start turns the option off and says so in the log and the settings' menu. (Not if the report of the lost card names a program that another option brings: then that option goes back to its default instead. So far that is `rt_local_shadows`, whose two programs for the shadows of hair the card was lost at.)
If file, card or driver will not do, the log has one line that says which, and the picture stays as it is.
A file that NGX refuses is not used: the log says so, and the picture stays as it is.

### Panels

`src/panels/`: how the game runs, in a corner of the picture (F9: how fast, all of it, off), what limits it and what helps (F2), and the player's settings (F1, or F10). Nothing of a panel is
`src/panels/`: how the game runs, in a corner of the picture (F3: all of it or nothing; F9: one line, all of it, off), and the player's settings (F1, or F10). Nothing of a panel is
drawn by the card but the panel itself: a thread of ours works out what it says (`page.rs`), Windows' own drawing makes a picture of it in ordinary
memory (`panels/brand`), and the present lays that over the frame, texel for texel, from memory the card reads directly. A panel is painted anew when
something on it changes, the figures twice a second at most. While none is open, that is a look at one number a frame, and the thread sleeps.

How everything looks is said in one place, `panels/brand`: the colours (`ink.rs`), the letters, sizes, distances and the name (`mod.rs`), and Classic's own
drawing (`canvas.rs`, `grid.rs`, `cards.rs`, `tabs.rs`, `font.rs`), so that the fps line, the panel of figures, the notices, the trophies and the menu are
Classic's to the texel where Classic has the same. The letters are fonts Windows has; none is given out. All of it lies in the game's picture, not in the black
beside it (`brand::picture_lies`).

The figures (`panels/overlay/`) come from the frames' times, from `render/figures.rs` (what the renderer counts, the card's memory by what it is for, what the
picture is made with) and from Windows. The panel has Classic's rows by itself. What only this engine knows is there if it is wanted: `XIAOHU_NATIVE_PANEL_GAME`,
`PICTURE` (with "held up", what `render/slow.rs` notes for each frame and all threads together, so it is no part of the frame's time), `SPECS`, `GPU_TEMP` and
`COST`, each `=1`; and `FPS`, `GPU`, `MEMORY`, `CPU`, `GRAPHS` can be left out with `=0`. `XIAOHU_NATIVE_PANEL_CORNER` (`top-left`, `top-right`, `bottom-left`,
`bottom-right`; else `panel_side`), `XIAOHU_NATIVE_PANEL_OPACITY` (how much the fps line's ground covers, in percent), `XIAOHU_NATIVE_PANEL_SMALL_DETAIL=1` (more
than the frame rate on it), `XIAOHU_NATIVE_PANEL_SEE` (percent one sees through the panel's ground) and `XIAOHU_NATIVE_UI_PCT` (its scale) are the other options;
`overlay::set` changes them while the game runs, by the menu's names.

The keys come from the window (`panels::message`, before the input side sees them), pads are read by the thread while the menu is open, and the game
hears of neither then.

Pixels are drawn four at a time, and at a panel's edge some of the four lie outside of it. Nobody sees what comes of those, but they read too, and
memory given by its address alone has no length the card could hold them to: the first version lost the device. The shader keeps them inside.

## Very many dispatches

A frame has two to three thousand dispatches. In a few places, most of all where many people stand together, it has ten to seventeen thousand, and then the
card takes a third longer. After a frame with 6,000 and more the next one is looked at (`many.rs`), at most once in 1,800 frames and 40 times in a run: "very
many dispatches: 16715 in a frame, of 212 programs: 8210x cs=<program> (4 groups each), ..." with the eight programs that have the most.

## Long frames

`render/slow.rs`. A player feels the few long frames. Whatever of ours can hold one up adds how long it did to a sum of its kind: a draw that waits for its
graphics program or for a texture, a texture that is made, memory that is mapped or comes from Windows, lists and pictures handed over, a thread that
sleeps until the card is so far. When the window shows a frame that took half as long again as they did before (and 6 ms more), the sums' growth since the
last frame is kept; with the rate, every five seconds, the log has the four longest: their number, how long they took, when they were over, and what there
was of each kind. All threads count together, so it can be more than the frame took. What is usual is the middle one of the last ninety.

A frame of the world over 50 ms has a line at once, `long frame <n>`: the longest wait of each kind and how many there were, what is left unexplained
when the usual time and the longest of all are taken away, the card's memory against its budget, and how much the driver's own threads work (they compile
again what it learnt: `XIAOHU_NATIVE_PC_RENDER_LEARN=0`). Then what the PC did meanwhile: the longest of the engine's last ticks and how much of it its thread was
at work (`tick.rs`), and (`meanwhile.rs`) how many processors this program and all others had, the pages Windows put in place for it and what it read, how many were free in the some twenty
frames before (next to none: another program has the PC, and a thread may stand ready for a frame's length), and where the time went: until the first recording
job, recording with the job that was done last, and until the picture was shown. Many
pages at once mean memory that was taken away or is new; a tick mostly not at work waited for somebody. `compiling programs`: a pipeline that was not on disk; `programs from disk that stood still`: Windows'
lock; `lines for the log`: the many lines every 300 frames; `waiting for the textures' books`: a thread had to wait for another one that had them, for
example while textures nobody shows were let go (`files.rs`, `trim`). `the books were with files.rs:<line> for ...` is where that one took them; with
`XIAOHU_NATIVE_PC_LONG_FRAME_MORE=1` also how much of that time it ran: next to nothing means that Windows let others run, or that it stood for something itself.

If next to nothing is there, the engine itself was slow. `XIAOHU_NATIVE_PC_RENDER_LOOKS=1` shows with what (`render/looks.rs`): a thread waits for the next picture,
and when that is late it looks at the stacks of all threads, every eight milliseconds until the picture is there. Each is stopped for some microseconds
then; in usual frames nobody is, but for one look every three seconds to compare with. The log has the stacks by numbers.

`XIAOHU_NATIVE_PC_LONG_FRAME_STAGES=1` (off by itself, `render/stages.rs`) says of each frame that sticks out by a quarter and 4 ms which stage of it was longer
than usual: until the first recording job, recording, or behind the last job; together that is the whole frame. Of the job done last it says how long it took,
what one usually takes and how much of that its thread ran. The line comes three frames later, for then it is known what the card did: `only the call was late`
(the card had enough to do, and its frames ended about as far apart as ever), `the card stood`, or `the card took longer`. The sum of these comes with the rate.

With the same switch the calls into the driver are timed (`slow::begins`): one that takes a millisecond or more has a line of its own, with the programs,
how long ago their state was made and how often a list had it set. (The first dispatch or draw with a program costs no more than the others, a microsecond,
measured with 300 of the game's programs that came from disk. What takes long now and then is the driver putting another version of a program in place, one it
compiled behind our back while the game ran.)

Nothing slow happens under a lock that every draw needs: textures of the engine's are made outside the book's lock and only entered under it (two threads
may make the same one at once; the first in stays), and each of the engine's shared tables has a lock of its own while it is written (`engine/tables.rs`).

## Looking at it

* Every `XIAOHU_NATIVE_PC_RENDER_EVERY` frames (300) each part writes a line of counts. What was refused, and why, is in the first and the last line.
* F2, F9 and the menu say how busy the card is: the driver's word, or how much of a usual frame the graphics queue worked on our lists (`work.rs`),
  whichever is more. A pause makes the driver's far too little. Lists have that clock only while one of these is open.
* `XIAOHU_NATIVE_PC_RENDER_TIMES=1`: the card's own time for each program, target and kind of work (`clock.rs`); `=2` names more. Without it eight frames of every
  3,600 are looked at, and the log says "the card's time per frame over 8 frames": a session that gets slower can be held against its own beginning.
  Eight are looked at as well once 20 in a row took 150 ms or more (or five a second or more), at most every five minutes: at half a frame a second the
  3,600th never came.
  `=0`: never.
  A second line, "what the card's time per frame went to", adds up all of it by what it is for (`purpose.rs`), also the hundreds of kinds too short for the
  first: shadows, light, light around, reflections, air and sky, water, things, what is seen through, the upscaler, what comes after the picture and so on, each
  with its longest programs. It goes by the names the engine's compiler left in the programs. A draw counts with the first program of its kind.
* "the card worked 28.3 ms for a frame" in the regular lines (`work.rs`): with a limit of the frame rate, a card that needs longer and longer shows in nothing else.
* `shot` also writes `<shot>-list.txt`: each draw and dispatch with its programs and what was bound, the order the lists ran in (`RAN`) and what was
  left out (`LEFT OUT`). `t2.5=` is entry 5 of the table in slot 2; `n2.5=` one a program takes by its number alone.
* `XIAOHU_NATIVE_PC_RENDER_LOOK=<hash>+<hash>` with a `shot`: `<shot>-look.txt` says from where in the engine such a program was called (`called from`), and has
  the buffers it read, word by word; `<shot>-tex<n>.bin` is each
  of our textures it named, whole: `HTEX`, then width, height, depth, format, bytes of a row and rows as words, then the rows.
  Its buffers are there as they were right behind the call, in `<shot>-<program>-<entry>.buf`.
  The word `rays` among the hashes keeps all that rays can hit: each list of instances (`-top-<address>.bin`, 64 bytes an instance), every
  structure's line (`-structures.txt`), what became of each since the start (`-past.txt`), the corners (or normals) of every triangle (`-corners.bin`) and
  where each structure's are (`-places.bin`).
* `XIAOHU_NATIVE_D3D12_DRED=1` (by itself in the one start after a lost card, where a frame takes the card about a fifth longer, without the slow look at ray lists, not under Wine, where the record stays empty and each draw takes four times as long; `0`: never): when the card is lost, the host's failure line says which command of which of our lists it was at, by name (an indirect one with the size the card read for it), and what other list (the window's, Streamline's) it stopped in (`crash.rs`:
  a marker in front of every draw, dispatch and build), and the address it could not read, if it kept one, with what lies there and what went
  lately. (Windows' system log has the driver's own record beside it, source `nvlddmkm`: the same `ESR` address in two losses is the same
  instruction.) With it the lists of instances are also gone through on the processor, slowly, and the first bad instance of each kind is
  written down.
* The scene runner's `shot` also asks for a contact sheet (`sheet.rs`): `<shot>-targets1.bmp` and on, every texture we draw into in a tile of 320 x
  180 with its number, and `<shot>-targets.txt` with size, format, least, greatest and mean value and texels that are no numbers. The first
  tile that is wrong names the pass to look at.

* Scenes (`docs/scenes/test-spot.txt`): `camera X Y Z PITCH HEADING` takes the picture from a camera of the scene's own, so that two builds or
  this renderer and the old path can be compared texel by texel; `ready S` waits until every pipeline asked for is made. The title's idle camera is
  kept away while a scene runs (the player takes a step too small to see now and then), and time is not stopped while the title saves.
* **Pads, keys and mouse always reach the title, in a test too.** Whoever sits there can take over: from the first touch to ten seconds after the
  last the scene lets go of its camera, of time and of the player, and the title does not end before a minute without a touch. The log has `the
  player takes the controls` and `has left the controls`; what is measured or pictured in between is not compared.
  Ten seconds after the last touch the scene goes back to its place, its time of day and the title's camera (`scene: back to`), and goes on from there;
  a wait begins again.

## Switches

| switch | |
|---|---|
| `XIAOHU_NATIVE_BONED_THINGS=0`, `XIAOHU_NATIVE_LEAVES=0` | NVIDIA: the translation in the place of ours for things on bones, trees and bushes |
| `XIAOHU_NATIVE_GROUND_PLANTS=1` | NVIDIA, off by itself: our programs for the ground's grass and small plants in the place of the translation. The translation is the faster one here: at a place full of plants the g-buffer's pass of the ground's plants took 1.09 to 1.16 ms with it (4.35 to 4.37 us a draw) and 1.21 to 1.33 with ours (5.06 to 5.11; 4.7 to 4.9 in three more runs of that day), 0.12 to 0.17 ms less in either of two blocks of runs (31 Dec 2026, RTX 4070, seven runs with `XIAOHU_NATIVE_PC_RENDER_TIMES=3`), and no other pass differed. Ours come by themselves with what only they have: `XIAOHU_NATIVE_GRASS_NEAR`, `XIAOHU_NATIVE_PAIR_PACK=1` and `XIAOHU_NATIVE_WIDE_PAIRS` (`render/nvidia.rs`, `by_itself`); `=0` goes before those. The log says `the ground's plants are drawn by the translation`. The pipelines of the ground's plants are compiled once more, before play as ever |
| `XIAOHU_NATIVE_WIDE_LOADS=0`, `=all` | NVIDIA: no wide builds; also where the engine runs a translation |
| `XIAOHU_NATIVE_LIGHT_FORMS=1` | NVIDIA, off by itself: three compute programs written anew; on made-up data they leave the same bits as the translation |
| `XIAOHU_NATIVE_FOG_MARCH=0`, `=1` | NVIDIA, by itself on an RTX 20, 30 and 40, off on all others and under Wine (`render/nvidia.rs`, `fog_by_itself`); `=0` turns it off, `=1` has it on every NVIDIA card: the march through fog, air and clouds (the sixteen programs with clouds: clear days, dull and rainy ones, haze) asks for the textures of a step together, where the title reads one after the other. The same picture but for the last digits of a value. It goes before the wide builds of the two of a clear day. Measured on an RTX 4070 (1 Jan 2027, parked, 2560x1440): 0.342 ms and not 0.538. Every pack made by 4.2.0 or later has them (number 9), and an older one is made anew at the first start; where a pack lacks one the translation runs, and the log says so |
| `XIAOHU_NATIVE_RAY_JOBS=1` | NVIDIA, off by itself: three compute programs that put rays into lists and sort the places to light with a whole group, where the translation has a thread or two at it. The pack has to be made by a version that has them: an older `render.pack` is not made anew by itself, and the log says that it lacks them |
| `XIAOHU_NATIVE_SKIP_HIDDEN=1`, `XIAOHU_NATIVE_SKIP_HIDDEN_PLANTS=1` | NVIDIA, off by itself: groups of triangles behind what this frame's first depth pass has drawn are left out by a closer test behind the game's own (`shaders/nvidia/hidden_groups.hlsli`): those of single objects, cars among them; those of trees, plants and the distant city. `XIAOHU_NATIVE_PC_PARTS=closer_things,closer_plants,nothing:40` says in one run what each saves; the lines `closer_things: on` and `closer_plants: on` come only with a pack that has the two programs (an older `render.pack` is not made anew by itself, and the log says that it lacks them) |
| `XIAOHU_NATIVE_FASTER_RAYS=1` | NVIDIA, with ray tracing alone; F1's row "Faster ray tracing on NVIDIA (beta)", from the next start on, and on where nobody chose (`panels/f1/base/begin.rs`, `by_itself`; `=0`: off) (`render/faster_rays.rs`): `XIAOHU_NATIVE_FAST_SUN_ALPHA` (the sun's shadow through coloured casters by a faster program, not where the driver makes it wrong), `XIAOHU_NATIVE_SKIP_HIDDEN`, `XIAOHU_NATIVE_LIGHT_FORMS`, `XIAOHU_NATIVE_GI_HALF_GATHER` and `XIAOHU_NATIVE_RT_FASTER` together. What one of them says itself goes first, also `0`. The first three choose programs, so the pipelines with these are compiled once more, before play as ever. The line `faster ray tracing` says which of the five are on. An older `render.pack` lacks some of the programs |
| `XIAOHU_NATIVE_LEANER_OBJECTS=1` | NVIDIA, off by itself; F1's row "Leaner drawing of objects on NVIDIA (beta)", from the next start on (`render/leaner_objects.rs`): `XIAOHU_NATIVE_PAIR_PACK=1` (16-bit values two in a number across all packable mesh+pixel pairs), `XIAOHU_NATIVE_MESH_TRIM=1` (mesh outputs unread by their pixel program left out where more groups fit) and `XIAOHU_NATIVE_WIDE_PAIRS=1` (wide builds of our own pair programs) together. What one of them says itself goes first, also `0` or `XIAOHU_NATIVE_PAIR_PACK=cars,people`. All three choose other forms, so the affected mesh pipelines are compiled once at the next start, before play as ever. The line `leaner drawing of objects` says which of the three are on. The forms are in shader pack version 9 already |
| `XIAOHU_NATIVE_MESH_TRIM=1` | NVIDIA, on by itself under Windows via `SAVINGS` (`XIAOHU_NATIVE_MESH_TRIM=0` or `XIAOHU_NATIVE_SAVINGS=0`: off; off under Wine): mesh programs hand on only what their pixel program reads, where the card holds more groups so (`render/meshtrim.rs`) |
| `XIAOHU_NATIVE_PAIR_PACK=cars`, `=people`, `=<hash>,<hash>` | NVIDIA, off by itself: like `XIAOHU_NATIVE_PAIR_PACK=1`, for these mesh programs alone (they can stand in one list), which besides hand on nothing that their pixel program does not read and keep their wide builds. Only their pipelines are compiled anew. The pack has the forms already. The line `halves two in a number, and nothing that nobody reads` names them |
| `XIAOHU_NATIVE_WIDE_LOADS=<hash>,<hash>` | NVIDIA: as by itself, and of the programs of `all` these besides, 16 digits each |
| `XIAOHU_NATIVE_WIDE_PAIRS=1` | NVIDIA, off by itself: the wide builds of ours for a pair too; not compared with the ordinary ones yet. For this and the light forms the pack has to be made by 4.0.3 or later: an older `render.pack` has neither, and is not made anew by itself |
| `XIAOHU_NATIVE_RECORD=<word>` | a file of its own beside the log, `record-<word>-<time>.txt` (`record-setup-<time>.txt` where pipelines are compiled), for one run on a card nobody here has: the card, refused pipelines, first uses, times by program, what the card was at when it was lost. Costs some speed, most of it in the first two minutes Words of this program and numbers alone, no text from outside (the lists: `render/record/words.rs`), 8 MiB at the most (`render/record.rs`, `render/crash.rs`; read by `tools/read_record.py`) |
| `XIAOHU_NATIVE_GRASS_NEAR=1` | NVIDIA, off by itself, and seen: the ground's grass and small plants (`a6a6702e5c2a8ba9`, `df4b2c7798c14c90`) thin out over the second half of `XIAOHU_NATIVE_GRASS_NEAR_METRES=<m>` (60; 10 to 1000) and end there (`shaders/nvidia/plants_near.hlsli`). The title's own `grass_lod` is read by nobody. The programs that ask are builds of their own, which nobody else runs; with `XIAOHU_NATIVE_PC_PARTS=grass_near,nothing:40` they run in every turn, and that says in one run what the distance saves. If the log does not say `grass thins out from`, the pack is older than this: delete `render.pack` |
| `XIAOHU_NATIVE_GROUP_VOTE=1` | NVIDIA, off by itself: groups of plants on bones (`89a622617919c92a`, `fe660f2d6d57de76`) of which every corner lies past the same side of the picture, however the wind blows, send nothing (`shaders/nvidia/group_vote.hlsli`). The programs that vote are builds of their own, which nobody else runs. `XIAOHU_NATIVE_PC_PARTS=group_vote,nothing:40` says in one run what the vote saves within them, not what their other order of reads costs (for that a run without the word); the line `group_vote: on` comes only with a pack whose programs ask. The line `groups of triangles:` counts the draws that voted, and the dispatches with the closer test of `closer_things` and `closer_plants`. Which plants have which test: rigid trees and bushes (`adc5c689b0552cc2`, `903776ba469c8bac`) the title's, for the picture's sides and for this frame's first depth, and behind it the one of `closer_plants`; those on bones this vote alone; the ground's (`a6a6702e5c2a8ba9`, `df4b2c7798c14c90`) none for a group, though the title can test each plant as a whole (`XIAOHU_NATIVE_GRASS_LOOK`) |
| `XIAOHU_NATIVE_FAR_LEAVES=1` | NVIDIA, off by itself, and seen: trees and bushes (`adc5c689b0552cc2`, `89a622617919c92a`) lose whole groups of leaves from 20 m on, `XIAOHU_NATIVE_FAR_LEAVES_SHARE=<n>` of 100 (50; 5 to 75) from 60 m on, and what is left of each plant grows to cover it (`shaders/nvidia/foliage_leaves.hlsli`). Not in cutscenes. The programs that ask are builds of their own, which nobody else runs. `XIAOHU_NATIVE_PC_PARTS=far_leaves,nothing:40` says in one run what it saves within them. If the log says that the pack lacks programs for it, delete `render.pack` |
| `XIAOHU_NATIVE_CUTOUT_SHADOWS_NEAR=1` | off by itself, and seen: leaves, fences and nets are left out of the two far maps of the sun's four (every card, no new pack). `XIAOHU_NATIVE_PC_PARTS=cutout_shadows_near,nothing:40` says what it saves |
| `XIAOHU_NATIVE_IMPOSTER_SHADOWS_NEAR=1`, `XIAOHU_NATIVE_NO_IMPOSTER_SHADOWS=1` | both off by themselves, and seen: the far pictures of trees (the engine's `Octa...Ortho` programs, one draw a map, each pixel through a pixel program) are left out of the two far maps of the sun's four, or of all of them (`render/shadow_rests.rs`; every card, no new pack, no new pipeline). A far tree's shadow is missing until the tree is near enough to be drawn whole. An RX 9060 XT's record has those draws at 0.17 to 0.92 ms a frame in the woods (`RADEON.md`, "Shadows"); nobody has measured the parts. `XIAOHU_NATIVE_PC_PARTS=no_imposter_shadows,nothing:40` says what it saves (the other in a run of its own: beside this one it does nothing for half of its turns); the line `the sun's shadows: .. draws of trees' far pictures` counts what was seen in each map and what was left out |
| `XIAOHU_NATIVE_AS_TRANSLATED=leaf-pixels`, `=leaves`, `=ground`, `=boned`, `=<hash>,<hash>` | NVIDIA, off by itself: these programs run as the translation makes them, although there are ones of ours (they can stand in one list; `render/nvidia.rs`). `leaf-pixels`: the pixel programs of trees and bushes alone, whose mesh programs stay ours and hand on all they have. Ours were measured in the translating engine; where leaves fill the picture they read two to three times as much a pixel as the translation does here. The same picture but for last digits, no new pack; the pipelines with them are compiled once more, before play as ever |
| `XIAOHU_NATIVE_PAIR_PACK=1` | NVIDIA, off by itself: 16-bit values go from the mesh to the pixel program two in a number |
| `XIAOHU_NATIVE_PC_RENDER_PACK=<file>` | the finished programs, with the list of the engine's pipelines beside them (`.pipelines`); without it `render.pack` beside the program |
| `XIAOHU_NATIVE_PC_RENDER_COMPILE=<threads>` | compiles every pipeline that is not kept yet, and ends; the title does not run |
| `XIAOHU_NATIVE_PC_RENDER_BESIDE=1` | a draw that waits for a pipeline has those made too that earlier runs met beside it |
| `XIAOHU_NATIVE_PC_RENDER_START_MOST=1` | with 32 GB of memory or more, 10 of them free, a start makes 15 of 16 of the pipelines that may stay, not three quarters |
| `XIAOHU_NATIVE_PC_RENDER_MET_AHEAD=1` | a pipeline that no list has is compiled as the engine creates it, not when a draw wants it |
| `XIAOHU_NATIVE_PC_RENDER_RELATIVES=1` | a draw whose pipeline is not there yet takes the pipeline's other form if that is (what should fade is whole for a moment); pipelines no list has are made one by one. On where nobody chose F1's row, but for a Radeon and Wine (`=0`: off) |
| `XIAOHU_NATIVE_PC_RENDER_PREPARE=0` | the start does not look whether pipelines are missing, and compiles none before play |
| `XIAOHU_NATIVE_PC_RENDER_OWN_DRAWN=0` | what this PC drew with in earlier runs is not made ahead: a run as on a PC that never played |
| `XIAOHU_NATIVE_USUAL_LIST=0` | what other runs usually drew with is neither compiled first nor made ahead |
| `XIAOHU_NATIVE_PLAY_WHEN_USUAL=1` | the step before play ends when what runs usually draw with is compiled (a third of the work); the rest is made when the game is closed. Not with AMD's compiler (off) |
| `XIAOHU_NATIVE_PC_RENDER_MIRRORS_AHEAD=0` | what mirrors are drawn with is not made ahead: the first one of a run then stands for a second |
| `XIAOHU_NATIVE_PC_RENDER_RAY_SHADOWS_AHEAD=1` | the up to 20 programs that trace the sun's shadows are made ahead once the world is there (`render/programs.rs`). Off by itself; without it the first frame that needs those for far things alone stood 368 ms on a player's PC |
| `XIAOHU_NATIVE_PC_RENDER_KEEP=0` | compiled pipelines are neither kept nor used from disk |
| `XIAOHU_NATIVE_PC_PACE_SLEEPS=1` | with twelve fast processors or fewer and a limit of the frame rate: the wait for the next picture is slept but for its last 0.5 ms, not 1.5 (`render/pace.rs`). Off by itself until a run has shown it; `XIAOHU_NATIVE_FEW_CORES=1` brings it along |
| `XIAOHU_NATIVE_PC_PIPELINE_THREADS=<n>` or `auto` | so many threads make pipelines (8), or half as many as the game may use processors, three to eight |
| `XIAOHU_NATIVE_PC_SECONDS_HURRY=1` | short addresses go back sooner where they are nearly out |
| `XIAOHU_NATIVE_PC_RING_BLOCKS=<n>`, `XIAOHU_NATIVE_PC_TABLE_PIECES=<n>`, `XIAOHU_NATIVE_PC_SECONDS_NONE=<seconds>` | a test of what a long drive comes to: no more blocks of views or pieces of tables than these, and no new short addresses after so long (ten seconds at the least) |
| `XIAOHU_NATIVE_PC_SAME_VIEWS=1` | draws of a frame that are shown the same buffer share a slot (off until a run has shown the same pictures) |
| `XIAOHU_NATIVE_PC_RENDER_PIPELINES=<n>` | so many pipeline states stay at the most, whatever memory the PC has (few of them: a test of taking away and making again) |
| `XIAOHU_NATIVE_CARD_BUDGET_MB=<n>` | the game takes no more of the card's memory than this (4096, 6144, 8192, 10240, 12288) |
| `XIAOHU_NATIVE_CARD_BALLAST_MB=<n>`, `XIAOHU_NATIVE_CARD_BALLAST_MORE_MB=<m>` | for measuring alone, never for players: a larger card made a small one in earnest. `CARD_BUDGET_MB` only has the game count less; Windows knows nothing of it and moves nothing out, and a real card of 8 GB gets far less than 8,192 MiB of Windows (a player's RTX 3060 Ti: 6,942 to 7,256 of 8,024), so no run "held to 8 GB" was ever over its line. With this the game takes so much of the card for nothing, in heaps of 64 MiB nothing is placed in, which count as what it draws into and so go out last, that Windows' own word leaves the game `n` MiB (2048 at the least; it follows that word until there is a world and stays then; one heap a frame). Everybody who asks for the card's size hears of one with 1,082 MiB more than `n`, 8,024 for 6,942, so the engine's budgets for textures and the sets are a small card's too); whoever asks how much there is hears of neither those bytes nor that room, and what is over is moved out by Windows as on the small card. `MORE_MB` is another program that comes and goes: `m` MiB more from second 45 of the world for 30 seconds. Use it with `CARD_BUDGET_MB=8192`, which makes the start take the card for a small one. The log says `ballast: … MiB are held in … heaps …; Windows counts … of … MiB as ours, the game goes by … of …`; the line of what Windows has outside must show none of "buffers, tables, pictures and structures for rays", or Windows took the ballast itself (`render/ballast.rs`, `render/card.rs`; off by itself) |
| `XIAOHU_NATIVE_EIGHT_GB_MODE=1` | F1's row "8 GB mode (beta)", from the next start on: `CARD_SET` by the size of the card on every maker's and `TEXTURE_HEAT` together, and `CARD_SET` turns neither `FETCH_BACK` on then nor `CARD_LINE`, whose coarser textures would wait for memory that nothing fetches back. A word of their own goes before it. `TEXTURES_LEAVE` and `RAYS_WAIT` are not in it: they have not done anything in a run yet. Nobody has measured yet what it brings (`render/limit.rs`; off by itself) |
| `XIAOHU_NATIVE_TEXTURES_LEAVE=1` | with `TEXTURE_HEAT`: when Windows has moved 64 MiB or more out of a full card for four seconds, heaps of the files' textures the card reads least of go into ordinary memory by our own hand, as many as Windows took and 64 MiB more, 768 MiB at the most, and only while 2 GiB of the PC's memory stay free. They come back when there is room; where it does not help within two steps all come back for five minutes (`render/leave.rs`; off by itself) |
| `XIAOHU_NATIVE_TEXTURE_HEAT=1` | on a full card the heaps of the files' textures in view count by how much the card reads of them (near before far, small before large), in three steps, so that Windows takes the coldest first; a texture that comes or moves goes to its like. Nothing is thrown out or made coarser for it. A line a minute (`render/files_heat.rs`; off by itself) |
| `XIAOHU_NATIVE_CARD_GUARD=0`, `XIAOHU_NATIVE_KEPT_GIVE_WAY=0`, `XIAOHU_NATIVE_RESIDENCY_RANK=0`, `XIAOHU_NATIVE_TEXTURES_RANK=0`, `XIAOHU_NATIVE_NGX_PRIORITY=1`, `XIAOHU_NATIVE_LATE_TWINS=0` or `=1`, `XIAOHU_NATIVE_FREE_OLD_TARGETS=0` | "A full card" |
| `XIAOHU_NATIVE_MEMORY_WORKERS=0`, `XIAOHU_NATIVE_MEMORY_BLAME=0` | "Pipelines before play" |
| `XIAOHU_NATIVE_KEPT_TEXTURES_MB=auto` or `=<n>`, `XIAOHU_NATIVE_KEPT_TIGHT=1`, `XIAOHU_NATIVE_MEMORY_AGAIN=0`, `XIAOHU_NATIVE_SMALL_PC=0`, `XIAOHU_NATIVE_PRETEND_RAM_MB=<n>` | "A PC with little memory" |
| `XIAOHU_NATIVE_THREADS_OF_PROCESS=0` | who wants this program's threads takes a snapshot of all threads of the PC again (`stacks.rs`) |
| `XIAOHU_NATIVE_DRIVER_THREADS=0`, `=1` or `=<n>` | on by itself on hybrid processors (slow cores) and on PCs with 12 or more usable processors (last quarter of processors, soft CPU-set hint; `=0` turns it off, `=<n>` picks the last n; no-op on Wine and non-hybrid PCs under 12 threads) (`driver.rs`) |
| `XIAOHU_NATIVE_DRIVER_EFFICIENCY=0` | on by itself on Windows (off on Wine; `=0` turns it off, `=1` forces it): places D3D background shader-compile threads in Windows efficiency mode (`ThreadPowerThrottling`) without lowering priority (`driver.rs`) |
| `XIAOHU_NATIVE_PC_LOST_PIPELINES=0` | pipelines that Windows' shader cache lost again are not looked for (`finished.rs`) |
| `XIAOHU_NATIVE_PC_MORE_PROGRAMS=0` | a recorder keeps 16 programs at hand, not 64 (`recorder.rs`) |
| `XIAOHU_NATIVE_PC_PROGRAM_BOOK=0` | not what is there by itself: a recorder keeps the programs it has met from one of the engine's segments to the next, until the engine describes another pipeline, in place of 64 for one segment (`1`), and (`2`, by itself) has the processor fetch what it will read of the one that came behind this one the last time. The list is told the same (`render/book.rs`) |
| `XIAOHU_NATIVE_PC_SHORT_TEXTURE_LISTS=0` | up to 256 textures to a list in play too, not 64 (`files_card.rs`) |
| `XIAOHU_NATIVE_PC_SAMPLER_CLAMP=0` | unwritten sampler slots 128..2047 wrap at a texture's edges, as the first 128 do, instead of clamping (`render/views.rs`) |
| `XIAOHU_NATIVE_STRETCH_FINITE=0` | the picture that is only stretched when Ray Reconstruction lacks something keeps its `+Inf`/`NaN` texels (`render/stretch.rs`, `shaders/stretch.hlsl`) |
| `XIAOHU_NATIVE_FLARE_FLOOR=0` | lens flares are drawn as large as the title has them, also at 1440p and more, where nobody chose (`settings/flare_floor.rs`) |
| `XIAOHU_NATIVE_LEVEL_BIAS_RESTS=1` | on a Series S (`texture_level_bias` -1.5 by the title's own preset; 0 on a Series X) that number counts as 0 while DLSS or FSR makes the picture large, where nobody chose the row: the engine asks for finer textures for the upscaler already. Calmer and softer, and fewer texels read (`settings/level_bias.rs`; off by itself until a run has shown it) |
| `XIAOHU_NATIVE_SHARPEN_LAST=0` | Not what is there by itself: the window's last draw sharpens the picture (RCAS, as strong as `upscaler_sharpening` says) in place of a pass of its own behind DLSS or FSR (`render/sharpen_last.rs`). Not in HDR, with generated pictures, Frame Warp, the neural pass or a window of another size: there it is as ever (off by itself until a run has shown it) |
| `XIAOHU_NATIVE_FG_SHARPEN_LAST=1` | the same with generated pictures: each of them and the engine's own is sharpened where it is drawn into the window, and who makes them gets the picture as it was before (`render/screen_generated.rs`; part `fg_sharpen_last`; not with icons that go with the world; off by itself until a run has shown it) |
| `XIAOHU_NATIVE_FG_READY=1` (`=plain`) | lays the interface and panels over each generated picture and the engine's own beforehand on the engine's queue (one shared scratch set and 3–4 waiting ready sets, no `pictures.over` copy), so the window's queue only copies them into its buffer; `=1` keeps the window queue's high rank, `=plain` sets it to normal (`render/screen_generated.rs`, `render/screen.rs`; read once with the window, not a turning part; falls back on `world_icons`, marks, or size mismatch; off by itself until measured) |
| `XIAOHU_NATIVE_HDR_FOLLOWS=1` | Where the game began in HDR and its screen is not in HDR any more, white is what that screen shows as white, and the engine's picture is as much darker (`render/hdr.rs` `on_screen`). Without it Windows cuts off all that is brighter than 80 nits (off by itself until a run has shown it; F1 and the log say in either case that the screen is not in HDR) |
| `XIAOHU_NATIVE_HDR_SHADOW_LIFT=1` | Shadow Lift works on HDR displays too (`render/laid.rs`, `render/screen.rs`; off by itself until a run has shown it) |
| `XIAOHU_NATIVE_SHADOW_LIFT_KEEPS_BLACK=1` | without HDR, Shadow Lift multiplies the light of the dark parts and lays no grey over them: black stays black (`render/screen.rs`, `shaders/screen.hlsl` with `KEEPS_BLACK`; off by itself until a run has shown it, and does nothing until the three `screen_*texel_black.dxil` are compiled) |
| `XIAOHU_NATIVE_DEBAND=1` | off by itself (F1 > Screen effects > **Smoother skies (beta)**, from the next start): uses its own two `DEBAND=1` present programs (`screen_texel_deband.dxil`, `screen_sharp_texel_deband.dxil`) to add static ±1-step triangular dither on 8- and 10-bit output while keeping black black and white white; leaves the interface, panels, captures, Streamline/XeSS frame-generator inputs, and `FG_READY` resize fallbacks untouched, and falls back to today's programs for `MOVED`, `GRADE`, `UI_CRISP`, `KEEPS_BLACK`, or full-float targets (`render/screen.rs`, `shaders/screen.hlsl`) |
| `XIAOHU_NATIVE_NO_FILM_GRAIN=1` | The noise the engine lays over the picture is left out, as with Classic's `film_grain` (`engine/effects.rs`; off by itself). F1 > Screen effects > **Film grain** says it from the next start on (Off is this switch's 1). The log says how much noise the engine asked for, the first time it asks for any |
| `XIAOHU_NATIVE_WORK_SPLIT_BUFFERS=1` | GPU timestamp queries have one placed buffer per list, and their clock is made at the start (`render/work.rs`; off by itself until a run has shown it) |
| `XIAOHU_NATIVE_FG_KEEP_FULL=1` | generated pictures stay when the card's memory is full, up to a last limit (`render/guard.rs`; F1 has it as "Keep frame gen when memory is full", off by itself) |
| `XIAOHU_NATIVE_FG_ROOM=1` | holds unallocated frame-generation card memory free from the start and keeps file-heap compaction slack on, taking from textures nobody shows first without double-counting once live; while it is not live yet, the card also counts as short of memory that much sooner (`render/guard.rs`, `render/files.rs`, `render/card.rs`; F1 and launcher have it as "Keep room for frame generation", off by itself) |
| `XIAOHU_NATIVE_FG_ROOM_TAKEN=1` | with `FG_ROOM` an eighth of the file textures' heaps stays free besides the card's last gigabyte, and it stayed so after frame generation had taken its memory: 281 MiB on a player's RTX 4060 (4.3.1, 1 January 2027), where 1,201 MiB of textures nobody shows were kept. With this they may have that eighth from then on, as without the row, where at least 512 MiB are left for them and nobody asks for room (`render/files.rs`; off by itself: no run has shown it yet) |
| `XIAOHU_NATIVE_STREAM_THREAD_NORMAL=0` | with four threads or fewer the engine's low threads, its loader of the world among them, stand behind the workers again (`system/threads.rs`; with more they always do) |
| `XIAOHU_NATIVE_SIX_AS_FOUR=1` | with five or six threads: the engine's low threads stand at normal, as with four (`xiaohu-native-core`, `few.rs`; with `XIAOHU_NATIVE_READS_NO_STARVE=1` that too). Off by itself until a run has shown it |
| `XIAOHU_NATIVE_EIGHT_AS_FOUR=1` | with five to eight threads: what `SIX_AS_FOUR` and `READS_NO_STARVE` do, and the thread that sends textures to the card, and the unpacking of reads that waited 50 ms, stand beside the engine's workers, not under them (`few.rs`, `system/reads.rs`, `render/lend.rs`). For textures that come late on a full processor. Off by itself until a run has shown it |
| `XIAOHU_NATIVE_READS_NO_STARVE=1`, `XIAOHU_NATIVE_FOUR_THREAD_WORKERS=1` | with four threads or fewer: reads that waited 50 ms are unpacked beside the game's threads; five threads record, not six (`system/reads.rs`, `engine/threads.rs`; off by themselves until a run has shown them) |
| `XIAOHU_NATIVE_AIM_RECOVER=0` | after a full card the engine's budgets only grow again where they are nearly used up, so textures can stay coarse (`system/aim.rs`, for cards of 10 GiB and more) |
| `XIAOHU_NATIVE_CARD10_WHOLE=1` | a card sold with 10 GB, which shows some 10,053 MiB, has the console's budgets for textures and gives way only when it is full, as one of 12 GB (`system/mod.rs`; off by itself) |
| `XIAOHU_NATIVE_FSR_VERSION=card` | an RX 6000 or 7000 has its picture made larger by FSR 3.1, though AMD's library would take FSR 4 there: less time and memory of the card, and less steady far away. `=3.1`: every card (`render/fsr.rs`; off by itself). The line `FSR: made for at most` names the one that answers. The word `faster` in the row "DLSS model" (`dlss_preset`) does what `card` does, from the next start, where no version is named here: by AMD's tables (FidelityFX SDK, `docs/techniques/super-resolution-ml.md` and `super-resolution-temporal.md`) FSR 4 takes 2.05 ms on an RX 7800 XT and 2.46 on an RX 6700 XT at 2560x1440, 3.19 on an RX 6900 XT at 3840x2160, and FSR 3.1 0.4 to 1.0 ms for the same; FSR 3.1 keeps 20 to 120 MB more of the card |
| `XIAOHU_NATIVE_FSR_VERSION=auto`, `XIAOHU_NATIVE_FSR_FG_VERSION=auto` | where AMD's library refuses its newest version (FSR 4 on an RX 9000), FSR 3.1 is tried before the game goes without; the second is for generated frames, and takes 3.1 at once for a picture of half floats. `XIAOHU_NATIVE_FSR_FG_VERSION=3.1`: that one alone (`render/fsr.rs`, `render/fsr_generated.rs`; off by themselves until a run has shown them). The line `frame generation: FSR's is made for` names the one that answers |
| `XIAOHU_NATIVE_FSR_REACTIVE_MASK=1` | FSR gets the mask of smoke, fire and rain the game draws anyway and does not hand over, so that they trail less; they may look grainier (`render/reactive_mask.rs`; off by itself until a run on a Radeon has shown it) |
| `XIAOHU_NATIVE_FSR_FG_SAFE=0` | FSR's frame generation gets the very textures our program wrote the distances into, not plain copies of them (`render/fsr_generated.rs`) |
| `XIAOHU_NATIVE_FSR_NO_EARLIER_DEPTH=1` | it gets a frame's own distances, not those as the camera of the frame before saw them (`render/fsr_generated.rs`; to find a fault with) |
| `XIAOHU_NATIVE_FSR_NIGHT_SHADOWS=1` | FSR's frame generation keeps the shadow of a car under it on a dark road, too: what counts as a step from road to shadow goes by how bright the place is (`render/fsr_generated.rs`, `shaders/earlier_depth.hlsl` with `NIGHT`; off by itself until it was seen in play, and does nothing until `earlier_depth_night.dxil` is compiled) |
| `XIAOHU_NATIVE_FSR_SHOTS=<n>` | writes what FSR's frame generation makes into the folder of `XIAOHU_NATIVE_CAPTURE` every `n` frames, four sets at the most (`fsr-<frame>-0-real.png`, `fsr-<frame>-1-made-of-1.png`, `fsr-<frame>-2-real.png`; no twins, zero cost when off; `render/fsr_generated.rs`, `render/mvfg_shots.rs`) |
| `XIAOHU_NATIVE_DLSS_CLEAN_INPUTS=0` | DLSS and FSR get no number that is none, DLSS no exposure beside its own, and both begin anew after a pause of a second (`render/dlss.rs`, `render/fsr.rs`; on by itself, `=0` turns it off) |
| `XIAOHU_NATIVE_RR_AT_START=1` | Ray Reconstruction switched on during play is kept and begins with the next start; F1 says so. One that was on at the start is as ever (`render/rr.rs`; off by itself: one card stopped after such a switch, and what did it is not known) |
| `XIAOHU_NATIVE_RR_HOLD_SPARKS=1` or `=<2 to 64>` | with Ray Reconstruction lone bright rays among dark ones are held down four times (or so many times) as strongly as the engine does it; the rim of a mirrored lamp gets darker too (`render/rr/energy.rs`; off by itself until a run has shown it) |
| `XIAOHU_NATIVE_RR_KEEP_FILTERS=1` | with Ray Reconstruction from the start: the engine's filters of mirrored light, its earlier frames and its coarser grid of rays stay, as when it is switched on during play. Mirrors are softer, lone bright rays are spread; raw reflections and the three switches beside this one do nothing then. F1 says that the filters could not be turned off (`render/rr/filters.rs`; off by itself, to find a fault with) |
| `XIAOHU_NATIVE_RR_OWN_NUMBERS=1` | with Ray Reconstruction from the start: the three programs that begin rays run in their raw forms, so that each point draws random numbers of its own in every frame, and not from the engine's table, which has eight layers and begins again. Of raw reflections nothing else: rays are still left out for the budget, the picture is not cleaned. The start makes `render.raw.pack` for it (`render/rr.rs`; off by itself until a run has shown it) |
| `XIAOHU_NATIVE_RR_RAYS=half` or `=quarter` | with Ray Reconstruction from the start: where floors, glass or water fill the picture only every second or fourth of their points gets a ray, by the engine's own bound (`quarter` is as many as the engine traces without Ray Reconstruction at most); small mirrors keep all. Nothing beside raw reflections, whose programs keep every ray (`render/rr/filters.rs`; off by itself until a run has shown it) |
| `XIAOHU_NATIVE_RR_WATER_RESOLVE=1` | with Ray Reconstruction from the start: when it is switched off during play, or rests, the engine's finer grid of rays stays, but its resolve for water with its filters on is made for the coarse grid alone and has nothing to do there, so water keeps old mirrored light. With this it takes its resolve for either grid, as it does while Ray Reconstruction makes the pictures. The filter of our own for water (`XIAOHU_NATIVE_WATER_FILTER`) does nothing in such a run, with this or without (`render/rr/filters.rs`; off by itself until a run has shown it) |
| `XIAOHU_NATIVE_CALM_TEXTURES=1` or `=<0 to 1>` | with an upscaler and without rays the scene's textures are read half a level (or so much of one) less fine: less glitter while moving, a little softer standing still (`render/samplers.rs`; counts from the start on; a choice in "Texture LOD bias" goes before it; off by itself) |
| `XIAOHU_NATIVE_LIVE_MIP_BIAS=1` | the levels of textures go with the size that is drawn when it is changed in F1, not at the next start only (`render/samplers.rs`; written while the card stands still for the new pictures; a choice in "Texture LOD bias" stays as it is; off by itself until a run has shown it) |
| `XIAOHU_NATIVE_DLSS_MIN_PHASES=1` | DLSS has 16 places in a pixel at the least, at native size too (`render/dlss.rs`; off by itself until a run has shown it) |
| `XIAOHU_NATIVE_ESTIMATE_SHARED=1` | with rays off the light around is worked out once for four pixels at one depth, not for each (`render/estimate.rs`, `shaders/estimate.hlsl`; off by itself until a run has shown it; among the parts that take turns it is `estimate_shared`) |
| `XIAOHU_NATIVE_AIR_LAMPS=1` | with rays off, the light in the air (the volume from which glass, smoke and all else one sees through take their haze) is held to `fog_cap` times the light around before the engine adds the lamps' light, not after: the haze round lamps stays as bright there as with rays (`render/estimate.rs`, `hold_air`; off by itself until somebody has compared the pictures) |
| `XIAOHU_NATIVE_REFLECT_ROOM=1` | with rays off, what paint, wet ground and other opaque surfaces reflect and the screen does not show is the light around with half of the sky, no brighter than that light; without it, black (`render/estimate.rs`; off by itself until somebody has compared the pictures; the setting `reflection_estimate` goes first) |
| `XIAOHU_NATIVE_REFLECT_SKY=1` | with rays off, what the screen does not show is reflected as the sky where the sky reaches the surface, and as the light around in rooms, on paint, wet ground and floors, and on windows if `XIAOHU_NATIVE_GLASS_SEES=1` is there too; without it, black (`shaders/estimate_open.hlsl`; the light the engine resolves from its probes tells one from the other, so not together with `XIAOHU_NATIVE_RAYLESS_PROBES` before somebody has looked). It brings `XIAOHU_NATIVE_SKY_LIGHT` with it: the engine blends its light into what we wrote the frame before, so with ours over all of it there would be no sky left to tell. It goes before `XIAOHU_NATIVE_REFLECT_ROOM`; with both, a sky darker than the light around does not leave a floor dark by night. Does nothing until the four programs of that file are compiled. Off by itself until somebody has compared the pictures |
| `XIAOHU_NATIVE_GLASS_SEES=1` | with rays off, windows reflect what the screen shows (`CS_TemporalResolve1_Alpha` is recorded; `render/light.rs`); without it, nothing. Where the screen has nothing for them they stay black, as rays without a hit reflect nothing. Off by itself until somebody has compared the pictures, glasses on a face in a room above all; among the parts that take turns it is `glass_sees` |
| `XIAOHU_NATIVE_LIGHT_BEHIND=1` | with rays off, what faces the eye gets six tenths of what it lacks of the light around: our estimate knows only what the picture shows, and what is behind the eye lights a face as well (`raise_open` in `shaders/estimate_open.hlsl`). Rooms are lit as with `XIAOHU_NATIVE_ROOM_CONTRAST` then. Does nothing until the four programs of that file are compiled. Off by itself until somebody has compared the pictures |
| `XIAOHU_NATIVE_ROOM_SHINE=0` | with rays off, doors, their frames and people in rooms glow blue and white again: the engine sends no ray for what they reflect but takes it from its probes, which have the sky's light at some places in a house. By itself that is the light around there, where most of the picture has nothing from the probes, or where it is far too bright for any sky (`Role::Gathers` in `render/estimate.rs`, `shaders/estimate_shine.hlsl`); outdoors nothing changes |
| `XIAOHU_NATIVE_ROOM_GRAINS=1` | with rays off and `XIAOHU_NATIVE_ROOM_SHINE`: in a room the sky by night is not reflected either, nor single bright points of a sky. Without it nothing that is 0.02 bright or less is looked at, which is all of the sky by night, and a point that drew the one probe near by that has the sky was taken for a lamp, as next to none of that light lies there: doors, frames and floors of a dark house sparkled blue and white. A point counts as alone if at most one or two of eight beside it are half as bright, so the reflection of a lamp keeps its corners and edges, but a line of light one texel wide loses some. Only as far as the picture is a room (from 30 to 60 of 100 surfaces with nothing from the probes); outdoors it is the same to the bit. What the picture is like is asked once with it, as with `XIAOHU_NATIVE_SHINE_ONCE=1`. Rests beside `XIAOHU_NATIVE_ROOM_BY_SIGHT`. Does nothing until `hold_grains` of `shaders/estimate_grains.hlsl` is compiled (`render/estimate.rs`, `holds_grains`). Off by itself until somebody has compared the pictures; among the parts that take turns it is `room_grains` |
| `XIAOHU_NATIVE_ROOM_BY_SIGHT=1` | with rays off and `XIAOHU_NATIVE_ROOM_SHINE`: a room is known by what the picture shows too, and nothing within 25 m in it reflects more than the light around where that is a sky's. Some rooms the engine takes for outdoors as a whole: its probes have the sky's light on every wall, and only what was 30 to 80 times as bright as the picture was held, so by day plaster, doors, floors and eyes in a lit hallway shone white. `tell_inside` (`shaders/estimate_inside.hlsl`) looks at 64x36 places: a flat ceiling above the eye makes it a room within half a second, sky or what is over 40 m away on a quarter to a half of the picture makes it outdoors as fast, with neither it stays what it was, and where all lies within 25 m for some five seconds it is a room. Outdoors with a wall filling the picture that long, rough things in the shade lose the sky they reflect until the view opens. What the picture is like is asked once with it, as with `XIAOHU_NATIVE_SHINE_ONCE=1`, whatever that one says. Does nothing until the two programs of that file and `tell_picture` of `shaders/estimate_shine.hlsl` are compiled. Off by itself until somebody has compared the pictures; among the parts that take turns it is `room_by_sight` |
| `XIAOHU_NATIVE_LOCAL_COVER=1` | off by itself until the pictures were compared; with rays off and `XIAOHU_NATIVE_ROOM_SHINE`: what rough things (paint, metal, sand, cloth, skin) reflect of the sky goes by what lies over each of them, and `ROOM_BY_SIGHT` is not asked beside it (`render/cover.rs`, `shaders/estimate_cover.hlsl`). Blocks of half a metre, 64 metres to a side around the eye, note what the picture showed that is solid and stay where they are in the world, so a roof is still known while one looks at the ground; a line of sight that goes through empties them. From each of the estimate's 160x90 points twelve ways go up through them, 12 metres far. As much of the sky's light as is covered becomes the light around from where the surface reflects, but 8 % at the least stays. Found anew in 0.3 seconds, whatever the frame rate, and at once behind a cut. What was never seen counts as open, and beyond 29 metres nothing changes. 0.7 MiB. Its programs stand in this one: no new pack |
| `XIAOHU_NATIVE_ESTIMATE_QUICK=0` | not by itself on NVIDIA's cards; `=1`: on other makers' cards too, of which none has been measured. With rays off, our own light around is gathered in less time: a point's 2,304 cells are shared out among four threads and read as constants, and the depths kept for the next frame are read by five threads a cell. The same light but for the last bits of a sum in another order, also with `XIAOHU_NATIVE_ESTIMATE_HALF=1`; not where the setting `reflection_estimate` gathers the points. On an RTX 4070 in the parking save it took 0.064 ms less of a frame, give or take 0.014, with half of the points gathered in a frame (1 January 2027). Does nothing until the four programs of `shaders/estimate_quick.hlsl` are compiled (`render/estimate_quick.rs`); among the parts that take turns it is `estimate_quick` |
| `XIAOHU_NATIVE_ROOM_CONTRAST=1` | with rays off, a fifth of the light around is the mean of the whole picture, not half, and creases have no shade of ours, as in Classic at first: what stands near a lamp is brighter, what is far from it darker (`raise_shared` in `shaders/estimate.hlsl` with its second number above 0). A room may grow darker as its lamp leaves the view. Off by itself until somebody has compared the pictures; among the parts that take turns it is `room_contrast` |
| `XIAOHU_NATIVE_SKY_GUARD=1` | with rays off and `XIAOHU_NATIVE_SKY_LIGHT` or `XIAOHU_NATIVE_REFLECT_SKY`: under a roof, a bridge or a house on stilts the sky's light and its reflection are held down, by how much of the sky above a place the picture shows to be covered (`sky_cover` in `shaders/estimate_open.hlsl`, "Light without rays"; `render/estimate.rs`, `guards_the_sky`). Off by itself until somebody has compared the pictures; among the parts that take turns it is `sky_guard` |
| `XIAOHU_NATIVE_RAYLESS_LIGHT=1` | the row "Better light without ray tracing": `GLASS_SEES`, `REFLECT_SKY`, `SKY_LIGHT` and `SKY_GUARD` together where rays are off; what a switch of one of them says goes first (`engine/parts.rs`). Off by itself |
| `XIAOHU_NATIVE_RAYLESS_LEAN=0`, `=same`, `=1` | with rays off, on by itself on an RTX 20 to 50 (`1`: on every card of NVIDIA's; `0`: nowhere): what makes such a frame cheaper, as "Faster ray tracing" does one with rays (`engine/parts.rs`). `same`: `PC_HITS_REST`, `PC_SORTS_REST` and `SHINE_ONCE`, the same picture. By itself and with `1`: these and `ESTIMATE_SHARED`, `PC_GATHER_REST` and `PC_MIRROR_REST`, each with its `_RAYLESS`; what things reflect may be a frame old. A switch of their own goes first. Without it a start without rays works all of this out in every frame, where one with rays rests. Measured on 1 Jan 2027 on an RTX 4070 in a car park, 1488x832 drawn: the parts, each measured in turns, add up to 0.78 ms less of the card. In `PC_SYSTEM.md` they are called off: that is what each is without this word |
| `XIAOHU_NATIVE_SKY_LIGHT=1` | with rays off, shade under the open sky keeps the light the engine worked out for the sky, up to four times the light around, where our own estimate else goes over it; rooms are lit as with `XIAOHU_NATIVE_ROOM_CONTRAST=1`, and hold their light for some seconds as the lamp leaves the view (`raise_open` in `shaders/estimate_open.hlsl`, as Classic has it). Does nothing until `estimate_raise_open.dxil` and the three beside it are compiled. Not together with `XIAOHU_NATIVE_RAYLESS_PROBES` before somebody has looked. Off by itself until somebody has compared the pictures |
| `XIAOHU_NATIVE_FREE_DEAD_TARGETS=1` or `=all`, `XIAOHU_NATIVE_FREE_DEAD_FRAMES=<n>` | "A full card" |
| `XIAOHU_NATIVE_FREE_DEAD_PROACTIVE=1` | proactively reclaims render targets proven overwritten in engine memory or console pool pages every 150 frames after 300 idle frames, without waiting for VRAM to fall below 768 MiB free or 3,600 idle frames; keeps pause-menu protection and 4x remake backoff, and logs MiB saved (`render/textures.rs`; off by itself) |
| `XIAOHU_NATIVE_LAZY_UAV_BIRTH=1` | reclaims drawn targets that were allocated on a barrier touch but never actually drawn, cleared, copied, or dispatched to after 120 idle frames; recreated seamlessly on demand if used later, and logs MiB saved (`render/textures.rs`; off by itself) |
| `XIAOHU_NATIVE_TARGET_ALIASING=1` or `=watch` | placed-heap aliasing (`CreatePlacedResource2` + D3D12 Enhanced Barriers `SYNC_ALL` / `UNDEFINED -> target` + `DISCARD`) for non-overlapping single-subresource console-pool render targets on Tier-2 single-queue GPUs; logs aliased count, heaps, MiB saved, and switches (`render/alias.rs`, `render/textures.rs`, `render/layouts.rs`; off by itself). **For measuring, not for players**: its one run (an RTX 4070, 31 Dec 2026) shared nothing, because that card has the title's compute on a queue of its own (the log says so now; `XIAOHU_NATIVE_SECOND_QUEUE=0` has one queue), and who owns a heap is still decided while lists are recorded side by side, not in the order they run, so a list may discard what it is about to read. Since 1 Jan 2027 a target goes into a heap only if it shares a page of the engine's pool with each target in it (before: with any of them, so two the console has at the same time could share), and a heap goes with its last target. `=watch` shares nothing and changes no picture: the textures' line gets `; sharing watched: N targets of the engine's pool with A MiB on the card could lie in B MiB ...`, what that rule would come to; of how many of the pool's targets the engine's own barriers say where they begin with nothing and where they end (going by those would need no order); and how many it ended 300 frames ago or more with nothing done to them since, which hold nothing by its own word (a stricter sign of a dead target than an address written over or a page taken, `FREE_DEAD_TARGETS` and `DEAD_BY_PAGES`). On 29 Dec 2026 (2560x1440, DLSS Quality, rays, held to 8 GB) 371 such targets had 1,030 MiB on the card and lay on 375 MiB of the console's pages |
| `XIAOHU_NATIVE_TEXTURE_CENSUS=1` | logs the 40 largest live drawn textures (size, mips, format, MiB, twin MiB, flags, write count or `NEVER`, idle age, console pool pages) and total never-written MiB in each periodic status block (`render/textures.rs`; off by itself; changes no picture) |
| `XIAOHU_NATIVE_CLEAR_CENSUS=1` | counts the title's clears by what is cleared to which value through which view, and holds each kind against the rules AMD gives for fast clears on its cards (RDNA Performance Guide: the whole image; a colour of 0,0,0,0, 0,0,0,1, 1,1,1,0 or 1,1,1,1; depth 0 or 1 with stencil 0; all slices of a depth array at once; no target with slices and levels) and against D3D12's own (the value the texture was made for). The textures line of each status block gets `; clear census (...)`: clears a frame, how many are slow with a Radeon, the texels those write, and each kind with `fast` or `SLOW with a Radeon: why`, beside what may be viewed in other formats, is typeless or may be written by shaders. With `XIAOHU_NATIVE_PC_RENDER_TIMES=1` each kind has its own time (`clears: 2560x1440 f10 to 0,0,0,0, fast`), and `clears` alone is then the way into the layouts before them. The verdict is AMD's rule held against the title's clears, which are the same with every card, and no measurement; a Radeon's times are one (`render/clear_census.rs`, `render/transfer.rs`; off by itself; changes no picture) |
| `XIAOHU_NATIVE_LAZY_COPIES=1` | defers allocating the 32 MiB (8 MiB with `FIXED_ROOM_SMALL`) constant-copy upload buffer until a constant view actually lacks a short address; logs MiB saved (`render/views.rs`; off by itself) |
| `XIAOHU_NATIVE_VIEWS_NAMED_PORTIONS=1` | off by itself: scans `Views::short_of` (606,782 slots, 2.43 MiB) in portions of 32,768 slots a frame during `Views::seconds_go` (19 frames per sweep) instead of walking the whole table in one frame (`render/views.rs`) |
| `XIAOHU_NATIVE_SPARSE_FRAMES_COPY=1` | the card's copy of the last 100 MiB of the frames' data gets memory in parts of 1 MiB, each when the engine is first done with bytes in it or the card is to write there itself (copies, updates, results, unordered views), and keeps it; the `space:` line says how many parts have some, how many were never needed and how often the card was to write where there was none yet (`render/space.rs`, `render/cached.rs`; off by itself: no run has shown it yet; the copy stays whole with `CACHED_LASTING_DIFF`, without Resizable BAR, on a Radeon under Windows, and where `PC_RENDER_BUFFER_HEAP=0.5` makes the buffers' heaps smaller than a part) |
| `XIAOHU_NATIVE_VERTICES_REST=1`, `2` | vertex buffers of the game's files of 64 KiB and more that no draw has reached for 600 frames (`XIAOHU_NATIVE_VERTICES_REST_AFTER=<frames>`, 60 at the least) give their memory back to the card while less than 1.5 GiB of it is free (`2`: always), and come back, with the title's bytes, before the next draw that names them is written down; what a lasting view shows and what the engine writes again never rests ("Vertices that rest"; `render/rests.rs`, `render/buffers.rs`; off by itself: no run has shown it yet. Reckoned from six standing frames: 160 to 290 MiB in a city, 50 at sea) |
| `XIAOHU_NATIVE_BUFFERS_CENSUS=1` | writes "buffers' census" with the log's other lines: the buffers that have memory of the card's by kind (written by the card, constants, vertices of files, other vertices, indices, only read by programs), how much of each in buffers of 1 MiB and more, bytes named and different bytes, the memory behind them in pieces of 64 KiB and what of it lies between them, and the eight largest (`render/buffers.rs`; off by itself: it walks some 84,000 buffers for each line) |
| `XIAOHU_NATIVE_SPACE_AHEAD_GO_BACK=1` | a heap for buffers that was made ahead of need and never had a granule taken goes back to the card as one that ran empty does, above the same reserve; without it such a heap stays for good, which is 12 to 17 MiB too many where the holes in other heaps count as the reserve (`SPACE_TIGHT_HEAPS`, `FIXED_ROOM_SMALL`) and changes nothing otherwise (`render/space.rs`, `round`; off by itself: no run has shown it yet) |
| `XIAOHU_NATIVE_SPACE_HEAPS_OUTSIDE=1` | off until a drive held to eight threads has shown it: where a buffer needs heaps nobody made ahead, they are made before the books of the card's memory are locked, not under the lock (`render/space.rs`, `heaps_before`). The same picture. For PCs with four to eight cores, where whoever records stood behind that lock while the card's driver made a heap. In the log: `when needed at once` in the line `space:`, and `buffers` among what the long frames name |
| `XIAOHU_NATIVE_SPACE_FILL_FIRST=0` | on by itself (`=0` turns it off): while at least 256 MiB stays free under Windows' card-memory budget, `pc-memory` refills buffer heaps back to `low()` before releasing empty heaps in `gone`, and end-of-frame retirement leaves aged empty heaps at the front (keeping their age) while retiring one would drop free granules below `low()` (bypassed when under 256 MiB free, `promise::is_in_doubt()`, or on OOM retry). In the log: `fill first: N frees held back while refilling` in the line `space:`, and fewer `when needed at once` heaps |
| `XIAOHU_NATIVE_SPACE_PACED_FREE=0` | on by itself (`=0` turns it off): heaps of the card's memory that are over with leave the books eight in a frame at the most, and one thread gives them back to Windows one at a time, 4 ms apart (`render/space.rs`). All at once as before while the card refuses memory |
| `XIAOHU_NATIVE_SPACE_TIGHT_HEAPS=1` | packs buffer granules fullest-heap-first, trims empty-heap retention to 60 frames, lowers pre-allocated headroom to 16 MiB, and keeps at most 4 MiB of empty heaps once partial-heap holes supply 16 MiB; logs MiB returned sooner (`render/space.rs`; off by itself) |
| `XIAOHU_NATIVE_EIGHT_GB_PACK=1`, `0` | by itself since 4.2.4 where no pictures are generated and "60 fps" is off (630 MiB less on an RTX 4070 held to 8 GB, at the same frame rate; there `FREE_DEAD_PROACTIVE`, `LAZY_UAV_BIRTH`, `SPACE_TIGHT_HEAPS` and `LAZY_COPIES` go with it): 8 GB memory package for NVIDIA cards (or `XIAOHU_NATIVE_CARD_BUDGET_MB` caps) under 9 GiB: enables `CARD_SET` without `CARD_LINE` (`CARD_LINE=0` unless explicitly set) together with `FIXED_ROOM_SMALL`, `KEPT_BY_ROOM` and `VRAM_HEADROOM` even with frame generation off (not `VRAM_PRESSURE`, which makes far textures coarser) (`panels/f1/base/begin.rs`, `render/limit.rs`) |
| `XIAOHU_NATIVE_CARD_RULE=1`, `2` | off by itself until runs on a full card have shown it: the one rule for which set goes on for which card, as the table in "Which card has which set" has it. It is the word for `PACK_WITH_SIXTY`, `TEN_GB_SAVES`, `SAVINGS_WITH_GENERATED` and `SAVINGS_WIDER` together; `2` adds the newest parts on cards under 11.5 GiB, of which the guard for far textures can be seen (`panels/f1/base/card_sets.rs`) |
| `XIAOHU_NATIVE_PACK_WITH_SIXTY=1` | off by itself until a run on a full card has shown it: the package for cards of 8 GB (`EIGHT_GB_PACK`, with its four small savings) counts with the choice "60 fps" as without it; the process that only compiles goes by the same. "60 fps" draws less and was left out for that, and still a player's RTX 3060 Ti with it (3840x2160, DLSS Performance, rays off; 1 Jan 2027) held 7,374 MiB where Windows gave 6,942 from the first frame of the world on, with no set on. By the parts' sizes in that log some 300 MiB less there (reckoned, not measured: small rooms 90 to 125, the list of places for rays 32, copies of constants 24, buffers' heaps packed tight 33 to 226); what a card of 10 to 12 GB gets is not in it (`panels/f1/base/begin.rs`) |
| `XIAOHU_NATIVE_TEN_GB_SAVES=1` | NVIDIA, off by itself: a card that shows 9 to 11.5 GiB (an RTX 3080 of 10 GB, an RTX 2080 Ti) has `CARD_SET`, `FIXED_ROOM_SMALL`, `VRAM_HEADROOM`, `KEPT_BY_ROOM`, `FREE_DEAD_PROACTIVE`, `LAZY_UAV_BIRTH`, `SPACE_TIGHT_HEAPS` and `LAZY_COPIES` at every size, where one of 12 GB has them from 4.5 million points with rays on. Not with "60 fps". `XIAOHU_NATIVE_CARD_BUDGET_MB=10240` tries it on a larger card (`panels/f1/base/begin.rs`) |
| `XIAOHU_NATIVE_SAVINGS_WIDER=1` | NVIDIA, off by itself: `FIXED_ROOM_SMALL`, `RAY_NORMALS`, `RAY_LIST_SHORT` and `LAZY_COPIES` on a card sold with 12 GB or less (or held to as much), also with "60 fps", with generated pictures and without rays, where the two sets below are not on or have fewer of them. By the parts' sizes in the logs of 31 Dec 2026 some 190 MiB less with rays at 2560x1440 Quality and some 130 without; no run has measured it as a whole. Not on larger cards: the small rooms were sized from runs at up to 3440x1440. A word of a part's own goes first, `XIAOHU_NATIVE_CARD_SET=0` turns all four off here, and the process that only compiles is told of `RAY_NORMALS` with it (`panels/f1/base/begin.rs`) |
| `XIAOHU_NATIVE_SAVINGS_WIDEST=1` | off by itself, and no step of `CARD_RULE` brings it: on NVIDIA's cards sold with 12 GB or less (or held to as much) `FIXED_ROOM_SMALL`, `RAY_NORMALS`, `RAY_LIST_SHORT`, `SPARSE_FRAMES_COPY`, `SPACE_AHEAD_GO_BACK` and, where no pictures are generated, `SHOWN_IN_ONE`. (Not `LAZY_COPIES`, which asks for its memory in the middle of play, nor `SPACE_TIGHT_HEAPS`, which hands on used pieces sooner, nor `RT_SMALL_FILES`, which moves structures for rays while the game runs, for some 40 MiB.) Only memory that is set aside and not used, or there twice: no picture goes, no texture is coarser, nothing is kept for a shorter time. Reckoned some 310 to 360 MiB at 2560x1440 with rays, more in the city than on a beach; no run has measured it. A word of a part's own goes first, and `XIAOHU_NATIVE_CARD_SET=0` turns all of it off (`panels/f1/base/card_sets.rs`, `begin.rs`) |
| `XIAOHU_NATIVE_SAVINGS_WITH_GENERATED=1` | NVIDIA under 9 GiB where the start asks for generated pictures, with "60 fps" and without; off by itself until a run has shown it: `FREE_DEAD_PROACTIVE`, `LAZY_UAV_BIRTH`, `SPACE_TIGHT_HEAPS` and `LAZY_COPIES`, which such a card has only without generated pictures, beside the `CARD_SET` it has by itself. Without generated pictures the four gave 300 to 350 MiB on an RTX 4070 held to 8 GB at 2560x1440 (31 Dec 2026, one drive of 150 s each, the same frame rate); with them nobody has measured it. Not `VRAM_HEADROOM`, which takes detail of textures sooner. `EIGHT_GB_PACK=0` or `CARD_SET=0` turns it off, and a word of a part's own goes first (`panels/f1/base/begin.rs`) |
| `XIAOHU_NATIVE_RADEON_SAVINGS=1`, `watch` or `2` | a Radeon under Windows, off by itself; no Radeon has run it, and what it gives is reckoned, not measured. `1`: `LAZY_COPIES`, `RAY_LIST_SHORT` and `VRAM_RESERVE`, which are chosen at the start and take nothing away in play (32 MiB, and 32 more with rays off). `watch`: the same with `DEAD_BY_PAGES=watch`, which lets nothing go and says what would. `2`: the first step with `KEPT_BY_ROOM` and `VRAM_HEADROOM`, and on a card sold with 12 GB or less `FREE_DEAD_TARGETS` and `DEAD_BY_PAGES`; not on an RX 9000 with ray tracing asked for at the start, nor on a Radeon inside a processor, which have the first step alone. A word of a part's own goes first; the log says `menu: XIAOHU_NATIVE_RADEON_SAVINGS=… on <card>: …` with what is on and what is held back. What of NVIDIA's sets is in no step and why: [RADEON.md](RADEON.md), "Card memory" (`panels/f1/base/radeon_saves.rs`) |
| `XIAOHU_NATIVE_RR_GUIDES_GO=1` | off by itself until a run has shown it: when Ray Reconstruction makes no pictures any more (switched off in play, rays off, another upscaler), what we make for it leaves the card: its guides after 30 frames and a second without a picture plus the 5 s every old size of them waits for lists on their way, the two pictures for raw reflections the same way. 40 MiB at 1707x960, 220 at 3440x1440; without it they stay until the game ends. The log says `Ray Reconstruction: it makes no pictures, so N of its guides went: A -> B MiB on the card`. Switched on again they are made anew, as at the start (`render/rr.rs`, `render/rr/light.rs`; not the guide for skin, which only `RR_SSS_GUIDE=1` makes) |
| `XIAOHU_NATIVE_VRAM_PRESSURE_STEADY=1` | off by itself until a run on a full card has shown it: the guard of `VRAM_PRESSURE` (far textures a level or more coarser on a full card) in a form that takes no detail for nothing and does not swing; it turns the guard on by itself. It goes by the bytes somebody uses, without the textures that are only kept and with what is set aside for generated pictures; by what Windows gives us or the player's limit (a level from 512 MiB or a sixteenth below it, the second from 128 MiB); by what Windows itself says it moved out, and only while the card is nearly full; and a level goes down only when what it gave has room besides, which it learns when the textures come back. The other form began at three quarters of an 8 GB card, went to its third level in the first half minute of every run on such a card, and let a level down and brought it back at the same line. The log says `VRAM pressure level -> N (… in use and … only kept …)` (`render/pressure.rs`, `render/card.rs`, `render/strayed.rs`) |
| `XIAOHU_NATIVE_VRAM_PRESSURE_NEAR_STAYS=1` | for `VRAM_PRESSURE_STEADY`, off by itself until a run on a full card has shown it: the nearest textures lose a level only once Windows has in fact moved things out (256 MiB of a card that is nearly full, as before; a gigabyte for the last level). Without it two seconds over the line bring the third level, half a second behind the second and before the first two can show what they give: a coarser texture leaves a hole in its heap, and Windows counts the heap until what is left in it has moved together. A card that enters the world over its line, as a player's RTX 3060 Ti did (7,247 MiB of 6,602 in the world's first frame), would have levels one to three within 127 frames. Under the line it changes nothing (`render/pressure.rs`) |
| `XIAOHU_NATIVE_NORMALS_AHEAD=1` | off by itself until a start has shown it: the process that only compiles is told of `RAY_NORMALS` where the game will have it without a word of anybody's, so by the package for 8 GB, by what a full card of 10 to 12 GB gets, by `CARD_SET` with generated pictures and by the row "8 GB mode", on a card as large as the player's limit leaves it (F1's row `card_budget` too, which only the game reads). The process the game itself starts has the game's variables, `CARD_SET=1` among them where the start gave it: there the same is said by the card's size. Without it the six programs that shade what reflections hit are compiled in their other form before play and in the right one during it. Its log says `menu: … XIAOHU_NATIVE_RAY_NORMALS=1` (`panels/f1/base/begin.rs`, `sets_keep_normals`) |
| `XIAOHU_NATIVE_DEAD_BY_PAGES=1`, `=always` or `=watch` | "A full card": old targets none of whose pages is left in the engine's pool give their memory back when the card is short (`always`: with room, too; `watch`: none goes, the log says what would), after 600 frames (off by itself until a run has shown it) |
| `XIAOHU_NATIVE_DEAD_WHOLE=1` | off by itself: a target gives its memory back as written over only if others were written in every byte of it since. Without it one page is enough, and of a large texture the rest may stand there still and be read: it is black then until the engine draws it anew. And once a dead one is read by somebody (the log: `a dead target is read by`) none goes any more in this run. For whoever has the package for 8 GB, `CARD_SET` or `FREE_DEAD_PROACTIVE` on and sees light or colours go; it costs memory (`render/stale.rs`, `written_over_whole`) |
| `XIAOHU_NATIVE_POOL_CLEAN=1` | off by itself: the engine's buffers that only the card writes (some 130, in the pool of the render targets, all made while it starts) get memory that is nought, as on the console. Without it they begin with what the driver gives, which is nought as a rule but not surely. The log says in any case what was found (`began with what lay there before`). Where the processor does not see the card's memory (no Resizable BAR) it does nothing (`render/buffers.rs`, `begins`) |
| `XIAOHU_NATIVE_CARD8_PICKS=1` | cards of 8 GB get in F1 what the launcher starts them with: auto-detect picks Balanced and whole textures for a Radeon or an Arc too (else Quality and one level down), the presets "Low" and "Medium" keep whole textures from 8 GB on, and the advisor suggests Performance on 6 GB. With 16 GB of memory the textures stay lighter (`panels/f1/base/rig.rs`; off until such a card has run with it) |
| `XIAOHU_NATIVE_CARD8_SET=1` | on a card, or under a limit, of less than 9 GiB: `FREE_DEAD_TARGETS`, `FIXED_ROOM_SMALL`, `RAY_NORMALS` and `RAY_LIST_SHORT` together; the own switch of each goes before it (`render/limit.rs`; off until runs have shown it) |
| `XIAOHU_NATIVE_CARD_SET=1`, `0` | one word for what gives memory of a card back and is meant not to be seen, by the size of the card or of the limit. By itself on an NVIDIA card under 9 GiB where frame generation is asked for at the start; the log says so. And, since 4.2.4, on one of 10 to 12 GB with ray tracing that draws 4.5 million points a frame or more (3440x1440 whole), together with `FIXED_ROOM_SMALL`, `VRAM_HEADROOM` and `KEPT_BY_ROOM` (`panels/f1/base/begin.rs`): 1 GB less on an RTX 4070, at the same frame rate. Under 9 GiB: `FIXED_ROOM_SMALL`, `RAY_NORMALS`, `RAY_LIST_SHORT`, `FREE_DEAD_TARGETS`, `DEAD_BY_PAGES`, `FG_SPARE_BACK`, `VRAM_RESERVE`, `CARD_LINE` (not with `EIGHT_GB_MODE`); up to 12 GB the same without the first and the last. The own switch of each goes before it (`=0` leaves it out); the log says once which are on (`render/limit.rs`; nobody has tried it on a Radeon or an Arc, nor on 10 and 12 GB: off there) |
| `XIAOHU_NATIVE_RTX50_SKIP_BROKEN_GLASS=0` | an RTX 50 under Windows runs the program `aad44729dfb5ab59`, too, drawn when glass breaks (left out there by itself: such cards were lost over it, by another project's finding; `render/pipelines.rs`) |
| `XIAOHU_NATIVE_STALE_RESCUE=0` | an old target touched while it is put behind gets its rank back only where its mark still stands (`render/textures.rs`) |
| `XIAOHU_NATIVE_STALE_SWEEP=1` | off by itself: computes `stale::over_with` and `written_over` / `written_over_whole` in O(N log N) via a descending-frame merged-interval sweep instead of O(N^2) scans in `Textures::put_behind` and `old_ones` (`render/stale.rs`, `render/textures.rs`) |
| `XIAOHU_NATIVE_SL_REFUSED_ONCE=0` | a number of generated pictures that is refused is asked for again with every present (`render/streamline.rs`) |
| `XIAOHU_NATIVE_CVV_OOM_RETRY=0` | memory of the card's that the processor sees is asked for once, also where it is refused for a moment (`render/cvv.rs`) |
| `XIAOHU_NATIVE_QUEUE_RETRY=0` | the start's queues and fences are asked for once (`render/submit.rs`) |
| `XIAOHU_NATIVE_POOL_PAGES=1` | the lines of the textures and of the buffers say how many pages the engine's pool of render targets has for what we give memory of its own (`system/memory.rs`) |
| `XIAOHU_NATIVE_VOLUMES_STAY=1` | heaps with a volume of the files in view (clouds and fog may be marched through them) count as pictures do, so Windows takes them after all other textures; 256 MiB at the most (`render/files_card.rs`; off by itself) |
| `XIAOHU_NATIVE_EARLY_TEXTURE_RANK=1` | textures nobody shows get the lowest rank already before the card is short (`render/files_card.rs`; off by itself) |
| `XIAOHU_NATIVE_FETCH_BACK=1` or `=always` | textures Windows moved out of the card come back into it: seldom, or whenever there is room (`render/strayed.rs`; off by itself) |
| `XIAOHU_NATIVE_FENCE_RETRY=1` | a word's fence is asked for again where memory is refused for a moment (`render/submit.rs`; off by itself) |
| `XIAOHU_NATIVE_FG_TRY=1` | generated pictures that rest because the card is full come back once in a run after their rest though there is not the room, up to the last limit (512 to 1,024 MiB beyond); they rest again where, in the first 20 seconds, they show less than a quarter more pictures and 256 MiB lie outside (`render/guard.rs`; off by itself) |
| `XIAOHU_NATIVE_FG_WORTH=1` | frame generation that stays on a full card because it was turned off and on again rests all the same where, in the first 20 seconds, it shows less than a quarter more pictures than there were without it and 256 MiB lie outside; once in a run, and not with the setting that keeps it on (`render/guard.rs`; off by itself) |
| `XIAOHU_NATIVE_CALLHOOK_ALIGN=1` | a call taken in the middle of a function has its stack put in order first (`xiaohu-native-loader` `callhook.rs`; off by itself) |
| `XIAOHU_NATIVE_VRAM_HEADROOM=1` | more of the card is kept free, and where a card of 10 GiB and more overflows all the same, textures go lower (`render/guard.rs`, `system/aim.rs`; off by itself) |
| `XIAOHU_NATIVE_SMALL_CARD_FLOOR=1` | on a card under 10 GiB that overflows for some seconds, textures go lower than their usual floor (`system/aim.rs`; off by itself) |
| `XIAOHU_NATIVE_RAY_LIST_SHORT=1` | with ray tracing off the list of where a structure's triangles lie takes 64 KiB on the card and not 32 MiB (`render/rays.rs`; off by itself) |
| `XIAOHU_NATIVE_RAY_BLOCK_KB=512` | memory comes behind ray structures and what lies beside them by 512 KiB (or 256, 1024) and not by 2 MiB (`render/field.rs`; off by itself, not where memory stays) |
| `XIAOHU_NATIVE_LAMPS_NOT_BY_CLASSIC=0` | `rt_local_shadows` above `low` that was chosen in Classic alone counts here too (`settings/mod.rs`). By itself it is `low` here, for Native cannot show the lamps' own structures for rays to the programs yet: such lamps would cost time and shine through walls. What is chosen in Native's own settings stays |
| `XIAOHU_NATIVE_SUN_RAYS_NOT_BY_CLASSIC=1` | `rt_directional_shadows` above `low` that comes from Classic's file alone does not count here: the engine's own does, `low` on both consoles (`settings/mod.rs`; off by itself). What Native's own settings, the environment or the launcher's mode say stays, and all of it where the game starts with Ray Reconstruction. Above `low` shadows beside moving cars may show dots without Ray Reconstruction (`XIAOHU_NATIVE_WHOLE_SUN_RAYS` in `PC_SYSTEM.md`) |
| `XIAOHU_NATIVE_LAMP_STRUCTURES=1` | with `rt_local_shadows` above `low` the lamps' own structures for rays are shown to the programs that take them from the heap by a number, so those lamps cast their shadows; the line of the views counts them (`render/views.rs`; off by itself). `XIAOHU_NATIVE_LAMPS_NOT_BY_CLASSIC` does nothing then |
| `XIAOHU_NATIVE_LAMPS_BY_SETTING=1` | NVIDIA, off by itself (after pull request 32, where it was so without a word and on every card): `rt_local_shadows` above `low` with rays on is enough to have the lamps' own structures for rays shown, as `XIAOHU_NATIVE_LAMP_STRUCTURES=1` shows them, and what was chosen in Classic alone counts here then (`settings/mod.rs`, `render/views.rs`). By the settings at the start: raised in the menu while the game runs, it holds from the next start. `XIAOHU_NATIVE_LAMP_STRUCTURES=0` goes first. Not on another maker's card: a mark left standing over memory nothing was built in can stop an RX 6000 for good. Not among the parts that take turns: a mark comes six frames behind its view, and the structures are built either way. Off until a run with lamps behind walls has shown the shadows and what they cost |
| `XIAOHU_NATIVE_SAY_LAMP_RAYS=1` | the line of the views counts the structures for rays in the heap that show nothing, and names the first ones (`render/views.rs`; off by itself; changes no picture) |
| `XIAOHU_NATIVE_RAY_NORMALS=1` | beside each structure for rays its triangles' normals are kept, 4 bytes each, and not their corners, 36 (`render/rays.rs`; off by itself, not on a Radeon) |
| `XIAOHU_NATIVE_RAY_BENCH_SMALL=0` | the buffers structures for rays are built in begin with 32 MiB for each recording thread, not with 8 that grow where a build needs more (`render/structures.rs`) |
| `XIAOHU_NATIVE_RAY_BENCH_SHRINK=1` | off by itself: such a buffer that grew for one large build goes back to 8 MiB at its next build once 20 s have passed without another large one (`render/structures.rs`, `bench_is_over`); the old one is kept for the six frames a list may still name it, as where one grows. No run has had it, and it is not worth one: on 1 Jan 2027 (RTX 4070, city by day) a buffer met its first large build after 53 s in the mean, so of the 128 MiB some 44 would be spared, for a new buffer of 0.6 to 1.1 ms on a recording thread each time one grows again (reckoned) |
| `XIAOHU_NATIVE_RT_SMALL_FILES=1` | off by itself, not on a Radeon (`radeon`: there too, for a tester): a structure of the game's files is copied to a place of its real size once the card has said what that is, and rays go through the copy (`render/rays.rs`, `files_go_small`, `Small`). At most 64 MiB lie twice on the way, and an old place goes when no structure of instances in use was built before the move. Not beside `XIAOHU_NATIVE_LAMP_STRUCTURES`. Two runs of 31 Dec 2026 (4.2.2, RTX 4070, city by day, rays) had 303 and 309 MiB behind all structures, the three beside them 368 to 379. That was with the title's room for structures at 500 MiB and 1,830 of them, and with `XIAOHU_NATIVE_RAY_STILL_TRACED=1` beside it; with the 250 MiB of today and 1,180 of them some 40 MiB less are to be expected (reckoned). It has not run alone, and no run has told apart what it costs or spares in time |
| `XIAOHU_NATIVE_FIXED_ROOM_SMALL=1` | the rooms set aside for good are smaller: 24 MiB for tables (64), 8 for copies of constants (32), 40 for the constants of materials (64); and empty heaps for buffers go where others have room for 48 MiB. Some 125 MiB of the card where the processor writes there in place, some 40 elsewhere (`render/space.rs`). Off by itself until a run has shown it |
| `XIAOHU_NATIVE_COARSER_FROM_CARD=1` | a whole set of a file's texture that begins at a coarser level than one the card still has of the same picture is copied from that one by the card, and not read or unpacked again; the same picture ("The files' textures"; `render/files.rs`; off by itself: no run has shown it yet; `XIAOHU_NATIVE_PC_PARTS=coarser_from_card,nothing` has it take turns) |
| `XIAOHU_NATIVE_FILES_CENSUS=1` | the line of the files' textures ends with a census: those shown, once each, by the longer side of the first level they hold (4096, 2048, 1024, 512, 256, below), with their MiB by kind (whole sets, in place, loaded with a resource, the title's own), how much of that is first levels alone and how much lies in textures that have every level of their file; the kept ones by size; the five formats with the most bytes; and how many changes of a picture's first level went back within 10 s to the one before, with the MiB that had to be read again for it (`render/files_census.rs`; off by itself; changes no picture; each report looks at every record, with the books held in portions) |
| `XIAOHU_NATIVE_RAM_TRIM_TELLS=1` | a minute after the world is there the log says once which files are mapped, of the driver and others, how much of them is in the working set, and where the lowest lies; nothing else is trimmed for it (`system/trim.rs`; off by itself: for a question of ours) |
| `XIAOHU_NATIVE_PC_FRAMES_OLD_BLOCK=watch` or `=1` | the block of 220 MiB the engine made for the frames' data, which the renderer then moves into memory of its own. `watch`: nobody can read or write there any more, so a run shows whether anybody still does (the game ends there, and the log of the crash names the place); `1`: it goes back to Windows, out of what is promised, not out of what is used (`system/memory.rs`; off by itself: no run has shown it yet) |
| `XIAOHU_NATIVE_PC_STATES_BY_ROOM=1` | on a PC with 16 GB that keeps 8,192 of the card's programs, no more than 4,096 stay while less than 2 GiB of memory are free, and as many as before once more than 4 GiB were free for a minute. They go as ever, those nobody wanted for longest first and 256 in a second at the most. 4,096 from the start on made such a PC wait for programs for 19 s in place of 1.6, so this gives way only when memory is really short (`render/pipelines.rs`; off by itself: no run has shown it yet) |
| `XIAOHU_NATIVE_KEPT_COMES_BACK=1` | of the textures nobody shows, one that was asked for again after it was let go is let go later than the others, and up to 96 MiB of such stay where the card's line alone would let none be kept, unless somebody asks for the room or Windows has moved some out ("The files' textures"; `render/files.rs`; off by itself: no run has shown it yet) |
| `XIAOHU_NATIVE_BOOKS_PORTIONS=1` | textures nobody shows give way 256 at a time, and whoever waits for the textures' books has them in between (`render/files.rs`; off by itself) |
| `XIAOHU_NATIVE_BOOKS_APART=0` | whoever has the textures' books waits for a texture that is being made and for the heaps, as before (`render/files.rs`, `render/files_card.rs`) |
| `XIAOHU_NATIVE_PC_FILES_HEAP_MEND=0` | on by itself (`=0` turns it off): holes in the heaps (compaction floor) count when textures give way, and the heaps lock is not held across `CreateHeap` (`render/files.rs`, `render/files_card.rs`) |
| `XIAOHU_NATIVE_FILES_PACED_TRIM=1` | off by itself: smooths non-urgent cold-texture trims to at most 64 MiB per 250 ms tick while free card memory stays above 384 MiB (`render/files.rs`) |
| `XIAOHU_NATIVE_VRAM_DRAW_STEP=1` | off by itself: last-resort live far draw-distance step-down (`100% -> 85%`) while the card stays short of memory after cold textures have given way, restoring `100%` once sustained headroom returns; never overrides explicit player choices (`settings/vram_distance.rs`) |
| `XIAOHU_NATIVE_REFLEX_OWN_LEAD=0` | NVIDIA's own sleep, as the row "Reflex timing" with "NVIDIA's own". By itself ("More fps"): with Reflex "on" (not "boost"), without generated pictures, V-Sync or a limit of the frame rate of ours that leaves the card 15 % more time than it needs, ticks wait by our depth rule (`render/lead_depth.rs`), keeping Reflex markers on (`render/reflex.rs`). A limit from outside (NVIDIA's panel, RTSS) is not known to it and costs delay. `XIAOHU_NATIVE_PC_PARTS=own_lead,nothing:190` has it and the driver hold the ticks in turns |
| `XIAOHU_NATIVE_LEAD_GUARD=1` | with the rule above, off by itself: where the card goes on standing whatever the rule does (a limit from NVIDIA's panel or RTSS, V-Sync forced there, a PC that cannot keep up), the driver has the ticks back after 120 frames, and looks within a frame too as long (`REFLEX_MIN_QUEUE`). For a minute, and two, four and eight where it was asked again for nothing. A limit of ours has the driver hold them from 8 % of spare time on, and only as long as it is there. Not while the benchmark or "Tune my PC" measures, nor in turns (`render/lead_depth.rs`, `Guard`). Not run yet |
| `XIAOHU_NATIVE_LEAD_GAPS=1` | off by itself, with the rule above: the driver holds the ticks until the card stood 0.6 ms a frame or more with its sleep (120 frames), then ours does, and the driver has them back to be looked at once ours were held for 0.45 of a frame (300 frames, longer each time the card stood again at once). In play they changed hands 7 times in 270 s (`render/lead_depth.rs`) |
| `XIAOHU_NATIVE_LEAD_LEAN=0` | with the rule above: six tenths of a frame lie in front of the card, for fewer moments in which it stands and more input delay. By itself a tick begins as late as leaves the card standing for so long as `LEAD_STANDS` says. With `XIAOHU_NATIVE_LEAD=depth` it is off by itself (`render/lead_depth.rs`) |
| `XIAOHU_NATIVE_LEAD_STANDS=<0.02 to 1>` | with `LEAD_LEAN`: for so many milliseconds a frame the card may stand (0.15 by itself); with more, ticks begin later (`render/lead_depth.rs`) |
| `XIAOHU_NATIVE_PC_DELAY=1` | a tool, off by itself: a line `delay:` every 300 frames with how long it took from a tick's beginning, which reads the pads, until its picture was given to the screen and until the card was through with that picture: the mean, the longest, and how many took so many whole milliseconds; apart for ticks that nobody, the driver or our own rule held (AMD's Anti-Lag counts as nobody). With markers on, the driver's own count (`NvAPI_D3D_GetLatency`) stands beside it. Not for generated pictures. Nothing is recorded into a list for it (`render/delay.rs`) |
| `XIAOHU_NATIVE_TEXTURE_HOST_BY_RULE=1` | the RAM-VRAM cache also takes textures that leave the card only to keep our own room there free, whatever that room is. Without it the cache takes them while less than three quarters of the reserve are free, which hardly ever comes to pass: in a player's log of 1 January 2027 (RTX 4060, 16 GB chosen for the cache) 153,540 textures were let go and none was kept. At most 128 textures and 16 MiB a second, a quarter of that at once; those of 128 KiB and more, and smaller ones that came back before; for 180 s. Nothing on a PC with 16 GB or less, with less than 4 GiB free, where Windows' own memory is short, or with the cache off. The line `files:` ends its part on the host with what it did (`render/host_rule.rs`; off by itself: no run has shown it yet) |
| `XIAOHU_NATIVE_TEXTURE_HOST_LONGER=1` | on PCs with 20 GiB of RAM or more, evicted textures in the RAM-VRAM cache stay 180 s instead of 30 s while the cache budget has room (`render/files.rs`; off by itself) |
| `XIAOHU_NATIVE_WINDOW_FITS=1` | An ordinary window gets the edges of the screen it opens on. Without it they are those of the main screen's scaling, and on a second screen with another scaling the window is some lines too high or too low inside, which blurs the picture (`system/window.rs` `edges`; off by itself until a run has shown it) |
| `XIAOHU_NATIVE_PC_CAPTURE_ASYNC=1` | a picture of the window is waited for and written beside the frames (`render/screen.rs`, `render/pictures.rs`; off by itself) |
| `XIAOHU_NATIVE_PC_LONG_FRAME_MORE=1` | the line of a long frame says more: sums, heaps made, waits for the window, the tick's sleep, the card's longest list (`render/slow.rs`; off by itself) |
| `XIAOHU_NATIVE_PC_LONG_FRAME_ALL=1` | a frame that took a quarter (and 4 ms) longer than usual has a line too, not only one over 50 ms; 3,000 a run at the most (`render/slow.rs`; off by itself) |
| `XIAOHU_NATIVE_PC_READS_WAITS=1` | the regular report says who waits at the two locks of the threads that read files (`system/reads.rs`: where what is read goes to, and the line of reads): how often each was taken, and for each kind of thread how often and how long it stood there and the longest time; for the game's threads together the milliseconds a frame, the most in one, and how much of it fell into frames over 33 ms. Only while the world is drawn (`system/reads_waits.rs`; off by itself) |
| `XIAOHU_NATIVE_PC_GAP=1` | the regular report says what lies between a frame's last recording job and the next one's first, step by step (the mean, and what 99 of 100 stay under), which jobs of the engine's graph in there are long and which of them stand one behind the other, in how many frames each of them held the graph and how long it ran alone, how long the two ways before it were (the tick and the thread that draws), where the engine's thread stood in its tick, and what the parts of `XIAOHU_NATIVE_LESS_WORK` found to spare and spared (`engine/gap.rs`, the lines "the gap"; off by itself) |
| `XIAOHU_NATIVE_PC_THREAD_TIMES=1` | every five seconds of play the log says what each kind of thread worked for a frame, by the processor's own count (`render/thread_times.rs`, the line "threads:"; off by itself) |
| `XIAOHU_NATIVE_PC_JOB_TAIL=1` | after 15 µs of quiet at most one worker of a pool looks on, up to 30 (`engine/jobs.rs`; off by itself) |
| `XIAOHU_NATIVE_PC_JOB_WAKE_GRADED=1` | off until it is measured: a worker of the frame's queue without a job waits at its flag before it sleeps, the first ones for 200 µs, the last one for 10, and one that is not asleep yet is woken without the system (`engine/job_wake_graded.rs`). They wait so only with 16 fast processors or more; with fewer they sleep at once. It stands in for `XIAOHU_NATIVE_PC_JOB_LOOK`, `_JOB_TAIL`, `_FEW_LOOK`, `_LOOK_RESTS`, `_WAKES` and `_WARM_WAKES`, which do nothing beside it, and it cannot take turns within a run |
| `XIAOHU_NATIVE_SUBRENDER_BY_FAST=1` | as many threads record as there are fast cores for them (`engine/threads.rs`; off by itself) |
| `XIAOHU_NATIVE_PC_RENDER_AHEAD_FULL=1` | all pipelines this PC drew with that may stay are made at the start, with 16 GB too (`render/programs.rs`; off by itself) |
| `XIAOHU_NATIVE_PC_RENDER_AHEAD_OWN=1` | a PC with 16 GB of memory or less, 6 of them free, where 4,096 pipelines may stay: a start makes all of this PC's own list that may stay but for 288 places for mirrors, 3,808 and not 3,072 (`render/programs.rs`). No more stay than before. Off by itself; `XIAOHU_NATIVE_PRETEND_RAM_MB=16384` tries it on a larger PC |
| `XIAOHU_NATIVE_PC_RENDER_AHEAD_COMPLETE=1` | fills the pipeline room for both this PC's list and the usual list while keeping 288 slots for mirrors, and fetches usual neighbours on a miss (`render/programs.rs`, `render/pipelines.rs`, `render/ahead.rs`). On where nobody chose F1's row with an NVIDIA card (`=0`: off). It rests on a PC with 16 GB of memory or less, unless `XIAOHU_NATIVE_SMALL_PC=0` |
| `XIAOHU_NATIVE_PC_RENDER_NEAR=1` | when the title runs on one queue (async compute off), targets and depth textures rest in `DIRECT_QUEUE_COMMON` instead of `COMMON`, opening into `COMMON` only for outside passes (`render/textures.rs`, `render/layouts.rs`; off by itself) |
| `XIAOHU_NATIVE_PC_RENDER_NEAR_WRITTEN=1` | with the switch above, and only with it: what shaders write rests there too, and is written in `DIRECT_QUEUE_UNORDERED_ACCESS` instead of `UNORDERED_ACCESS` (`render/layouts.rs`, `Near`; off by itself). What that saves on a card says `what_writing_costs` in `render/barriers_cost.rs` |
| `XIAOHU_NATIVE_PC_LAYOUT_LEDGER=1` | counts for people, of every change of layout that takes a target or a depth texture out of a layout it is drawn into, where it goes (`COMMON`, the direct queue's own layout, or where shaders write), how many of them as a list ended, and how many megapixels, each frame; one line `layouts (...)` in each status block (`render/layout_ledger.rs`; off by itself, and then nothing is counted; changes no barrier). The counts are the same on any card: they say what a card that keeps targets packed is asked to unpack (`docs/RADEON.md`, "Layouts") |
| `XIAOHU_NATIVE_DLSS_MODEL_BY_CARD=1` | where no model is chosen, an RTX 40 has DLSS's model K at Quality and Balanced, not M (`render/dlss.rs`). So it is without a word, too, and then an RTX 20 or 30 has the model the launcher gives it, E or K, also where the game was started without the launcher. `=0`: M, but where the launcher gives an older card its own. `=all`: the model goes by every card and step, and the launcher's choice for older cards does not count |
| `XIAOHU_NATIVE_DLSS_LIGHTER=1` | off by itself: where the player chose no model, DLSS has one model lighter than the card's own at the step that is drawn, E for K and K for M, as with the word `faster` in the row "DLSS model" (`render/dlss.rs`, `chosen_or`; the part `dlss_lighter` of `XIAOHU_NATIVE_PC_PARTS`, where both models are kept so that neither is made anew with each turn). Softer where things move, so it is never there by itself. NVIDIA's table (DLSS Programming Guide 310.6.0, "DLSS Execution Times & GPU RAM Usage", Performance): at 2560x1440 E, K, M take 0.62, 1.80, 3.41 ms on an RTX 2080 Ti, 0.98, 2.39, 5.05 on an RTX 3060, 0.68, 1.53, 3.03 on an RTX 3070, 0.45, 0.91, 1.18 on an RTX 4070 Ti, 0.43, 1.02, 1.33 on an RTX 5070, and about 2.1 times that at 3840x2160; they keep 95, 144, 204 MB at 2560x1440 and 198, 307, 456 MB at 3840x2160. Here, RTX 4070, Quality to 2560x1440: E 0.55, K 1.21, M 2.30 ms |
| `XIAOHU_NATIVE_PC_RENDER_TIMES=3` | the log says what the card's time goes to pass by pass: the engine's own name for the part of the frame, what is drawn into, and what kind of work it is; far fewer marks than `=2` (`render/clock.rs`; up to `XIAOHU_NATIVE_PC_RENDER_TIMES_NAMED=<n>` of them are named) |
| `XIAOHU_NATIVE_RRB=1` | textures of the files that the card has no room for lie in the PC's memory |
| `XIAOHU_NATIVE_PIPELINE_RELEASE=0` | no pipeline state is taken away while the game runs, however many there are |
| `XIAOHU_NATIVE_DRAWN_FLUSH=1` | writes recently drawn pipelines to `drawn.bin` at 60 s and on clean exit so the next start preloads the player's last location first (`render/programs.rs`, `render/pipelines.rs`, `system/ending.rs`; off by itself) |
| `XIAOHU_NATIVE_PC_RENDER_AHEAD_STAYS=1` | when more pipelines are there than may stay, hardly more go than need be (32 beyond, not 256), and what mirrors are drawn with goes behind the rest of what no draw wanted yet (`render/pipelines.rs`). Off by itself; `XIAOHU_NATIVE_PC_RENDER_AHEAD_COMPLETE=1` brings it along, `=0` takes it back |
| `XIAOHU_NATIVE_FLIP_TRACKER_ASIDE=1` | off by itself: the priority of Streamline's thread `nv.sl.dlss_g.thread.flip-tracker` is the lowest while no pictures are generated, and its own again before they are asked for; the log says once how much processor time it took in two seconds before that (`render/driver_threads.rs`). `XIAOHU_NATIVE_DRIVER_THREADS_ASIDE=1` does the same and moves D3D's background threads aside besides |
| `XIAOHU_NATIVE_BESIDE_FIRST=1` | off until a drive held to eight threads has shown it: pipelines asked for because of a place (`PC_PIPELINES_BY_PLACE`) or beside a draw that stood (`PC_RENDER_BESIDE`) are made before those the start still has in line; and by place nothing is asked for in the 2 s after a draw stood for one, then 8 a second for each thread that makes them in play, not 48. What was held back is asked for later if its square is still near (`render/pipelines.rs`, `render/by_place.rs`; "held back" in the line `pipelines by place:`) |
| `XIAOHU_NATIVE_PACK_READ_AHEAD=1` | off by itself: calls `Pack::read_ahead` (`PrefetchVirtualMemory` on `pc-pack`) during renderer startup when `!ram::is_careful()` and at least 4 GiB of physical RAM are free, avoiding hard page faults on `native.pack` in play (`render/start.rs`, `render/pack.rs`) |
| `XIAOHU_NATIVE_ROOTSIG_UNLOCKED=1` | off by itself: runs `CreateRootSignature` outside `Shared::signatures` and drops any raced duplicate outside the lock so concurrent shader lookups do not stall behind root-signature creation (`render/pipelines.rs`) |
| `XIAOHU_NATIVE_PC_RENDER_SINGLE_TARGET=0` | on by itself on NVIDIA cards under Windows: compiles the G-buffer's single-target form before play (`render/ahead.rs`, `SingleTarget`) — all of them with 8 fast threads or more and more than 16 GiB of memory, else only those whose mesh and pixel pair stands in `drawn.bin` or `usual.bin`. `=0` turns it off; non-NVIDIA cards and Wine never compile them, but for a Radeon that asks (next row) |
| `XIAOHU_NATIVE_RADEON_SINGLE_TARGET=1` | off by itself, a Radeon under Windows: the same before play, for the pairs of `drawn.bin` or `usual.bin` alone, never all (`render/ahead.rs`, `of_a_radeon`; `RADEON.md`, "In the renderer"). The first start takes longer. No Radeon has run it |
| `XIAOHU_NATIVE_FOG_FILTER=1` | the pattern in fog and smoke is evened out (`smooth/fog.rs`) |
| `XIAOHU_NATIVE_WATER_FILTER=0` | on by itself (skipped while Ray Reconstruction makes the pictures): what water mirrors is gathered from its rays (`smooth/water.rs`); `=0` turns it off |
| `XIAOHU_NATIVE_WHAT_LIMITS_FPS=1` | the panel that says what limits the frames (F2) is there from the start |
| `XIAOHU_NATIVE_FULL_SUN_SHADOWS=1` | off by itself: the sun's shadows never fall back to maps of half the width, filtered for every other pixel (`engine/small.rs`) |
| `XIAOHU_NATIVE_HALF_SUN_SHADOWS=1` | for tests alone: they always are in that form, which some players have for minutes and our bench hardly ever |
| `XIAOHU_NATIVE_SUN_SHADOW_LAYERS=1` | without ray tracing the sun's shadows reach 160 metres, not 40 (`engine/small.rs`) |
| `XIAOHU_NATIVE_SHADOW_SHARPNESS=1` | off by itself: the sun's shadows near the eye have sharper edges, without the wide soft rim round people and cars; `5` to `50` for how much (`1` is 30). The card has the same work (`engine/shadow_sharpness.rs`; among the parts that take turns it is `shadow_sharpness`). Carried over from Classic `shadow_sharpness` where Native's own settings say nothing |
| `XIAOHU_NATIVE_SHARP_SHADOWS=1` | off by itself: the sun's four shadow maps have 2048 points a side and are always drawn whole, the first three reach twice as far, and lamps have larger maps where the card has room: 512 from 9 GB on, 768 from 11 (about 150 MiB more than a Series X), 1024 from 15 (about 350). Costs the card about a millisecond by day. For one start (`engine/sharp_shadows.rs`). Carried over from Classic `sharp_shadows` where Native's own settings say nothing |
| `XIAOHU_NATIVE_CRISP_SHADOWS=1` | off by itself; F1 > Shadows > "Crisp shadows" (from the next start on; `engine/crisp_shadows.rs`, `settings/mod.rs`): coordinates sharper sun shadows for the card's memory and ray-tracing state without overriding settings chosen by hand. Holds `shadow_soft_shadows = low` unless chosen by hand or `= own`, narrows near sun edges (`shadow_sharpness` at 30 unless overridden), disables half-res fallback (`+0x146E483`), disables checkerboard CSM (`+0x97EDE9`), removes the cascade-0 near bubble (`+0x98142E`), unlocks the 4th cascade (`~160 m`, 0 MiB extra) when ray tracing is off, and sizes High sun maps by free card memory: **4096** + lambda 0.70 on 16 GB+ discrete cards (~+160 MiB), **3072** + lambda 0.74 on 10–12 GB discrete cards (~+70 MiB), **2048** + lambda 0.78 under 10 GB / UMA / 8 GB mode / tight VRAM / when `rt_directional_shadows` is above Low, or title's own sizes on <= 6 GB / short VRAM. Individual overrides: `XIAOHU_NATIVE_SUN_SHADOW_DETAIL` (`2048`/`3072`/`4096`/`game`, still capped by card memory), `XIAOHU_NATIVE_SUN_SHADOW_REACH` (`far`/`farther`/`game`/`0.1..0.99`), `XIAOHU_NATIVE_SUN_SHADOW_CHEQUERED` (`0`/`1`), `XIAOHU_NATIVE_SUN_SHADOW_BUBBLE` (`0`/`1`) |
| `XIAOHU_NATIVE_FINE_HAIR=0` | on by itself (F1 > Picture > Detail > "Finer hair", live; `=0` off): where DLSS makes the picture, strands of hair are one drawn pixel wide and not blurred close by (`render/hair.rs`; NVIDIA alone, with a pack from number 9 on). Without it hair is as the title has it: two pixels at least, and blurred. Among the parts that take turns it is `fine_hair` |
| `XIAOHU_NATIVE_TEXTURE_NEAREST=<0\|1\|2>` | unset by itself (`As Texture quality`; F1 > Memory > Textures > "Nearest textures", live): keeps the closest streamed band (`band 3`, ground/people/player car) at `0` (full), `1` (1 level down), or `2` (2 levels down) when `texture_detail` is lowered, never coarser than `texture_detail`, with geometric soft stepping across `[t0, t1]` so walking drops at most one mip level at a time (`engine/small.rs`). `XIAOHU_NATIVE_TEXTURE_NEAR=<0\|1\|2>` does the same for the near band (`band 2`: signs, walls, close cars; F1 > "Near textures") |
| `XIAOHU_NATIVE_CALM_REFLECTIONS=1` | off by itself: with ray tracing on, what floors, paint and windows mirror is held in a longer history of ours and no longer crawls or sparkles (`render/smooth/mirrored.rs`, every card; not while Ray Reconstruction makes the picture). 28 bytes a drawn pixel for each of two pictures, 88 MiB together at 1704x960. Does nothing until `mirrored_calm` and `mirrored_calm_copy` are compiled (`tools/frame-shaders/build.ps1`). Among the parts that take turns it is `calm_reflections` |
| `XIAOHU_NATIVE_KEEP_REFLECTION_DEPTH=1` | off by itself: keeps the last live scene depth/stencil view in table 0 entry 56 (`t0.56`) whenever the reflection ray budget culler (`03e3e26783a5799b`) or screen-space reflection resolve (`130d3d04172e5456`) finds that slot empty (`render/reflection_depth.rs`). Empty `t0.56` slots are always counted in the periodic renderer log even while the switch is off |
| `XIAOHU_NATIVE_PC_HITS_REST=1` | with rays off, what shades the hits of rays is not recorded (`render/light.rs`; off by itself until a run has shown the same pictures) |
| `XIAOHU_NATIVE_CULL_READS=1` | NVIDIA, off by itself: the closer culling of mesh groups (`XIAOHU_NATIVE_SKIP_HIDDEN`, `.._PLANTS`) asks for its reads of the depth pyramid in sixteens, where it else waits for each (up to 96 in a row; `SeenTogether` in `shaders/nvidia/hidden_groups.hlsli`). The same answer, held against the other on made-up pyramids (`render/renewed/cull_reads.rs`). No new pack: the two programs come with this one and bind what the pack's do. `cull_reads` among the parts that take turns; the line `the culling of mesh groups:` counts |
| `XIAOHU_NATIVE_SAVINGS=1` | the savings of 4.3.2 and 4.3.3 that are on by themselves (`SAVINGS` in `engine/parts.rs`), all at once: `0` takes them back, `1` asks for them where they would not come by themselves; each part's own switch goes first |
| `XIAOHU_NATIVE_SHORT_LEAVES=1` | NVIDIA, off by itself: leaves that bend run the shorter mesh program of 32 threads (`foliage_mesh_short.hlsli`) in place of the pack's of 128, with the same result bit for bit. Made by `native/tools/short-leaves.ps1`, no new pack; from the next start |
| `XIAOHU_NATIVE_SMALL_MESHLETS=1` | NVIDIA, off by itself: mesh groups whose bounding sphere spans less than `XIAOHU_NATIVE_SMALL_MESHLETS_PX` (0.5; 0.2 to 4.0) drawn pixels on both axes of the main picture are left out before the depth pyramid is read (`TooSmall` in `shaders/nvidia/hidden_groups.hlsli`); not in cutscenes. Ships in the renewed culling programs (`native/tools/cull-reads.ps1`), no new pack |
| `XIAOHU_NATIVE_GRASS_LOOK=1` | off by itself, for one run, and changes nothing: once in 64 frames the log's line `the ground's plants:` learns whether the title's own culling of the ground's plants (`9209777e8face9dd`) tests them against the depth, and which pyramid it asks (`render/grass_depth.rs`) |
| `XIAOHU_NATIVE_FAST_SUN_CHEQUERED=1` | off by itself: the sun's shadow for every other pixel by programs of our own, on NVIDIA's cards on Windows (`render/sun_chequered.rs`; `sun_chequered` among the parts that take turns). The line `the sun's shadow for every other pixel` says how many passes had them |
| `XIAOHU_NATIVE_PC_LAMP_SQUARES=1` | off by itself: the title's two programs for the lamps' shadow masks are started only as far as squares of 8 by 8 points with work for them reach, not for every square of the picture (`render/lamp_squares.rs`, `shaders/lamp_squares.hlsl`; `lamp_squares` among the parts that take turns). The same picture, on every card. The line `the lamps' shadow masks` says how many passes went by it |
| `XIAOHU_NATIVE_FASTER_RAYLESS=1` | NVIDIA, with rays off: `FAST_SUN_ALPHA` and `LIGHT_FORMS`, which "Faster ray tracing" has on with rays alone though neither traces one (`render/faster_rays.rs`; from the next start on; the process that compiles before play goes by it too; a word of their own goes first). Off by itself until a run has shown it |
| `XIAOHU_NATIVE_RAYLESS_SMALL=1` | with rays off, memory of the card's that only rays need goes back: 176 MiB at every size of the picture on NVIDIA with Resizable BAR, 48 elsewhere. Always 32 for the list of structures (`RAY_LIST_SHORT`, whose own word goes first) and 16 for structures of instances nobody builds; on NVIDIA with Resizable BAR, and only with `XIAOHU_NATIVE_PC_HITS_REST=1` that takes no turns, 128 behind twelve buffers of the engine's that only hits are put into (`render/hollow.rs`). What is still written there is lost, by the card or the processor, and it reads as noughts; what goes back is made nought before anybody else has it, which the processor can only do where it sees the card's memory. Off by itself until a run has shown it; counts from the start on |
| `XIAOHU_NATIVE_PC_RENDER_DRAIN=<programs>[:n]` | mesh draws of these programs (16 digits each, commas between them, or `all`) go one after another, or `n` at once: for a card that hangs in a long run of them (`drain.rs`) |
| `XIAOHU_NATIVE_PC_RENDER_LEARN=0` | tells the driver every second that what it learnt about the programs is of no use any more, so that it compiles none again beside the game (`driver.rs`) |
| `XIAOHU_NATIVE_PC_SCALE=<0.2 to 1>` | how much of the output's width and height the title draws itself under its own upscaler (`scale.rs`). Its own is two thirds: 1706x960 for 2560x1440. 1 draws every pixel |
| `XIAOHU_NATIVE_PC_NOREBAR_WINDOW=1` | without Resizable BAR, on NVIDIA's cards: the first 120 MiB of the frames' data lie in the card's memory, in the little of it that the driver shows |
| `XIAOHU_NATIVE_PC_RENDER_GPU_UPLOAD=0` | Windows is taken not to have heaps of the card's that the processor writes, to try those of NVIDIA's driver (`XIAOHU_NATIVE_CVV=1`), or copies in their place |
| `XIAOHU_NATIVE_RADEON_CARRY_QUEUE=1` or `2` | where what the processor writes goes to the card by copies: the queue that copies is one that computes (`1`) or draws (`2`), not one that only copies (`render/carry.rs`; off by itself, not measured on a Radeon; any card takes it) |
| `XIAOHU_NATIVE_PACE_HOLDS=1` | `pace` goes by the clock where the screen's refreshes cannot be waited for, or not any more (another screen, a screen that slept). Without it frame pacing ends there until the screens change again (`render/refresh.rs`; off by itself until a run has shown it) |
| `XIAOHU_NATIVE_VSYNC=1` | every present waits for the screen's refresh (as `sync_interval`) |
| `XIAOHU_NATIVE_NO_TEARING=1` | presents are left to the desktop, which shows them with the refresh; pictures of Streamline's frame generation wait for the refresh, where it says that they can |
| `XIAOHU_NATIVE_PERF_OVERLAY=simple`, `=full` | the figures (F3, F9) are there from the start |
| `XIAOHU_NATIVE_ANISO=<0 to 16>`, `XIAOHU_NATIVE_ANISO_ALL=0` | samples for surfaces seen at a slant (16); only where the engine's sampler asks for several itself |
| `XIAOHU_NATIVE_ANISO_BY_CARD=1` | NVIDIA, off by itself: where nobody chose F1's row, 8 samples and not 16 on a GTX 16, RTX 2060 and 2070, RTX 3050 and 3060 (Ti), the RTX 30 of laptops, RTX 4050, 4060 and 5050 (`panels/f1/base/begin.rs`, `render/arch.rs`). The row shows 8x there. What it saves is measured on any card with `XIAOHU_NATIVE_ANISO_CAP_MAX=8` and the part `aniso_cap` |
| `XIAOHU_NATIVE_ANISO_CAP=1`, `XIAOHU_NATIVE_ANISO_CAP_MAX=<0 to 16>` | off by itself: caps anisotropic filtering on dynamic samplers (default 4; 0 restores the engine's own filtering, 1 drops anisotropic samplers to trilinear) (`render/samplers.rs`; among the parts that take turns it is `aniso_cap`; no new pack or pipelines) |
| `XIAOHU_NATIVE_ANISO_SEEN=1`, `XIAOHU_NATIVE_ANISO_SEEN_BUT=<number>[,...]` | off by itself: the samples of `XIAOHU_NATIVE_ANISO` go only to samplers that read surfaces, all others are what the title asks for (`render/samplers.rs`, `Seen::keeps`; among the parts that take turns it is `aniso_seen`; no new pack or pipelines). A surface's are those the title wants several samples of, those it marks as its materials' for an upscaler, and those that repeat in one direction at least; without an upscaler nothing is marked, and only those with a colour past the edges or less than a level go back. The log names each sampler once and says which it is. `_BUT`, for measuring: those places go back too. Number 66 is the one the title's lighting of ray hits (`CS_RaytracingResolve`) reads with a slant, and 173 of its pixel programs beside it: by number, so the two cannot be told apart here |
| `XIAOHU_NATIVE_CALM_MIP=1`, `XIAOHU_NATIVE_CALM_MIP_BY=<0 to 1>` | off by itself: softens the engine's upscaler mip bias by 0.5 of a level (or so much of one), also with ray tracing on (`render/samplers.rs`; among the parts that take turns it is `calm_mip`; check window glass with rays on; no new pack or pipelines) |
| `XIAOHU_NATIVE_CARD_AWAKE=1` | NVIDIA: the card keeps its clocks behind menus and black screens, three minutes at the most (needs Reflex "on") |
| `XIAOHU_NATIVE_PC_RENDER_WAIT=0` | a draw whose pipeline is not made yet is left out instead of waiting up to 5 s |
| `XIAOHU_NATIVE_PC_RENDER_DEFER=1` | off by itself: in the world's own passes a draw goes without a pipeline that has to be compiled, for 3 s at the most, instead of holding the frame up; "The recorder" |
| `XIAOHU_NATIVE_PC_RENDER_LET_GO=1` | a thread of its own gives back the memory of textures the engine is through with, not the one that ends a frame |
| `XIAOHU_NATIVE_GI_CONSOLE_PACE=1` | off by itself: the two caches of bounced light are checked and renewed at the console's 30 a second, not in every frame; not in cutscenes, and only with ray tracing on (`render/gi_pace.rs`) |
| `XIAOHU_NATIVE_PC_RENDER_RAYS=0` | no structures for rays are built: all are empty |
| `XIAOHU_NATIVE_PC_RENDER_TIMES=1`, `=2`, `=0` | the card's clock for all frames, or for none (else a few of every 3,600) |
| `XIAOHU_NATIVE_PC_RENDER_TIMES_NAMED=<n>` | how many kinds of work it names (36, and 14 kinds of draws) |
| `XIAOHU_NATIVE_GI_HALF_GATHER=1`, `=turns` | off by itself, NVIDIA, with a pack made since: the probes' light is worked out for every other point, the rest take that of the four beside them; not in cutscenes, not with Ray Reconstruction, and only with ray tracing on. `turns`: 1,200 frames so and as many as ever, for a test (`render/half_gather.rs`) |
| `XIAOHU_NATIVE_GI_HALF_GATHER_RAYLESS=1` | off by itself: the same with ray tracing off, where the switch above does nothing; every point is lit in one frame of eight, for a pass of ours reads that light before it is mixed (`render/half_gather.rs`; among the parts that take turns it is `half_gather_rayless`, `docs/PC_SYSTEM.md`) |
| `XIAOHU_NATIVE_OPTIMISED=2` | on by itself where the player chose nothing in the row "Simpler far things", no picture preset from "Very high" up and nothing for more detail far away (`panels/f1/base/begin.rs`; `0`: off), in the place of `=1`: things keep the console's whole distance (100 %; 70 % until 4.3.2), small ones left out from size 2 on, rays' structures low; trees and fog stay, and so does what the player chose (`settings/optimised.rs`) |
| `XIAOHU_NATIVE_PC_RENDER_TOP_BUILD=1`, `=2` | a trial: structures of instances are built as the engine asks (fast to build), not to be traced fast; `2`: neither |
| `XIAOHU_NATIVE_STRUCTURE_WAITS=1`, `=2` | a trial: the parts of a build of structures for rays wait for each other alone, not everything for everything; `2`: and draws behind it do not wait for it (on an RX 6000 as `1`) (`render/rays.rs`, `Waits`) |
| `XIAOHU_NATIVE_RAY_WATCH=1` | for whoever changes how structures for rays come to be: says at once when the memory of one goes to others while a list may still use it, and when rays begin in one of instances that names what is not there any more (`render/rays_watch.rs`). It looks into those of up to 64 instances; `2`: into all, which takes milliseconds of each frame. 0 findings in the line "structures:" are right |
| `XIAOHU_NATIVE_RAY_UNPACK_ONCE=1` | a trial: what two structures for rays built beside each other read alike is unpacked once, and all triangles are unpacked before all corners (`render/structures.rs`, `Batch`) |
| `XIAOHU_NATIVE_PC_RENDER_TIMES_PARTS=1` | with `XIAOHU_NATIVE_PC_RENDER_TIMES` (1 to 3): copies are told apart by what goes where, structures for rays by what is done to them (off) |
| `XIAOHU_NATIVE_PC_PARTS_CARD=1` | off by itself, for measuring alone: with `XIAOHU_NATIVE_PC_RENDER_TIMES` (1 to 3; `3` for passes) and `XIAOHU_NATIVE_PC_PARTS`, the card's own time is added up apart for every turn of the parts, and the log has a line `the card's time in turn <n> (on: <parts>): ...` of each: its frames, the card's memory, both queues, and every kind of work with its milliseconds (sums of the turn, not per frame). A list counts for the turn in which its first work was recorded; the 12 frames in which the parts settle and the 2 before they change belong to no turn. It sets no timestamp more than the clock does and changes nothing the card does (`render/clock.rs`, `turn`; `engine/parts.rs`). `tools/parts_card.py` reads such a log: for each part and each pass the difference with its error and a verdict; `tools/parts-card.ps1` makes a queue of such drives. While the clock runs, the second thread for the driver's calls (`XIAOHU_NATIVE_PC_SCRIBE`) rests, so that part cannot be measured this way |
| `XIAOHU_NATIVE_PC_RENDER_TOP_BUILD=1` | a trial: structures of instances are built as the engine asks (fast to build), not to be traced fast |
| `XIAOHU_NATIVE_CACHED_LASTING_DIFF=1` | the lasting data is sent to the card only where it changed, not whole every frame (to compare) |
| `XIAOHU_NATIVE_OPTIMISED=1` | off by itself: some of the game's settings are held lower where the player chose none: things and plants from 75 % of the distance, trees and their pictures low, fog low, rays' structures low (`settings/optimised.rs`) |
| `XIAOHU_NATIVE_HANDHELD=1`, `=all` | off by itself, for graphics inside a processor and handhelds: where the player chose nothing the picture is 1280x720 in the screen's shape with Quality, 30 frames a second at the most, and the textures one level down, two with 16 GB or less. `all`: before the file and Classic as well; a row's own variable goes first. The log says what it set and what it left (`settings/handheld.rs`, `docs/HANDHELD.md`; measured on no such PC) |
| `XIAOHU_NATIVE_FARTHER=1` | off by itself, for a card of 11 GiB or more, and nothing beside `XIAOHU_NATIVE_OPTIMISED`: where the player chose nothing, things and cars keep their detail a quarter further, small things are drawn from size 0.5 on (both consoles: 1), trees and their far pictures are at least on high (`settings/optimised.rs`) |
| `XIAOHU_NATIVE_FPS60=1` | off by itself: the choice "60 fps" (F1 > Picture, and the launcher's settings) for this start: DLSS model K, Balanced and `XIAOHU_NATIVE_OPTIMISED`, each where no variable from outside says otherwise. For an RTX and, as a beta, a Radeon RX 6000, 7000 or 9000, by the card and the picture (`XIAOHU_NATIVE_FPS60_CLEVER`; this is the set of an RTX 4070 at 2560x1440); a smaller picture and model E stay (until 4.3.0 it had `XIAOHU_NATIVE_REFLEX_OWN_LEAD` too); nothing is written into the settings (`panels/f1/base/begin.rs`) |
| `XIAOHU_NATIVE_EXTRA_FPS=1`, `=2` | **"Faster" by itself since 4.3.3 on NVIDIA's cards** ("Fastest" until 4.3.2; `BY_ITSELF` and `ITS_STEP` in `panels/f1/base/extra_fps.rs`), not with the presets Very high, Max, Like a PS5 Pro and Photographic, nor with more detail far away; off by itself on Radeon and Intel (where "Faster" changes nothing). By itself "Faster" asks for `DLSS_LIGHTER` alone (never `CALM_MIP`, `OPTIMISED_FURTHER`, `ANISO_CAP` or `PC_FEWER_LAMP_MAPS`); "Fastest" stays as before for who chooses it. What can change at once rests in Photo Mode. The choice "Extra fps" (F1 > Picture, and the launcher's settings), "Faster" and "Fastest". It only asks for finished parts, each by its own switch: the table is `PARTS` in `panels/f1/base/extra_fps.rs`, and a part is struck by deleting its line. Both steps: `DLSS_LIGHTER`. The second also: `CALM_MIP` by 0.585, `OPTIMISED_FURTHER`, `ANISO_CAP` at 8 samples (4 in 4.3.1: roads looked coarse to a player who drew 1112x624), `PC_FEWER_LAMP_MAPS`. Measured in turns in the city by day, each in its own passes alone (RTX 4070, Quality to 2560x1440, 1 Jan 2027): the lighter model (E for K) 0.64 ms; the others have no sure number yet. Where the card has model E by itself (RTX 20, the smaller RTX 30), and without DLSS, "Faster" changes nothing. `PC_CASCADE_REST` and `_FAST` (0.15 ms) were in both steps in 4.3.1 and are out: cars blink in the sun, see their own rows in `PC_SYSTEM.md`. `PC_ENLARGED_REST` is out: its copies cost about what it saves. So is `PC_SKY_REST`: see its own row. First a variable from outside, then what the player set himself in another row, then "60 fps" (the size, the rays), then this; where "60 fps" is on too, the lighter of the two models and the nearer of the two distances count. None of it is measured as a whole yet |
| `XIAOHU_NATIVE_OWN_DEFAULTS=lean` | off by itself, NVIDIA alone, from the next start on: where nobody chose, what this engine adds to the title's Series X picture by itself goes back to a cheaper form if that saves 0.1 ms or more and is hardly seen. With rays: 8 samples on slanted surfaces and not 16 (F1's row shows 8x). Without rays besides: `ESTIMATE_HALF`, `ESTIMATE_SHARED`, `SHINE_ONCE`. The one table of all we do by itself, with costs and what one sees, is `ALL` in `panels/f1/base/own_defaults.rs`, and the log prints it (`menu: by itself: ..`). It speaks last: a variable from outside, "60 fps", the player's row and "Extra fps" go before it. Textures are read as finely as the title wants it for an upscaler, so nothing of that is in here. Not measured as a whole yet |
| `XIAOHU_NATIVE_OPTIMISED_FURTHER=1` | off by itself, and seen: with either set of `XIAOHU_NATIVE_OPTIMISED` things keep their detail to 55 % of the distance (`settings/optimised.rs`). Without a set, or with `XIAOHU_NATIVE_FARTHER`, it does nothing. Nobody has measured it yet |
| `XIAOHU_NATIVE_OPTIMISED=3` | off by itself, and said by "60 fps" with `XIAOHU_NATIVE_FPS60_SMALL_SOONER=1`: both sets together, so all that `=1` lowers (things from 75 % of the distance, trees and their pictures, fog, rays' structures) with small ones left out from size 2 on, as in `=2`. Nothing in it is new. The row in F1 shows it as "Trees and fog too" (`settings/optimised.rs`) |
| `XIAOHU_NATIVE_FPS60_RAYLESS=1` | off by itself: wherever the game has no rays with "60 fps" on, because that takes them or because the player has none, it also turns on what belongs to such a picture: `ROOM_BY_SIGHT`, `PC_HITS_REST`, `PC_SORTS_REST`, `SHINE_ONCE`, `ESTIMATE_SHARED`, `ESTIMATE_HALF`, and on NVIDIA's cards `FASTER_RAYLESS`, `RAYLESS_SMALL` and `GI_HALF_GATHER_RAYLESS`. A switch of their own goes first, so each can be held off alone. Without this switch only those are said that the table `WITHOUT_RAYS` in `panels/f1/base/sixty.rs` marks as shown by a run: none yet. Who has the rays on beside "60 fps" gets none of them. The log names each (`menu: 60 fps, without ray tracing: ...`). Before `FASTER_RAYLESS` is marked, `apps/start` has to look for its programs again as it does for "Faster ray tracing" (`native/prepare.rs`, `Job::made_for`): else the first start with it makes them in play |
| `XIAOHU_NATIVE_FPS60_SMALL_SOONER=1` | off by itself: "60 fps" says `XIAOHU_NATIVE_OPTIMISED=3` in the place of `=1`. Since 4.2.4 a start where nobody chose has `=2` by itself (which keeps 100 % detail distance since 4.3.3, 70 % until 4.3.2, and leaves small things out sooner), while `=1` keeps small things as the console has them; `=3` keeps `=1`'s 75 % distance, low trees and fog together with `=2`'s small-object culling. Nobody has measured `=1` against `=3`; a variable from outside goes first (`panels/f1/base/sixty.rs`) |
| `XIAOHU_NATIVE_FPS60_WOULD=1` | off by itself: where "60 fps" stays below 60 on this PC by its table, and the same table has them within reach with less, the row in F1 names the nearest such thing in one sentence: fewer pixels of the same picture (where more than Performance stays drawn), else the largest smaller picture of the same shape (3840x2160 to 2560x1440 on an RTX 4070, 5070, 3080 or RX 9070; 2560x1440 to 1920x1080 on an RTX 3070, 2080 Ti or 5060 Ti of 8 GB), else, on a card that keeps its rays and has 60 only without them, no ray tracing. Ray Reconstruction that stays on is named first, by the sentence the row has already. A card the table has below 60 at every size (RTX 4060, 3060, 3060 Ti, 2060, the small Radeons, laptops) is told the size at which it comes closest, as no promise (3840x2160 and 2560x1440: 1920x1080). The log says the same at the start without the switch (`menu: 60 fps: by the table it stays below 60 here, and has them within reach with ...`). It changes nothing in the game and no choice of the player's; all of it is reckoned from the table, whose one measured cell is an RTX 4070 at 2560x1440 (`panels/f1/base/sixty.rs`) |
| `XIAOHU_NATIVE_FPS60_CLEVER=0` | on by itself: "60 fps" goes by the card, its memory, the size of the picture, rays and Ray Reconstruction, and can be chosen on every RTX and on a Radeon RX 6000, 7000 or 9000 (the table is in `panels/f1/base/sixty.rs`). An RTX 40 or 50 of more than 8 GB has at 2560x1440 what it had before this. Else the finest of Quality, Balanced and Performance that the card has time for (finer than Balanced only with a tenth of the time to spare), and never more than the player chose; rays off on cards of 8 GB, on an RTX 20, below an RTX 3080 and on every Radeon; Ray Reconstruction goes on only where there is time for it at Performance. Only the RTX 4070 at 2560x1440 was measured. The row in F1 says what it does on this PC. A variable from outside goes first, nothing is written into the settings, and without "60 fps" it changes nothing. `=0`: one set for an RTX 40 or 50 alone, as in 4.1. A Radeon has no DLSS model, and an RX 6000 or 7000 has FSR 3.1 in the place of FSR 4 (`XIAOHU_NATIVE_RADEON_FSR31_DEFAULT=1`, which counts for its generated frames too; `=0` from outside, `XIAOHU_NATIVE_FSR_VERSION` or the player's own FSR 4, `fsr4_int8`: not); its rows are reckoned from the records of an RX 9070 XT, 9060 XT and 6950 XT without the button, and nobody had run it on one when they were written. Where a Radeon is lost with it on, it is off from the next start on until somebody turns it on again (`lost-sixty.txt` beside `settings.ini`), and rays rest in that one start, though the file keeps the player's choice of them; a variable from outside goes first. `=small`: for a test, as if the card had 8 GB |
| `XIAOHU_NATIVE_FPS60_SHARP=1` | off by itself: while "60 fps" is on and Ray Reconstruction does not make the pictures, it draws at Quality in the place of Balanced and takes `XIAOHU_NATIVE_OPTIMISED=2` in the place of `1`, so trees and fog stay as they are. About 1.4 ms a frame more on an RTX 4070 at 2560x1440, so just under 60 frames a second there [reckoned]. A smaller picture the player chose stays. It stands for `XIAOHU_NATIVE_FPS60_CLEVER=0` where nobody says that one, so for an RTX 40 or 50 alone (`panels/f1/base/begin.rs`) |
| `XIAOHU_NATIVE_FPS60_RR_RESTS=1` | off by itself: while "60 fps" is on, Ray Reconstruction rests, so that DLSS model K makes the pictures (an RTX 5070 took 3.8 ms for the one and 1.1 for the other at 2560x1440, Quality). A variable from outside goes first; nothing is written into the settings, and without "60 fps" it does nothing (`panels/f1/base/begin.rs`) |
| `XIAOHU_NATIVE_PC_RENDER_CACHED_CHECK=1` | looks for what the engine wrote into memory it shares with the card and never said it is done with (slow) |
| `XIAOHU_NATIVE_PC_RENDER_LOOK=<hash>+<hash>+rays` | with a `shot`: what these programs were given, word by word, what they wrote, and all that rays can hit |
| `XIAOHU_NATIVE_D3D12_DEBUG=1` | the debug layer of Direct3D (very slow) |
| `XIAOHU_NATIVE_D3D12_DRED=1` | when the card is lost: which command of which list it was at, by name, and of what size an indirect draw or dispatch was; every instance of a ray list is looked at (slow) |
| `XIAOHU_NATIVE_PC_LIGHT_WATCH=1` | the one start after a lost card, where nobody set the switch above and no record is kept: Windows keeps the address the card could not read and not every command, which costs that start about a fifth of its frames; what the card was at is told by marks of our own, as in a record (at every draw and dispatch while the game loads and for two minutes of the world, then at each change of targets and every eighth dispatch). Once they are few a lost card names the draws into the same targets, not the one draw, and no size of an indirect draw. The log says "this start alone keeps the address" and, two minutes into the world, "the light watch after a lost card: from here on". Off by itself until a player's start after a loss has shown what it brings; it takes no turns, for Windows is told before there is a device (`render/crash_light.rs`) |
| `XIAOHU_NATIVE_PC_RENDER_SWAP=<folder>` | `<hash>.<stage>.dxil` in it run in the place of the pack's |
| `XIAOHU_NATIVE_PC_RENDER_EVERY=<frames>` | how often the counts are logged |
| `XIAOHU_NATIVE_PC_CALL_COST=1` | off by itself: every 30 s the log says what the driver's calls took of the processor, kind by kind, for a frame, and how many draws have a root signature of more than 13 words ("What the driver's calls cost"; `render/call_cost.rs`) |
| `XIAOHU_NATIVE_PC_RENDER_LATE_FILES=<ms>` | every texture of the files comes so much later (to find work that does not wait for one) |
| `XIAOHU_NATIVE_PC_RENDER_LATE_FRAMES=<ms>` | the data of every frame is copied so much later (to find work that does not wait for it) |
| `XIAOHU_NATIVE_PC_RENDER_LOOKS=1` | while a long frame goes on, the log gets the stacks of all threads ("Long frames") |
| `XIAOHU_NATIVE_SECOND_QUEUE=1` | the title's own compute runs on queues of the card's of its own, beside its draws (`engine/threads_async.rs`; by itself only as the line for `XIAOHU_NATIVE_SECOND_QUEUE_BY_ITSELF` says) |
| `XIAOHU_NATIVE_SECOND_QUEUE_LISTS_GO_ON=1` | `3` by itself, `0`: not; with `XIAOHU_NATIVE_SECOND_QUEUE=1` or its row in F1 our lists do not end where the engine closes its own only to sort its work; `2`: nor in front of a word for the processor; `3`: as `1`, and `render/submit.rs` holds back any word written for another queue or end of a batch until the list that went on has been given to its queue, so not even the first frame signals early (`render/hooks.rs`, `lists_go_on`). The line "lists" in the log counts the places, what stood there, and with `3` how many were held until the list ran. Where a word or the end of a batch stood once, ours end at that change of kind from then on, and the log names it; behind a list of somebody else's they end everywhere again |
| `XIAOHU_NATIVE_SECOND_QUEUE_BY_ITSELF=0` | nowhere by itself. Else, where nobody chose F1's row, the second queue is on: an RTX 30, 40 or 50 with 10 GB or more (`XIAOHU_NATIVE_SECOND_QUEUE_RTX30=0`, `XIAOHU_NATIVE_SECOND_QUEUE_RTX50=0`: not), more than twelve fast processors, eight fast cores beside slow ones (`XIAOHU_NATIVE_SECOND_QUEUE_BY_CORES=0`: not), or six fast cores with twelve usable threads or more (`XIAOHU_NATIVE_SECOND_QUEUE_SIX_CORES=0`: not, guarded by `XIAOHU_NATIVE_SECOND_QUEUE_CPU_GUARD`), rays on, including with generated pictures (`XIAOHU_NATIVE_SECOND_QUEUE_GENERATED=0`: not) and mods (`XIAOHU_NATIVE_SECOND_QUEUE_MODS=0`: not) (`engine/threads_async.rs`, `is_for`). Whoever has it by the row or by itself, and whose run is cut short (`runs-beside.txt` is still beside `settings.ini`), has the row off from the next start on until it is turned on again: the log, a notice and the row say so |
| `XIAOHU_NATIVE_PC_EMPTY_MESH=0` | not what is there by itself, on every card: a mesh draw whose numbers the card reads takes the number of its groups for the number of its commands too (one at the most), so one of which the card has left out every group runs no command (`render/recorder.rs`, `counts_itself`). The picture is the same. `XIAOHU_NATIVE_PC_PARTS=empty_mesh,nothing` says in one run what it is worth |
| `XIAOHU_NATIVE_PC_EMPTY_DISPATCH=1` | off by itself: the same for a dispatch whose numbers the card reads, with its groups in x (`render/recorder.rs`, `counts_itself`). With rays two in three of some 1,300 such dispatches a frame have nothing to do. The picture is the same. Not under Wine, where a dispatch with a count may not run at all (vkd3d left it out; nobody has tried today's). **Measured, and it loses:** 1 Jan 2027, RTX 4070, 2560x1440 with DLSS Quality and rays, city by day, `XIAOHU_NATIVE_PC_PARTS=ray_lengths_kept,empty_dispatch,hits_rest,nothing:60`, 13 rounds: frames 3.54 ms longer with it, give or take 0.39 (half within 19.8 ms with it and 16.1 without). A count for each of them costs far more than those that have nothing to do. No other maker's card has run it |
| `XIAOHU_NATIVE_PC_EXACT_WAITS=1` | between the engine's commands it is waited for what the engine says, not for everything ("Barriers"); with what drivers are known to overlook (`render/waits.rs`) |
| `XIAOHU_NATIVE_PC_TEXTURE_WAITS=1` | off by itself: also a texture's barrier that changes no layout of ours is waited for ("Barriers"); `XIAOHU_NATIVE_PC_PARTS=texture_waits,nothing` says what it costs |
| `XIAOHU_NATIVE_PC_ONE_WAIT=0` | lists for the graphics queue wait for everything at their beginning too ("Barriers") |
| `XIAOHU_NATIVE_PC_CLEAR_VALUES=0` | targets and depth textures are made without the value the engine clears them to; it counts from the start on and does not turn |
| `XIAOHU_NATIVE_PC_ROWS_ASKED=0` | on by itself: rows of textures go back to the title's memory only where it has the address ("What the processor reads"); `0` copies all of them |
| `XIAOHU_NATIVE_PC_ROWS_NET=<frames>` | off by itself; 2 to 600, with `XIAOHU_NATIVE_PC_ROWS_ASKED`: what that leaves out comes once in so many frames |
| `XIAOHU_NATIVE_PC_POST_REST=1` | off by itself (`post_rest` in `XIAOHU_NATIVE_PC_PARTS`): skips `CS_DepthUpscale` and runs phase-15 bloom and bilateral/Gaussian luminance pyramid passes on alternating 2-frame windows |
| `XIAOHU_NATIVE_AFTER_PICTURE=1` | off by itself: what the engine does for nothing, or nearly so, behind the lit picture is left out: `history_rest`, `backdrop_near` and `enlarged_rest` together, from the next start on. Not `tables_rest`, which has its own switch alone: a table that somebody else writes twice in one list could be wrong for up to 64 frames. What a switch of their own says goes first (`XIAOHU_NATIVE_PC_BACKDROP_NEAR=0` keeps that one out), and in one run they take turns with `XIAOHU_NATIVE_PC_PARTS=history_rest,backdrop_near,enlarged_rest,nothing` |
| `XIAOHU_NATIVE_PC_TABLES_REST=1` | off by itself (`tables_rest` in `XIAOHU_NATIVE_PC_PARTS`): a colour table that changes nothing is not written again while it is still there (`render/tables_rest.rs`) |
| `XIAOHU_NATIVE_PC_BACKDROP_NEAR=1` | off by itself (`backdrop_near` in `XIAOHU_NATIVE_PC_PARTS`): the picture that is blurred for the interface is blurred only round the radar, while nothing else shows it; all of it in every eighth frame (`render/backdrop.rs`). On a picture of 16:9 alone |
| `XIAOHU_NATIVE_PC_HISTORY_REST=1` | off by itself (`history_rest` in `XIAOHU_NATIVE_PC_PARTS`): where DLSS or FSR makes the picture, `CS_ReconstructSurfaces` and `CS_Disocclusion` do not run; the mask they make, which says what was hidden a frame ago, is nought. Only the engine's half-size picture for haze and blur asks for it. Not in cutscenes, nor with the engine's own upscaler (`render/history_rest.rs`) |
| `XIAOHU_NATIVE_PC_SKY_REST=1` | off by itself (`sky_rest` in `XIAOHU_NATIVE_PC_PARTS`; `engine/sky_rest.rs`): twelve programs of the sky's prepass (phases 36 and 18) that work from the numbers of the frame alone rest in two of three frames, all or none of them. What the title does bit by bit or in some frames only (the cache of light between the clouds, every other point of their shadow, the wind, the rain's map) always runs, and so does every program that is not in the two lists. All runs for two seconds behind a cut, a load, a pause, a jump of the clock, lightning, another room, another weather, or other work than the frame before had; also under 40 frames a second and in cutscenes. It needs `PC_PROBE_REST`, which says what jumped. The log's line `the sky:` counts. Until 1 Jan 2027 it went by the number of the frame and took the bits too: after a jump of the clock the sky could stay as by day |
| `XIAOHU_NATIVE_NARROW_INTERFACE=0` | on by itself (`1`), counts from the start: "Auto" in F1's "Ultrawide compatibility" gives outputs more than 1 % narrower than 16:9 (16:10, 3:2, 4:3) an interface of their own shape (`3840x2400` on 16:10, `+6` to `+8 MiB`), unless the player changed `hud_scale` or `hud_placement`. `=0` restores the previous rule where "Auto" leaves narrow outputs on the squeezed `3840x2160` plane and only "Enabled" reshapes them (`engine/budget.rs`) |
| `XIAOHU_NATIVE_PC_NARROW_CASTS=1` | off by itself until measured, counts from the start: swizzled `UNORM` and `FLOAT` render targets omit `UINT`, `SNORM`, `SINT` and cross-class formats from `pCastableFormats` (keeping only sRGB/linear twins) so hardware colour compression can stay on; row-major `in_place` targets stay full-cast. If an omitted cast is ever asked for at run time, the texture is made anew with full casts, live texels are copied via `CopyResource`, tracked UAV layouts are handed over, and all persistent descriptor slots and `share()` aliases are rebound before GPU use (`render/textures.rs`, `render/views.rs`, `render/layouts.rs`, `render/recorder.rs`) |
| `XIAOHU_NATIVE_PC_ROWS_ASKED=1` | rows of textures go back to the title's memory only where it has the address ("What the processor reads") |
| `XIAOHU_NATIVE_PC_ROWS_NET=<frames>` | off by itself; 2 to 600, with `XIAOHU_NATIVE_PC_ROWS_ASKED=1`: what that leaves out comes once in so many frames |
| `XIAOHU_NATIVE_PC_RINGS=1` | the bounds of the particles' emitters lie in the card's memory and come back ("What the processor reads"); it counts from the start on |
| `XIAOHU_NATIVE_PC_DISCARDS=1` | off by itself: depth the engine says is not needed any more is not copied to where shaders write it, nor back from there ("Barriers"); depth with a stencil always is on its way there |
| `XIAOHU_NATIVE_PC_FEWER_CLOCKS=1` | off by itself: for its regular line on how long the card worked the log looks at 60 frames of 300 and not at three seconds, so that in the others no list takes the card's time; F2, F9 and the tuning have every frame as ever (`render/work.rs`) |
| `XIAOHU_NATIVE_PC_TWIN_PLANES=1` | off by itself: of a depth texture nothing is copied to where shaders write it while both sides are the same, and only the plane a program may have written comes back ("Barriers") |
| `XIAOHU_NATIVE_PC_TWIN_ANEW=1` | off by itself; brings `PC_TWIN_PLANES=1` with it: where the engine says that neither plane is needed any more, neither is copied there ("Barriers") |
| `XIAOHU_NATIVE_PC_ROWS_LEDGER=1` | a tool, off by itself: the textures' line names the rows that go back to the title's memory, how often, and whether the title asked where they lie ("What the processor reads"); it changes no copy |
| `XIAOHU_NATIVE_REFLEX_MIN_QUEUE=1` | off by itself: with Reflex on and without generated pictures, NVIDIA's driver is told to go by everything that is handed to the card, within a frame too (`bUseMinQueueTime` of its `NvAPI_D3D_SetSleepMode`), for a frame of ours comes in some six calls while the card is at the first. A driver that refuses it is asked without (`render/reflex.rs`). `XIAOHU_NATIVE_PC_PARTS=min_queue,nothing:300` has it take turns |
| `XIAOHU_NATIVE_REFLEX_UNMARKED=1` | off by itself: with Reflex on and the driver holding the ticks, it is told not to go by our markers (`bUseMarkersToOptimize` 0, as in the example of NVIDIA's guide, which says it is for "boost" alone); the markers go on (`render/reflex.rs`). `XIAOHU_NATIVE_PC_PARTS=min_queue,unmarked,nothing:300` has both take turns |
| `XIAOHU_NATIVE_REFLEX_QUEUES=1` | off by itself: NVIDIA's driver is told that the queues for files' textures and for mappings do not keep step with the frames (`NvAPI_D3D12_NotifyOutOfBandCommandQueue`), or it may count their work for the frame whose present comes next; `2`: also the queue for what the processor wrote. Cannot be taken back, so no turns: a run has it or not (`render/cadence.rs`) |
| `XIAOHU_NATIVE_REFLEX_FRAMES=1` | a tool, off by itself: the log says what the driver knows of the last 64 frames (`NvAPI_D3D_GetLatency`): when our markers came, when it was given the first work, when the card was at it, and how often work came before the marker for it (`render/reflex_frames.rs`) |
| `XIAOHU_NATIVE_PC_GAPS=1` | a tool, off by itself: the log's line of what the card worked also says for what it stood between two of our lists on the graphics queue: a frame's first lists, or later ones, were not there yet; they waited for another queue, or for memory; or nothing we know of. Needs no clock of `PC_RENDER_TIMES`, which makes the recording slower (`render/gaps.rs`) |
| `XIAOHU_NATIVE_PC_RENDER_NAMED=1` | a tool, off by itself, beside `XIAOHU_NATIVE_PC_RENDER_TIMES` (1 to 3): each kind of work lies in a range with its name in the list, so that a trace by NVIDIA's Nsight Graphics or Microsoft's PIX says which pass is which (`render/clock.rs`) |
| `XIAOHU_NATIVE_PC_WRITTEN_LATE=1` | off by itself: in a list for the graphics queue, what shaders write leaves home at the first command that may write some of it, all of it in one call, and not at the list's beginning; a list that writes none of it leaves it there ("Barriers"). `XIAOHU_NATIVE_PC_PARTS=written_late,nothing` says what it is worth, and the recorder's line how many textures "stayed at home for a list" |
| `XIAOHU_NATIVE_PC_WRITTEN_NAMED=1` | off by itself; brings `PC_WRITTEN_LATE=1` with it: whether a draw or a dispatch may write what shaders write is asked of each view it has, so that one that only reads the title's files or writes buffers leaves those textures at home ("Barriers"). `XIAOHU_NATIVE_PC_PARTS=written_named,nothing` says what both are worth |
| `XIAOHU_NATIVE_PC_FEWER_CHANGES=0` | what changes a texture's layout several times before a command is given to the card step by step ("Barriers") |
| `XIAOHU_NATIVE_SECOND_QUEUE_BY_CORES=0` | on by itself (`1`): eight fast cores or more with slow ones beside them (Core Ultra 7 and 9 of the 200 series, whose cores have one thread each) are not few processors, so the second queue is on by itself there where the rest of its rule holds. Six fast cores with twelve usable threads or more are handled separately by `XIAOHU_NATIVE_SECOND_QUEUE_SIX_CORES` (on by itself with `XIAOHU_NATIVE_SECOND_QUEUE_CPU_GUARD`). `=0` takes eight-fast-core chips without Hyper-Threading back out (`engine/parts.rs`, `BY_CORES`) |
| `XIAOHU_NATIVE_PC_FEWER_LOCKS=1` | off until it is measured: draws and dispatches take their list without counting that they have it, and look whether the engine said something before they take it ("The recorder"); `XIAOHU_NATIVE_PC_PARTS=fewer_locks,nothing` says what it is worth |
| `XIAOHU_NATIVE_SECOND_QUEUE_WATER_STAYS=0` | with `XIAOHU_NATIVE_SECOND_QUEUE=1` the pass that lights the water goes to a queue of its own, too. By itself it stays beside the draws: in another engine a card hung in it there (`engine/threads_async.rs`, `LIGHTS_WATER`), and nobody has driven by the sea with it yet. The log says then "the passes 0x860c of 0xde4f stay beside the draws". `XIAOHU_NATIVE_SECOND_QUEUE_WITHOUT` goes before it |
| `XIAOHU_NATIVE_SECOND_QUEUE_GENERATED=0` | on by itself (`1`) with rays on: the second queue is on by itself with generated pictures too, where the rest of its rule holds (an RTX 30, 40 or 50 of 10 GB+, rays, more than twelve fast processors). `=0` takes generated pictures back out (`engine/threads_async.rs`, `GENERATED_TOO`) |
| `XIAOHU_NATIVE_SECOND_QUEUE_RANK=usual` | off by itself: the queues for the title's compute have the rank of the one for its draws and not the higher one that the window's own queue has while we make pictures between the engine's. For one question alone: whether generated pictures come more evenly so (the line `frame generation: N pictures shown, ...`) (`engine/threads_async.rs`, `RANK`) |
| `XIAOHU_NATIVE_SECOND_QUEUE_FEW=1` | off by itself: the second queue is on by itself on a PC still treated as few processors (fewer than six fast cores or fewer than twelve usable threads; six fast cores with twelve usable threads or more are already admitted by `XIAOHU_NATIVE_SECOND_QUEUE_SIX_CORES` with `XIAOHU_NATIVE_SECOND_QUEUE_CPU_GUARD`), where the rest of its rule holds (an RTX 30, 40 or 50 of 10 GB+, rays). The start's line `recording threads: where nobody chose, the title's compute goes beside its draws, on this PC (.. few: true .. few_too: true ..)` says that it counted (`engine/threads_async.rs`, `FEW_TOO`) |
| `XIAOHU_NATIVE_SECOND_QUEUE_RTX30=0` | on by itself (`1`): RTX 30 cards of 10 GB or more (including 10 GB RTX 3080, ~10,053 MB) get the second queue with rays, as RTX 40, under the same bad-end safety net (`runs-beside.txt`, `lost_lately`). `=0` takes RTX 30 back out (`engine/threads_async.rs`, `RTX_30_TOO`) |
| `XIAOHU_NATIVE_SECOND_QUEUE_RTX50=0` | on by itself (`1`): RTX 50 cards of 10 GB or more get the second queue with rays, as RTX 40, under the same bad-end safety net (`runs-beside.txt`, `lost_lately`). `=0` takes RTX 50 back out (`engine/threads_async.rs`, `RTX_50_TOO`) |
| `XIAOHU_NATIVE_SECOND_QUEUE_FOR=mods,rtx30,rtx50,rayless` | nothing by itself: the second queue is on by itself on these PCs too, each by its word, where the rest of its rule holds. `rtx30`, `rtx50` and `mods` are on by themselves since 4.3.3 (`RTX30`, `RTX50`, `MODS` switches take each back out; with mods on, nothing goes there for 600 world frames after start or mod load). `rayless`: with rays off; what finds out what is seen, skin, hair and wind go there without rays too (stays off by itself). The start's line `recording threads: where nobody chose, ..` has the words it took under `also` (`engine/threads_async.rs`, `MORE_PCS`) |
| `XIAOHU_NATIVE_SECOND_QUEUE_FACES=1` | off by itself, NVIDIA (`XIAOHU_NATIVE_SECOND_QUEUE_MORE_ANY_CARD=1`: others too), with `XIAOHU_NATIVE_SECOND_QUEUE=1`: the small neural network that works out a near face in every frame (150 to 360 dispatches, some 0.19 ms on the graphics queue in the city) runs on a queue of the title's compute, beside clouds and sky, with the title's own signals. The title has all of it and never uses it in this build. For a whole run or not at all: it takes no turns, and beside a `second_queue` that does it stays off. The graphics queue is told to wait for the network only if its signal that sets it going went out before, so no wait can stand without its signal; should one stand for a second all the same, it is let go and the faces stay with the draws (`engine/faces.rs`). The line `async compute:` ends with `the faces' network went there in N frames, ...`. Wrong would be: a face that flickers, lags or is drawn out of shape |
| `XIAOHU_NATIVE_DEPTH_ENLARGED=0` | the depth is not made as large as the output (`CS_DepthUpscale`; `light.rs`): a test's, to see who reads it. `XIAOHU_NATIVE_PC_ENLARGED_REST=1` (off; `enlarged_rest` in `XIAOHU_NATIVE_PC_PARTS`) is the same as a part, which takes turns in one run |
| `XIAOHU_NATIVE_PC_RENDER_WATCH=<width>x<height>x<format>` | logs every call, in every frame, that writes a texture of this size and format of the card's |

## Its neighbours

| | |
|---|---|
| `system/window.rs` | the window; it hears how large the pictures are |
| `system/memory.rs`, `streamed.rs` | the game's memory; the renderer hears of memory before it goes back (`memory_goes`), and lends the engine's own allocator for the device's few structures |
| `system/files.rs`, `reads.rs` | reads into textures (`landing`, `landed`) |
| `system/ending.rs` | the end when the card is lost, with what is known of it (`crash.rs`) |
| `engine/textures.rs` | the engine's streaming of textures, which names them by handles (`handles.rs`) |
| `streamline.rs` | the same pictures by NVIDIA's Streamline; its functions' shapes are Xiaohu Native's own file (`crates/xiaohu-native-gpu/src/slfg/abi.rs`) |
| `generate.rs`, `dlssg.rs`, `fsr_generated.rs`, `screen_generated.rs` | `frame_generation`: pictures between the engine's frames, by DLSS or FSR ("Generated pictures") |
| `frames.rs` | which frame it is, how long one takes at least, what the log says about them |
| `pictures.rs` | pictures of the window for whoever asks |
| `libraries.rs` | what the game asks of the console's graphics libraries: the device, sizes of structures, the few that have a meaning here |
| `driver_profile.rs` | NVIDIA's profile for the program, read and never written: how much room there is for its shaders; how busy the card is |
| `src/panels/` | what of ours lies over a picture |

## Upscalers

`upscaler.rs` has the player's choice and the engine's questions about it, `dlss.rs` the engine's calls to its upscaler, which are answered in a
list of ours where they stand.

| Setting | Environment | What it does |
|---|---|---|
| `upscaler` | `XIAOHU_NATIVE_UPSCALER` | `dlss`, `fsr`, or `off` for the engine's own (then `XIAOHU_NATIVE_PC_SCALE` says how large it draws). Not set: DLSS where the card has it, else FSR where its library is there, else the engine's own. `XIAOHU_NATIVE_UPSCALER=off` loads nothing of NVIDIA's or AMD's at all |
| `upscaler_mode` | `XIAOHU_NATIVE_UPSCALER_SCALE` | how much of the output's width and height is drawn: `quality` (two thirds) if not set |
| `ray_reconstruction` | `XIAOHU_NATIVE_RR` | DLSS takes the noise out of traced light too (`rr.rs`): `off` if not set |
| `rr_preset` | `XIAOHU_NATIVE_RR_PRESET` | the model for that, a letter: the library's own choice if not set |
| `rr_raw` | `XIAOHU_NATIVE_RR_RAW` | from the next start, with that: the five programs behind the reflections in their raw forms (`render.raw.pack`: random numbers of its own for every pixel and frame, no ray left out), and the picture cleaned for the library (`rr/light.rs`): `off` if not set |
| `dlss_preset` | `XIAOHU_NATIVE_DLSS_PRESET` | DLSS's model, a letter (`e`, `k`, `j`, `m`, `l`): M if not set, K at full size, and on an RTX 40 at Quality and Balanced (E or K on an RTX 20 or 30; see `XIAOHU_NATIVE_DLSS_MODEL_BY_CARD`). Or a plain word: `faster`, one model lighter than that (E for K, K for M; nothing changes where the card has E), `sharper`, one heavier (K for E, M for K; K stays at full size). The log names the model. Beside "60 fps" `faster` stays, as E does. On a Radeon RX 6000 or 7000 `faster` has FSR 3.1 make the pictures (see `XIAOHU_NATIVE_FSR_VERSION`) |
| `fsr4_int8` | `XIAOHU_NATIVE_FSR4_INT8` | from the next start: FSR with the player's `amd_fidelityfx_upscaler_dx12.dll` in `fsr4-int8` in the Xiaohu Native folder (`XIAOHU_NATIVE_HOME`, else `%LOCALAPPDATA%\xiaohu-native`), in a copy of AMD's folder, whichever of those below that is |
| `upscaler_sharpening` | `XIAOHU_NATIVE_SHARPENING` | how much the picture is sharpened after it (`sharpen.rs`), 0 to 1: 0.2 if not set. Nothing with the engine's own |
| `upscaler_sharpener` | `XIAOHU_NATIVE_SHARPENER` | with what after DLSS: `rcas` or `cas` |

The first two count while the game runs: once a choice has stood for 1.2 s and the world is there, the engine is asked for its frame reset, which makes its
targets anew; the log says `upscaler: from now on ...` when it did. `XIAOHU_NATIVE_DLSS_PATH`, or the folder `dlss` beside the program, has `nvngx_dlss.dll`. AMD's `amd_fidelityfx_loader_dx12.dll` and
`amd_fidelityfx_upscaler_dx12.dll` are taken from the first folder with both (`fsr_files.rs`): the one `XIAOHU_NATIVE_FSR_PATH` names, `fsr` beside the program, and `fsr` beside
`xiaohu-native.exe` (one folder above `native`). The log names
the folders it passed by, or, where there is none, all it looked in. AMD's library records with the older kind of barriers, so what it reads leaves home for
`SHADER_RESOURCE` and what it writes for `UNORDERED_ACCESS`, and all of it is at home again behind it. (With `XIAOHU_NATIVE_FSR_PATH` and `XIAOHU_NATIVE_D3D_DEBUG=1` a test has AMD's library do that
under Direct3D's debug layer: no complaint on an NVIDIA card. FSR 4, which wants a card of AMD's, was not tested so.) FSR sharpens by itself, with the same strength.

Where AMD's library refuses to begin, DLSS does it if it is there. Else, and wherever it refuses a picture, the engine's own is stretched (`stretch.rs`), so that
there is always a new one; the log has the reason (`upscaler: a picture without it`), and F1 says it below the row. It is asked to begin again after ten seconds,
then after twice as long each time, five minutes at the most.

Ray Reconstruction wants `nvngx_dlssd.dll` beside `nvngx_dlss.dll`. The driver may have models of its own instead. If the
library has none and no folder has the file, the log and F1 say that it is missing. It needs the surfaces' colours, normals and roughness, how far mirrored light
went, and the camera; all of those are the engine's, found by the formats of its targets and by a few of its programs. What is not found is said once
(`Ray Reconstruction: a picture without it`). Up to eight such pictures in a row are the engine's own, stretched (`stretch.rs`); from the ninth on DLSS
makes them alone. That takes memory of its own, up to half a gigabyte at 3840x2160, which goes back once Ray Reconstruction has made every
picture for five seconds (or 300 pictures, if those are over sooner). It can be switched while the game runs, but the engine's own two
filters of mirrored light can only be left off if it is on at the start. With them goes what else keeps
the model from seeing the rays themselves (`raw_reflections` in `xiaohu-native-game`): light of earlier frames, rays of screen space, and one ray for four points. The
engine's own budget still says how many of the points get a ray, but its passes for reflections work on four times as many, and up to four times the rays
are traced where the budget allows it. The last of the engine's four presets has that grid by itself. What it costs is not measured.
In a run without ray tracing it rests, whatever is chosen: DLSS alone makes the pictures, the engine keeps its filters, the raw reflection programs are neither built nor loaded, and F1 says that ray tracing is off.
Once Ray Reconstruction is off, given up, DLSS is not the upscaler, or it made no picture for 300 frames, the filters and all of that are back from the next
frame on (`rr/filters.rs`; the log: `the engine's own filters of reflections are back`), but for the finer grid, which stays until the game ends: F1 says so.
What it does now stands beside its row in F1, with the reason if it does nothing (`rr::state`), and short behind the upscaler's name in F3: `+ RR`,
`+ RR (RESTART)` (switched on during play, so the engine's filters run too), `NO RR`.

What the model gets besides, each found by a program of the engine's and each by itself: what one of them lacks is said once, and the picture is made without it.

* **As much mirrored light as there is** (`rr/energy.rs`, `rr_energy.hlsl`): the engine presses bright samples together before it takes their mean. Its resolve
  without its filters writes them as they are, and their plain mean is brighter than the engine's picture. So right behind it each traced point's own sample is
  scaled by its weight in that mean. Only with the engine's filters off. The log: `mirrored light is as bright as the engine makes it`, or `may be too bright`
  and why.
* **Each point's own ray in glass and water** (`rr/own.rs`, `rr_own.hlsl`): the engine's resolves of those take bits of the ray's word for which of four points
  it went from. With a ray for each point they are 0, and three of four points get a neighbour's sample, so that what a window mirrors is blurred before the
  model sees it. Right behind them each point with a ray gets its own sample. Only with the engine's filters off. The log: `glass and water mirror by each
  point's own ray`, or `stays blurred` and why.
* **Glass** (`rr/glass.rs`, `rr_glass.hlsl`): where the engine lays glass over the picture, the guides say how the glass mirrors, how it is turned, how rough it
  is and how far its mirrored light went, in place of what lies behind it. The log: `knows of glass`.
* **How far mirrored light went** (`guides.hlsl`): with a ray for each pixel, one that left the scene counts as far away, and a point the engine left out for its
  budget takes the distance of a neighbour on the same surface. Without that both would move as the mirror itself does, and be smeared as the camera turns.
* **How mirrored light moves** (`rr/motion.rs`, `rr_motion.hlsl`): where the mirrored thing was in the picture before, from how far the light went and both
  cameras. DLSS gets that in place of the distance. Only with a camera that fits the picture exactly, and a picture of Ray Reconstruction right before.
* **How mirrored things move by themselves** (`rr/objects.rs`, `rr_objects.hlsl`): the ray's hit names an instance of the scene it was traced in; where that
  instance stood in the scene before is added to the above. The last four scenes are kept for it, on the card.
* **Water** (`rr/water.rs`, `rr_water.hlsl`): the same guides as for glass, for its surface. Glass before water goes over it. The log: `knows of water`.
* **Light under skin** (`rr/skin.rs`, `rr_skin.hlsl`): the engine lays its scattering over the lit picture in draws of their own. How bright the picture is
  is measured before the first and behind the last of them, and the difference goes to DLSS. Only with `XIAOHU_NATIVE_RR_SSS_GUIDE=1`: with it the library smooths beards, pores and tattoos away. The log: `knows of skin`.
  Nobody has yet seen the game run with it.
* **Raw reflections** (`rr_raw`, "Beer RR", off by default; from NOTICE#05 and NOTICE#04). Five programs run in another form while the engine's filters are off
  (`rr::raw`): the three that begin rays take their two random numbers from a hash of the pixel and the frame in place of a table of 128 by 128 that repeats
  (`xiaohu-native-shader`, `emit/lower/raw_rays.rs`), the one that leaves rays out for the budget keeps all of them, and the one that says which points get a ray takes
  those that are certain in place of a moving pattern (`xiaohu-native-pack`, `build.rs`). They bind what the usual ones bind. `xiaohu-native.exe` makes them into
  `render.raw.pack` at the first start with both rows on, within seconds; `render.pack` stays. With them go twenty-one programs of the light
  (`emit/lower/raw_light.rs`). The engine's filters average its random places over many frames; without them the darkest corners and small shadows move by themselves,
  because a pixel draws from the same few places again and again. In the raw form the light's probes look at the 64 places of their tile one after another, sixteen
  in a round, and the table of random numbers moves on by some texels every eight frames, once each of its eight layers was read: nineteen programs get the count of
  the frames for that (`Source::Frames`), beside what the usual ones bind. For the same reason a corner is shaded by four cones a quarter of a turn apart where the
  engine traces one, and glossy light comes from the four probes around the pixel by their weights where it draws one of them. Without that file, or until the
  card's driver has made them, the usual
  ones run. The picture goes to DLSS without values no light has, and with a mask of lone bright points, or the engine's own mask, whose earlier frames count for
  little (`rr/light.rs`, `rr_light.hlsl`). The log: `knows of a clean picture`. More rays cost time; how much, and how it looks, is not measured here.

Not here, though Classic has it: the smudges of glass, and how many rays a point gets by how far away or rough it is.
Classic changes the engine's own programs for those as it translates them with Ray Reconstruction on. The pack is made without that, once for every player. For
the smudges the same converter would do it here too: with `XIAOHU_NATIVE_RR=1` 151 pixel programs come out otherwise (all pass the validator), and three replacements
of ours do not fit any more. So it takes a second, small pack for Ray Reconstruction, or every player's pack made anew; and the renderer would have to give
those programs a place to write to, which is nought now, and hand it to DLSS.

## Generated pictures

`frame_generation` (`XIAOHU_NATIVE_FRAME_GENERATION`) says how many there are to each of the engine's frames, `frame_generator` (`XIAOHU_NATIVE_FRAME_GENERATOR`) who makes
them. Both count while the game runs.

| | `dlss` | `fsr` | `xess` |
|---|---|---|---|
| Made by | `nvngx_dlssg.dll`, looked for where DLSS's libraries are (`dlssg.rs`) | `amd_fidelityfx_framegeneration_dx12.dll` beside AMD's other two, in the folder those are taken from (`fsr_generated.rs`) | `libxess_fg.dll` with `libxell.dll`: `XIAOHU_NATIVE_XESS_PATH`, `xess` beside the program or `xiaohu-native.exe`; the launcher fetches them from Intel's GitHub into `xess` beside itself and names that folder: at PLAY, after the player's yes, where XeSS is the chosen maker (`scripts/launcher-native.ps1`, `Invoke-NativeXessFetch`), or by `Get-Intel-XeSS.cmd` (`xess.rs`; this program fetches nothing) |
| Cards | those the driver offers it for | those AMD's library has a version for: the log's line `FSR: ready` names them | any the library takes; on those that are not Intel's it makes one picture |
| To a frame | as many as the driver says, at most 5 | 1 | as many as its swap chain says, at most 3 |

Not set, it is DLSS where that is offered, else FSR where its library is there. If one fails eight times in a row it is given up until the next start, with
the reason in the log; the other goes on only if none was named. A size a library refuses to begin with is not tried again, and the menu says so.

* Depth, movements and camera are gathered where the engine calls DLSS or FSR to make its picture as large as the screen; it does not matter which of the two. With
  `upscaler = off` the engine calls neither, so there is nothing to make pictures of: none are made, and the menu says why.
* The interface is laid over each picture afterwards and does not go through a generator. At 3840x2160 with `XIAOHU_NATIVE_UI_PLANE_4K=0` the engine draws it into the picture: there it does.
* The window shows them at even steps by a thread of ours, for both alike, unless Streamline makes DLSS's (`streamline.rs`). AMD's own swap chain and its pacing are not used.
* With `frame_generator = fsr` at the start Streamline is not begun: the window would be its own. Changed to that while Streamline runs, it counts from the next start.
* On a screen in HDR FSR is told that the picture is in PQ, up to 10000 nits.
* Intel's is another kind: a swap chain of its own that stands in place of the window's and makes the pictures at the present, and shows them at their times itself. So the
  window's buffers are made anew when it is chosen or left, which it can be at any time. It needs Intel's library for low latency (XeLL), and NVIDIA's Reflex rests as long. That
  library is told of the frames in Reflex's place, and holds a tick of the game back before it reads the pads: the line "XeLL: N sleeps before a tick" says for how long. It is
  only taken by name. Frame Warp stands aside and `sync_interval` does not count. With black
  beside the picture in the window it is told where the picture lies, and leaves the rest as it is.
* What DLSS's can be told beyond what it needs (`dlssg.rs`), each `=1`, all off, **none of it seen in the game yet**: `XIAOHU_NATIVE_FG_LIGHTER` has the library put
  its picture together in a lighter way, for the card's time; `XIAOHU_NATIVE_FG_SPARE` says when it is made that it never gets the interface nor a second picture
  without it, for the card's memory; `XIAOHU_NATIVE_FG_ALL_TOLD` says which movement means none and how far apart in depth two things are, as NVIDIA's own helper
  does; `XIAOHU_NATIVE_FG_ONE_AT_RESET` has one picture made and not all where there is
  no frame before, as nobody sees them (3x and more);
  `XIAOHU_NATIVE_FG_TIMES` has the log say every ten seconds how long the card took to it (`DLSS's pictures took the card ... ms a frame`). A library that
  refuses the first two is asked again without them.
* What the card's time under generated pictures could be better used by, each a switch of its own, all off, **none of it seen in the game yet**:
  `XIAOHU_NATIVE_PC_PARTS=fg_pass,fg_show,fg_sleeps,fg_own_waits,nothing:40` says in one run what the
  library's work, the showing, and the next two cost or save (the picture is not right meanwhile).
  `XIAOHU_NATIVE_FG_OWN_WAITS=1` has the engine's queue wait only for the
  pictures that are written; `XIAOHU_NATIVE_FG_SLEEPS=1` has the thread
  that shows them sleep where it else keeps a processor busy;
  `XIAOHU_NATIVE_LEAD_PICTURES=1` tells the tick's wait
  (`lead.rs`) of the time our pictures take the card, `XIAOHU_NATIVE_LEAD_EARLY=<0 to 5>` (ms; 0.3) how much earlier than needed a frame may come,
  `XIAOHU_NATIVE_LEAD_GROWS=1` has that wait give way as fast as it comes back,
  `XIAOHU_NATIVE_LEAD=depth` is another rule for it (`lead_depth.rs`): so much work lies in front of the card that it always has some, up to
  `XIAOHU_NATIVE_LEAD_DEPTH=<0.6 to 2>` times a frame's time (1.15; 1.0 with our own timing of Reflex, `OWN_CAP`, for with more the pictures are handed over unevenly).
  `XIAOHU_NATIVE_FG_EVEN=1` (reckoned, not seen) lets a frame's pictures wait up to a whole step, not half a one, so that they follow the last frame's more evenly;
  all of them are seen later by about 2 ms at 60 frames a second and 2x.
  `XIAOHU_NATIVE_FG_SPREAD=1` (off, not seen yet) shortens all steps of a frame alike that the card was through with early, where else the first picture alone comes
  right behind the one before it; the engine's own is shown when it is without that. It matters most from 3x on, for the steps are shorter there.
  With `XIAOHU_NATIVE_FG_TIMES=1` the log also says how many pictures were handed over more than a quarter of a step behind their time: that is the thread's doing, not the frames'.
  `XIAOHU_NATIVE_FG_FIT_SCREEN=1` (untried) has no more pictures made to a frame than the screen has refreshes for it, one at the least. With
  `XIAOHU_NATIVE_FG_TIMES=1` the log also has the card's time for the copies, the pictures and each picture's way into the window, and how long the engine's thread
  hands a frame over. (Making the pictures on a queue for programs, beside the engine's next frame,
  was tried on 28 Dec 2026 and went again: the pass took 2.3 ms there in the place of 1.5, and a frame 0.7 ms longer. The window's queue without precedence, the
  same day, won nothing.)
* **Pictures of a frame too many.** Each frame that waits for its time has pictures of its own on the card: the engine's, the generated ones and the interface, 59 MiB
  at 2560x1440 with 2x. Up to three wait and a fourth is made; what a hitch once needed stayed for good. The log says once when such a set lay idle for 600 frames.
  With `XIAOHU_NATIVE_FG_SPARE_BACK=1` (off, not seen in the game yet) it goes then, one a frame, and is made anew when three wait again; if that is within 3,600 frames
  the next has to lie idle four times as long.
* **Mods that draw into the window's buffers at the present.** Direct3D does not tell them which queue those belong to, and some take the one that was given a list
  last, for good. While we make pictures the window has a queue of its own beside the engine's. So while mods are on, and never without, that queue gets an empty list
  right before each present and is the last. Once such a mod is seen the window keeps the queue it has: frame generation can still be switched off, but switched on for
  the first time it waits for the next start. `XIAOHU_NATIVE_PRESENT_QUEUE_LAST=0` leaves out both.
* `XIAOHU_NATIVE_FG_RECT=<top>,<bottom>` (pixels, or `%` of the height) has FSR make only what is between those rows, for a picture with bars.
* FSR gets each frame's depth as the camera of the frame before saw it (`shaders/earlier_depth.hlsl`). It takes a place to have been as far away in the last frame as
  in this one. The road that comes out from under a car driving on is nearer than the car by then, so for FSR it had been before the car, and the car's back was drawn on
  it a second time. What stands still was where the two cameras say; what moved otherwise by its movement keeps its depth. Without a camera before it, it is the frame's own.
  A shadow under a car lies on the road, whose movement it has, but goes with the car: FSR drew it again behind the car, with the exhausts over it. So where the picture
  before does not fit a standing place by its movement, and does by the movement of what drives above it (up to a fifth of the picture), the place gets that one. For
  this the last picture is kept (8 MB at 1920x1080).
* Frame Warp stands aside while FSR makes them.

Tested for FSR: what the library is given, and, where `XIAOHU_NATIVE_FSR_PATH` names a folder with it, that AMD's library puts a square that moves in the middle of its way and draws no
second car on the road under one, and (`XIAOHU_NATIVE_DLSSG=fsr`) that a window nobody sees gets its pictures between ours. That was on an NVIDIA card, not in HDR.

Tested for XeSS, with Intel's files of SDK 3.0.2 (`XIAOHU_NATIVE_DLSSG=xess`, `XIAOHU_NATIVE_XESS_PATH`), on an NVIDIA card: that a window nobody sees gets a picture to each of ours but the
first after a pause, with black beside it too, that it can be chosen and left, and that Windows' debug layer has nothing to say. Not in HDR, and not on Intel's or AMD's cards.
By Intel's own guide (`doc/xess_fg_developer_guide_english.md` of SDK 3.0.2, read on 1 January 2027) it takes any card with shader model 6.4 on Windows 10 19043 or later, makes
one picture to a frame on a card that is not Intel's, wants Microsoft's Visual C++ files of 14.40.33810 or later, and in HDR a window's buffer of `R10G10B10A2` in HDR10,
which is what `hdr.rs` makes; no other HDR form. Intel's licence (Intel Simplified Software License, October 2022, saved beside the files) lets the files be used and handed on
unchanged with its text beside them. More than one of Intel's pictures on an RTX is only had from tools of others that, by their own pages, change NVIDIA's code or run a port of Intel's model made from
its files (MFG Unlocker, DLSSG for SM86): those stay out (`kept_out.rs`).

## What Classic brought to it

Four things of Classic's (`crates/xiaohu-gpu`, `crates/xiaohu-hle` beside this folder), each behind a switch of its own. **None of them has been seen in the
game here yet.**

* **The frame limit by the screen** (`settings/by_screen.rs`, `outputrate.rs`; on, `XIAOHU_NATIVE_FRAME_RATE_BY_SCREEN=0` turns it off, `=old`
  restores the 4.1.0 cap of 30 below 75 Hz and at most 60 from 75 Hz on, `=120` lets it go up to 120). Where nobody chose a number, from 60 Hz on the limit is the screen's rate divided by
  the pictures to a frame, clamped to 30..60 (60 Hz: 60 without frame generation, 30 with 2x; 144 Hz: 60 without and with 2x, 48 with 3x). Above 60 people turn on foot too fast without
  `XIAOHU_NATIVE_OVER_60=1` (`PC_SYSTEM.md`), which lets the limit go up to 120 as well.
  A choice in the menu, the file or `XIAOHU_NATIVE_FRAME_RATE` is never touched, and a Steam Deck keeps 30. The log says at the start
  `frame rate limit at the start: ...` with the reason, and a line when it follows the screen or frame generation later.
* **Our own frame maker** (`mvfg.rs`; `frame_generator = mvfg`, or by itself on a card that gets none from its own maker: an RTX without DLSS's generation from 3x on, and
  without AMD's library at 2x too, and a Radeon that has FSR's upscaler and not its frame generation. (Without DLSS or FSR as the upscaler nobody makes any: the engine's own says nothing
  of movement.) If it fails for good, whoever else can goes on. Whoever is named by the player does it if he makes any here. The menu and the log say who and why. `XIAOHU_NATIVE_FG_BY_COUNT=0`: as before
  4.0.2): one to five pictures to a frame from the engine's movements and depth, on
  every card and without a library. It takes the way of DLSS and FSR through `screen_generated.rs`. The finer form of its passes makes them (`XIAOHU_NATIVE_MVFG_FINE=0`: the plain one),
  `XIAOHU_NATIVE_MVFG_FEWER_PASSES=1` makes a picture in 6 passes in the place of 16 (the same picture), `XIAOHU_NATIVE_MVFG_NO_CLEAR=1` skips clearing level 0 before scatter (the same picture), `XIAOHU_NATIVE_MVFG_OFF=<names>` leaves rules out.
  `XIAOHU_NATIVE_MVFG_MENDS=1` (or some of `band`, `chance`, `smear`, `tried`, `dark`, with commas between; off) mends the strip across the road before the line where the
  newer frame ends, single unmoved pixels, dark dashes and bites at the outline of a running person, and a shadow that goes with the road by night.
  `light`, by its name alone too (`1,light` or `band,dark,light`): beside and behind a car at speed its shadow, the glow of lamps and a flash of the exhaust are
  not torn. It reads much more where the picture moves fast; what that costs has not been measured.
  `arm`, by its name alone (`1,arm`): a limb that the next frame hides in part is not cut along that frame's outline (one pass a frame and 4 bytes a drawn pixel more).
  `XIAOHU_NATIVE_MVFG_SHOTS=<n>` writes what it makes into the folder of `XIAOHU_NATIVE_CAPTURE` (every n frames, four times): other pictures of a run never
  show a generated one. With `XIAOHU_NATIVE_MVFG_SHOTS_TWIN=1` each set has its generated pictures in the other form too, of the very same frames: with all
  mends (`...-with-mends.png`) where the game goes without, and without where it has some. What is shown stays as asked for. At
  3840x2160 the interface is in the picture and is carried along, as with the others.
* **Cuts and gaps**: behind a cut of the camera the game does not name, and behind a gap of 100 ms or three usual frames, our own maker makes nothing between
  the two frames (`generate.rs`, `Resets`; `XIAOHU_NATIVE_FG_RESETS=1`: the libraries neither, `0`: nobody). The log counts such frames every ten seconds.
* **Icons that hang on the world** (`world_icons.rs`, `screen_moved.rs`; off, `XIAOHU_NATIVE_FG_WORLD_ICONS=1`): the small pieces of the interface that moved
  since the frame before are drawn where they were on their way in generated pictures. For DLSS, FSR and ours, where the interface is a picture of its own.
  Streamline, where it is chosen, and Intel lay the interface over their pictures themselves: there it does nothing.
  `XIAOHU_NATIVE_FG_WORLD_ICONS_TEST=1` lays twelve round marks into the world, to look at. With a folder in the place of 1 the icons go with the world for
  150 frames and not for 150, by turns, and the folder gets `icons.csv` (where the marks were, what the card found) and some generated pictures
  (`world_icons_seen.rs`).
* **Quicker controls** (`hold.rs`, `hold/`; off, `quicker_controls`, `XIAOHU_NATIVE_QUICKER_CONTROLS=1`): while we make pictures, a tick waits until the card's queue has drained to a
  target, on every card; where the frame limit binds (2x, past the screen's refresh) it is kept in step with the flips (`XIAOHU_NATIVE_LIMIT_AT_TICK=0`: not). It
  stands in the place of `lead.rs`, never beside it. **Anti-Lag 2** (`antilag.rs`; off, `XIAOHU_NATIVE_ANTILAG2=1`) is AMD's own; while it is on, this holds no
  tick. The figures in the log have `tick hold: ...` and `limit at the tick: ...`, and why a tick was the game's own (`hold/guard.rs`: cutscenes, menus, loads,
  other cameras, fades, and half a second behind the long ones).
* **Neural forecast** (`hold/forecast.rs`, `net.rs`, `learns.rs`; off, `neural_forecast`, `XIAOHU_NATIVE_NEURAL_FORECAST=1`; only with Quicker controls): a network
  of 14,382 weights (`forecast.bin`, 17 KB, Classic's file) says from the last frames when the card will be done with the frame of the coming tick. The tick goes by
  it only while it was nearer over the last frames (128 to 256) than the rule's sum, and no more uneven. Its weights were taught before, outside the game, on
  traces of Classic on one PC, and do not change; only a last layer of five weights learns how far it is off here, in memory, and forgets it at every load,
  cutscene and menu. Nothing is saved or sent. How it is made and checked: `tools/neural/forecast.md`. What it adds in this program is not measured yet; the log
  has how far both were off and for how many ticks it was used.

Both can be turned on and off while the game runs, to be held against each other in one run.

The programs of the second and third are `shaders/mvfg*.hlsl`, `world_icons.hlsl` and `screen.hlsl` with `MOVED`; `native/tools/frame-shaders/build.ps1` makes the
`.dxil` files of them, and with `-Check` says whether those in the tree are what the sources make.

## Frame Warp

`warp.rs`, for `frame_warp = on` (`XIAOHU_NATIVE_FRAME_WARP=1`), on cards that have DLSS. Right before a picture is shown it is turned to where the camera looks by
then. The player's own `nvngx_latewarp.dll`, version 310, does it; it is looked for where DLSS's libraries are.

* Whether the player looks through the camera is known from the game's own look function, whoever turns it: `mouselook.rs` watches it, or TrueKeys tells. While
  nobody looks nothing is turned.
* What the mouse and the right stick said after the engine read its camera comes from `xiaohu-native-input`'s `aim.rs`; `warp/foretell.rs` makes an angle of it. By
  how much a count of the mouse turns the camera is checked against the camera itself, and until that is known nothing is turned. The stick is read once a
  frame, while a frame's camera is noted as its lists are written, so between two cameras there are none, one or two readings: the stick's mean is over the
  time that was read. (Taken over the time between cameras, the turn jumped between nothing and all of it from picture to picture: up to a degree.)
* `frame_warp_reach` (`XIAOHU_NATIVE_FRAME_WARP_MAX_DEG`) is the most a picture is turned, 1.9 degrees if not set: from 2 on NVIDIA's library works another way, which can
  leave holes.
* `warp_edges.hlsl` lays 96 mirrored pixels around the picture, so that the strip a turn brings into view shows something.
* The interface and the panels are laid over it afterwards and stay where they are. At 3840x2160 with `XIAOHU_NATIVE_UI_PLANE_4K=0` the engine draws its interface into the picture: there it turns too.
* With DLSS frame generation the engine's picture is turned before the others are made from it, only about the eye, and `warp_field.hlsl` writes for DLSS where
  everything went. If DLSS refuses that, pictures of that size are not turned any more. Streamline is told the same. With FSR's nothing is turned.
  On an RTX 20 or 30 an add-on makes DLSS's pictures: it is not told (with one of them the pictures were full of squares), and with Streamline nothing is turned there.

`XIAOHU_NATIVE_FRAME_WARP_...`, for trying: `WITH_FG=0` (not with generated pictures), `FG_FIELD=0` (DLSS is not told; `1`: on an RTX 20 or 30 too), `EDGE_PAD=<0 to 256>`, `ORBIT` and `PITCH` (the
camera behind a person moves as it turns), `INPUT_DELAY_MS`, `TRACE=1` (every turn in the log). The log says `Frame Warp: turns the pictures now` at the
first one, and with the figures how many there were and how it stands. Nobody has yet seen the game run with it.

## Not done yet

* XeSS as the upscaler. Its frame generation is there; in the game it has been tried on one NVIDIA card (2x, no HDR), and on none of AMD's or Intel's.
* Frame generation through Streamline has not been seen in the game yet.
* Reflex is there, but only its parts are tested: nobody has yet seen the game run with it.
* What Xiaohu Native tells Ray Reconstruction besides: smudges of glass, colours before what is seen through.
* HDR has run on a player's PC (RX 9060 XT, 29 December 2026), but nobody has said yet how it looks: neither the world's brightness nor the interface's has been
  held against the console's.
