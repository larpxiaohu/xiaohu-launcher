"""Trains the network that forecasts the card's time for the hold of the game's tick
(crates/xiaohu-gpu/src/reflex/forecast.rs) and writes its weights and its test.

Licensed under GPL-3.0-or-later.

    python forecast.py train runs.txt --out <folder>    forecast.bin, forecast-test.bin, the table of errors
    python forecast.py folds runs.txt                   each scene once left out, to choose by

runs.txt has a line for each run: a present trace (XIAOHU_PRESENT_TRACE=<file.csv>), the
seconds of play in it, the scene, and what it is for: train, or hidden (only scored):
    <file.csv>;<from>;<to>;<scene>;<train|hidden>
Needs numpy and torch, for the processor alone. See forecast.md for what the network in the
tree was trained with, and what came of it.

What it learns: a tick is about to begin. The card is two or three frames behind. When will
it be done with the frame of this tick? Asked at the tick, at each frame the card finishes in
the 18 ms before it, and at one moment by chance there, as the hold asks. What a row holds was
known at that moment; `inputs` below and `Forecast::inputs` in Rust make the same numbers.
What learns in the game itself is in learns.py.
"""

import argparse
import csv
import os
import struct
import sys

for name in ('OMP_NUM_THREADS', 'OPENBLAS_NUM_THREADS', 'MKL_NUM_THREADS'):
    os.environ.setdefault(name, '2')
import numpy as np  # noqa: E402

LONG = 60.0  # ms: a longer frame is a hitch or a load, not the card's work
SEEN = 0.1  # ms: what the thread that sees the card's ends needs to say so
KEPT = 16
INPUTS = 43
WAYS, DEPTHS = [26, 30, 34, 39], [35, 36, 37, 38]  # tick to sending, sending to done
HS = (1, 2, 4, 8)
# The four frames ahead, one that is not used (once the chance of a heavy moment; it is taught
# nothing), and until this tick's frame is done.
OUTPUTS = 6
LOW, HIGH = -0.35, 0.6  # shares of the rule's time

# ----------------------------------------------------------------------- the runs


def read(path):
    """tick, sent, done (ms from the first picture) and the title's lists, a row a frame."""
    frames = {}
    with open(path, newline='') as f:
        rows = csv.reader(f)
        head = next(rows)
        at = {name: i for i, name in enumerate(head)}
        base = None
        for row in rows:
            if len(row) != len(head):
                continue
            if base is None:
                base, hz = int(row[2]), int(row[1])
            tick = int(row[at['tick_qpc']])
            if not row[6].startswith('ngx') or tick == 0 or tick in frames:
                continue
            lists = row[at['lists']] if 'lists' in at and row[5] == 'generated' else ''
            done = (int(row[4]) - base) * 1e3 / hz if int(row[4]) else np.nan
            frames[tick] = ((tick - base) * 1e3 / hz, (int(row[2]) - base) * 1e3 / hz, done,
                            int(lists.partition('=')[0] or 0))
    return np.array([frames[k] for k in sorted(frames)]).reshape(-1, 4)


class Rule:
    """The hold's own: the middle one of 16, smoothed by an eighth (`Hold::learn_period`)."""

    def __init__(self):
        self.last, self.period = [], 0

    def push(self, ms):
        us = int(ms * 1000)
        self.last = (self.last + [us])[-16:]
        mid = sorted(self.last)[len(self.last) // 2]
        self.period = ((self.period * 7 + min(max(us, mid * 4 // 5), mid * 5 // 4)) // 8
                       if self.period else mid)


def inputs(t, m, k, tick, sent, done, lists, took, rule):
    """What is known at `t`, before tick `m`, with `k` the newest frame the card has
    finished. None where too little is. `Forecast::inputs` in forecast.rs is this."""
    last = took[max(k - KEPT + 1, 0):k + 1][::-1]
    if len(last) < KEPT or not rule:
        return None
    lo = np.searchsorted(done[:k + 1], done[k] - 2000)
    window = took[max(lo, 1):k + 1]
    window = window[(window > 0.5) & (window < LONG)]
    if len(window) < 30:
        return None
    last = np.where(last > 0, np.minimum(last, LONG), rule) / rule - 1
    count = lists[k - 3:k + 1][::-1]
    mean, counted = max(count.mean(), 1.0), count.min() > 0
    x = [*np.clip(last, -0.6, 1.5), last[:4].mean(), last[:8].mean(), np.median(window) / rule - 1]
    x += list((count / mean - 1) * counted)
    for q in range(k + 1, k + 4):
        if q < m and sent[q] <= t:
            x += [1.0, (lists[q] / mean - 1) * counted, min((t - sent[q]) / rule, 3),
                  min(min(sent[q] - tick[q], 300) / rule, 6)]
        else:
            x += [0.0, 0.0, 0.0, 0.0]
    x += [min(min(done[k - i] - sent[k - i], 200) / rule, 4) for i in range(4)]
    x += [min(min(sent[k] - tick[k], 300) / rule, 6), min((t - done[k]) / rule, 3), m - k,
          min(max((t - tick[m - 1]) / rule - 1, -1), 2)]
    return np.clip(x, -8, 8)


def questions(frames, frm, to, seed):
    """inputs, targets (shares of the rule), the rule's time, whether it is the tick itself."""
    tick, sent, done, lists = frames.T
    n = len(frames)
    took = np.zeros(n)
    took[1:] = np.nan_to_num(np.diff(done))
    took[took <= 0.5] = 0
    ends = np.where(np.isnan(done), np.inf, done)
    heavy = heavy_moments(took, ends)
    rule, pushed, rng, rows = Rule(), 0, np.random.default_rng(seed), []
    for m in range(2, n):
        lo = max(tick[m] - 18, tick[m - 1] + 1)
        asked = [tick[m]]
        if tick[m] > lo:
            asked += [e + SEEN + 0.02 for e in ends[max(m - 6, 0):m] if lo <= e < tick[m] - 0.2]
            asked.append(rng.uniform(lo, tick[m]))
        for t in sorted(asked):
            k = m - 1
            while k >= 0 and not ends[k] <= t - SEEN:
                k -= 1
            while pushed < k:
                pushed += 1
                if 0.5 < took[pushed] < LONG:
                    rule.push(took[pushed])
            if not frm <= t <= to or k < KEPT + 4 or not np.isfinite(done[:k + 1]).all():
                continue
            x = inputs(t, m, k, tick, sent, done, lists, took, rule.period / 1000)
            if x is None:
                continue
            ms = rule.period / 1000
            y = [took[m + h - 1] / ms - 1 if m + h - 1 < n and 0.5 < took[m + h - 1] < LONG
                 else np.nan for h in HS]
            y.append(float(heavy[m:m + 12].any()) if m + 18 < n else np.nan)
            way = took[k + 1:m + 1]
            whole = np.isfinite(ends[m]) and ((way > 0.5) & (way < LONG)).all()
            y.append((done[m] - done[k]) / ms - (m - k) if whole else np.nan)
            rows.append((x, y, ms, t == tick[m], m, t))
    return [np.array(c) for c in zip(*rows)]


def heavy_moments(took, ends):
    """Where six frames and more over 1.15 times the median of the 2 s before begin."""
    n, on, until, lo = len(took), np.zeros(len(took), bool), -1, 0
    for i in range(1, n - 6):
        while lo < i and ends[i - 1] - ends[lo] > 2000:
            lo += 1
        window = took[max(lo, 1):i]
        window = window[(window > 0) & (window < LONG)]
        if i <= until or len(window) < 30:
            continue
        limit = 1.15 * np.median(window)
        if ((took[i:i + 6] > limit) & (took[i:i + 6] < LONG)).all():
            on[i], until = True, i + 6
            while until < n and took[until] > limit:
                until += 1
            until += 6
    return on


def load(path):
    runs = []
    for i, line in enumerate(open(path, encoding='utf-8').read().split('\n')):
        if line.strip():
            file, frm, to, scene, part = line.strip().split(';')
            x, y, rule, at_tick, m, t = questions(read(file), float(frm) * 1e3, float(to) * 1e3, i)
            runs.append(dict(x=x, y=y, rule=rule, tick=at_tick, m=m, t=t, scene=scene, part=part, file=file))
            print(f'{i:3d} {part:6s} {scene:10s} {len(x):6d} questions, {rule.mean():.1f} ms', flush=True)
    return runs


# ------------------------------------------------------------------------ learning


def following(runs):
    """For each question that is a tick itself, the row of the next tick; else its own."""
    out, start = [], 0
    for r in runs:
        row = np.arange(len(r['m']))
        ticks = row[r['tick'].astype(bool)]
        pairs = np.flatnonzero(np.diff(r['m'][ticks]) == 1)
        row[ticks[pairs]] = ticks[pairs + 1]
        out.append(row + start)
        start += len(row)
    return np.concatenate(out)


def network(mean, std, size=96):
    """Two layers, the second one added to the first, and a straight way round both. The last
    layer's numbers are tenths, so that they start small beside the inputs'."""
    from torch import nn
    from netfile import Plus, Residual, Scaled
    n = len(mean)
    # (In this order: the numbers they start from are drawn one after the other.)
    first, second = nn.Linear(n, size), nn.Linear(size, size)
    last, straight = nn.Linear(size, OUTPUTS), nn.Linear(n, OUTPUTS)
    for layer in (last, straight):
        nn.init.zeros_(layer.weight)
        nn.init.zeros_(layer.bias)
    body = nn.Sequential(first, nn.SiLU(), nn.Dropout(0.1),
                         Residual(nn.Sequential(second, nn.SiLU())), nn.Dropout(0.1), last)
    return Scaled(Plus(body, straight), mean, std,
                  np.maximum(mean - 6 * std, -8), np.minimum(mean + 6 * std, 8), [0.1] * OUTPUTS,
                  np.zeros(OUTPUTS), [LOW] * 4 + [-1e3, -0.5], [HIGH] * 4 + [1e3, 1])


def train(runs, epochs=15, seed=0, even=0.4, other=0.4, breathe=lambda: None):
    """`even`: how much the change of the error from tick to tick counts beside the error.
    A tick comes as much too early or too late as the forecast is off: one that is off by
    the same each time is even, one that is off a little less but never alike is not.
    `other`: how far another PC's processor is from this one's beside the card. What hangs on
    the processor (a frame's way to its sending, its wait at the card) is stretched by chance
    while it learns; a network taught without that is worse than the rule on other shares."""
    import torch
    from torch import nn
    torch.set_num_threads(2)
    torch.manual_seed(seed)
    draw = torch.Generator().manual_seed(seed)
    x, y, rule = (np.concatenate([r[k] for r in runs]) for k in ('x', 'y', 'rule'))
    x = np.asarray(x, np.float32)
    # A long run says more than a short one, but not as much more as it is longer; and a run
    # that is hard to say anything about does not drown the others.
    weight = np.concatenate([np.full(len(r['x']), len(r['x']) ** -0.5
                                     / (np.nanmean(np.abs(r['y'][:, 5])) + 0.004)) for r in runs])
    mean, std = x.mean(0), np.maximum(x.std(0), 0.02)
    known = torch.tensor(np.isfinite(y))
    after = torch.tensor(following(runs))
    x, y = (torch.tensor(np.nan_to_num(v), dtype=torch.float32) for v in (x, y))
    y[:, :4].clamp_(-0.6, 1.5)
    y[:, 5].clamp_(-0.6, 2.5)
    scale = torch.tensor(weight / weight.mean() * rule / rule.mean(), dtype=torch.float32)[:, None]
    net = network(mean, std)
    batch, optimizer = 1024, torch.optim.AdamW(net.parameters(), 3e-3, weight_decay=1e-3)
    steps = len(x) // batch
    pace = torch.optim.lr_scheduler.OneCycleLR(optimizer, 4e-3, epochs * steps)
    lists, says = torch.tensor([19, 20, 21, 22, 24, 28, 32]), [0, 1, 2, 3, 5]
    net.train()
    # What is kept is the mean of the last hundred steps or so.
    kept = {k: v.detach().clone() for k, v in net.state_dict().items()}
    for _ in range(epochs):
        breathe()
        order = torch.randperm(len(x), generator=draw)
        for i in range(steps):
            b = order[i * batch:(i + 1) * batch]
            n = after[b]
            seen = torch.cat([x[b], x[n]])
            # Lists that nobody counted: it must do without.
            without = torch.rand(len(b), generator=draw) < 0.1
            seen[torch.cat([without, without]).nonzero(), lists] = 0
            for group in (WAYS, DEPTHS):
                by = torch.exp(other * torch.randn(len(b), 1, generator=draw))
                seen[:, group] = (seen[:, group] * torch.cat([by, by])).clamp(0, 6)
            out, later = net(seen).split(len(b))
            off = torch.sqrt((out[:, says] - y[b][:, says]) ** 2 + 0.006 ** 2)
            loss = (off * known[b][:, says] * scale[b]).mean()
            # (The rule's time is near enough the same at both.)
            both = known[b, 5] & known[n, 5] & (n != b)
            change = (later[:, 5] - y[n, 5]) - (out[:, 5] - y[b, 5])
            change = torch.sqrt(change ** 2 + 0.006 ** 2) * both
            loss = loss + 0.6 * even * (change[:, None] * scale[b]).mean()
            optimizer.zero_grad(set_to_none=True)
            loss.backward()
            nn.utils.clip_grad_norm_(net.parameters(), 1.0)
            optimizer.step()
            pace.step()
            with torch.no_grad():
                for k, v in net.state_dict().items():
                    kept[k].lerp_(v, 0.01)
    net.load_state_dict(kept)
    return net.eval()


def linear(runs):
    """The rival: the same inputs, a sum with weights, the same kind of error (Huber)."""
    x, y = (np.concatenate([r[k] for r in runs]) for k in ('x', 'y'))
    ok = np.isfinite(y[:, 5])
    x, y = x[ok], y[ok, 5]
    mean, std = x.mean(0), np.maximum(x.std(0), 0.02)
    a = np.hstack([(x - mean) / std, np.ones((len(x), 1))])
    k, ridge = np.ones(len(a)), 10 * np.eye(a.shape[1])
    for _ in range(12):
        w = np.linalg.solve((a * k[:, None]).T @ a + ridge, (a * k[:, None]).T @ y)
        k = 0.01 / np.maximum(np.abs(y - a @ w), 0.01)
    return lambda x: np.hstack([np.clip((x - mean) / std, -6, 6), np.ones((len(x), 1))]) @ w


def answers(net, x):
    import torch
    with torch.no_grad():
        return net(torch.tensor(np.asarray(x), dtype=torch.float32)).numpy().astype(float)


def table(title, runs, others):
    """Each run counts the same. `heavy`: a frame that takes over 15 % of a frame longer
    until it is done than the rule thought; that is where being wrong is costly.
    `uneven`: how much the error changes from tick to tick."""
    print(f'\n{title}: {len(runs)} runs, {sum(int(r["tick"].sum()) for r in runs)} ticks')
    print(f'{"until the frame of this tick is done":38s} {"error ms":>8s} {"where heavy":>11s} '
          f'{"over 3 ms off":>13s} {"uneven ms":>9s} {"of the rule":>11s}  better in; as even in')
    names = {'simple rule': lambda r: 0 * r['rule'], **others,
             'last frame': lambda r: r['x'][:, 0] * r['x'][:, 41]}
    first = None
    for name, says in names.items():
        rows = []
        for r in runs:
            ok = r['tick'].astype(bool) & np.isfinite(r['y'][:, 5])
            off = (says(r) - r['y'][:, 5])[ok] * r['rule'][ok]
            heavy = r['y'][ok, 5] > 0.15
            step = np.abs(np.diff(off))[np.diff(r['m'][ok]) == 1]
            rows.append((np.abs(off).mean(), np.abs(off[heavy]).mean() if heavy.sum() > 9 else np.nan,
                         (np.abs(off) > 3).mean() * 100, step.mean()))
        rows = np.array(rows)
        first = rows if first is None else first
        a = np.nanmean(rows, 0)
        print(f'{name:38s} {a[0]:8.3f} {a[1]:11.2f} {a[2]:12.2f}% {a[3]:9.3f} '
              f'{np.exp(np.mean(np.log(rows[:, 0] / first[:, 0]))):11.3f}  '
              f'{int((rows[:, 0] < first[:, 0]).sum())}/{len(rows)}; '
              f'{int((rows[:, 3] <= first[:, 3]).sum())}/{len(rows)}')
    sys.stdout.flush()


# -------------------------------------------------------------------------- the test


def learned_from(net, run):
    """How often the last layer has something to add in the questions of the test."""
    from learns import behind
    start = int(np.searchsorted(run['m'], run['m'][len(run['m']) // 2]))
    part = {k: run[k][start:start + 500] for k in ('x', 'y', 'm', 't')}
    share = answers(net, part['x'])[:, 5]
    return int((np.abs(behind(part, share) - np.clip(share, -0.5, 1)) > 0.005).sum())


def write_test(path, net, run):
    """A stretch of a real run for the tests in Rust: frames (tick, sent, done in us and the
    lists), then 500 questions in order (moment, tick's number, the newest frame done, the
    rule's us, whether it is the tick itself) with the inputs (in steps of 1/4000), the
    network's answers and the last one again with what the last layer adds: it learns from
    the first of these questions on."""
    from learns import behind
    count = 500
    frames = read(run['file'])
    first = int(run['m'][len(run['m']) // 2])
    # (The frames 200 before the first question have all it goes by: the last 2 s.)
    base = max(first - 200, 0) // 4 * 4  # the beat of four is the same in both counts
    base_ms = frames[base, 0]
    start = int(np.searchsorted(run['m'], first))
    most = int(run['m'][start + count - 1]) - base + 1
    part = np.rint((frames[base:base + most, :3] - base_ms) * 1000).astype('<i8')
    out = struct.pack('<2I', most, count)
    tick, sent, done = (part[:, i] / 1000 for i in range(3))
    lists = frames[base:base + most, 3]
    out += b''.join(struct.pack('<3qI', *row, int(n)) for row, n in zip(part, lists))
    took = np.zeros(most)
    took[1:] = np.diff(done)
    took[took <= 0.5] = 0
    heads, xs, truth = [], [], []
    for i in range(start, start + count):
        m = int(run['m'][i]) - base
        us, rule = int(round((run['t'][i] - base_ms) * 1000)), int(round(run['rule'][i] * 1000))
        t, k = us / 1000, m - 1
        while not done[k] <= t - SEEN:
            k -= 1
        heads.append((us, m, k, rule, int(run['tick'][i])))
        xs.append(inputs(t, m, k, tick, sent, done, lists, took, rule / 1000))
        way = took[k + 1:m + 1]
        truth.append((done[m] - done[k]) / (rule / 1000) - (m - k)
                     if ((way > 0.5) & (way < LONG)).all() else np.nan)
    xs = np.array(xs)
    said = answers(net, xs)
    y = np.full((count, OUTPUTS), np.nan)
    y[:, 5] = truth
    whole = behind(dict(m=np.array([h[1] for h in heads]), t=np.array([h[0] for h in heads]) / 1000,
                        x=xs, y=y), said[:, 5])
    for head, x, answer, all_of_it in zip(heads, xs, said, whole):
        out += struct.pack('<q4I', *head) + np.rint(x * 4000).astype('<i2').tobytes()
        out += np.append(answer, all_of_it).astype('<f4').tobytes()
    with open(path, 'wb') as f:
        f.write(out)


def main():
    a = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    a.add_argument('what', choices=('train', 'folds'))
    a.add_argument('runs')
    a.add_argument('--out', default='.')
    a = a.parse_args()
    from learns import behind
    runs = load(a.runs)
    known = [r for r in runs if r['part'] == 'train']
    if a.what == 'folds':
        for scene in sorted({r['scene'] for r in known}):
            seen = [r for r in known if r['scene'] != scene]
            line, net = linear(seen), train(seen)
            table(f'never saw "{scene}"', [r for r in known if r['scene'] == scene],
                  {'linear, same inputs': lambda r: line(r['x']),
                   'network': lambda r: answers(net, r['x'])[:, 5],
                   'network and last layer': lambda r: behind(r, answers(net, r['x'])[:, 5])})
        return
    from netfile import export, quantise
    net, line = quantise(train(known)), linear(known)
    size, weights = export(net, os.path.join(a.out, 'forecast.bin'), bits=8)
    print(f'\n{weights} weights, {size} bytes')
    hidden, scenes = [r for r in runs if r['part'] == 'hidden'], {r['scene'] for r in known}
    says = {'network': lambda r: answers(net, r['x'])[:, 5],
            'network and last layer': lambda r: behind(r, answers(net, r['x'])[:, 5]),
            'linear, same inputs': lambda r: line(r['x'])}
    table('hidden, scenes it never saw', [r for r in hidden if r['scene'] not in scenes], says)
    table('hidden, other runs of scenes it knows', [r for r in hidden if r['scene'] in scenes], says)
    counted = [r for r in known if r['x'][:, 19:23].any(1).mean() > 0.9]
    write_test(os.path.join(a.out, 'forecast-test.bin'), net,
               max(counted, key=lambda r: learned_from(net, r)))


if __name__ == '__main__':
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    main()
