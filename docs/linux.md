# Linux and Steam Deck

Xiaohu is a Windows program. On Linux it runs under **Proton** (or Wine with vkd3d-proton). We have no Linux PC and no Steam Deck: what is written here follows from the code and is not tested by us. If something is wrong, tell us and send the log (last section).

The launcher and the other `.cmd` files are for Windows and do not run here. You start `victory.exe` itself, and it chooses what the launcher would have chosen for your machine.

## What you need

- A graphics card (or a Steam Deck) with mesh shaders: RX 6000 or newer, RTX 20 or newer, or Intel Arc.
- A new graphics driver. AMD and Intel: the newest Mesa your system offers. NVIDIA: the newest driver of NVIDIA's own.
- A new Proton. Take the newest one Steam offers, or Proton Experimental.
- 16 GB of memory or more, and your own game folder on an SSD.

## Step by step

1. **Unpack Xiaohu** into a folder of its own, for example `/home/deck/xiaohu`.

2. **Get AMD's FSR files.** Without them there is no FSR and no frame generation; the game then uses its own upscaler. They work on every maker's card. Open a terminal in Xiaohu's folder:

   ```sh
   mkdir -p amd-sdk/FidelityFX/bin && cd amd-sdk/FidelityFX/bin
   from=https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX
   for name in loader upscaler framegeneration; do
     curl -fLO "$from/signedbin/amd_fidelityfx_${name}_dx12.dll"
   done
   curl -fLO "$from/docs/license.md"
   sha256sum -c <<'EOF'
   e2191d3c0828be45eb8affd4e3ec0378f2293adc345b772a7170edcf3b021ecb  amd_fidelityfx_loader_dx12.dll
   aad4fccccb29084a655f9a4f9f613bd22c8c03fb4a0f8840148cc6543b4ccace  amd_fidelityfx_upscaler_dx12.dll
   e6843252f58b0341a0d80f6a20bc0d840643ee95bc48c22cac08745344577bb6  amd_fidelityfx_framegeneration_dx12.dll
   EOF
   ```

   The last command must say `OK` three times. The files are AMD's, under AMD's licence (`license.md`).

3. **Write your settings.** Make a text file `victory-settings.txt` beside `victory.exe` (in `target/release`) with these two lines. Change the folders to yours, and keep the `Z:` in front: that is how a Windows program sees your Linux folders.

   ```
   VICTORY_HOME=Z:/home/deck/xiaohu-files
   XIAOHU_GAME_DIR=Z:/home/deck/Games/my-game-folder
   ```

   `VICTORY_HOME` is where your **saves**, the prepared shaders (several GB) and the logs go. Without this line they lie inside Proton's own folder for the game, and are lost when that folder is deleted. Already played without it? Copy the folder `drive_c/users/steamuser/AppData/Local/victory` out of Proton's folder first.

4. **Add it to Steam.** In desktop mode: **Games > Add a Non-Steam Game**, choose `target/release/victory.exe`. Then in its **Properties**: under **Compatibility** force a Proton version, and under **Shortcut > Launch options** write:

   ```
   play
   ```

5. **Start it.** The first start takes long, because the shaders are made ready. Let it finish. Later starts are much shorter.

## What is chosen for you

| | Most PCs | 16 GB of memory | Steam Deck and other built-in graphics |
| --- | --- | --- | --- |
| Console | Series S (Series X with a large RTX card) | Series S | Series S |
| Output | 1920x1080, or the largest size below it your screen holds | the same | 1280x720 |
| Frame generation | 2x, by Xiaohu's own generator | off | off |

What you set yourself always wins: in the menu (**F1**, or **View + Menu** on a controller) or in `victory-settings.txt`. The menu cannot restart the game here: close it and start it again.

`play --direct` starts with none of these choices. `XIAOHU_ALLOW_DIRECT_START=1` does the same: take that line out if you used it before.

## Steam Deck

- To fill the whole screen, add `XIAOHU_RESOLUTION=1280x800`. If the game does not start with it, take the line out again.
- Leave ray tracing and frame generation off.
- A steady 30 looks better than an uneven 40: set the frame limit in the Deck's own menu, or add `XIAOHU_FRAME_RATE=30`.
- If memory runs short, `XIAOHU_VIEW_HEAP=portable` saves some. The shaders are made ready again after that change.

## DLSS on NVIDIA cards

Make a folder `dlss` beside `victory.exe` and put NVIDIA's `nvngx_dlss.dll` in it. Without it FSR is used. Proton 9 and newer give the game what DLSS needs by themselves: set nothing for it, and take `PROTON_DISABLE_NVAPI=1` out if you have it.

## If something goes wrong

- **It closes at once, and the log says `no usable D3D12 device`** (a terminal shows the exit code 78; Steam does not show it): your graphics card cannot run the game, or the driver or Proton is too old. Compare your card with the list above, and update both.
- **Reflections or lighting look wrong, and the log says `shaders of ours: one did not compile`:** install Microsoft's shader compiler into the game's Proton folder: `protontricks <number> d3dcompiler_47`. `protontricks --search victory` shows the number.
- **The graphics card hangs:** start once with the launch options `VKD3D_CONFIG=fault VKD3D_DEBUG=err PROTON_LOG=1 %command% play`, and send us the file `steam-<number>.log` from your home folder as well.
- **The log:** the newest `xiaohu-v3-....log` in `logs` in the folder you gave as `VICTORY_HOME`. Send the whole file. Near its beginning it names what was chosen for you (`wine start`), Wine's version and your system (`os`), the processor (`cpu`), the memory and the graphics card (`gpu`). Look through it for personal information before you send it.
