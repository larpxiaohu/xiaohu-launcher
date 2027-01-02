# What Xiaohu Native has, and the native program

As of 2026-12-23. "Missing" is still to be ported: nothing is meant to stay so. Found by reading both sources; "there" means the code is there and its
tests pass, not that it was seen in the game. What other branches bring is named with its branch and not judged here.

| Feature | State | Notes |
| --- | --- | --- |
| Saves and settings.ini | there | the same data folder |
| Mouse and keyboard, mouse camera, map, menus, driving | there | `xiaohu-native-input` |
| Keys from bindings.ini, changed live | there | taken over once from Xiaohu Native's controls.ini, by its layout (`xiaohu-native-input/src/{controls_ini,layouts}.rs`) |
| DualSense, DualShock 4: triggers, light bar, haptics (USB; Bluetooth not tried on a pad yet), touchpad | there | `playstation.rs`, `touchpad.rs`, `haptics.rs` (what the actuators get of the sound: `haptics/felt.rs`; what a PlayStation 5 does in another way: `haptics/ps5.rs`) |
| Steam Controller of 2026 on its dongle: haptics in the grips, trigger vibration on the touchpads, gyro aiming | there; seen in the game by SMT, who wrote it, not in this form | `xiaohu-native-grips`, `xiaohu-native-input` (`sdl/gyro.rs`, `haptics.rs`, `playstation.rs`) |
| First person, field of view, crowds, screen effects | there | `engine/` |
| Rain and weather fixes | there | a weather that a mission left standing is let go by itself (`XIAOHU_NATIVE_WEATHER_FIX=0`: not; `=1`: the whole fix, with the seasons and every lock in free roam) |
| Sound: other endpoint, mix unlock | there | `xiaohu-native-sound` |
| Range allocator race, turn limit | there | `engine/ranges.rs`, `small.rs` |
| Record set guard, record pool room, script call on a gone object | there | added here |
| List of visible objects kept within its room | there | added here; not seen in the game yet |
| Achievements: kept in Classic's `achievements.txt`, notice with a cup and a chime by Classic's rules, list in the menu; off by default | there | added here; not seen in the game yet |
| Achievements: pictures, page, pins, pause menu entries | there | added here; not seen in the game yet |
| Screenshot key (F12 or controls.ini's) | there | added here; not seen in the game yet. The menu's folder choice: `screenshot::set_folder`, for nat-menu's row; the pad's button is nat-keys' |
| Object detail distance held (LOD scale) | nat-hud | its settings commit names draw distance; whether the scale is held is not checked |
| Switch, 8BitDo, generic and Stadia pads | there | added here: with `SDL3.dll` beside the program (or in the folder above) SDL reads every pad but Sony's, else XInput and our HID readers. SDL's start was tried on a PC without a pad; no such pad was tried. Without SDL these pads do not rumble, as in Xiaohu Native |
| Pad buttons bound anew, macros, pad hotkeys | nat-keys | `gameinput/{bindings,hotkeys}.rs` |
| Switch, generic and Stadia pads (SDL3, HID) | missing | `gameinput/{sdl,generic,stadia}.rs` |
| Pad buttons bound anew, macros, pad hotkeys | there | `xiaohu-native-input/src/{pad_bindings,hotkeys,chord_gate}.rs`; not seen in the game yet. An action of the trainer: logged only |
| What F5 to F8 and the sensitivity keys did, on the picture | there | not seen in the game yet |
| Walk key, keys' push on the map | there | `Walk`, `WalkScale`; `XIAOHU_NATIVE_KEY_STICK_MENU` |
| Keys for one game action each (indicators, radio, holster, phone, ...), puzzle drag, aircraft throttle, roll and fire, radio wheel, left click as melee, wheel turned round | missing | the first group needs the script hook |
| Vibration and trigger strength, Xbox impulse triggers | missing | `gameinput/{vibration,strength}.rs`, `impulse.rs` |
| Vibration (strengths, switches), key press strength, L2/R2 strength, Xbox impulse triggers | there | added here; no pad was connected, not seen in the game yet |
| Co-op and multiplayer | nat-coop | `xiaohu-native-coop`, `xiaohu-native-mp` |
| Update notice | the launcher's | the game's program asks nobody; it only knows its own number (`XIAOHU_NATIVE_BUILD`, in the log's first line and in F1) |
| Log zip from inside the game | nat-size | `xiaohu-native zip-logs` takes the native log too |
| Ultrawide | nat-size | `mods.rs` says so itself |
| Settings export and import | missing | |
| Key presets | layouts there | Classic PC, Modern PC: `layouts::set_layout`; saved files: nat-menu |
| Settings export and import | nat-menu | with the F1 menu (`panels/f1/share.rs`) |
| Key presets | nat-keys | |
| Save export and import | nat-size | |
| F1 menu, F3 overlay | nat-menu, nat-f3 | |
| HUD, exposure, language, Frame Warp | nat-hud | |
| Reflex, HDR | nat-rx | |
| Frame generation; upscalers, sharpening, ray reconstruction; DLSS 5 | nat-fg; nat-rr; nat-nr | |
| Shader translation, console memory, descriptor and heap fixes | not needed | the native renderer and memory take their place; not checked one by one |
