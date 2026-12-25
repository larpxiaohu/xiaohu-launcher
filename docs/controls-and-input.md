# Controls, Controller, Mouse & Keyboard, DualSense & Trainer Guide

---

## 1. Mouse & Keyboard (`XIAOHU_CONTROLS=auto|mnk|pad`)

Stock `xiaohu` only supported keyboard-as-gamepad buttons with no mouse input. Our **Enhanced Fork (v2+)** adds Raw Input (`WM_INPUT`) mouse camera look, mouse triggers, scroll-wheel cycling, PC keyboard key-cap prompts, and customizable `controls.ini` keybinds.

### Capturing & Releasing the Mouse
- **Capture mouse:** Wait for startup shader compilation to finish, then **left-click inside the game window** (when no controller is active, or anytime when `XIAOHU_CONTROLS=mnk`). A stick or trigger that rests off centre without moving does not count as active, up to half of its way.
- **Release mouse:** Press **`F1`** or **`F10`** (opens the settings overlay) or **`Alt+Tab`** out of the window.
- **For another program's overlay (ReShade, Steam, Discord and the like):** press **`F6`** first, then open the overlay. The mouse then no longer turns the camera and its pointer is free. **`F6`** again, or a left click into the picture, gives it back to the game.

### Default PC Keyboard & Mouse Bindings

| Action | Default Key / Mouse Button | Xbox Equivalent |
|---|---|---|
| **Move / Steer** | `W` `A` `S` `D` | Left Stick |
| **Camera Look / Aim** | **Mouse Movement** *(or `I` `J` `K` `L` by default; rebindable in F10 → Controls)* | Right Stick |
| **Shoot / Accelerate (Gas)** | **Left Mouse Button** *(or `X`)* | Right Trigger (`RT`) |
| **Aim / Brake / Reverse** | **Right Mouse Button** *(or `Z`)* | Left Trigger (`LT`) |
| **Sprint** | `Left Shift` | `A` |
| **Confirm / Accept** | `Enter` | `A` |
| **Jump / Handbrake** | `Space` | `X` |
| **Reload / Cancel / Back** | `R` / `Backspace` | `B` |
| **Enter / Exit Vehicle** | `F` | `Y` |
| **Interact / Context** | `E` | D-Pad Right |
| **Weapon Wheel** | `Tab` / **Mouse Side Button 4** | Left Bumper (`LB`) |
| **Take Cover** | `Q` / **Mouse Side Button 5** | Right Bumper (`RB`) |
| **Cycle Weapons / D-Pad Left-Right** | **Mouse Scroll Wheel** | D-Pad Left / Right |
| **Crouch / Stealth** | `Left Ctrl` | Left Stick Click (`L3`) |
| **Look Behind** | `C` / **Middle Mouse Click** | Right Stick Click (`R3`) |
| **Phone / D-Pad** | `1` `2` `3` `4` *(or Arrow Keys)* | D-Pad Up / Down / Left / Right |
| **Camera Mode / View** | `V` | View / Select |
| **Pause / Map** | `Esc` / `P` / `M` | Menu / Start |
| **Xiaohu Settings Menu** | **`F1`** / **`F10`** | — |
| **Xiaohu Performance Overlay** | **`F9`** | — |
| **Analog Trigger Keys (minigames)** | **`F11`** | — |
| **Borderless Window Toggle** | **`Alt + Enter`** | — |

### Controls profiles
`F1` / `F10` → Controls starts with a **Controls profile** row. You can also pick the startup preset in the Xiaohu Launcher (**Settings → Controls / Input → M&K controls preset**) or pass `XIAOHU_MNK_PRESET=suggested|modern|classic`.

**Which preset starts.** (1) `XIAOHU_MNK_PRESET` / the launcher setting, when set to `modern`, `suggested` or `classic`, wins (in memory; the controls file is not changed). (2) Otherwise a choice saved in your controls file is kept: a `profile = ...` line (written when you pick a profile in `F1` → Controls) or bindings you edited. (3) Otherwise (you never chose: no controls file, an empty one, a stock Modern PC `controls.ini` without a `profile` line, or the stock `bindings.ini` seeded on first start) **Suggested** starts. Sensitivity and invert settings are kept either way. The value `default` (empty in the launcher) means "no override" and so the default, Suggested; before this change it meant Modern PC, which is now `modern`. The startup log line `mouse & keyboard config ready` shows `preset=` and `preset_source=default|chosen|env`.

- **Suggested (default)**: an alternative layout many players prefer, with explicit key/mouse bindings (no hidden secondary `1`–`4` or side-button binds on foot), keyboard driving (`W`/`S` gas/brake, `LMB`/`RMB` vehicle fire/aim) enabled by default, vehicle camera auto-center off (free camera), a persistent virtual cursor on the weapon/radio radial wheel (scroll wheel cycles `LT`/`RT` variants inside the wheel), Smooth EMA stick-look fallback (`0.06` sensitivity, `0.25` dead-zone floor, `0.40` EMA smoothing), and half-speed (`0.50x`) `WASD` movement on the map and menus. Every behaviour setting remains individually adjustable in `F1` → Controls or `controls.ini`.
- **Modern PC**: the built-in layout above (the ini names follow Xbox buttons: `sprint` is A, `jump` is X, `crouch` is L3). Pick it in `F1` → Controls (saved as `profile = modern`, kept from then on) or set `XIAOHU_MNK_PRESET=modern`.
- **Classic PC**: maps traditional PC action-game keys onto the title's Default pad scheme so the in-game *effects* match: `Shift` runs (L3, not A), `Space` jumps (A, not X), `Ctrl` crouches (B, not L3), `F`/`E` interact or enter (Y), `Q` takes cover (RB), `Tab` is the loadout (LB), `C` looks behind (R3), `Caps Lock` is Focus, `Mouse3`/`B` melee (X), `V`/`M` the map (View), `T` the phone, and — in a vehicle — `G` horn (L3), `Q` radio / vehicle menu (D-pad Left), `H` headlights (B), `Space` handbrake (A); in an aircraft's pilot seat the flight keys (below); `Mouse4` / `Mouse5` held for the puzzle drag (below). A `profile = classic` file written before those keys existed stays Classic PC and takes them at the next start.
- **Custom**: any binding or behaviour edit you make in `F1` → Controls is saved as **Custom** and never overwritten silently. Switching away from Custom backs up your custom file to `controls.custom.bak.ini` in the same settings folder, and switching back to Custom restores it.

**AZERTY, QWERTZ and the like.** The letters in the tables here are those of a US keyboard. On a layout that has them in another order, a preset's keys lie at the same places: `Z` `Q` `S` `D` walk, `A` takes cover and `W` aims on AZERTY, and `Y` aims on QWERTZ. `F1` → Controls and the button prompts show the letters your keyboard prints. The controls file of such a preset says so with the line `letters = place`; the first key you bind yourself writes the letters out as your keyboard prints them and takes the line away. Files saved before this are read as they are written: to get the new places, choose the preset again in `F1` → Controls. `XIAOHU_KEY_PLACES=0` turns it off.

### Suggested layout

| Context | Action | Suggested Key / Mouse | Xbox Equivalent |
|---|---|---|---|
| **On foot** | Move | `W` `A` `S` `D` | Left Stick |
| **On foot** | Camera Look / Aim | **Mouse (1:1)** *(or `I` `J` `K` `L`)* | Right Stick |
| **On foot** | Shoot / Fire | **Left Mouse Button** *(or `C`)* | Right Trigger (`RT`) |
| **On foot** | Aim | **Right Mouse Button** *(or `Z`)* | Left Trigger (`LT`) |
| **On foot** | Sprint / Confirm | `Shift` / `Enter` | `A` |
| **On foot** | Jump / Melee | `Space` | `X` |
| **On foot** | Reload / Cancel / Back | `R` / `Backspace` | `B` |
| **On foot** | Enter / Exit Vehicle | `F` | `Y` |
| **On foot** | Weapon Wheel | `Tab` | Left Bumper (`LB`) |
| **On foot** | Take Cover | `Q` | Right Bumper (`RB`) |
| **On foot** | Crouch / Stealth | `Ctrl` | Left Stick Click (`L3`) |
| **On foot** | Look Behind | **Middle Mouse (`Mouse3`)** | Right Stick Click (`R3`) |
| **On foot** | Pause / Menu | `Esc` | Menu / Start |
| **On foot** | Camera Mode / View | `V` | View / Select |
| **On foot** | Phone / D-Pad | `Up` `Down` `Left` `Right` | D-Pad |
| **Driver seat** *(car/bike/boat)* | Gas / Brake / Steer | `W` / `S` / `A` `D` | `RT` / `LT` / Left Stick X |
| **Driver seat** | Lean Forward / Back | `Shift` / `Ctrl` | Left Stick Y |
| **Driver seat** | Aim / Fire from Vehicle | **Right Mouse (`LB`)** / **Left Mouse (`RB`)** | `LB` / `RB` |
| **Driver seat** | Look Behind | **Middle Mouse (`Mouse3`)** | `R3` |
| **Driver seat** | Vehicle Camera | Free camera (auto-center off; `F8` cycles) | — |
| **Aircraft pilot** | Pitch / Roll / Throttle | `W` `A` `S` `D` / **LMB** (`RT`) / **RMB** (`LT`) | Left Stick / `RT` / `LT` |
| **Radial wheel** | Select Sector / Cycle Variants | Persistent mouse cursor / **Scroll Wheel** (`LT`/`RT`) | Right Stick / `LT`/`RT` |
| **Shop / bar lists** | Previous / Next Item | **Scroll Wheel** (`menu_scroll = 1`, build 1.0.2.1) | D-Pad Up / Down |
| **Pool minigame** | Adjust Cue / Cue Stroke | **Mouse**, `A` `D` (without RMB), or `Left` `Right` / `W` `S` (`pool_controls = 1`, build 1.0.2.1) | Right Stick X / Left Stick Y |
| **World map** | Pan / Zoom / Waypoint / WASD | Drag / Scroll / Click / `WASD` at `0.50x` speed | Left Stick / Triggers / `A` |

Suggested is the default for anyone who never chose a preset. To switch to it from another preset:
- **In-game:** Press **`F1`** → **Controls** → set **Controls profile** to **Suggested (default)** (applies live; keyboard driving activates on next start if it was off).
- **Launcher:** Open **Settings** → **CONTROLS / INPUT** → set **M&K controls preset** to **Suggested (default)** (the controls file then decides; an untouched one gets Suggested).
- **Environment variable:** Set `XIAOHU_MNK_PRESET=suggested` (or `modern` to force Modern PC without modifying `controls.ini`).

### Optional Vehicle Controls (off by default)
- **Keyboard driving** (`keyboard_driving = 1` in `controls.ini`, or `XIAOHU_KEYBOARD_DRIVING=1`): in the driver's seat (not aircraft), `W` / `S` are gas / brake, `Shift` / `Ctrl` lean, and the right / left mouse buttons are `LB` / `RB`. In the Cinematic Camera, non-gameplay vehicle cameras, and while the weapon / item / radio wheel is open, `Shift`, `Ctrl`, and `Space` keep their profile bindings (e.g. Modern PC / Suggested: `Shift` equips an item, `Space` uses / stows one), and `W` / `S` leave the left stick centered while the wheel is open.
- **No vehicle camera auto-center** (`vehicle_auto_center = 0`, or `XIAOHU_VEHICLE_AUTO_CENTER=0`): with mouse and keyboard control, the camera stays where you left it. A gamepad keeps the title's **Camera → Follow Speed** / follow-delay behavior: at speed 0 the camera never centers, whatever is set here.
- **Horn / radio / headlights** (`horn = G`, `radio_wheel = Q`, `headlights = H` in `controls.ini`; unbound by default): while driving with `keyboard_driving` on, hold to sound the horn (`LS`), send D-pad Left (radio on foot, indicator / vehicle menu at the wheel), or toggle headlights (`B`). The key's on-foot action is replaced at the wheel.
- **Pilot-seat flight keys** (Classic PC, configurable with the `flight_*` bindings in `controls.ini`; unbound in Modern PC and Suggested). Hold `W` to accelerate or climb in a helicopter (`RT`) and `S` to brake or descend (`LT`). `A` / `D` work the rudder (`X` / `B`). To take off in a plane, build speed with `W` and keep it held while pulling the nose up with `Num5` or `K`. `Num8` / `I` lower the nose; `Num4` / `J` and `Num6` / `L` roll left and right. `Num+` / `Num-` are alternate throttle keys and `Num7` / `Num9` are alternate rudder keys. `Space` / `Num0` fire (`RB`) and `G` toggles the landing gear (`L3`). Turn NumLock on to use the numpad. Mouse buttons keep their trigger inputs unless a flight binding claims them. Set `flight_mouse = 1` (or `XIAOHU_FLIGHT_MOUSE=1`) to control pitch and roll with the mouse in the pilot seat.

These need build 1.0.2.1 (checked at start) and change nothing when left off.

### Vertical Shop / Bar Menus & Pool Minigame (on by default, build 1.0.2.1)
- **Menu list scrolling (`menu_scroll = 1` / `XIAOHU_MENU_SCROLL`):** while a vertical shop, bar, or purchase list menu is open, scrolling the mouse wheel up / down steps previous / next row (D-pad Up / Down, one pulse per notch). Explicitly excluded on the weapon/radio wheel, cellphone, binoculars, map zoom, and during active gameplay. Set `menu_scroll = 0` in `controls.ini` (or `XIAOHU_MENU_SCROLL=0`) to disable.
- **Pool cue aiming (`pool_controls = 1` / `XIAOHU_POOL_CONTROLS`):** while the pool minigame's cue-aiming context (`ADJUST CUE`) is active, direct camera look yields automatically so horizontal mouse movement, `A` / `D` (when `RMB` / `LT` is not held), and `Left` / `Right` arrow keys all steer Right Stick X to adjust the cue direction, while `W` / `S` remain on Left Stick Y for the cue stroke (and `RMB` + `WASD` preserves Left Stick spin / English). Set `pool_controls = 0` in `controls.ini` (or `XIAOHU_POOL_CONTROLS=0`) to disable.

- **Activities that use the right stick (`XIAOHU_ACTIVITY_STICK`):** when the title turns on input for such an activity and switches the camera's own input off (a lock, something to turn), the mouse moves the right stick until it ends, and the direct camera pauses. `XIAOHU_ACTIVITY_STICK=0` turns this off. For an activity in which the mouse does nothing (a tool in the hands), try `tools`: it adds three activities that keep the camera's input on, while no weapon is in hand; `all` adds them with a weapon too. Aiming may feel softer there.

### Puzzle drag (swipe / drag / turn minigames)
`left_stick_drag` / `right_stick_drag` (unbound by default; the **Classic PC** profile binds `Mouse4` / `Mouse5`, the side buttons): hold the key and move the mouse; that stick follows the mouse like a thumb on the stick, stays where you leave it while the key is held, and recenters on release. The camera pauses while a drag key is held. With both held, the mouse moves only the stick whose key was pressed last and the other stays where it was left, so two-stick puzzles such as hotwiring are set one stick at a time. `stick_drag_range` (mouse counts from center to a full stick, default 400; `XIAOHU_STICK_DRAG_RANGE`) sets how far to move. A side button bound to a drag no longer presses `LB` / `RB` (Tab / Q still do in the Classic PC profile).

### Analog Trigger Keys (`F11`)
A key presses a trigger all the way, but some minigames want a trigger held part of the way: the safe drill wants both triggers held at different pressures. **`F11`** turns the analog trigger keys on (a system sound plays, and a different one when they are turned off). While they are on:
- the **move right / move left** keys (`D` / `A` by default) raise and lower the **left trigger**, and the **D-pad up / down** keys (`Up` / `Down`, also `1` / `2`) raise and lower the **right trigger**;
- a trigger stays where it is when no key is held;
- those keys no longer move the left stick or press the D-pad, and the mouse buttons press no trigger.

A held key moves a trigger all the way in 0.8 s. **`F11`** again turns them off and lets both triggers go. They are off at every start. While enabled, the left trigger still has its normal in-game meaning: on foot with a weapon, raising it above halfway also engages aim (and any configured ADS look-sensitivity change). Turn F11 off for ordinary aiming. F11 remains a bindable key: if `controls.ini` also assigns an action to F11, that action fires alongside the analog-trigger toggle, like F5/F6/F8.

### Customizing Keybinds & Sensitivity (`controls.ini`)
`controls.ini` is **optional** (defaults work automatically without creating it). To customize bindings or sensitivity:
1. Edit live in **`F1` / `F10` → Controls** (which creates and saves your controls file automatically), or copy [`docs/controls.example.ini`](controls.example.ini) to `%LOCALAPPDATA%\victory\controls.ini` (or point `XIAOHU_CONTROLS_INI` to your file).
2. Edit any key or sensitivity value and restart the game. The four `right_stick_*` bindings can also be changed live in **F10 → Controls**. They act only while the mouse is idle, and only in mouse & keyboard mode (with `XIAOHU_CONTROLS=pad` the keyboard stand-in pad keeps `I` `J` `K` `L`).

The menu saves `controls.ini` as UTF-8. It reads UTF-16 files with a byte order mark and converts them to UTF-8 on the first save. Editing a setting or binding keeps an existing UTF-8 byte order mark. When no `controls.ini` was read at start, the first save makes a new file and never writes over one that appeared since (or one that could not be read); the save then fails with a note instead.

### Showing PC Key-Cap Button Prompts In-Game
To replace in-game Xbox controller icons with PC Keyboard key caps, set in `victory-settings.txt`:
```ini
XIAOHU_PROMPTS=keys
```

---

## 2. Controller settings

The launcher's **Controller** tab and **F1 > Controller** have the same rows and keep them in the same file. What is changed in the menu is in effect at once, except for the rows marked for a restart; what is changed in the launcher counts from the next start.

- **Sticks**, each on its own: sensitivity (50 to 200 %), response curve (linear, or quadratic for finer aim) and dead zone (for a worn stick that drifts). A dead zone for both triggers.
- **Vibration**: its strength from off to 150 %, and the trigger motors of an Xbox One or Series controller.
- **PlayStation controller**: how it is read (auto, direct, or as an Xbox controller through Steam Input or DS4Windows), button icons, adaptive triggers and their resistance, and the light bar (its own, the game's colours, one colour, or off).
- **Buttons**: another button, a key, a menu action or nothing for every button and paddle. In the F1 menu they are under **Controller Bindings**, which also has the `Create +` combinations of PlayStation controllers and finds a button when you press it. The paddles, Share and Guide of an **Xbox controller** cannot be set here: Windows does not pass them on to games. Give the paddles and Share a job in the **Xbox Accessories** app instead.

With every row at its default the game gets the controller exactly as it is.

**The launcher with a controller.** While the launcher's window is in front, a controller Windows knows as an Xbox one works in it: D-pad or left stick moves, **A** chooses, **B** goes back, **LB** / **RB** turn the pages, the right stick scrolls. Windows' own question boxes and folder windows need a mouse or keyboard. A DualSense works there only through Steam or DS4Windows. `XIAOHU_LAUNCHER_PAD=0` (as a Windows variable) turns it off.

**Two controllers.** Only the one you play with vibrates; one left untouched for a few seconds meanwhile stays still (`XIAOHU_RUMBLE_IDLE_PAD=1`: both). A DualSense is not read while an Xbox controller is connected, since it may be the same one, passed on by Steam or DS4Windows. If you really have both, set **PlayStation controller** to direct.

**While another window is in front** the controller goes on playing, for those who play on a television. `XIAOHU_PAD_FOCUS_ONLY=1` stops that.

---

## 3. PlayStation DualSense / DualSense Edge / DualShock 4

`victory.exe` includes **native HID support** over **both USB and Bluetooth** — no third-party remappers needed!

1. **Close DS4Windows and Steam completely** before launching! Both tools intercept or create virtual Xbox controllers that conflict with native HID polling.
2. Connect your DualSense or DualShock 4 via USB or Bluetooth and start the game from `Xiaohu-Launcher.cmd`.
3. **PlayStation Prompts** (`Cross`, `Circle`, `Square`, `Triangle`, `L1`–`R2`, `Touchpad`) activate **automatically** when `XIAOHU_PROMPTS=auto` detects a PlayStation controller.
4. **Adaptive Triggers** can be turned on in the launcher's **Controller** tab or in F1 > Controller (`XIAOHU_DS_TRIGGERS=1`), with the resistance light, normal or strong. On DualSense pads, 95% of trigger travel reads as fully pressed (with or without adaptive trigger resistance) so worn triggers or resistance effects never stop hold prompts or workout reps short of 1.0.
5. **Optional Customization** (in `victory-settings.txt`):
   - `XIAOHU_DS_LIGHTBAR=FF0080` (any colour by its number; the Controller tab has the common ones, the game's own and off)
   - `XIAOHU_DS_TRIGGER_RUMBLE=1` (mirrors game rumble motors onto adaptive triggers)
   - `XIAOHU_PROMPTS=xbox` (if you prefer Xbox ABXY icons on a PlayStation pad)

When SDL is unavailable, the startup log identifies XInput and the native PlayStation HID reader. With `XIAOHU_DUALSENSE=0`, it reports XInput only.

---

## 4. Native `mods\` Loader & Trainers (WorldSmith / Z-ROX / Kerosene)

`victory.exe` loads `.dll` and `.asi` mods natively at startup — no `xinput1_4.dll` proxy needed:

1. Create a **`mods`** folder inside your `Xiaohu\` folder (`Xiaohu\mods\`).
2. Drop your trainer `.dll` or `.asi` (e.g., `worldsmith.dll`) into `Xiaohu\mods\`.
   - **Keys used twice:** with a script-hook plugin host loaded, `F7` (first-person view) and `F8` (vehicle camera) belong to its trainer; both settings are in the `F1` menu (`XIAOHU_MOD_KEYS=ours` gives the keys back). `F11` still switches our analog trigger keys, also when the trainer uses it (for flying without collision, for example): press it twice, or give the trainer another key.
   - **Script-hook plugin folders:** when a recognized script-hook plugin host DLL is present in a mods folder and loads successfully, `victory.exe` leaves every `.asi` file in that same folder to the host so plugins are not loaded twice or before the host they import. If the host DLL fails to load, `victory.exe` falls back to loading those `.asi` files itself. To have a standalone `.asi` loaded directly without a plugin host in the same folder, put it in another mods folder, such as `%LOCALAPPDATA%\victory\mods`.
3. **Z-ROX Controller Hold (`XIAOHU_TRAINER=1`):** When `XIAOHU_TRAINER=1` is set, `victory.exe` maps the shared Z-ROX memory page (`0x5A52_4F58_0000`) so navigating the Z-ROX menu on a gamepad pauses D-Pad / A / B / LB / RB inputs in-game automatically.
4. Set `$env:XIAOHU_NO_MODS = '1'` if you want to temporarily boot with all mods disabled.

With Classic PC controls, hold Tab and press Q to switch item-wheel panels while driving. Q alone still opens the vehicle radio. In a non-gameplay vehicle camera, Ctrl keeps its Back binding and the movement keys can navigate menus.
