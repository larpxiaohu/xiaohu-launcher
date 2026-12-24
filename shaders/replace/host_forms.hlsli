#ifndef XIAOHU_HOST_FORMS_INCLUDED
#define XIAOHU_HOST_FORMS_INCLUDED

// The forms a replacement written on an NVIDIA card needs on another maker's. The build compiles a
// source that includes this file once more with XIAOHU_PORTABLE_FORMS into `portable/` (README,
// "Builds for a card of another maker"). Without the define every macro is its argument, so the
// ordinary build sees the tokens it saw before.
#include "view_heap_layout.hlsli"

#ifdef XIAOHU_PORTABLE_FORMS
// The host's zero added to a user-data row: the translation declares that dword on NVIDIA only.
// Elsewhere it lies past the root constants, and what is read there picks the tables.
#define XIAOHU_HOST_ZERO(word) 0u
// A heap index every lane holds alike, made scalar: in a pixel program a handle made from a
// per-lane register can leave the heap (the translation's XIAOHU_AMD_HEAP_FIRST_LANE).
#define XIAOHU_FIRST_LANE(index) WaveReadLaneFirst(index)
// The same for a finished slot, kept in the heap also where only helper lanes run.
#define XIAOHU_ONE_SLOT(slot) min(WaveReadLaneFirst(slot), NULL_SLOT)
// The slot of a buffer whose size is asked: a handle of its own that shares neither the handle
// nor the index value of the buffer's loads, or the driver's compiler reads a null pointer.
#define XIAOHU_SIZE_SLOT(slot) NonUniformResourceIndex(min(WaveReadLaneFirst(slot), NULL_SLOT))
#else
#define XIAOHU_HOST_ZERO(word) word
#define XIAOHU_FIRST_LANE(index) index
#define XIAOHU_ONE_SLOT(slot) slot
#define XIAOHU_SIZE_SLOT(slot) slot
#endif

#endif
