# The neural forecast (`XIAOHU_BRAIN_NEURAL`)

A small neural network that says when the graphics card will be done with the frame of the
game tick that is about to begin. "Quicker controls" starts the tick by that.

- In the game: `crates/xiaohu-gpu/src/reflex/forecast.rs` (inputs, comparison with the rule),
  `crates/xiaohu-gpu/src/brain/net.rs` (runs the network), `reflex/forecast.bin` (its weights).
- A last layer that learns while the game runs: `reflex/learns.rs`, `learns.py`.
- Here: `forecast.py` makes the weights and the test `reflex/forecast-test.bin`, `netfile.py`
  writes the file.

## What it was taught with
Present traces of 64 runs of 24 and 25 December 2026, 234,597 ticks and 622,501 questions:
18 standing still, 11 with the camera turning, 35 walking, all of them from a few saved places.
Two layers of 96 (the second added to the first) and a straight way round both, 14,382 weights
of 8 bits, 17 KB.

Not in it: cutscenes, runs with a frame rate limit of 30, runs that recorded pictures. One
graphics card, one processor, one preset, frame generation at 2x with few exceptions. No data
of players. The network's weights never change in the game, and nothing is sent anywhere.

**Other PCs.** What hangs on the processor, a frame's way from the tick to its sending and its
wait at the card, is stretched by chance while the network learns. Without that it was up to
twice as bad as the rule where those shares were made 0.6 or 1.6 times as large; with it the
error stays the same. Those are made-up PCs: no other one has been tried.

## The last layer, which learns in the game
The card's time beats with two and four frames, and how high the beat is depends on the scene.
So five numbers (1, that beat in three parts, the network's own answer) are weighed and added
to the answer, at most 0.15 of a frame's time. Once a frame, when the card is done with it, the
weights are moved towards what would have been right: a Kalman filter for weights that drift.
It starts from nothing and forgets everything at a load, a cutscene, a menu and a change of the
size rendered. It takes some hundred frames to learn a beat. After a break, the
rolling input times stay available, but old predictions cannot train the new layer
or count towards the next decision.

The hold compares up to 256 completed predictions. The network needs at least 128,
more than a 2% reduction in total error, no increase in unevenness and no extra
errors over 3 ms to start. To stay in use it must still have lower total error.
It may then have up to 1% more unevenness and two extra errors over 3 ms.

## What came of it
The error of "when is the card done with this tick's frame", from the last frame it has
finished on, with two or three frames under way; as a share of the simple rule's error. "Uneven"
is how much the error changes from one tick to the next: a tick comes as much too early or too
late as the forecast is off, so that is how rough the game's steps get. In brackets: in how many
of 64 runs it is worse than the rule.

Each run was forecast by a network that had not seen it. Above, one that had seen nothing of
that scene at all (standing, turning, walking); below, one that had seen other runs of it.

| | error | uneven | over 3 ms off | where the time jumps | worst 1 % of the frames |
|---|---:|---:|---:|---:|---:|
| **scene never seen** | | | | | |
| the network | 0.893 (0) | 0.805 (2) | 0.786 (1) | 0.924 (25) | 0.884 (1) |
| and the last layer | 0.888 (0) | 0.800 (0) | 0.771 (1) | 0.922 (21) | 0.885 (1) |
| as the game goes by it | 0.915 (0) | 0.824 (1) | 0.808 (3) | 0.957 (24) | 0.935 (7) |
| **other runs of known scenes** | | | | | |
| the network | 0.848 (0) | 0.751 (0) | 0.714 (1) | 0.872 (9) | 0.845 (1) |
| and the last layer | 0.845 (0) | 0.753 (0) | 0.709 (1) | 0.873 (9) | 0.846 (1) |
| as the game goes by it | 0.870 (0) | 0.767 (0) | 0.740 (1) | 0.899 (11) | 0.895 (4) |

"As the game goes by it": only where it was the better one lately, no less even and not more
often far off; that was so for 83 % and 92 % of the ticks. The jumps are picked by the true
time (over 10 % off the median of the last 2 s), which nobody knows beforehand, so a forecast
that is always a little too high looks good there: do not judge by that column alone.

These runs also served to choose the network. **Nothing has been measured in the game yet**:
not the delay between hand and screen, not the evenness, not the frame rate, and no other card.
By a simulation of the hold even a perfect forecast shortens the delay by about half a
millisecond only. In the engine a step takes 0.7 us, 2 to 4 us with cold caches; the inputs and
the last layer come on top. The ignored `forecast_time` test times a simulated tick,
including scoring and learning, both with and without a second question after a
frame finishes. It excludes startup, lock contention and the wait itself.

## Put another in its place
Same 43 inputs, same 6 outputs (the time of this tick's frame, the next, the 4th and the 8th,
less 1, as shares of the usual time; one that means nothing yet; and the one that is used:
until this tick's frame is done, in shares of the usual time beyond the rule). Any layers that
`netfile.py` knows, with up to 4 MiB of convolution history across all layers.
Copy `forecast.bin` and `forecast-test.bin`. The first
five outputs are not used in the game yet: they help the learning.
