"""From a torch module to the file of weights that brain/net.rs runs in the game.

Licensed under GPL-3.0-or-later.

    from netfile import Scaled, Residual, Heads, Gru, CausalConv, export, quantise, check

    body = nn.Sequential(Gru(24, 48), Residual(nn.Sequential(nn.LayerNorm(48), nn.Linear(48, 48),
                         nn.SiLU())), Heads(nn.Linear(48, 4), nn.Sequential(nn.Linear(48, 1), nn.Sigmoid())))
    net = Scaled(body, mean, std, low, high, out_scale, out_offset, out_low, out_high)
    ... train net on (batch, frames, inputs) -> (batch, frames, outputs) ...
    export(net, 'net.bin')                      # 32 bits
    check(net, 'net.bin', x)                    # x: (frames, inputs), one run in order
    small = quantise(net); export(small, 'net8.bin', bits=8); check(small, 'net8.bin', x)

`quantise` gives a module with the rounded weights, so that the referee can score
exactly what the game would run.

Modules it knows: nn.Sequential, nn.Linear, nn.LayerNorm (over the last axis),
nn.Identity, nn.Dropout, nn.ReLU, nn.Tanh, nn.SiLU, nn.Sigmoid, and those below. All
take and give (batch, frames, numbers). A window of the last N frames into a dense
layer is CausalConv(inputs, outputs, N). A module with a forward of its own says how
it is written: `def to_net(self, w, a)`, `w` a Writer, `a` the value it reads; it
returns the value it makes. Everything else is refused, never guessed.

The format is described at the head of net.rs.
"""

import copy
import os
import struct
import subprocess
import tempfile
import zlib

import numpy as np

try:
    import torch
    from torch import nn
except ImportError:  # the Writer alone needs numpy only
    torch = None

ACTS = {'none': 0, 'relu': 1, 'tanh': 2, 'silu': 3, 'sigmoid': 4, 'exp': 5}
DENSE, GRU, CONV, NORM, SUM, PRODUCT, JOIN, COPY = range(8)
HERE = os.path.dirname(os.path.abspath(__file__))
NET_RS = os.path.join(HERE, '..', '..', 'crates', 'xiaohu-gpu', 'src', 'brain', 'net.rs')
LIMIT, WIDE, MOST = 1e6, 1e15, 100 * 1024


def _array(x):
    if torch is not None and isinstance(x, torch.Tensor):
        x = x.detach().cpu().numpy()
    return np.asarray(x, dtype='<f4')


def _rounded(w):
    """Rows (the first axis) as 8 bit numbers and a scale each."""
    rows = w.reshape(len(w), -1)
    scale = (np.abs(rows).max(axis=1) / 127).astype('<f4')
    # A row too small for a scale is a row of zeros.
    by = np.where(scale > 0, scale, 1)[:, None]
    return np.clip(np.rint(rows / by), -127, 127).astype('i1'), scale


class Writer:
    """The layers one by one. A value is a number: 0 the scaled inputs, then each
    layer's. Takes numpy arrays or tensors, so any trainer may use it."""

    def __init__(self, inputs, bits=32):
        assert bits in (8, 32)
        self.bits, self.sizes, self.layers, self.weights = bits, [inputs], [], 0

    def _add(self, kind, act, a, b, n, k=0, d=0, bits=0, data=b''):
        head = struct.pack('<8I', kind, ACTS[act], a, b, n, k, d, bits)
        self.layers.append(head + data)
        self.sizes.append(n)
        return len(self.layers)

    def _numbers(self, *arrays):
        out = b''
        for x in arrays:
            if not np.all(np.abs(x) <= LIMIT):  # also NaN
                raise ValueError('a weight is NaN or too large')
            self.weights += x.size
            out += x.tobytes()
        return out

    def _matrix(self, w):
        if self.bits == 32:
            return self._numbers(w)
        self._numbers(w)  # looks at them and counts them
        rows, scale = _rounded(w)
        if np.any(scale > LIMIT / 128):  # net.rs refuses the file: -128 times it is over the limit
            raise ValueError('a weight is too large for 8 bits')
        return scale.tobytes() + rows.tobytes()

    def dense(self, a, w, bias=None, act='none'):
        w = _array(w)
        bias = np.zeros(len(w), '<f4') if bias is None else _array(bias)
        assert w.shape == (len(bias), self.sizes[a]), (w.shape, self.sizes[a])
        return self._add(DENSE, act, a, 0, len(w), bits=self.bits,
                         data=self._matrix(w) + self._numbers(bias))

    def gru(self, a, wx, wh, bx=None, bh=None):
        """Weights as in torch.nn.GRU: reset, update, new, one under the other."""
        wx, wh = _array(wx), _array(wh)
        n = wh.shape[1]
        bx = np.zeros(3 * n, '<f4') if bx is None else _array(bx)
        bh = np.zeros(3 * n, '<f4') if bh is None else _array(bh)
        assert wx.shape == (3 * n, self.sizes[a]) and wh.shape == (3 * n, n)
        assert bx.shape == bh.shape == (3 * n,)
        return self._add(GRU, 'none', a, 0, n, bits=self.bits,
                         data=self._matrix(wx) + self._matrix(wh) + self._numbers(bx, bh))

    def conv(self, a, w, bias=None, dilation=1, act='none'):
        """Weights as in torch.nn.Conv1d: outputs, inputs, frames, the newest last."""
        w = _array(w)
        n, inputs, k = w.shape
        bias = np.zeros(n, '<f4') if bias is None else _array(bias)
        assert inputs == self.sizes[a] and bias.shape == (n,), (w.shape, self.sizes[a])
        w = np.ascontiguousarray(w[:, :, ::-1].transpose(0, 2, 1))
        return self._add(CONV, act, a, 0, n, k, dilation, self.bits,
                         self._matrix(w) + self._numbers(bias))

    def norm(self, a, gain, bias, eps=1e-5, act='none'):
        gain, bias = _array(gain), _array(bias)
        assert gain.shape == bias.shape == (self.sizes[a],)
        return self._add(NORM, act, a, 0, len(gain),
                         data=struct.pack('<f', eps) + self._numbers(gain, bias))

    def sum(self, a, b, act='none'):
        assert self.sizes[a] == self.sizes[b], (self.sizes[a], self.sizes[b])
        return self._add(SUM, act, a, b, self.sizes[a])

    def product(self, a, b, act='none'):
        assert self.sizes[a] == self.sizes[b], (self.sizes[a], self.sizes[b])
        return self._add(PRODUCT, act, a, b, self.sizes[a])

    def join(self, a, b, act='none'):
        return self._add(JOIN, act, a, b, self.sizes[a] + self.sizes[b])

    def activation(self, a, act):
        return self._add(COPY, act, a, 0, self.sizes[a])

    def save(self, path, out, inputs, outputs):
        """`out` the value to give out; `inputs` = mean, scale, low, high and
        `outputs` = scale, offset, low, high, an array each. Gives the bytes."""
        if out != len(self.layers):  # the last one is the output
            out = self.activation(out, 'none')
        tables = []
        for columns, n in ((inputs, self.sizes[0]), (outputs, self.sizes[out])):
            table = np.stack([np.broadcast_to(_array(c), (n,)) for c in columns], 1).astype('<f4')
            if not np.all(np.abs(table) <= WIDE) or np.any(table[:, 2] > table[:, 3]):
                raise ValueError('a scale or a range is NaN, too large or upside down')
            tables.append(table.tobytes())
        body = struct.pack('<3I', self.sizes[0], self.sizes[out], len(self.layers))
        body += tables[0] + b''.join(self.layers) + tables[1]
        data = b'XNET' + struct.pack('<2I', 1, zlib.crc32(body)) + body
        if len(data) > MOST:
            print(f'netfile: {len(data)} bytes are over the 100 KB a network may have')
        with open(path, 'wb') as f:
            f.write(data)
        return len(data)


if torch is not None:
    class Gru(nn.Module):
        """nn.GRU, batch first, that gives the sequence alone."""

        def __init__(self, inputs, size, layers=1):
            super().__init__()
            self.gru = nn.GRU(inputs, size, layers, batch_first=True)

        def forward(self, x):
            return self.gru(x)[0]

        def to_net(self, w, a):
            for i in range(self.gru.num_layers):
                p = [getattr(self.gru, f'{name}_l{i}')
                     for name in ('weight_ih', 'weight_hh', 'bias_ih', 'bias_hh')]
                a = w.gru(a, *p)
            return a

    class CausalConv(nn.Module):
        """Over this frame and the `frames - 1` before it, `dilation` apart."""

        def __init__(self, inputs, outputs, frames, dilation=1):
            super().__init__()
            self.conv = nn.Conv1d(inputs, outputs, frames, dilation=dilation)
            self.back = (frames - 1) * dilation

        def forward(self, x):
            return self.conv(nn.functional.pad(x.transpose(1, 2), (self.back, 0))).transpose(1, 2)

        def to_net(self, w, a, act='none'):
            return w.conv(a, self.conv.weight, self.conv.bias, self.conv.dilation[0], act)

    class Residual(nn.Module):
        """x + body(x)"""

        def __init__(self, body):
            super().__init__()
            self.body = body

        def forward(self, x):
            return x + self.body(x)

        def to_net(self, w, a):
            return w.sum(a, write(self.body, w, a))

    class Plus(nn.Module):
        """one(x) + two(x)"""

        def __init__(self, one, two):
            super().__init__()
            self.one, self.two = one, two

        def forward(self, x):
            return self.one(x) + self.two(x)

        def to_net(self, w, a):
            return w.sum(write(self.one, w, a), write(self.two, w, a))

    class Gated(nn.Module):
        """one(x) * two(x)"""

        def __init__(self, one, two):
            super().__init__()
            self.one, self.two = one, two

        def forward(self, x):
            return self.one(x) * self.two(x)

        def to_net(self, w, a):
            return w.product(write(self.one, w, a), write(self.two, w, a))

    class Heads(nn.Module):
        """The results of several bodies side by side; Heads(nn.Identity(), body)
        also keeps the input."""

        def __init__(self, *heads):
            super().__init__()
            self.heads = nn.ModuleList(heads)

        def forward(self, x):
            return torch.cat([head(x) for head in self.heads], -1)

        def to_net(self, w, a):
            all_, *rest = [write(head, w, a) for head in self.heads]
            for one in rest:
                all_ = w.join(all_, one)
            return all_

    class Exp(nn.Module):
        def forward(self, x):
            return torch.exp(x)

    class Scaled(nn.Module):
        """The whole network: inputs held to low..high, then (x - mean) / std; what
        `body` gives times out_scale plus out_offset, held to out_low..out_high (not
        while it trains: outside the range nothing would be learned)."""

        def __init__(self, body, mean, std, low, high,
                     out_scale=1.0, out_offset=0.0, out_low=-1e6, out_high=1e6):
            super().__init__()
            self.body = body
            std = torch.as_tensor(std, dtype=torch.float32)
            scale = torch.where(std > 1e-12, 1 / std.clamp_min(1e-12), torch.zeros_like(std))
            for name, x in (('mean', mean), ('scale', scale), ('low', low), ('high', high),
                            ('out_scale', out_scale), ('out_offset', out_offset),
                            ('out_low', out_low), ('out_high', out_high)):
                self.register_buffer(name, torch.as_tensor(x, dtype=torch.float32).clone())

        def forward(self, x):
            x = torch.maximum(torch.minimum(x, self.high), self.low)
            y = self.body((x - self.mean) * self.scale) * self.out_scale + self.out_offset
            if self.training:
                return y
            return torch.maximum(torch.minimum(y, self.out_high), self.out_low)

    _ACTS = {nn.ReLU: 'relu', nn.Tanh: 'tanh', nn.SiLU: 'silu', nn.Sigmoid: 'sigmoid', Exp: 'exp'}


def write(module, w, a):
    """Writes `module`, reading value `a`; gives the value it makes."""
    if hasattr(module, 'to_net'):
        return module.to_net(w, a)
    if type(module) is nn.Sequential:
        steps = [m for m in module if type(m) not in (nn.Identity, nn.Dropout)]
        i = 0
        while i < len(steps):
            one, act = steps[i], _ACTS.get(type(steps[i + 1])) if i + 1 < len(steps) else None
            if act and type(one) in (nn.Linear, CausalConv):  # one layer in the file
                a = (w.dense(a, one.weight, one.bias, act) if type(one) is nn.Linear
                     else one.to_net(w, a, act))
                i += 2
            else:
                a = write(one, w, a)
                i += 1
        return a
    if type(module) in (nn.Identity, nn.Dropout):
        return a
    if type(module) is nn.Linear:
        return w.dense(a, module.weight, module.bias)
    if type(module) is nn.LayerNorm:
        n = w.sizes[a]
        if tuple(module.normalized_shape) != (n,):
            raise ValueError('a layer norm over more than the last axis')
        gain = np.ones(n) if module.weight is None else module.weight
        bias = np.zeros(n) if module.bias is None else module.bias
        return w.norm(a, gain, bias, module.eps)
    if type(module) in _ACTS:
        return w.activation(a, _ACTS[type(module)])
    raise ValueError(f'netfile: {type(module).__name__} is not known; give it a to_net(w, a)')


def export(net, path, bits=32):
    """Writes `net`, a Scaled, to `path`; gives (bytes, weights)."""
    if type(net) is not Scaled:
        raise ValueError('netfile: wrap the network in Scaled, it needs the ranges')
    w = Writer(len(net.mean), bits)
    out = write(net.body, w, 0)
    size = w.save(path, out, (net.mean, net.scale, net.low, net.high),
                  (net.out_scale, net.out_offset, net.out_low, net.out_high))
    return size, w.weights


def quantise(net):
    """A copy whose matrices are rounded as a file of 8 bits rounds them."""
    net = copy.deepcopy(net)
    with torch.no_grad():
        for p in net.parameters():
            if p.dim() >= 2:
                rows, scale = _rounded(_array(p))
                p.copy_(torch.from_numpy((rows * scale[:, None]).reshape(tuple(p.shape))))
    return net


def build(work=None):
    """Compiles net_check.rs if net.rs is newer; gives the path of the program."""
    work = work or os.environ.get('NET_CHECK_DIR') or tempfile.gettempdir()
    os.makedirs(work, exist_ok=True)
    source = os.path.join(HERE, 'net_check.rs')
    exe = os.path.join(work, 'net_check.exe' if os.name == 'nt' else 'net_check')
    if os.path.exists(exe) and all(os.path.getmtime(exe) > os.path.getmtime(s)
                                   for s in (source, NET_RS)):
        return exe
    low = {'creationflags': subprocess.BELOW_NORMAL_PRIORITY_CLASS} if os.name == 'nt' else {}
    subprocess.run(['rustc', '--edition', '2024', '-O', '-C', 'target-cpu=x86-64-v3',
                    '-C', 'codegen-units=1', '-o', exe, source], check=True, cwd=work,
                   env={**os.environ, 'TMP': work, 'TEMP': work}, **low)
    return exe


def run(path, x, work=None):
    """What the game's code makes of `x` (frames, inputs), and the line it prints."""
    exe = build(work)
    with tempfile.TemporaryDirectory(dir=os.path.dirname(exe)) as t:
        one, two = os.path.join(t, 'in'), os.path.join(t, 'out')
        _array(x).tofile(one)
        p = subprocess.run([exe, os.path.abspath(path), one, two], capture_output=True, text=True)
        if p.returncode:
            raise RuntimeError(p.stderr.strip() or p.stdout.strip())
        return np.fromfile(two, '<f4').reshape(len(x), -1), p.stdout.strip()


def check(net, path, x, work=None, within=1e-4):
    """The file against the module, frame by frame over one run `x` (at least 500
    frames). Fails if any output is off by more than `within` of its scale."""
    x = _array(x)
    if len(x) < 500:
        raise ValueError('netfile: at least 500 frames')
    was = net.training
    net.eval()
    with torch.no_grad():
        want = net(torch.from_numpy(x)[None])[0].numpy()
    net.train(was)
    got, line = run(path, x, work)
    unit = np.maximum(np.abs(_array(net.out_scale)), 1e-12)
    off = np.abs(got - want) / unit
    worst = float(off.max())
    print(f'{os.path.basename(path)}: {os.path.getsize(path)} bytes, off by at most '
          f'{worst:.1e} of the scale, {line}')
    if not worst <= within:  # also NaN
        frame, output = np.unravel_index(np.argmax(off), off.shape)
        raise AssertionError(f'netfile: frame {frame} output {output}: '
                             f'{got[frame, output]} for {want[frame, output]}')
    return worst, line
