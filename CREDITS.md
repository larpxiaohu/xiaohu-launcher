# Credits

Xiaohu builds on other people's work. Thank you to:

- **VIctory** (trustno1-coder/VIctory-NVIDIA): the original project everything started from.
- **larp** (larpcity/larp): the v3 base, its shader fixes, many later fixes and speed-ups, and the Intel Arc fixes.
- **Darner** (TrustNo1/Darner, tyr0nsur/Darner) and **VI-Patch** by ZiZc3: the weather fix.
- **vodka** (skuza-oss/vodka): ideas for performance.
- **VIctory-Intel-Arc** (MRSEEO/VIctory-Intel-Arc): ideas for Intel Arc support.
- **larp-amd** (iceboerg00/larp-amd): ideas for AMD support.
- **JustCity** (JustNowaa/JustCity): ideas from comparing builds.
- **foxhound**: ideas from comparing builds.
- **Coroq** (InternalEXE/coroq, GPL-3.0-or-later): ideas for timers, memory, controllers, start and window handling, and places
  it found in the game. The code for them here is our own, but for the march through fog, air and clouds
  (`shaders/replace-candidates/fog_march.hlsli`): taken over from it and changed, copyright (C) 2026 the Coroq
  contributors.
- **larp-more-better** (GPL-3.0): the finds that the game counts a save's wait for memory in frames, and that its memory
  for materials can run out. The code for both here is our own.
- **vi-ultrawide** (outcome/vi-ultrawide): the ultrawide HUD idea.
- **Larp More Better** (larp-more-better, GPL-3.0-or-later): four faults of the game it mends and the places it found
  for them (a pool without room, the brightness while the phone is opened, loading screens without a limit, prompts
  on the handbrake key). The code for them here is our own.
- NVIDIA DLSS, frame generation, Reflex and Streamline; AMD FSR; Intel XeSS: upscaling and frame generation.
- Tracy and PresentMon: measuring frame times.

And to every tester who sent logs and reports.
