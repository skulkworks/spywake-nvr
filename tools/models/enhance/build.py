"""Convert the Real-ESRGAN x4plus checkpoint to model.mlpackage: a SIDE x SIDE picture in, one four times as large out, both
as 8-bit pictures, with 16-bit weights. fetch.sh runs it with the network denied.

Usage: build.py --weights DIR --input SIDE --output DIR     DIR holds RealESRGAN_x4plus.pth
"""

import argparse
import sys
from pathlib import Path

import coremltools as ct
import torch
from torch import nn

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import esrgan
from convert import make_repeatable


class Pictures(nn.Module):
    """0 to 255 at the end, as a picture's pixels are; Core ML makes the beginning 0 to 1 itself."""

    def __init__(self, net):
        super().__init__()
        self.net = net

    def forward(self, x):
        return self.net(x).clamp(0, 1) * 255


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--weights", required=True)
    parser.add_argument("--input", type=int, required=True)
    parser.add_argument("--output", required=True)
    args = parser.parse_args()
    out = Path(args.output) / "model.mlpackage"
    torch.set_num_threads(2)
    net = Pictures(esrgan.load(Path(args.weights) / "RealESRGAN_x4plus.pth")).eval()
    picture = torch.zeros(1, 3, args.input, args.input)
    with torch.no_grad():
        traced = torch.jit.trace(net, picture)
    model = ct.convert(
        traced,
        inputs=[ct.ImageType(name="image", shape=picture.shape, scale=1 / 255, color_layout=ct.colorlayout.RGB)],
        outputs=[ct.ImageType(name="enlarged", color_layout=ct.colorlayout.RGB)],
        convert_to="mlprogram",
        minimum_deployment_target=ct.target.macOS13,
        compute_precision=ct.precision.FLOAT16,
    )
    model.save(str(out))
    make_repeatable(out)


if __name__ == "__main__":
    main()
