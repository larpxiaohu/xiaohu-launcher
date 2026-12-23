# Setup, Quick Start & Save Migration Guide

> **Important:** This repository contains **only** the open-source `victory.exe` compatibility layer (`GPL-3.0-or-later`). It contains **no** game files, assets, or proprietary SDK DLLs.

---

## 1. Install the release

1. Download the Xiaohu ZIP from GitHub Releases. Right-click it and choose **Extract All**. Give the release its own folder.
2. Open the extracted folder and double-click **`Xiaohu-Launcher.cmd`**.
3. In **This PC → Game Folder → Browse**, select **`game_scarlett_master.exe`** in your unpacked game folder. Keep the game's `.rpf` archives and `data` folder beside that file. The launcher saves the folder path in `game_dir.txt`.

> [!IMPORTANT]
> The ZIP already includes `target\release\victory.exe`. You never need to download or copy it separately. Start the game from the launcher. A manual game start requires `--direct` by default.

Key files in the extracted folder:

```text
Xiaohu-Launcher.cmd
PLAY_FRAMEGEN.cmd
PLAY_16GB.cmd
REPORT.cmd
Fix-NVIDIA-ShaderHeap.cmd
Get-NVIDIA-DLSS.cmd
Get-AMD-FSR.cmd
scripts\
target\
    release\victory.exe
    shader-replace\
```

## 2. First launch

On NVIDIA cards, double-click `Fix-NVIDIA-ShaderHeap.cmd` to set the driver shader heap to 2048 MiB. Accept the administrator prompt. To check the current setting, open PowerShell in the extracted folder and run `.\target\release\victory.exe nv-profile`.

If Windows selects your integrated GPU, open **Settings → System → Display → Graphics**. Add `target\release\victory.exe` as a desktop app and select **High performance**.

| GPU VRAM | Console profile | Recommended `options.ini` | Recommended `F10` Menu Settings |
|---|---|---|---|
| **16–32 GB** (RTX 4080/4090/5070 Ti/5080/5090, RX 7900/9070 XT) | Series X | `stream_budget = default` | DLSS/FSR Quality, Frame Gen 2x–4x, Reflex On |
| **12 GB** (RTX 3060 12GB, 4070, 5070, RX 6700 XT / 9060 XT) | Series S *(or Series X w/ budget)* | `stream_budget = 3000` (if Series X) | DLSS/FSR Quality or Balanced, Frame Gen 2x |
| **8–10 GB** (RTX 3070, 3070 Ti, 3080 10GB, 4060 Ti 8GB) | **Series S** | `stream_budget = 2500` (8 GB cards: auto `2500` if unset; 10 GB cards untouched unless set) | DLSS Quality or Balanced, Frame Gen 2x, Texture Detail Default/-1 |
| **6 GB** (RTX 2060, 3060 Laptop, 4050 Laptop — *tight!*) | **Series S** | `stream_budget = 2500` (with `XIAOHU_AUTO_STREAM_BUDGET=1`: auto floor `2400`; below about 2200 the game misses roads and faces and may crash) | DLSS Performance, Texture Detail -2, close browsers/overlays |

In the launcher, select **Mode 3** and click **Play**. **Mode 7 (LOW SPEC)** uses less texture memory on 8 GB graphics cards. **Mode 16** lowers memory use on PCs with 16 GB of system RAM.

### First launch — Wait for Shader Precompilation at Startup!
On first launch (or after clearing `%LOCALAPPDATA%\victory\cache`), **all keyboard, mouse, and controller input is intentionally held** until the pipeline compilation counter at the top of the window reaches 100%. Once `play.log` prints:
```text
pipelines: every queued one is made, the title gets its input
```
your controller, keyboard, and mouse will immediately work!

---

## 3. Updating GPU Drivers or `victory.exe` (Clearing Shader Cache)

Whenever you:
- Update your **NVIDIA or AMD GPU driver**, OR
- Update `victory.exe` to a version with shader translator fixes (such as the **AMD `amdxc64` crash fix**),

**delete the `%LOCALAPPDATA%\victory\cache` folder** before launching! Old cached DXIL/pipeline blobs will otherwise continue to be loaded and can cause stutters or repeat crashes. *(Deleting `%LOCALAPPDATA%\victory\cache` never touches your saves — saves live in `%LOCALAPPDATA%\victory\data`.)*

### Keep the same folder when you update

Windows keeps the graphics driver's shader cache **per program path** (`%LOCALAPPDATA%\D3DSCache`, one folder per exe path, 0.7-1 GB). A release unpacked into a **new folder** starts that cache empty: for about the first quarter of an hour of play the driver recompiles shaders in the background, the frame rate is a few percent lower and frame pacing is less even, and the old folder's cache stays behind on the system drive.

To avoid that, do one of these:
- update with the launcher's own updater (`Xiaohu-Launcher.cmd` asks when a new release is out and replaces the files in place), or
- unpack a new release **over the same folder path** as the last one, or
- set the Windows environment variable `XIAOHU_STABLE_PATH=auto` once (`1` also works, but starts one cold cache if this folder's is already filled): the launcher then always starts the game through one fixed path, whichever folder you unpack to.

Old caches can be removed with Windows **Disk Cleanup > DirectX Shader Cache** (this empties the cache of every game; each rebuilds its own).

---

## 4. Migrating Game Saves (Darner / VIctory / FoxHound ↔ Xiaohu)

Saves are **100% compatible** across Darner, VIctory, FoxHound, and Xiaohu because they all use the same Xbox save container format — **as long as you copy BOTH `saves` and `storage` into the exact folder level**:

1. **Close the game completely.**
2. Open your source save directory:
   - **Darner:** `%LOCALAPPDATA%\darner\data\7952987A\`
   - **VIctory / FoxHound:** `%LOCALAPPDATA%\victory\data\7952987A\`
3. If the source and destination are the same folder, your saves are already in place. Otherwise, back up the destination and copy **both** the **`saves`** folder and the **`storage`** folder.
4. Paste both folders into the active data directory's `7952987A` folder:
   - **Default Windows location:** `%LOCALAPPDATA%\victory\data\7952987A\saves\` and `%LOCALAPPDATA%\victory\data\7952987A\storage\`.
   - **Custom launcher / custom data directory**: `<data_dir>\7952987A\saves\` and `<data_dir>\7952987A\storage\`, where `<data_dir>` is the effective `XIAOHU_DATA_DIR` (or `VICTORY_DATA_DIR`) value. Run `victory.exe config` in the same environment to see it.

> [!IMPORTANT]
> If you only copy `saves` without `storage`, or accidentally create an extra nested folder (`%LOCALAPPDATA%\victory\data\7952987A\7952987A\saves`), the game will treat the profile as empty, start from scratch, and overwrite it! Always keep a backup copy first.

---

## 5. Using `xiaohu` Inside AmericasLauncher (Optional)

Xiaohu does not require an external launcher, but if you want to build and launch this fork from **AmericasLauncher** (credit to `u/xI_AM_AFRICAx`):

1. Close **AmericasLauncher**.
2. Open `<AmericasLauncher>\Data\runners.json` in Notepad.
3. Add a comma `,` after the last `}` entry before the closing `]`, and add:
   ```json
   {
     "id": "xiaohu",
     "name": "Xiaohu (Enhanced)",
     "gitUrl": "<the git URL of this repository: the green Code button on its GitHub page>",
     "dependencies": [
       { "name": "Git", "wingetId": "Git.Git", "check": "command:git" },
       { "name": "Visual Studio Build Tools (C++)", "wingetId": "Microsoft.VisualStudio.2022.BuildTools", "check": "vsbuildtools" },
       { "name": "Rust (rustup)", "wingetId": "Rustlang.Rustup", "check": "command:rustup" }
     ],
     "buildCommands": [
       "cargo build --release -p xiaohu"
     ],
     "exe": "target\\release\\victory.exe",
     "launchArgs": "run \"{gameExe}\" --execute --direct",
     "notes": "Community Enhanced Xiaohu fork.",
     "recommended": {}
   }
   ```
4. For a source build, set `XIAOHU_SHADER_REPLACE` to the extracted release’s `target\shader-replace` folder.
