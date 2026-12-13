// The entries of `by_hash::BOUNDED_SCALAR_READS`: data only, read by the code
// there (which says what an entry means); not part of the translator's global
// identity (`crate::sources`): each program's cache key takes what applies to
// it (`crate::emit::rules_for`). Active only when `XIAOHU_EXTRA_SHADER_FIXES=1`.
&[
    // Mirror makeup decoration blur shaders: read with count=7 over a 16-byte
    // (2-pair) SRV. Unbounded `BYTES_IN_HEAP` reads past byte 16 pull adjacent
    // blur constants and saturate face alpha; forcing bounded host SRV slots
    // lets D3D12 return 0 past the end of the 16-byte SRV.
    0xfd67_a8f1_ed9d_bd52,
    0x99c7_7b68_6a2d_332c,
]
