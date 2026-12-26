"""The last layer of the neural forecast, the part that learns while the game runs: the same as
crates/xiaohu-gpu/src/reflex/learns.rs, to try it on recorded runs and to test that one.

Licensed under GPL-3.0-or-later.

    share = answers(net, run['x'])[:, 5]
    better = behind(run, share)

`run` as `questions` in forecast.py makes it. A frame is learned from once, as the card is done
with it, by the last question before its tick; a question sees nothing of what came later.
"""

import numpy as np

MOST, HEAVIEST, UNSURE, DRIFT, USUAL = 0.15, 2.0, 0.2, 1e-4, 0.02
EARLIER, LATER = -0.5, 1.0
LOAD = 500.0  # ms without a frame: a load, and it begins anew


def seen(m, share):
    """`seen` in forecast.rs: 1, the beats of two and of four frames, the network's answer."""
    four, off = ((0.3, 0.0), (0.0, 0.3), (-0.3, 0.0), (0.0, -0.3))[m % 4]
    return np.array([0.3, -0.3 if m % 2 else 0.3, four, off, min(max(share, -0.3), 0.3) * 10])


class Learns:
    def __init__(self, d=5):
        self.weights, self.spread = np.zeros(d), np.eye(d) * UNSURE

    def says(self, x):
        return min(max(float(self.weights @ x), -MOST), MOST)

    def learn(self, x, off):
        rest = off - self.weights @ x
        trust = min(USUAL / max(abs(rest), 1e-9), 1.0)
        doubt = self.spread @ x
        whole = 1 + trust * max(x @ doubt, 0)
        gain = doubt * trust / whole
        self.weights = np.clip(self.weights + gain * rest, -HEAVIEST, HEAVIEST)
        less = self.spread - np.outer(gain, doubt)
        left = less @ x
        less = less + trust / whole**2 * np.outer(doubt, doubt) - np.outer(left, gain)
        less += DRIFT * np.eye(len(x))
        by = np.sqrt(np.minimum(UNSURE / np.maximum(np.diag(less), 1e-12), 1))
        self.spread = (less + less.T) / 2 * by * by[:, None]


def behind(run, share):
    """The network's answers with what this layer adds, for each question of a run in order."""
    m, t = run['m'].astype(int), run['t']
    k = m - np.round(run['x'][:, 41]).astype(int)
    share = np.clip(np.asarray(share, float), EARLIER, LATER)
    truth = np.clip(run['y'][:, 5].astype(float), EARLIER, LATER)
    learns, waiting, done, out = Learns(), {}, k[0], np.empty(len(m))
    for i in range(len(m)):
        if i and t[i] - t[i - 1] >= LOAD:
            learns, done = Learns(), k[i]
            waiting.clear()
        while done < k[i]:
            done += 1
            x, off = waiting.pop(done, (None, np.nan))
            if np.isfinite(off):
                learns.learn(x, off)
        x = seen(m[i], share[i])
        out[i] = min(max(share[i] + learns.says(x), EARLIER), LATER)
        # (`truth` is known when that frame has landed, and not used before.)
        waiting[m[i]] = x, truth[i] - share[i]
    return out
