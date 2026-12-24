#ifndef XIAOHU_LOOP_BOUNDS_INCLUDED
#define XIAOHU_LOOP_BOUNDS_INCLUDED

// Ends for loops whose number of turns is read from title memory. The translation leaves a loop after
// 4,096 turns whatever its data says; a source written by hand has only the ends it was given, and a count
// read before its bytes arrived can be four billion: the card then stands until the driver removes it.
// The build compiles a source that includes this file once more with XIAOHU_LOOP_BOUNDS into
// `loop-bounds/` (README, "Builds with an end for every loop"). Without the define each macro is its first
// argument, so the ordinary build sees the tokens it saw before.
//
// Each caps the count once, ahead of the loop: nothing is added to a turn.
#ifdef XIAOHU_LOOP_BOUNDS
#define XIAOHU_AT_MOST(n, most) min((n), (most))
#define XIAOHU_AT_LEAST(n, least) max((n), (least))
#else
#define XIAOHU_AT_MOST(n, most) (n)
#define XIAOHU_AT_LEAST(n, least) (n)
#endif

#endif
