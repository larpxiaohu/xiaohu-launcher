# Troubleshooting, Exit Codes & Crash Address Self-Diagnosis

Use this guide to diagnose any startup error, exit code, or mid-game crash in seconds using the newest run log in `%LOCALAPPDATA%\victory\logs\` (`xiaohu-v3-*.log` or `victory-nvidia-*.log`; `logs\play.log` is written only on direct `bin\` runs without a launcher redirect) and `%LOCALAPPDATA%\victory\data\7952987A\crashes.log`. For a shorter plain-English guide, see [Help & Quick Fixes](help.md).

---

## 1. Quick Exit Code Lookup Table

| Exit Code (Decimal) | Hex Code | Meaning | Primary Fix |
|---|---|---|---|
| **`-2005270523`** | `0x887A0005` | `DXGI_ERROR_DEVICE_REMOVED` (GPU hung / driver reset) | **NVIDIA:** Double-click `Fix-NVIDIA-ShaderHeap.cmd`.<br>**All cards:** Update to 3.4.5+ and current GPU driver, try Series S in the launcher, or run `Raise-GPU-Timeout.cmd` on slower cards; delete `%LOCALAPPDATA%\victory\cache` if it repeats. |
| **`-1073741819`** | `0xC0000005` | Access Violation (most common during shader compile on **AMD RX 9060 XT / 9070 / 9070 XT**) | Both known crashes of AMD's shader compiler are already worked around in this program (nothing to download). Delete the shader cache folder `%LOCALAPPDATA%\victory\cache` and start again; if it still happens, run `REPORT.cmd` and send us its output (see 2.B). |
| **`-1073740791`** | `0xC0000409` | Abort | Check the last diagnostic in `play.log` or `crashes.log` first. If it says `(WaterTarget): no host copy of the texture; stopping`, follow section 2C. |
| **`-2147483645`** | `0x80000003` | Engine breakpoint / assertion (`int3`) | Check the `+0x...` offset in `%LOCALAPPDATA%\victory\data\7952987A\crashes.log` against **Section 3** below! (Usually missing `ttdb_graphics.ttpf` or custom `resolution` in `settings.ini`). |
| **`78`** | `0x4E` | The layer's own stop: `host device: no usable D3D12 device` (no adapter could be used at all; the reason is in brackets, e.g. no enhanced barriers), `host device: the D3D12 device was made, but ... failed` (a setup step: a queue, fence or event, with its HRESULT), or, only with `XIAOHU_REFUSE_UNSUPPORTED_GPU=1`, `host device: unsupported GPU` | No device: update the GPU driver, run on the discrete GPU, and keep the `D3D12\D3D12Core.dll` the package ships beside `victory.exe`. Under Wine/Proton the device comes from vkd3d-proton: keep it and the Vulkan driver current. A failed setup step is no missing feature: update the driver, and report it with the log if it repeats. When `XIAOHU_LOG` filters error-level events, the fatal refusal is printed directly to stderr rather than being dropped. |

---

## 2. Detailed Fixes for Common Errors

### A. `exit -2005270523` (`0x887A0005` / `0x887A0006` Device Removed)
- **On NVIDIA GPUs:** Almost always caused by NVIDIA's default **512 MiB shader heap** filling up once ~2,200+ ray-tracing/compute pipelines are loaded right after the loading screen.
  - **Fix:** Open **PowerShell as Administrator** in the extracted release folder and run one command:
    ```powershell
    .\target\release\victory.exe nv-profile --mb 2048
    ```
    *(Use `--mb 1024` on 8 GB cards.)* Verify it applied by running `.\target\release\victory.exe nv-profile`.
  - Make sure **Resizable BAR** is enabled in BIOS and Windows **Hardware-Accelerated GPU Scheduling (HAGS)** is on.
- **On AMD GPUs (e.g., RX 6700 XT / 6900 XT / 7000 / 9000):**
  - Launch with **Series S (Mode 3)** first (Series X mode allocates significantly larger heaps and ray-tracing pools).
  - Delete `%LOCALAPPDATA%\victory\cache` after updating drivers or `victory.exe`.
  - In `victory-settings.txt`, set `XIAOHU_STREAM_BUDGET=2500` (automatic on cards under 10 GB) to prevent VRAM eviction hangs during world entry.

### B. `exit -1073741819` (`0xC0000005`) on AMD RX 9060 XT / RX 9070 / RX 9070 XT
- **Cause:** AMD's `amdxc64.dll` shader compiler had two null-pointer crashes on RDNA 3/4 drivers:
  1. When a buffer's `getDimensions` size query shared a uniform heap handle with the buffer's loads.
  2. When compiling pixel shader `cad3ecfdcdcf2a7d` (breakable-glass alpha prepass).
- **Both are worked around in this program** (since v2.5; there is nothing to download or replace): the size query gets a handle of its own, and the breakable-glass prepass shader is left out on AMD cards (`XIAOHU_AMD_GLASS_PREPASS=1` keeps it, for tests).
- **If you still get this exit code:**
  1. Close the game and delete the shader cache folder `%LOCALAPPDATA%\victory\cache` (shaders translated by an older version stay in it otherwise and are handed to `amdxc64.dll` again). The next start builds it anew, which takes several minutes.
  2. Update the AMD graphics driver, then start with `Xiaohu-Launcher.cmd` again.
  3. If it crashes again, run **`REPORT.cmd`** (in the program's folder) right after the crash. It names the module that crashed and where. Open an issue on this project's GitHub page with that output, your card and your driver version: a crash of `amdxc64.dll` in a place we do not know yet needs exactly that to be worked around.
  4. For a test, one shader can be left out by its hash: `XIAOHU_LEAVE_OUT=<16-character hash>` in `victory-settings.txt` (the log names the shader that was being compiled).

### C. `exit -1073740791` (`(WaterTarget): no host copy of the texture; stopping`)
- **First check host-device initialization.** The final `WaterTarget` message means the CPU readback path has no usable host copy; by itself it does **not** prove VRAM exhaustion. Inspect the earlier startup lines in `play.log`:
  - `host device: no D3D12 device; command lists will not run` marks host-device initialization failure. Use the attached `error` field and the preceding adapter lines to distinguish missing enhanced-barrier support or interfaces (`D3D12_OPTIONS12.EnhancedBarriersSupported`, `ID3D12Device10`, or `ID3D12GraphicsCommandList7`), a failed `D3D12CreateDevice` call (the default-adapter fallback can report an earlier candidate's error), and command-queue or fence creation failing after adapter selection. If the error points to missing capabilities, verify that your GPU meets the D3D12 requirements and update its driver.
  - `Xiaohu host device: skipping adapter without enhanced barriers` or `Xiaohu host device: skipping adapter (D3D12CreateDevice failed)` only means that candidate adapter was rejected; check whether `Xiaohu host device: created on high-performance adapter` or `Xiaohu host device: created on default D3D12 adapter` appears afterward. `host device: no D3D12 device; command lists will not run` is the definitive host-initialization failure line.
- **If a host device was created successfully**, investigate why the texture/readback copy could not be made:
  - Scroll up above the final `ERROR` in `play.log` for a `WARN` line saying `no host texture`, which includes the creation error, resource description, and layout; include that line in bug reports.
  - **Laptops & desktop CPUs with an iGPU:** set `target\release\victory.exe` to **High Performance** in **Windows Settings > System > Display > Graphics** so Windows does not route it to integrated graphics.
  - **Tight VRAM on 6–8 GB GPUs:** use **Mode 7 (LOW SPEC)**, leave `XIAOHU_STREAM_BUDGET` unset (with `XIAOHU_AUTO_STREAM_BUDGET=1` on cards with less than 10 GiB of dedicated VRAM, automatic sizing picks the smaller of dedicated VRAM and the process's current card budget, less 4096 MB, never below 2400 MB) or set `XIAOHU_STREAM_BUDGET=2500` in `victory-settings.txt` (consistent with section 2A; never pin below the automatic value, which starves streaming and can crash at `+0x2279daa`, section 3; on 6 GB cards lower **Texture Detail** in `F1` / `F10` instead), and close VRAM-heavy background apps (web browsers, Wallpaper Engine, hardware-accelerated overlays).
  - **Windows commit pressure:** press `Win+R`, run `SystemPropertiesPerformance.exe`, then open **Advanced > Virtual memory** and choose **System managed size** on an SSD with free space.

### D. `Error: no replacement shaders: none of these folders exists`
- **Cause:** You ran `victory.exe` outside the Xiaohu runtime folder (or compiled from source and ran `target\release\victory.exe` directly without `XIAOHU_SHADER_REPLACE`).
- **Fix:** Extract the whole release ZIP. Check for `target\shader-replace\`, then open `Xiaohu-Launcher.cmd`.

### E. Command Prompt Opens and Closes Immediately
- Check the game path in **This PC → Game Folder → Browse**. Select `game_scarlett_master.exe`.
- To read a startup error, run `PLAY_FRAMEGEN.cmd` from an open Command Prompt in the release folder.

---

## 3. Diagnosing `exit -2147483645` (`0x80000003`) by Exact Crash Offset

Whenever the game exits with **`-2147483645`**, open **`%LOCALAPPDATA%\victory\data\7952987A\crashes.log`** in Notepad and look at `#0` at the end of the file:
```text
xiaohu: unhandled exception 0x80000003 at xiaohu-image-b99f876b74d4a77f.dll+0x3e42541
```
Match the **`+0x...`** offset after `dll` to the table below:

### `+0x3e42541` — Crashes a Few Seconds After the Title Screen
- **Registers:** `rcx = 0x1f31873945e`, `rsi = 0xf98c39ca2f0cd62a`, `rdi = 0x29db39a8e9fc1f17`
- **Exact Cause:** Your game folder is missing **`data\ttdb\graphics\ttdb_graphics.ttpf`** (exact size **`34,411,776` bytes**). Certain repacks/downloads only have `ttdb_peds.ttpf`, `ttdb_props.ttpf`, and `textures_loose.ttpf` inside `data\ttdb\` with no `graphics\` subfolder. When the game looks up a graphics texture database key while entering the world, it hits this exact breakpoint.
- **Fix:** Check `<game_dir>\data\ttdb\graphics\ttdb_graphics.ttpf`. Restore/recheck that file from a complete game package, and verify `game_dir.txt` points to the complete game directory.

### `+0x3e425da` — Crashes After a Long Session or as a Mission Changes the Area
- **Exact Cause:** The title keeps what its streaming knows of each texture in a pool of 40,000 records and stops itself when the pool is empty. xiaohu has it made for 60,000 (`XIAOHU_TEXTURE_ROOM`, on by default; `play.log`: `texture records: the title's pool holds 60000 instead of 40000`).
- **Fix:** Start again from the last save. If the line above is missing from `play.log`, remove `XIAOHU_TEXTURE_ROOM=0` from your settings; if it is there and the crash came all the same, add your zip-logs to a report.

### `+0xfa05d` / `+0xf9f58` — Crashes After a Very Long Session
- **Exact Cause:** The title keeps the constants and texture tables of all materials in one pool of 18 MiB, and its allocator does not check that it found room. With none left it writes or reads far outside its own list.
- **Fix:** Start again from the last save. If it comes again, set `XIAOHU_MATERIAL_POOL_MIB=64` (46 MB more of memory and of card memory) and add your zip-logs to a report: `play.log` has lines `material pool: ... in use, the most so far`.

### `+0x247af2d` — Crashes Immediately at Startup (`System Init, Frame 0`) After Changing Resolution
- **Exact Cause:** On older builds, changing `resolution` away from the console preset's native output size (`3840x2160` in Series X, `1920x1080` in Series S) asserted the UI render-target pool check at `+0x247af2d`. Current builds automatically patch the retail UI pool (`+0x247AD4A` / `+0x247AD45`) for supported presets (`2560x1440`, `1920x1080`, `1664x936`, `1280x720`, plus `3440x1440` and `5120x1440`) and for `3840x2160` when it is chosen on Series X, so this error now only triggers on older versions or unsupported custom dimensions.
- **Fix:**
  1. Update to a recent build that supports `2560x1440` / `1440p`, `1920x1080` / `1080p`, `1664x936` / `936p`, and `1280x720` / `720p` on Series X, or delete `resolution = ...` from `%LOCALAPPDATA%\victory\data\7952987A\settings.ini` to reset to console default. Without a chosen resolution the title starts with its own unpatched pool.
  2. You can also keep output resolution higher and lower **`Upscaler Scale`** in the `F10` menu (`Quality` / `Balanced` / `Performance`) to reduce internal rendering load.
  3. For **21:9 / 32:9 Ultrawide**, use `resolution = 3440x1440` or `5120x1440` (or [VI-Ultrawide](https://github.com/outcome/VI-Ultrawide)).

### `+0x2473e88` — Crashes Seconds After the First Frame, at a High Render Size
- **Registers:** `rcx = 0x80000000`, `rax` above it (for example `0x975d0000`)
- **Exact Cause:** The title's render-target alias pool is full: the render targets it needs at one step (`rax`) are more than the pool xiaohu gives it (`rcx`, 2 GiB in v1.3.0 and v1.3.1-rc.2). Seen on Series X at `3840x2160` with `upscaler_mode = native` and every `[untested]` quality option at `ultra`.
- **Fix:** Fixed on the v1.3.1 release line from v1.3.1-rc.3: the pool is now as large as the title can count (4 GiB less 64 KiB; addresses only, no memory). On an older build, lower the render size (`upscaler_mode = quality` or `balanced`) or set the `[untested]` quality options in `settings.ini` back to `default`.

### Green/Red Fringes Along Water Edges or Colored Blocks in Focus (≤12 GB Cards)
- **Cause:** On cards whose DXGI local budget is under 12 GiB (or when the 12 GB profile is active), xiaohu automatically enables shared memory for the render-target alias pool (`XIAOHU_ALIAS_SHARE` / `VICTORY_ALIAS_SHARE`) to save ~1–1.5 GiB of VRAM. Discarded render targets read or partially written by shaders could sample leftover data from other pool members, causing green/red fringes along water/object edges or green/yellow blocks in Focus on Series S. Such targets are now given zeros first.
- **Workaround:** If such artifacts still appear, set `XIAOHU_ALIAS_SHARE=0` (or `VICTORY_ALIAS_SHARE=0`) to give each alias-pool target its own backing memory.

### `+0x2219650` — Crashes During Boot Screens on Series S
- **Registers:** `rdx = rdi = 0x882000`, `r8 = rsi = 0x10000`
- **Exact Cause:** Series S mode does not support native `1920x1080` DLAA (`upscaler_scale = 1.0`): the title has no room for render targets of that size. Up to version 3.5.2 the same was asked of it with the Upscaler off at an output of another shape (1920x1200, 2560x1600, 3440x1440); now two thirds are rendered there (`XIAOHU_SERIES_S_SCENE_GUARD`).
- **Fix:** Open `%LOCALAPPDATA%\victory\data\7952987A\settings.ini` and change `upscaler_scale` to `quality` (`0.67`) or `performance` (`0.5`), or select Mode 1 (Series X) in the launcher.

### `+0x2237178` or `+0x2237320` — Crashes Within 1 Second (`System Init, Frame 0`)
- **Exact Cause:** Package mount failure — `appdata0.rpf` is missing, corrupted, renamed (e.g. `appdata0 (1).rpf`), or `game_scarlett_master.exe` is in a parent folder above the `.rpf` files.
- **Fix:** Keep `game_scarlett_master.exe` in the exact same directory as `appdata0.rpf` and the other `.rpf` archives, and select the executable again in **This PC → Game Folder → Browse**.

### `+0x1ce6e13` or `+0x29defb1` — Crashes During Boot or 1–4 Minutes Into Loading Screen
- **Exact Cause:** Truncated or zero-filled `.rpf` files (often `pack\story000_restofworld\story000_restofworld.rpf` or `levels.rpf` from a paused/resumed torrent download that still shows the right file size).
- **Fix:** Run a **Force Recheck** in your torrent client on the game folder to repair corrupted blocks.

### `+0x4dcbc9d` — Crashes About 15 Seconds After Launch (`Frame: 82`)
- **Registers:** `rax = 0x17fb0`, `rbx = 0x50`, `rsi = r8 = 0x6c0`
- **Exact Cause:** The game could not set up your default playback device (it uses Windows spatial audio, `ISpatialAudioClient`, on it) and went on without an audio output. In that mode its audio mix takes the audio stream lock and returns without giving it back (a bug in the game that a console never reaches). The audio thread then waits on that lock forever, nothing empties the effect command buffers the game fills every tick, and the game breaks when one is full.
- **Fix:** Fixed in xiaohu: the game's early return now goes through its own unlocking exit so the game keeps running, and Xiaohu also retries with stereo and falls back automatically to another working physical output (headphones/headset, then speakers) when the default device rejects `ISpatialAudioClient` (common with virtual audio routers). If no output works, the game runs without sound and logs `audio: the title found no audio output it could use`. To restore sound, set your real headphones or speakers as the Windows default playback device and restart; if it still fails, set **Settings → System → Sound → your device → Spatial sound → Windows Sonic for Headphones** once (then back to **Off** if you like) and restart.

### `+0x27efbe` — A Job Whose Object Is Gone
- **Exact Cause:** A worker of the title came to a job whose object was destroyed while the job was queued, and called a method through memory that was used for something else by then. xiaohu leaves such jobs out (`XIAOHU_STALE_JOB_GUARD`, on by default; `play.log`: `stale jobs: 1 so far left out`); one whose object goes in the last moment can still end the run.
- **Fix:** Start again from the last save. If `XIAOHU_STALE_JOB_GUARD=0` is in your settings, remove it; if it is not, report the crash with `xiaohu zip-logs`.

### `+0x4aad563` or `+0x4bebb60` — A Vehicle That Is Not Finished
- **Registers:** at `+0x4aad563` `rax = r14 = 0`, `r15 = 0x40` (read of `0x8`); at `+0x4bebb60` `rax = 0` (read of `0x650`)
- **Exact Cause:** A script of the game looked for a vehicle near a place. The game gives its vehicles and people their parts by need, while they already stand there, and its test of a vehicle reads through some of these parts without a look whether they are there: the vehicle's seats (the first address), and what steers a person who sits in it (the second). Seen in our own test scenes only, seconds after the world appeared; the game's scripts use the same test. xiaohu passes such a vehicle over (`XIAOHU_BARE_VEHICLE_GUARD`, on by default; `play.log`: `bare vehicle: a script asked for a vehicle`).
- **Fix:** Start again from the last save. If `XIAOHU_BARE_VEHICLE_GUARD=0` is in your settings, remove it; if it is not, report the crash with `xiaohu zip-logs`.

### `xiaohu-image-....dll+0x3de....` — Script Read of an Address Below `0x10000`
- **What it looks like:** `crashes.log` has an unhandled exception `0xc0000005` at `xiaohu-image-b99f876b74d4a77f.dll+0x3de....` with `read 0x2c`, `read 0x8` or another small number, and `+0x3de2054` as the next frame. It comes while a save, a mission or a chapter loads, or shortly after.
- **Exact Cause:** A script of the game reads through the address of something that is not there yet, or no longer: a character, a vehicle, an entry of a list.
- **Fix:** With `XIAOHU_EMPTY_READS=1` (off by default: a mission could then stay stuck, so save in another slot) the script gets a 0 for it, as if that memory were empty, and the game goes on (`play.log` logs `empty reads:`). If a mission step does not advance after that line, load the last save. If it still crashes there, `XIAOHU_EMPTY_READS=0` is set, or the script wrote, copied a block, or called through the null address (left alone to avoid corrupting state); attach `xiaohu zip-logs` to a report.

### `+0x8f67e7` — Crashes After Minutes of Play (Frame Batch Pool Empty)
- **Registers:** `eax = 0x1fffe` (the low half of `rax`), `rsi = 0xffffffff00000000`, the batch's kind in `r8`
- **Exact Cause:** Each parallel batch of the game's job system takes one of a small fixed pool of contexts (three on the Series S profile) and gives it back when its jobs are done. A batch that finds none free breaks the game at once instead of waiting. On the console that never happens; during a hitch the pool can be briefly empty even though a context comes back a few milliseconds later. Not a memory or VRAM problem.
- **Fix:** Fixed in xiaohu: the game's breakpoint is caught, the batch waits for a context to come back (up to 5 seconds) and then takes it. It is installed wherever the title's code matches the table byte for byte: the handler acts on that one breakpoint with the pool reading empty, and every other exception goes on to the search untouched, so a debugger's own breakpoint elsewhere still reaches it. A background thread summarizes the catches in the runtime log: `frame batch pool: N empty takes recovered since the last report, longest recovered wait observed since start M ms` (the count is per report, the longest wait is the largest since the game started). If it still crashes here, either no context came back within 5 seconds, or the break came by another path to the same `int3` (another register pattern, for example `rsi` zero), which xiaohu leaves alone. A timeout is summarized as `frame batch pool: N empty takes timed out after 5000 ms`, but the game can end before the reporter writes that line, so its absence does not tell the two cases apart. If the reporter could not start, the log says `reporting thread not started`.

### `+0xc32642` — No Room for One More Thing of the World
- **Exact Cause:** The game makes copies of things of the world in a pool with a fixed number of slots, and stops itself when none is free.
- **Fix:** Handled automatically: the copy is left out and the game goes on (`full pool: no room for a copy ...` in the log). If `XIAOHU_FULL_POOL_GUARD=0` is in your settings, remove it.

### `+0x2279daa` — Crashes Shortly After the World Appears or at a Scripted Streaming Wait (6–8 GB GPUs)
- **Seen on:** 6 GB and 8 GB cards (e.g. RTX 3050 6 GB Laptop), or with the streaming budget lowered well below the title's (one report also used Series X on an 8 GB card).
- **Exact Cause:** The title's own streaming deadlock check (`xmem_stream_pressure_frame_update_q`). The game is paused for a scripted prestream or blocking load while its stream pool (`g_mem_stream_pool_used`) is pinned at `g_mem_stream_pool_budget` with zero evictable objects for 3+ stalled frames, and the title breaks. The pool is full because its budget is far below what the title is sized for (~3,977 MB on Series S, ~6,000 MB on Series X; Series S's non-evictable working set is ~2,130–2,180 MB). With `XIAOHU_AUTO_STREAM_BUDGET=1` on cards with less than 10 GiB of dedicated VRAM, xiaohu lowers it automatically to the card's memory less 4096 MB, never below 2400 MB, and a low manual `stream_budget` (or `XIAOHU_STREAM_BUDGET=1500`) can lower it further.
- **On cards of less than 8704 MB (4, 6 and 8 GB) and on graphics built into the processor** xiaohu catches this stop: it raises the pool's budget by 128 MB at a time, at most to the title's own, and lets the game go on (`XIAOHU_STREAM_RESCUE`). The log then has `the title waited for streaming with its pool full`. A crash here on such a card means the budget was at the title's own already. On cards of less than 7000 MB and on built-in graphics it does the same where the picture stays black for two seconds with every load refused; on an 8 GB card `XIAOHU_STREAM_RESCUE=1` turns that on too.
- **What helps (likely, not certain):**
  1. Remove any low manual `XIAOHU_STREAM_BUDGET` from `victory-settings.txt` (or raise it to `XIAOHU_STREAM_BUDGET=2500`) before launching **`PLAY_FRAMEGEN.cmd`** on 6 GB cards so the pool stays above the title's working set.
  2. On 6–8 GB cards keep **Ray Tracing OFF**, use **Series S** (Mode 7), and lower **Texture Detail** (`1 level down` or `2 levels down`) in `F1` / `F10` to save VRAM, rather than lowering `XIAOHU_STREAM_BUDGET`.
  3. If it still happens and the card has room (the `card memory` line in the log shows its use below its budget), raise `XIAOHU_STREAM_BUDGET` a few hundred MB above the automatic value at a time.
  4. On 16 GB RAM PCs, give Windows a page file of 16 GB or more on an SSD (one report was nearly out of commit at the crash).

### `+0x2215c35` or `+0x23cf683` — Freeze for 30 Seconds Followed by Crash
- **Exact Cause:** The title's 30-second hang watchdog fired because the main loop stalled (usually heavy first-time shader compilation or disk I/O stall).
- **Fix:** Simply relaunch — already-compiled pipeline blobs in `%LOCALAPPDATA%\victory\cache` are kept, so the next start picks up right where it left off.
- **Is this start rebuilding the pipelines?** While the game is held at its menu the runtime log says `pipelines: warm start reusing N blobs, K made without (cold rebuild|warm reuse|manifest skip); S already on disk and skipped` (at the first drain, and every 30 s while a long rebuild runs). `N` counts only pipelines loaded from a blob; `S` counts entries found on disk and skipped without loading. `(cold rebuild)` after an update means the blobs are made once again: let it finish and do not delete `%LOCALAPPDATA%\victory\cache`; the next start is short. `(warm reuse)` means at least a quarter came from blobs; `(manifest skip)` means every listed pipeline was already on disk and nothing had to be made.
- **What the pipeline counter at the top shows:** the progress total counts queued work. **Loaded** means the driver accepted a cached blob. **Skipped** means a graphics cache entry was already on disk, so creation can wait until first use. **New** counts successful creations without a cached blob. These counters are sampled independently and may differ from the progress total. A large total with zero new creations is consistent with cache reuse. First use can still hitch.

---

## 4. Visual, Audio & Input Quirks

- **Controller / Keyboard / Mouse Doesn't Respond at Title Screen:**
  - Wait a moment for startup shader warmup: input can be held briefly while the startup list is queued (or until compilation finishes on builds without early menu unlock).
  - If a controller still doesn't respond afterward, close **Steam** (Steam Input hijacks controllers) and **DS4Windows** (not needed — DualSense & DS4 work natively in `victory.exe`).
- **1440p Monitor Shows a White Picture When Pressing `Alt+Enter` in Series X:**
  - Known quirk when stretching a `3840x2160` Series X swapchain via `Alt+Enter` on certain `2560x1440` displays (opening the pause menu temporarily restores it).
  - **Workaround:** Play in the normal window (Windows DWM scales it cleanly without white-out), use a third-party borderless window utility (e.g. Borderless Gaming), or choose a Series S mode in the launcher.
- **Missing Voices / Audio During Phone Calls:**
  - **Fixed in this program since v2.5** — ported full `DECODE_CONVERT_OPUS` and `CONVERT_PCM` sample-rate conversion (`xapu.dll`) along with XMA2 overlap-buffer carry/resume (`acphal.dll` / `xiaohu-formats`). Extract the latest release ZIP into its own folder.
  - *(Note: if the caller icon or subtitles shimmer/flicker while FSR Frame Generation is enabled, try toggling **Frame Generation: Off** in `F1` / `F10`.)*
- **Windows Defender Flagging `victory.exe` / `xiaohu.zip`:**
  - False positive: `victory.exe` is an unsigned Rust compatibility layer that maps and patches an Xbox PE executable in memory, which triggers generic heuristic detections. Full GPL-3.0 source is in this repository if you prefer to audit and run `cargo build --release -p xiaohu` yourself.
- **GTX 10-Series (Pascal, e.g., GTX 1080 Ti) / Older GPUs Without Mesh Shaders or Enhanced Barriers:**
  - Hardware ray tracing (`DXR`) is off by default on non-RTX 50 cards and is not required to start. What blocks startup (exit code `78`) is missing D3D12 Enhanced Barriers (`D3D12_OPTIONS12.EnhancedBarriersSupported`). GPUs without mesh shaders (GTX 10 and older, RX 5000 and older) are not supported: the launcher and the log warn, and most of the world stays undrawn (`XIAOHU_REFUSE_UNSUPPORTED_GPU=1` refuses the start instead). GPUs lacking only `SV_Barycentrics` use automatic emulation (`XIAOHU_EMULATE_BARYCENTRICS`) in pipelines with a vertex shader; a pipeline with a mesh shader whose pixel shader reads barycentrics is still refused there.
- **Windows Warns About Low Commit Headroom During Play:**
  - If `play.log` (or `xiaohu-v3-*.log`) says `Windows commit headroom fell below 4 GiB` or `Windows commit headroom is low`, Xiaohu has stopped retaining additional drawn pipelines and quad mask variants because Windows is close to its system-wide commit limit. Run **`REPORT.cmd`** to see the processes using the most commit memory (their names stand below the report, in its window alone), or open Task Manager → **Performance → Memory** and compare the two **Committed** numbers (in use / limit). Under **Details**, right-click a column heading, choose **Select columns → Commit size**, then sort that column largest first. Compare readings over time to see which process is growing.
  - After a crash, check **Event Viewer → Windows Logs → System** around the warning. Convert timestamps ending in `Z` in the log from UTC to Event Viewer's local time. If Windows recorded **Resource-Exhaustion-Detector** event **2004**, its message names the largest consumers at that moment (for example, a background or peripheral utility can commit tens of GB alongside Xiaohu). Check for a growing background process before changing the page file.
- **Pipelines That Were Compiled Before Hitch on First Use Again (Suspect Warm Manifest):**
  - Startup skips pipelines whose compiled blob is already on disk using per-identity `warm-map-<16hex>.bin` files (up to 16 retained, with read fallback from legacy `warm-map.bin`) under `cache\pipelines\` (or `XIAOHU_PIPELINE_CACHE_DIR`). Each build, driver, static sampler table, view heap limit, or replacement shader identity keeps its own file. If you suspect stale entries, close the game and delete just the `warm-map*.bin` files (or run with `XIAOHU_WARM_MANIFEST=0`); do not delete the rest of `cache\`.
- **Linux / Proton (`vkd3d-proton`):**
  - Xiaohu is made for Windows 10/11 x64 and also starts under Proton, without the launcher. Not tested by us: [Linux and Steam Deck](linux.md) says what to install and set.

---

## 5. How to Report a Bug Properly (`xiaohu zip-logs`)

If your issue isn't solved above, bundle your logs with the following steps. Your name, your PC's name, e-mail addresses, serial numbers and what lies below your user folder are taken out of every text. Look through it before sharing all the same.

1. Open **PowerShell** in the extracted release folder and run:
   ```powershell
   .\target\release\victory.exe zip-logs
   ```
2. Find the generated `xiaohu-v3-logs-<timestamp>.zip` inside **`%LOCALAPPDATA%\victory\logs\`** (or **`Xiaohu\logs\`**).
3. Open a new issue on this project's GitHub page (the **Issues** tab) and attach:
   - The `xiaohu-v3-logs-*.zip` file (or run `REPORT.cmd` for a short redacted summary)
   - Your **GPU model + VRAM**, **driver version**, **CPU**, and **RAM** (builds that print the header below already have them in the log)
   - Which launcher mode you used (e.g. Series S vs Series X)

The play launchers (`Xiaohu-Launcher.cmd`, `PLAY_FRAMEGEN.cmd`, `PLAY_16GB.cmd`) run `victory.exe zip-logs` automatically when the game ends with a code other than `0`, and print the zip's path before the window closes.

**What the zip holds:** every `*.log` and `*.txt` of this program in `%LOCALAPPDATA%\victory\logs\`, `logs\`, and `bin\logs\`, `victory-settings.txt`, `options.ini`, `BUILD.txt`, `controls.ini`, each title's `crashes.log` and `settings.ini`, `stalls.log` and the two marker files of a lost graphics card (`device-removed.marker`, `gpu-hang-seen.marker`) from the data folder, and the text files beside the compiled pipelines (`static-samplers.txt`, `quad-pipelines.txt`, `drawn-pipelines.txt`, `compiling.txt`, `compile-crashes.txt`, `warm-bad.txt`, under `cache/pipelines/` in the zip). Compiled pipelines, saves and Aftermath dumps are not included.

### What the first lines of `victory-nvidia-*.log` say

Each run starts its stdout log with which build this is and what it runs on, so a report can be read without asking:

```
xiaohu         build v3.1.5 (release line not named by the build), commit 0123456789ab
exe            victory.exe 41234432 bytes, SHA-256 <64 hex digits>
os             Windows 10.0 build 26100
cpu            AMD Ryzen 7 7800X3D 8-Core Processor, 16 logical processors
memory         32768 MB of RAM; commit limit 40960 MB (RAM and page file)
launch         --console series-s --execute; XIAOHU_CONTROLS=mnk XIAOHU_DATA_DIR=<path> ...
```

- `xiaohu`: the release the program was built as. If it is not the version you meant to install, an older copy is being started.
- `exe`: compare the SHA-256 with the release's file to rule out a damaged or modified `victory.exe`.
- `os`: under Wine or Proton it names Wine's version and the host's kernel.
- `launch`: the run options and every `XIAOHU_*` / `VICTORY_*` variable set. A variable whose value is a path is listed by name only.
- `gpu` follows a few lines later, once the D3D12 device is made: the card's name, vendor and device id, driver version, its memory and the budget Windows gives the game.

No computer name, account name or serial number is written.

### "does not translate" lines

`shader: 29 of the title's 29 compute programs without a DXIL part did not translate ... (known, harmless, see #81)` is expected on every run that translates shaders and is not a crash cause. A `WARN ... shader: does not translate` line with a `hash=` is a different program: include it in a report.
