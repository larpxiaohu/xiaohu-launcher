# Where the sources of these programs are

Each `<name>.dxil` here is compiled from `<name>.compute.hlsl`, `<name>.mesh.hlsl`, or `<name>.pixel.hlsl`, which lies beside it or in `native/shaders/replace` (with the `.hlsli` files it names).
`<name>.tabled.dxil` is the same source with the switch that `<name>.compute.tabled` there stands for. A program without a source does not belong here:
the test `every_program_that_comes_compiled_has_its_source` (`src/kept_out.rs`) looks for that.

`3b471c122be79b3e.reads` and `4fb416369fc50b6e.reads` are `native/shaders/nvidia/hidden_groups.hlsli` with a word more. `native/tools/cull-reads.ps1` makes both (`-Check` as below).
An empty one was not made yet: the pack's own program runs.

`89a622617919c92a.short` and `89a622617919c92a.short_pair` are `native/shaders/nvidia/89a622617919c92a.mesh.hlsl` with `XIAOHU_SHORT_CHAIN` and `XIAOHU_SHORT_PAIR` (`foliage_mesh_short.hlsli`). `native/tools/short-leaves.ps1` makes both (`-Check` as below).
An empty one was not made yet: the pack's own program runs.

`be6ce5d849d51127` and `922e1d0ee1e19a85` are one source, `sun_chequered.hlsli`, with a word more or less. `native/tools/sun-chequered.ps1` makes both (`-Check`: says whether the two here are what it makes).

`8dd8d739047fe557.fast` (`CS_GenerateShaderBinOffsets`) is compiled from `8dd8d739047fe557.fast.compute.hlsl` here:
`dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 8dd8d739047fe557.fast.dxil 8dd8d739047fe557.fast.compute.hlsl`

`be6ce5d849d51127.lean` and `922e1d0ee1e19a85.lean` are `sun_chequered.hlsli` with `SUN_LEAN 1`. `native/tools/sun-chequered-lean.ps1` makes both. An empty one was not made yet: the regular hand-written program runs.

`f0c91b4d2578f5bf.lean.tabled` is `native/shaders/replace/f0c91b4d2578f5bf.compute.hlsl` with `XIAOHU_MATERIAL_MASKS_LEAN` and `XIAOHU_NATIVE_PACK_TABLES`. `native/tools/material-masks-lean.ps1` makes it. An empty one was not made yet: the pack's own program runs.

`71883e40620a567a.rested.wide` and `71883e40620a567a.rested.wide.tabled` (`MIRROR_WIDE`) are compiled from `71883e40620a567a.rested.wide.compute.hlsl` (with `-D TABLED=1` for `71883e40620a567a.rested.wide.tabled.dxil`).
`2da4beb386509b77.fast`, `3d002bca51069e01.fast`, and `f753697c1c03772b.fast` (`CS_AlphaTransmission*`, `ALPHA_BLUR_FAST`) are compiled from the matching `<hash>.fast.compute.hlsl` files here. Empty `.dxil` placeholders fall back to the pack's own programs.

`64ea0f3428db6a24.early`, `64ea0f3428db6a24.early_pair`, `6539386abadf88c7.early`, and `6539386abadf88c7.early_pair` (`LEAF_PIXELS_FAST`) are compiled from the matching `.pixel.hlsl` wrappers (`leaf_pixels_early.hlsli`).
`47ec43235084505f.dry`, `47ec43235084505f.dry_pair`, `b0e293b1b8fa5a77.dry`, and `b0e293b1b8fa5a77.dry_pair` (`TRUNK_DRY_FAST`) are `native/shaders/nvidia/{47ec43235084505f,b0e293b1b8fa5a77}.pixel.hlsl` with `XIAOHU_TRUNK_DRY_FAST`.
`native/tools/leaf-pixels-fast.ps1` makes all eight (`-Check` as above). Empty `.dxil` placeholders fall back to the pack's own programs.

`903776ba469c8bac.wind`, `903776ba469c8bac.wind_pair`, `fe660f2d6d57de76.wind`, and `fe660f2d6d57de76.wind_pair` (`TRUNK_FAR_WIND_FAST`) are `native/shaders/nvidia/{903776ba469c8bac,fe660f2d6d57de76}.mesh.hlsl` with `XIAOHU_TRUNK_FAR_WIND` (and `XIAOHU_PAIR_HALVES` for `_pair`).
`native/tools/trunk-far-wind-fast.ps1` makes all four (`-Check` as above). Empty `.dxil` placeholders fall back to the pack's own programs.

`89a622617919c92a.wind` and `89a622617919c92a.wind_pair` (`LEAF_FAR_WIND_FAST`) are `native/shaders/nvidia/89a622617919c92a.mesh.hlsl` with `XIAOHU_LEAF_FAR_WIND` (and `XIAOHU_PAIR_HALVES` for `_pair`).
`native/tools/leaf-far-wind-fast.ps1` makes both (`-Check` as above). Empty `.dxil` placeholders fall back to the pack's own programs.

`2dc364df5d3278b8.quarter`, `940c2635dc1312f4.quarter`, `34fb51b8a0312e82.quarter.active`, and `34fb51b8a0312e82.quarter.rested` (`GATHER_QUARTER` / `GATHER_WIDE_REST`) are compiled from the matching `<stem>.compute.hlsl` files here.
`2dc364df5d3278b8.fast`, `940c2635dc1312f4.fast`, and `34fb51b8a0312e82.active.fast` (`GATHER_ACTIVE_FAST`) are compiled from the matching `<stem>.compute.hlsl` files here.

`1cd9bc634417a981.nolamp` (`TILED_NOLAMP`) is compiled from `1cd9bc634417a981.nolamp.pixel.hlsl` (`native/tools/tiled-nolamp.ps1`).
`0e90505eff274aa4.fast` (`PROJ_DECAL_FAST`) is compiled from `0e90505eff274aa4.fast.compute.hlsl` (`native/tools/proj-decal-fast.ps1`).
`71883e40620a567a.fast` and `71883e40620a567a.fast.tabled` (`MIRROR_RESOLVE_FAST`) are compiled from `71883e40620a567a.fast.compute.hlsl` (with `-D TABLED=1` for `.tabled.dxil`). Empty `.dxil` placeholders fall back to the pack's own programs.

`8cb27ccf2d50c606.fast` (`CS_ScreenProbes_RadianceSpatialFilter`, `SPATIAL_FILTER_FAST`) is compiled from `8cb27ccf2d50c606.fast.compute.hlsl` here:
`dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 8cb27ccf2d50c606.fast.dxil 8cb27ccf2d50c606.fast.compute.hlsl`

`117143a278e9a631.fast` and `117143a278e9a631.rested` (`CS_ScreenSpaceBentConesCheckerboard`, `BENT_CONES_FAST`) are compiled from `117143a278e9a631.fast.compute.hlsl` and `117143a278e9a631.rested.compute.hlsl` here:
`dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 117143a278e9a631.fast.dxil 117143a278e9a631.fast.compute.hlsl`
`dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo 117143a278e9a631.rested.dxil 117143a278e9a631.rested.compute.hlsl`

`cb6adcc6da2613ff.fast` (`CS_ScreenProbes_EvaluateRayRequests_RayBinning`, `EVAL_RAYS_FAST`) is compiled from `cb6adcc6da2613ff.fast.compute.hlsl` here:
`dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo cb6adcc6da2613ff.fast.dxil cb6adcc6da2613ff.fast.compute.hlsl`
Empty `.dxil` placeholders fall back to the pack's own programs.

`fd46520032208bed.fast` is `fd46520032208bed.fast.compute.hlsl` (`CS_ComputeLuminanceBilateralGrid`, `BILATERAL_GRID_FAST`). `native/tools/bilateral-grid.ps1` makes it (`-Check` as above). Empty `.dxil` placeholders fall back to the pack's own program.
