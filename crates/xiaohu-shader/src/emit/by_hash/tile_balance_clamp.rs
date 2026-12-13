// The entries of `by_hash::TILE_BALANCE_CLAMP`: data only, read by the code
// there (which says what an entry means); not part of the translator's global
// identity (`crate::sources`): each program's cache key takes what applies to
// it (`crate::emit::rules_for`). Active only when `XIAOHU_EXTRA_SHADER_FIXES=1`.
&[
    // CS_ShadowTileBalanceRTCost: indexes a 12-entry VGPR array (v11..v22) in
    // a loop `for i in lo..=hi`. Out-of-range `hi > 11` runs to the compute
    // loop cap; capping the loop at 12 iterations is bit-identical for all
    // valid inputs (`0 <= lo <= hi <= 11`) and stops runaway lanes.
    0x7b2c_3c1d_b229_8f44,
]
