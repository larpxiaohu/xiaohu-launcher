# Frame generation tools

Set `XIAOHU_OPTISCALER=1` to recognize an installed OptiScaler and read the FrameGen section of OptiScaler.ini beside victory.exe. The alias is `VICTORY_OPTISCALER`. If OptiScaler requests DLSS-G input and Streamline is available, the runtime selects Streamline unless you explicitly select another backend.

In the settings menu, MFG Unlocker is under **Frame Gen / Performance**, immediately below Frame generation. Its separate switch is `XIAOHU_MFG_UNLOCKER=1`. Both settings default to off. The runtime identifies installed tools by their product or original filename in the version resource. The diagnostic reports the missing runtime filename if Streamline is incomplete.

Through Streamline, DLSS frame generation generates only while the game is the window in front and resumes automatically when focus returns. `play.log` logs `no generated frame is shown while the game is not the window in front` once while obscured, and `generated frames are shown again` afterwards. If the game is in front and nothing is generated, the warning names the reason reported by DLSS-G.

## AMDNR on AMD Radeon cards (your own copy)

AMDNR is a tool other people make: a changed OptiScaler for AMD Radeon cards, with neural rendering and frame generation of its own. **It is not ours.** Its makers have not published its source code, so nobody here can say what it does inside. We ship no copy, fetch none and link to none. You use it at your own risk, in single player only.

It is **off** until you switch it on, and it has not been tried by us on a Radeon card yet. If something goes wrong with it, switch it off first and see whether it still happens; reports about a run with it belong to its makers.

What you need: a Radeon RX 6000, RX 7000 or RX 9000 card (or a newer Radeon chip of the RDNA 3 generation in a handheld or laptop), a current AMD driver, and your own copy together with its runtime archive.

1. Unpack your copy into an empty folder of its own, and the runtime archive into the same folder. `OptiScaler.dll`, `OptiScaler.ini` and `MochizukiNrRuntime.dll` or `LmxxfNrRuntime.dll` then lie side by side. Do not put it beside `victory.exe` under a name like `dxgi.dll` or `winmm.dll`: Windows loads it there at every start, and no switch of ours can keep it out.
2. In the launcher, open **This PC**, row **AMDNR (your own copy)**, click **Choose your own copy...** and pick `OptiScaler.dll` in that folder. The launcher looks at the name the file gives itself and copies the folder into `amd-sdk\AMDNR`. Programs, scripts and archives are left out; your folder stays as it is. By hand works too: put the same files into `amd-sdk\AMDNR` in the launcher's folder.
3. Tick **Use it from the next start** (or set `XIAOHU_AMDNR=1` in `victory-settings.txt`) and start the game with FSR as the upscaler. **Insert** opens the tool's own menu, **Home** switches its picture on and off.

On any other card the row is grey and the game does not load it. **Remove from the slot** deletes the copy in `amd-sdk\AMDNR` with the settings made in the tool's menu, and nothing else.

**Frame generation.** Only one of the two may generate frames. If its `OptiScaler.ini` names an input and an output under `[FrameGen]`, ours is held off:

| `FGInput` | Here |
|---|---|
| `auto` or `nofg` | It generates nothing; our own frame generation works as without it. |
| `upscaler` (with `FGOutput=fsrfg` or `xefg`) | It generates and shows the frames itself; ours is held off. |
| `fsrfg`, `dlssg`, `nvngxfg` and others | It gets nothing it can use from this program. Set `upscaler` or `nofg`; the log says so. |

**MFG Unlocker and other OptiScalers.** They never run together with it. With `XIAOHU_AMDNR=1`, MFG Unlocker is not loaded. If MFG Unlocker or another OptiScaler lies beside `victory.exe`, AMDNR is not loaded and the log names the file to take out.

**If the game does not start with it.** A start counts as good after three minutes with the game showing frames, or when you close the game normally. After two starts in a row that ended earlier, or if Windows could not load the file, it is left out of the next start and the launcher, F1 and the log say so. To try it again, switch it off, start the game once and switch it on again, or choose another copy.

**What the log says** (`play.log`, all lines begin with `AMDNR: `): `found in the slot`, then `loaded OptiScaler.dll from the slot` or `not loaded:` with the reason, whose frame generation runs, and `the start came through with it`.
