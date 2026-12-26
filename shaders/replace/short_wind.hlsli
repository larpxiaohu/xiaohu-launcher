#ifndef XIAOHU_SHORT_WIND_INCLUDED
#define XIAOHU_SHORT_WIND_INCLUDED

// The foliage programs with less work one behind the other. A small foliage draw keeps one to three groups on
// a shader core: it lasts as long as ONE thread's way through the program, so only what stands in that way counts.
// The build compiles a source that includes this file (in the `.hlsl` itself) once more with XIAOHU_SHORT_WIND
// into `short-wind/`, which `XIAOHU_FOLIAGE_SHORT_WIND=1` loads. Without the define the ordinary build sees the
// tokens it saw before. What the define leaves out has no part in the result:
//   - The wind of an instance the title hides in this view (its bit is read before the wind, not after): every
//     vertex of it goes to 0,0,0,1.
//   - With a distance fade of exactly 0, the branches, the vertex's own rig level and the wind they need:
//     the title's own last step is (those - trunk) * fade + trunk. Not the same only if they are not finite.
//   - With a fade between 0 and 1 the two wind samples of an instance are read side by side, one by the even and
//     one by the odd threads of a wave, instead of one after the other by all.

#endif
