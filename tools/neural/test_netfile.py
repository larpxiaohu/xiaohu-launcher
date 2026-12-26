"""Torch against the game's code for every layer, and the time a frame by size.

Licensed under GPL-3.0-or-later.

    python tools/neural/test_netfile.py <work folder> [--testdata]

--testdata also writes anew the files the tests in brain/net.rs read.
"""

import os
import sys

import numpy as np
import torch
from torch import nn

import netfile as nf
from netfile import CausalConv, Exp, Gated, Gru, Heads, Residual, Scaled


def scaled(body, inputs, seed):
    """Random ranges, narrow enough that some inputs leave them."""
    r = np.random.default_rng(seed)
    mean, std = r.uniform(-20, 20, inputs), r.uniform(0.1, 9, inputs)
    with torch.no_grad():
        outputs = body(torch.zeros(1, 1, inputs)).shape[-1]
    net = Scaled(body, mean, std, mean - 2.5 * std, mean + 2.5 * std,
                 r.uniform(0.5, 6, outputs), r.uniform(-3, 20, outputs), -40.0, 60.0)
    walk = np.cumsum(r.normal(0, 0.3, (600, inputs)), 0) + r.normal(0, 1, (600, inputs))
    return net.eval(), (mean + std * walk).astype('f4')


def every_layer(inputs=5):
    return nn.Sequential(
        Heads(nn.Identity(), nn.Sequential(CausalConv(inputs, 7, 3, 2), nn.SiLU())),
        Gru(12, 9),
        Residual(nn.Sequential(nn.LayerNorm(9), nn.Linear(9, 10), nn.ReLU(), nn.Dropout(0.1),
                               nn.Linear(10, 9), nn.Tanh())),
        Gated(nn.Linear(9, 6), nn.Sequential(nn.Linear(9, 6), nn.Sigmoid())),
        nn.Tanh(),
        Heads(nn.Linear(6, 2), nn.Sequential(nn.Linear(6, 1), nn.Sigmoid()),
              nn.Sequential(nn.Linear(6, 1), Exp())))


def gated(size, inputs=24):
    """One gated layer and the heads: 4 forecasts and a chance."""
    return nn.Sequential(Gru(inputs, size), Heads(
        nn.Linear(size, 4), nn.Sequential(nn.Linear(size, 1), nn.Sigmoid())))


def dense(size, inputs=24):
    return nn.Sequential(nn.Linear(inputs, size), nn.SiLU(),
                         Residual(nn.Sequential(nn.Linear(size, size), nn.SiLU())),
                         nn.Linear(size, 5))


def conv(size, inputs=24):
    return nn.Sequential(CausalConv(inputs, size, 3), nn.ReLU(), *[
        Residual(nn.Sequential(CausalConv(size, size, 3, d), nn.ReLU())) for d in (2, 4)],
        nn.Linear(size, 5))


NETS = {
    'every': every_layer(),
    'relu': nn.Sequential(nn.Linear(3, 17), nn.ReLU(), nn.Linear(17, 1)),
    'one': nn.Linear(1, 1),
    'gru2': nn.Sequential(Gru(8, 16, 2), nn.SiLU(), nn.LayerNorm(16), nn.Linear(16, 3)),
    'window': nn.Sequential(CausalConv(6, 12, 32), nn.Tanh(), nn.Linear(12, 4)),
    'far': nn.Sequential(CausalConv(4, 8, 2, 128), nn.SiLU(), CausalConv(8, 8, 1), nn.Linear(8, 2)),
}


def main():
    work = sys.argv[1]
    torch.set_num_threads(2)
    for seed, (name, body) in enumerate(NETS.items()):
        torch.manual_seed(seed)
        for p in body.parameters():  # larger than a fresh layer's, to bend the curves
            nn.init.normal_(p, 0, 0.5)
        first = next(m for m in body.modules() if isinstance(m, (nn.Linear, nn.Conv1d, nn.GRU)))
        inputs = {'every': 5}.get(name) or getattr(first, 'in_features', None) \
            or getattr(first, 'in_channels', None) or first.input_size
        net, x = scaled(body, inputs, seed)
        small = nf.quantise(net)
        for bits, one in ((32, net), (8, small)):
            path = os.path.join(work, f'{name}{bits}.bin')
            nf.export(one, path, bits)
            nf.check(one, path, x, work)
        if name == 'every' and '--testdata' in sys.argv:
            data = os.path.join(os.path.dirname(nf.NET_RS), 'testdata')
            os.makedirs(data, exist_ok=True)
            x[:40].tofile(os.path.join(data, 'inputs.bin'))
            for bits, one in ((32, net), (8, small)):
                nf.export(one, os.path.join(data, f'net{bits}.bin'), bits)
                with torch.no_grad():
                    one(torch.from_numpy(x[:40])[None]).numpy().tofile(
                        os.path.join(data, f'want{bits}.bin'))
    print()
    for kind, sizes in ((gated, (9, 46, 80)), (dense, (21, 87, 145)), (conv, (8, 36, 60))):
        for size in sizes:
            torch.manual_seed(size)
            net, x = scaled(kind(size), 24, size)
            for bits in (32, 8):
                path = os.path.join(work, f'{kind.__name__}{size}-{bits}.bin')
                one = net if bits == 32 else nf.quantise(net)
                _, weights = nf.export(one, path, bits)
                print(weights, 'weights,', end=' ')
                nf.check(one, path, x, work)


if __name__ == '__main__':
    main()
