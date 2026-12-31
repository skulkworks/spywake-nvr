"""Real-ESRGAN x4plus, the model behind Enhance: the network (RRDBNet, 23 blocks, 16.7 million weights) and its weights.

Written from the paper's description (ESRGAN, arXiv 1809.00219; Real-ESRGAN, arXiv 2107.10833) with the names the
checkpoint gives its layers. The weights are the authors' own (github.com/xinntao/Real-ESRGAN, BSD-3-Clause).
"""

import torch
import torch.nn.functional as F
from torch import nn

# How much larger it makes a picture.
SCALE = 4
WIDTH, GROWTH, BLOCKS = 64, 32, 23


def conv(inputs, outputs):
    return nn.Conv2d(inputs, outputs, 3, 1, 1)


def bend(x):
    return F.leaky_relu(x, 0.2)


def twice(x):
    return F.interpolate(x, scale_factor=2, mode="nearest")


class Dense(nn.Module):
    """Five convolutions, each given what all before it made."""

    def __init__(self):
        super().__init__()
        for i in range(5):
            setattr(self, f"conv{i + 1}", conv(WIDTH + GROWTH * i, GROWTH if i < 4 else WIDTH))

    def forward(self, x):
        made = [x]
        for i in range(1, 5):
            made.append(bend(getattr(self, f"conv{i}")(torch.cat(made, 1))))
        return x + 0.2 * self.conv5(torch.cat(made, 1))


class Block(nn.Module):
    def __init__(self):
        super().__init__()
        self.rdb1, self.rdb2, self.rdb3 = Dense(), Dense(), Dense()

    def forward(self, x):
        return x + 0.2 * self.rdb3(self.rdb2(self.rdb1(x)))


class Enlarger(nn.Module):
    """A picture of RGB from 0 to 1, enlarged four times. The result may go a little past 0 and 1."""

    def __init__(self):
        super().__init__()
        self.conv_first = conv(3, WIDTH)
        self.body = nn.Sequential(*[Block() for _ in range(BLOCKS)])
        self.conv_body = conv(WIDTH, WIDTH)
        self.conv_up1 = conv(WIDTH, WIDTH)
        self.conv_up2 = conv(WIDTH, WIDTH)
        self.conv_hr = conv(WIDTH, WIDTH)
        self.conv_last = conv(WIDTH, 3)

    def forward(self, x):
        x = self.conv_first(x)
        x = x + self.conv_body(self.body(x))
        x = bend(self.conv_up1(twice(x)))
        x = bend(self.conv_up2(twice(x)))
        return self.conv_last(bend(self.conv_hr(x)))


def load(path):
    """The network with the weights of the checkpoint at `path`; only tensors are read from it, never code."""
    net = Enlarger()
    net.load_state_dict(torch.load(path, map_location="cpu", weights_only=True)["params_ema"])
    return net.eval()
