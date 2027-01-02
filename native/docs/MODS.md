# Mods in Xiaohu Native

**Off unless you switch them on**, in the game: **F1 > Mods**. While a switch is off, nothing is loaded and no folder is searched for mods. Nothing that
lies in a folder of mods can switch itself on, and settings you import in F1 cannot either. **Lines for `victory-settings.txt` can**: with
`XIAOHU_NATIVE_MODS=1` or `XIAOHU_NATIVE_VISE=1` there nobody asks you, so do not paste them from somebody else unless you want mods. (The file `enabled` that switched VISE on in 4.1.2
only has the start ask you, once: [VISE.md](VISE.md).) The list and what can be done with a mod are by Neo664evr (pull request 16), joined with our own work.

## Before you start

- **A mod is somebody else's program.** It may do whatever you may do on this PC: read, change and delete your files, start programs, use the internet.
  Xiaohu does not check it. Take mods only from people you trust.
- **Offline story mode only.**
- **Copy your saves first** (launcher: Saves, Open Save Folder). Xiaohu never touches them for a mod, but a mod may.

The first switch you turn on asks about this, and `No` is picked at first.

## The two switches

| Switch | What it loads, at every start | Where that lies |
| --- | --- | --- |
| Load mods | every `.dll` file, then every `.asi` file, by name | `mods` beside `nxiaohu.exe` (`target\native\native\mods` in your Xiaohu folder) |
| Load VISE | the script extender with its plugins and scripts | `VISE` beside `nxiaohu.exe`; you install it yourself ([VISE.md](VISE.md)) |

Both come behind everything of Xiaohu's and before the game's first instruction, VISE first. A mod that cannot be loaded is named in the log and left out;
the game starts all the same.
Once loading is through, the log lists every installed mod in the active folders (`mods: this start: <n> installed; plain mods on|off, VISE on|off`, and none of a kind that is off; then one `mod: <name>: ...` line each: `loaded`, `not loaded: <why>`, `switched off`, or `handed to VISE, which does not say`).
Plain mods and textures brought by Native say whether they loaded; scripts, packages and plugins left to VISE say that VISE has them, because VISE does not report back.

| Setting | What it does |
| --- | --- |
| `XIAOHU_NATIVE_MODS` | `1`: "Load mods" is on; anything else: off. The menu's switch does not count then |
| `XIAOHU_NATIVE_VISE` | the same for "Load VISE" |
| `XIAOHU_NATIVE_NO_MODS` | `1`: neither mods nor VISE, whatever the two above and the menu say. The launcher's "Load mods" writes it while Native is chosen |
| `XIAOHU_NATIVE_MOD_TEXTURES` | `0`: Native does not bring the textures of mods (see "Textures"). On by itself while one of the two switches is |
| `XIAOHU_NATIVE_MOD_TEXTURES_PACKAGES` | `0`: Native brings single files only and leaves VISE's packages alone. On by itself |
| `XIAOHU_NATIVE_MOD_TEXTURES_OTHER_POOLS` | `1`: a texture may also have a size and format that only another pool has, of those that mods have files for. Off by itself: new |
| `XIAOHU_NATIVE_MODS_HELPERS` | `1`: in a pack that you add while it is on, a library that the pack's others import is taken for theirs and not for a mod: it comes in with them, and lies beside a plugin of VISE's that imports it. If it did not come in that way it is loaded by itself as ever. Off by itself: not run in the game yet |

## The page Mods

- **Add mod...** copies a `.dll` or `.asi` file and the settings file of the same name (`.ini`, `.json`, `.toml`, `.cfg`, `.xml`, `.txt`) into the folder for
  its kind. A plugin for VISE goes to `VISE\plugins`. Nothing that is there is overwritten: your own settings file stays as it was.
- **A pack** (a `.zip`, or a folder with "Add mod folder...") is one entry, and each part of it goes where it is read: scripts, plugins of VISE's and the folders
  `mods\stream`, `mods\common`, `mods\platform` and `mods\g` into the folder `VISE` ("Load VISE" has to be on for them), plain mods into `mods`. A package of VISE's (a folder with
  a `vise.mod.json`) stays whole and goes to `VISE\packages`. If a script or library is there already in another version, that one stays and the page names it: the
  mod may need its own. A pack that has several in it side by side, a full and a small one for instance, is refused with their names: unpack it and add the folder
  of the one you want.
- **Load now** puts a plain mod into the running game. Not every mod can take that.
- **Off** and **On** add `.off` to the file's name and take it away again. They count from the next start on: a library that is loaded cannot be taken out
  safely, because what it has hooked would lead nowhere.
- **Remove** moves the files into `removed-<date>` in the same folder. Nothing is deleted. What a script of VISE's has kept for itself, such as your choices in a
  mod's own menu, stays in `VISE\scripts\.data`, and is there again if you add the mod once more.
- **A newer version of a pack**: remove the old one first, then add the new one. Added beside it, the old files would stay, as nothing is overwritten. A settings
  file of the mod's that you have changed goes with the old one: you find it in `removed-<date>`.

Files in deeper folders and links to files elsewhere are not loaded. What a mod asks for itself is looked for beside it and in Windows' own folder only.
VISE's own files are refused as plain mods: there is one way for VISE, and that is its switch. Its own download can be added whole ([VISE.md](VISE.md)).

## Textures

Pictures that stand in place of the game's own (`.dgtex` files) need no program and no VISE. Put them into `mods\textures` beside `nxiaohu.exe`, or into any
folder in there, and switch "Load mods" on. A pack that you add in F1 puts them there itself; where only VISE is on, into `VISE\mods\textures`, and there
they count while "Load VISE" is on. New files count from the next start on. If a pack has a folder `mods\textures` or `textures`, textures in other folders beside
it are to choose from and stay out: unpack the pack and add such a folder by itself with "Add mod folder...".

- The page has a row for them, **Textures of mods**: how many of the game's textures are replaced, and how many files do not fit. The log names each of those
  and says why. If the row is not there, no such file was found.
- A file fits if it is for a texture that the game has, and has the size and format of that one or of another one in the same pool of the game's. Files that
  **add** a texture are left out so far.
- Of two files for the same texture the one in `mods` counts, and there the later one by name. A folder whose name begins with a point or ends with `.off`
  is left alone.
- The game's files are not touched, and the pictures are not kept in the PC's memory: each is read from its file when the game wants it. They are not packed,
  so a fast drive is the better place for them.
- Where Native brings textures, VISE's own plugin for them (`vise-textures.asi`) finds nothing to do. `XIAOHU_NATIVE_MOD_TEXTURES=0` leaves them to that.
- **Packages of VISE** (`VISE\packages\<name>` with a `vise.mod.json`), while "Load VISE" is on: if you have packages alone, VISE's plugin brings their textures,
  added ones too. Once a single file replaces a texture, or if that plugin is missing or older than VISE 1.0, Native brings them itself, from the package's folder
  `textures` alone and in the order of `load_order`. A single file wins over a package. Textures that a package **adds** are left out then.

## Mods that change the finished picture

Some mods work on the picture after the game has drawn it (F1 > Mods names the file: "hooks the screen's output").

- **Frame generation** then stays on Native's own way, by itself; Streamline and Intel's XeSS are not used for it. Such a mod sees the generated pictures too.
  The same goes for a `dxgi.dll` beside `nxiaohu.exe` (ReShade goes in so), also with **Load mods** off: Windows loads it all the same.
  **With KZIOX REAL's AI filter keep frame generation off for now**: with both, about every second start of ours ended seconds after the world appeared (RTX 4070).
- **HDR**: many such mods only know pictures without it, and rest or show wrong colours. If the mod's page does not name HDR, leave HDR off.
- **DLSS 5 and sharpening** change the picture as well. Use one of the two, the mod or DLSS 5, and set sharpening lower if edges look hard.
- Our menu, the figures and the game's own display lie in the picture before the mod gets it, and change with it. The game's own screenshots do not show the mod.

**Keys.** Scripts and plugins of VISE's read the keyboard themselves while the game is in front, also while F1 is open, and the game hears the same key. With our usual
keys `P` is pause, so a mod's `Shift+P` opens the pause menu, too: press it again there, or give the mod another key if it lets you. If you chose `End` as a second
key for F1, a mod that uses `End` hears it as well.

## What mods cost

While mods are loaded the page has two rows more.

- **Our calls into mods**: how long loading them took, and what our own calls into them take in a frame, on average and at the most in ten seconds. There
  is one such call: whether VISE's menu is open. Plain mods get none. **This is not what a mod costs.** VISE and the mods work from hooks of their own in
  the game's code, and nobody but they see that time.
- **Compare with and without mods** measures all of it, by the frame rate. The game starts four times with a copy of your saves (with, without, without,
  with mods), measures the same place for 20 seconds each time, and comes back to your own game with the difference and how far the starts are apart. It
  takes starts because a hook cannot be taken out safely while the game runs. A mod that costs time elsewhere, or only while its menu is open, does not
  show there; nor does one that only takes the processor's time where the graphics card or VSync is what holds the frames back.

The log has all of it in one line, `mods: cost: ...`, about once a minute while VISE runs, and `REPORT.cmd` shows the last one.

## The launcher's Mods page

While Native is chosen the page shows Native's own mods: the folder `mods` here, and VISE's plugins and scripts. **Classic's mods** at its top shows those
of Classic, which are in other folders; Native does not load them.

- **Load mods** off keeps mods and VISE out of Native, whatever F1 says, and leaves Classic alone. On brings back what was on before. If nothing was, it
  asks about the risk as F1 does and switches on the row "Load mods" of F1. VISE has its switch in F1.
- **Classic's Load mods** switched off keeps mods and VISE out of both engines, as before. If you then switch mods on for Native, the page first asks,
  because Classic's come back with them.
- **Copy from Classic.** The page asks once whether it may copy the mods that are on in Classic. It names those that fit and those that were made for
  Classic, which it leaves out. Classic keeps its files, and nothing is switched on by it. Whether a mod then works in Native only a start will tell.
- **Add a mod** takes `.dll` and `.asi` files. Add a zip or a folder in the game; what was added there as a pack is switched and removed there too.
- While a game of either engine runs, or shaders are being prepared, the page changes nothing and says so.

An update of Xiaohu leaves the folders `mods` and `VISE` of Native alone. If you unpack a new version into a new folder instead, copy these two folders
over yourself; your switches in F1 are kept elsewhere and stay as they are.

## Mods that run in Native

The launcher's Mods page has a short list of other people's mods that we have tried, with a button that opens the maker's own page in your browser. Xiaohu
downloads nothing from there and installs nothing, and nothing of these mods is in Xiaohu. We link to them with their makers' permission.

| Mod | What it does | What it needs | What we have tried |
| --- | --- | --- | --- |
| [KZIOX REAL](https://libertycity.net/files/gta-6/252065-kziox-real-3-0.html) by Kziox | real light for the whole day, new ground textures, ten looks | VISE 1.2.2 ([VISE.md](VISE.md)); HDR off for its AI filter | version 3.3 with Xiaohu 4.2.1 on an RTX 4070, one short run |

The page shows the newest version, which may not be the one we tried: we do not check every version. Copy your saves first. Put in
what the mod needs, then add the file you got there in the game, under **F1 > Mods > Add mod...**, and switch on **Load mods** and **Load VISE** on that page.

## If something goes wrong

- If the game does not end properly while mods are loaded, the next start names them and asks whether to go without them this time. Your switches stay.
- `crashes.log` and `REPORT.cmd` name the mods that were loaded.
- **Try once without mods before you report a fault to us.** If it is gone then, it belongs to the mod.
