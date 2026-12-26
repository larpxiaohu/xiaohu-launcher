#ifndef XIAOHU_GROUP_VOTE_INCLUDED
#define XIAOHU_GROUP_VOTE_INCLUDED

// A mesh group whose every vertex ends up past the same side of the picture draws nothing, and one
// of an instance the title hides neither. The title has programs that throw such groups out ahead of
// the draw, but not for plants with bones: their mesh programs run every group of every instance.
// The build compiles a source that includes this file once more with XIAOHU_GROUP_VOTE into
// `group-vote/` (README, "Builds with a vote of the group"); `XIAOHU_GROUP_VOTE=1` loads it. Without
// the define nothing changes.
//
// The host's zero (`ud[4].y`) carries the vote's live switch there: bit 0 the vote, the rest the zero.
#ifdef XIAOHU_GROUP_VOTE
#define XIAOHU_VOTE_ON(word) (((word) & 1u) != 0u)
#define XIAOHU_VOTE_ZERO(word) ((word) >> 1u)
#endif

#endif
