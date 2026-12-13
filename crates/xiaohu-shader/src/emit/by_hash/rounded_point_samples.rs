// The entries of `by_hash::ROUNDED_POINT_SAMPLES`: data only, read by the code
// there (which says what an entry means); not part of the translator's global
// identity (`crate::sources`): each program's cache key takes what applies to
// it (`crate::emit::rules_for`). Active only when `XIAOHU_EXTRA_SHADER_FIXES=1`.
&[
    // CS_MinMaxGenerateMipMaps: on NVIDIA, point-sampling non-power-of-two
    // sun-shadow atlases (1280px medium / 1536px low) at u = n * (1/w) can
    // land on texel n - 1 instead of n when IEEE f32 rounding places
    // u * w slightly below n, shifting min/max pyramid levels 4-7 by 1 texel
    // and classifying 16x16 tiles of lit ground as shadowed.
    0x52a8_6f2c_41d1_882b,
]
