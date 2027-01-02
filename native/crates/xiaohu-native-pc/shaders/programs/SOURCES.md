# Where the sources of these programs are

Each `<name>.dxil` here is compiled from `<name>.compute.hlsl`, `<name>.mesh.hlsl`, or `<name>.pixel.hlsl`, which lies beside it or in `native/shaders/replace` (with the `.hlsli` files it names).
`<name>.tabled.dxil` is the same source with the switch that `<name>.compute.tabled` there stands for. A program without a source does not belong here:
the test `every_program_that_comes_compiled_has_its_source` (`src/kept_out.rs`) looks for that.

`3b471c122be79b3e.reads` and `4fb416369fc50b6e.reads` are `native/shaders/nvidia/hidden_groups.hlsli` with a word more. `native/tools/cull-reads.ps1` makes both (`-Check` as below).
An empty one was not made yet: the pack's own program runs.

`89a622617919c92a.short` and `89a622617919c92a.short_pair` are `native/shaders/nvidia/89a622617919c92a.mesh.hlsl` with `XIAOHU_SHORT_CHAIN` and `XIAOHU_SHORT_PAIR` (`foliage_mesh_short.hlsli`). `native/tools/short-leaves.ps1` makes both (`-Check` as below).
An empty one was not made yet: the pack's own program runs.

`be6ce5d849d51127` and `922e1d0ee1e19a85` are one source, `sun_chequered.hlsli`, with a word more or less. `native/tools/sun-chequered.ps1` makes both (`-Check`: says whether the two here are what it makes).
