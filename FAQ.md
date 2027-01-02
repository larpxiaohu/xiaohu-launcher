# Did you know? Eleven things players ask for that are already there

For version 4.1.2 and newer. Where something needs a newer version, it says so. The longer, more technical answers are in [docs/faq.md](docs/faq.md); if something goes wrong, start with [docs/help.md](docs/help.md).

**Native** is the main engine. The old **Classic** engine is no longer developed and lives under **Settings -> Show the old Classic engine** as a fallback. The settings menu in the game opens with **F1**; its search (`/`) finds every setting by name.

**Since 4.3.1 the launcher looks different.** Where this page names one of its old pages (**Play** with the modes, **This PC**, **Settings**), you find that page under **Settings > Advanced**; the search there knows the old names too. Your saves and the game folder are under **Settings** as well. The launcher as it was opens under **Settings > Advanced > The old launcher**.

### 1. Can I choose how sharp or how fast the picture is?
Yes, with the **render scale**. It says how large the game draws each frame before DLSS or FSR makes it full size: less is faster, more is sharper. You find it on the launcher's **Play** page and in the game under **F1 → Picture**. If you have chosen an upscaler quality in the settings, Native uses that one and not the value on the Play page; the launcher tells you when this is so.

### 2. Can I save my settings under a name and switch between them?
Yes: **F1 → Picture → My profiles**, up to 10 of them, for example one for playing and one for screenshots. Your keys, your controller, the camera and your saves are not part of a profile. A few settings count only after a restart; the menu says which.

### 3. How do I get 60 fps?
With a GeForce RTX card (or as a beta on Radeon RX 6000, 7000 and 9000), turn on **"60 fps"**: in the launcher under **Settings > Advanced** (or type "60 fps" into the search there), or in the game under **F1 → Picture → 60 fps**. It counts from the next start. The game then draws a smaller picture, which DLSS or FSR makes full size, and simpler far things, as much as your card needs to come near 60 real frames a second in the city by day. That is an aim and no promise: heavy places and smaller cards stay below. The picture gets a little softer. On cards with 8 GB, most RTX 20 and 30 and every Radeon it also turns ray tracing off. The row in F1 says what it changes on your PC and whether 60 can be expected; from 4.3.1 on the launcher says so too, beside the setting. Also from 4.3.1 on: if you change one of those settings yourself while it is on (ray tracing, say), your choice wins from then on; only on a Radeon ray tracing stays off until "60 fps" is off. Turning it off brings everything back as it was.

New in 4.3.1 (updated in 4.3.3): **"Extra fps"**, right below "60 fps" in F1 and in the launcher's settings. It gives up a little of the picture, in two steps: **Faster** is a little softer where things move, **Fastest** is softer as a whole, and small and far things appear later. Since 4.3.3, **Faster** is on by itself on NVIDIA cards (not with the presets Very high, Max, Like a PS5 Pro, Photographic or More detail far away) and off by itself on Radeon and Intel; **Fastest** stays opt-in. Set the row to **Off** to have the picture as before; a change counts from the next start. You can have both on.

### 4. I have a 60 Hz screen, and the game feels slow. Why?
Probably because of frame generation. With 2x on a 60 Hz screen, only 30 of the 60 frames are real: it looks smooth, but the controls answer late. Turn it off under **F1 → Frame generation** and compare. Frame generation is worth more on screens with 120 Hz and up.

### 5. Is there frame generation for my card?
Yes, for every card the game runs on. Choose the kind under **F1 → Frame generation**:

| Kind | Cards | Frames | What you need |
| --- | --- | --- | --- |
| NVIDIA DLSS | RTX 40 and 50 | 2x, on RTX 50 more | `Get-NVIDIA-DLSS.cmd`, once |
| AMD FSR | any | 2x | `Get-AMD-FSR.cmd`, once |
| Intel XeSS | any | 2x | nothing by hand: the launcher asks at PLAY and fetches Intel's files, once |
| MVFG, our own | any | 2x to 6x | nothing |

DLSS or FSR must be on as the upscaler. MVFG can still tear people who move fast and draw thin lines on roads at night; if you see that, choose another kind.

### 6. Where is XeSS frame generation?
In the launcher's settings choose **Intel XeSS (2x)** under **Frame Generator**, turn frame generation on, and press **PLAY**. The launcher asks once and fetches Intel's two files from Intel's own page (about 77 MB); nothing of Intel's comes with Xiaohu. It adds one picture between every two the game draws, so the screen shows twice as many. It works on NVIDIA and AMD cards too: it is meant for RTX 20 and 30, older Radeons and Intel cards, which have no frame generation of their maker's that fits. `Get-Intel-XeSS.cmd` in the Xiaohu folder fetches the same files by hand.

### 7. I imported a save, but the old one still shows. Where are my saves?
Open the launcher's **Saves** page to import a folder or a zip; it always backs up your current saves first. If you still have older saves in the retired Classic engine and want to bring them over, turn on **Show the old Classic engine** in **Settings**, choose **Native** on the **Play** page, and press **"Copy my Classic saves again"** (your previous saves are put aside, not deleted).

### 8. I have a card with 8 GB. What should I set?
At 1440p, leave **ray tracing** and **frame generation** off: once the card's memory is full, the game gets much slower. If that is not enough, lower the texture setting one step under **F1 → Picture**, or play at 1080p. Mode 7 (LOW SPEC) in the launcher is a good start: it plays at 1080p, but with frame generation on, so turn that off if the card's memory still runs full. Closing the browser and other programs that use the card helps as well.

### 9. Why do I lose frames with Ray Reconstruction, and why do lamps twinkle?
Ray Reconstruction makes ray-traced reflections cleaner, but it costs time: on an RTX 4070 at 1440p about 4 ms a frame (51 instead of 64 fps at DLSS Quality; 58 fps at DLSS Balanced). Two players also saw bright dots twinkle in the reflections of lamps. With Ray Reconstruction off the dots were gone, but reflections were noisier. We are working on it. After changing it, restart the game.

### 10. My keyboard has no numpad — how do I fly planes and helicopters?
Open **F1 → Controls → Fly planes and helicopters with** and switch it from **Numpad** to **Arrow keys** (takes effect at once, no restart). **Up / Down / Left / Right** then pitch and roll in helicopters and planes while the numpad keeps working too, and on-screen prompts show the arrow keys. The arrows' D-pad jobs (radio, lights, and so on) rest only while flying as driver; passenger seats, menus, and the phone are untouched. Your own arrow lines in `[plane]` or `[heli]` in `truekeys.ini` still win. (If you switched to Xiaohu Native's own controls instead of TrueKeys, flying already works without a numpad using **Shift / Ctrl** and **A / D**, or any keys you choose under Keybindings.)

### 11. NVIDIA card, and the game crashes right after the loading screen?
NVIDIA's driver sets aside only 512 MB for shaders, and this game can need more (the error is often `0x887A0005`). In the launcher, open **This PC** and press **"Fix Shader Heap"**, or run `Fix-NVIDIA-ShaderHeap.cmd`. Windows asks for administrator rights. Once is usually enough. You do not need NVIDIA Profile Inspector, unless the tool itself tells you so.

---

**Something else is wrong?** Play until it happens, then run `REPORT.cmd` in the Xiaohu folder and send us the text, together with one sentence on what you saw. It contains no user name, no computer name and no folder names of yours.
