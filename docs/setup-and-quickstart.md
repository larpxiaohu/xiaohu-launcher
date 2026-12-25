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

On NVIDIA cards, double-click `Fix-NVIDIA-ShaderHeap.cmd` to set the driver shader heap to 2048 MiB (1024 MiB on cards of 6 GB and less). Accept the administrator prompt. To check the current setting, open PowerShell in the extracted folder and run `.\target\release\victory.exe nv-profile`.

If Windows selects your integrated GPU, open **Settings → System → Display → Graphics**. Add `target\release\victory.exe` as a desktop app and select **High performance**.

| GPU VRAM | Console profile | Recommended `victory-settings.txt` | Recommended `F1` / `F10` Menu Settings |
|---|---|---|---|
| **16–32 GB** (RTX 4080/4090/5070 Ti/5080/5090, RX 7900/9070 XT) | Series X | *(default — automatic)* | DLSS/FSR Quality, Frame Gen 2x–4x, Reflex On |
| **12 GB** (RTX 3060 12GB, 4070, 5070, RX 6700 XT / 9060 XT) | Series S *(or Series X w/ budget)* | `XIAOHU_STREAM_BUDGET=3000` (if Series X) | DLSS/FSR Quality or Balanced, Frame Gen 2x |
| **8–10 GB** (RTX 3070, 3070 Ti, 3080 10GB, 4060 Ti 8GB) | **Series S** | *(automatic `2500` on 8 GB cards; 10 GB untouched unless `XIAOHU_STREAM_BUDGET` is set)* | DLSS Quality or Balanced, Frame Gen 2x, Texture Detail `full` or `1 level down` |
| **6 GB** (RTX 2060, 3060 Laptop, 4050 Laptop — *tight!*) | **Series S** | *(automatic `2500`; with `XIAOHU_AUTO_STREAM_BUDGET=1`: floor `2400`; below about 2200 the game misses roads and faces and may crash)* | DLSS Performance, Texture Detail `2 levels down`, close browsers/overlays |

In the launcher, select **Mode 3** and click **Play**. **Mode 7 (LOW SPEC)** uses less texture memory on 8 GB graphics cards. **PLAY_16GB.cmd** (**Mode 8** in `PLAY_FRAMEGEN.cmd` or the 16 GB RAM option in `Xiaohu-Launcher.cmd`) lowers memory use on PCs with 16 GB of system RAM.

### First launch — Wait for Shader Compilation at Startup!
On first launch (or after clearing `%LOCALAPPDATA%\victory\cache`), startup compiles shaders for your GPU. On supported builds, menu input unlocks during warmup once the startup list is queued (`pipelines: the title gets its input during warmup` in the `%LOCALAPPDATA%\victory\logs\` log), while entering the world still waits until required pipelines finish; on unsupported builds or when preloading, input stays held until compilation reaches 100% (`pipelines: every queued one is made, the title gets its input`). You can also prepare common shaders ahead of time with **`PREPARE-SHADERS.cmd`** or **Prepare shaders** in `Xiaohu-Launcher.cmd`.

---

## 3. Updating GPU Drivers or `victory.exe` (Shader Cache)

Windows builds automatically detect GPU driver changes (`driver-stamp.bin`) and translator/build changes (via the shader cache key), re-verifying or rebuilding cached pipelines as needed. You normally do **not** need to delete `%LOCALAPPDATA%\victory\cache` after an update.

Only if stutters or shader crashes persist after updating your GPU driver or `victory.exe`, close the game and **delete `%LOCALAPPDATA%\victory\cache`** so pipelines rebuild from scratch. *(Deleting `%LOCALAPPDATA%\victory\cache` never touches your saves — saves live in `%LOCALAPPDATA%\victory\data`.)*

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

*(Tip: you can also use **`Xiaohu-Launcher.cmd` → Saves → Import Save Folder / Import Save Zip** or `.\target\release\victory.exe import-save`, which backs up your current saves automatically first.)*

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
