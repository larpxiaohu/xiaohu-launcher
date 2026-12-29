# Optional VISE Integration for Xiaohu Native

Xiaohu Native includes an **opt-in**, source-only host adapter for user-installed [VISE](https://github.com/letilav0/VISE) builds on Windows. No VISE binaries, profiles, scripts, or game assets are bundled with Xiaohu.

## Why a Native Adapter Is Needed

- Classic mode loads `VISE` via a local `xinput1_4.dll` proxy. Native mode (`nxiaohu.exe`) does not use a local controller proxy; it keeps Windows System32 XInput active.
- `xiaohu-native-maker` appends `.pcdata` and `.pctext` sections to the generated `nxiaohu.exe`, increasing `SizeOfImage` (for example `0x0B06D000` -> `0x0B073000` on build `1.0.2.1`) while preserving the original game code and COFF timestamp. Stock VISE profiles expect the original `SizeOfImage`.

## Supported Versions & Scope

- **Verified baseline:** GTA VI Xbox Series build `1.0.2.1` + **VISE `0.9.10`** (Core runtime ABI 1.1, ViceHook ABI 0.30.0, menu extension ABI 1.1+).
- **Other VISE releases (e.g. `1.2.1`):** Retain the documented `vise_core_set_game_image` and `vise_core_bootstrap` exports and are supported wherever the documented ABI matches, but have not been fully runtime-verified.
- **Classic mode:** Unchanged.

## Setup (Opt-In)

VISE integration is **disabled by default**. Vanilla Native users incur zero startup or per-frame overhead.

1. Place your own VISE installation in a `VISE` folder beside `nxiaohu.exe` (typically `native\VISE\`), containing `vise_core.dll`, `vise.ini`, `profiles\`, `plugins\`, and `scripts\`.
2. **Do not place `xinput1_4.dll`** in either `native\` or `native\VISE\`. If a local `xinput1_4.dll` proxy is present, Xiaohu Native skips VISE with a warning so Windows System32 XInput remains active.
3. Enable VISE using **either**:
   - Create an empty marker file: `native\VISE\enabled`, **or**
   - Set `XIAOHU_NATIVE_VISE=1` in the environment.
4. *(Optional)* Point to a VISE directory outside `native\VISE\` with `XIAOHU_NATIVE_VISE_DIR=<path>`.

## What Happens at Startup

1. **Build & PE validation:** Xiaohu verifies the trusted `xiaohu-native-maker` metadata (`XNATIVE2` hash matching the supported build) and reads the live `nxiaohu.exe` PE32+ headers (`SizeOfImage` and `TimeDateStamp`) dynamically. Unknown or mismatched builds are rejected.
2. **Automatic Native profile generation:** Xiaohu checks VISE's `profiles_dir` (from `vise.ini`, defaulting to `profiles\`). If a stock profile matches the original executable's COFF timestamp and image size, Xiaohu writes a sibling `xiaohu-native-<build>.json` with `nxiaohu.exe` and the live `SizeOfImage`, leaving your original profile untouched.
3. **Catalog image discovery:** If `VISE_GAME_DIR` is unset, Xiaohu sets it to the selected game folder so `vise-menu.asi` and `vise-textures` can locate game archives automatically.
4. **Runtime bootstrap:** Xiaohu loads `vise_core.dll` with restricted DLL search flags (`LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32`), passes `(image_base, SizeOfImage)` to `vise_core_set_game_image`, and calls `vise_core_bootstrap`.
5. **Menu-aware input isolation:** While `vise-menu.asi` reports `is_menu_open() != 0` via `vise_menu_get_ext_v1()` (ABI `1.1+`), Xiaohu routes the frame through its existing input suppression gate so gameplay controls stay idle and held directional/close buttons do not leak into gameplay when closing the menu.

## Disabling / Rollback

- Set `XIAOHU_NATIVE_VISE=0` (overrides the `enabled` marker), **or**
- Delete or rename `native\VISE\enabled`.
- To remove generated profile files, delete `VISE\profiles\xiaohu-native-*.json`. Original profiles, saves, and graphics settings are never modified.

## Known Limitations

- Full physical controller regression testing (D-pad, shoulder buttons, held buttons across menu close, and pause/map transitions) and full in-game catalog photo visual verification remain recommended on target hardware.
- Older `vise-menu.asi` builds below menu extension ABI `1.1` do not expose `is_menu_open`; gameplay input suppression is skipped gracefully with a one-time warning.
- Incompatible or missing VISE files never block normal Native startup — check the Native game log for `vise:` diagnostic lines.
