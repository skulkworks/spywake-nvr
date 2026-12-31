"""Convert a SigLIP 2 checkpoint to the parts of a search package: picture.mlpackage (a 224 x 224 picture to a unit vector
of 768, 16-bit weights), words.mlpackage (64 token numbers to a unit vector, 8-bit weights) and words.table, the word list
sw-vision's tokenizer reads. It was measured why each half has the weights it has.

Usage: build.py --weights DIR --output DIR     DIR holds model.safetensors and tokenizer.json
"""

import argparse
import json
import struct
import sys
from pathlib import Path

import coremltools as ct
import coremltools.optimize.coreml as cto
import numpy as np
import torch

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import siglip
from convert import make_repeatable

NO_RANK = 0xFFFFFFFF


def save(model, path):
    model.save(str(path))
    make_repeatable(path)


def words_table(tokenizer_json, path):
    """Each piece as its number, the rank at which its two halves may be joined (NO_RANK: never), its length in bytes and
    its bytes. A piece of 256 bytes or more, a run of spaces nobody types, is left out."""
    model = json.loads(Path(tokenizer_json).read_text())["model"]
    rank = {}
    for k, (a, b) in enumerate(model["merges"]):
        rank.setdefault(a + b, k)
    with open(path, "wb") as out:
        for piece, number in sorted(model["vocab"].items(), key=lambda entry: entry[1]):
            body = piece.encode()
            if len(body) < 256:
                out.write(struct.pack("<IIB", number, rank.get(piece, NO_RANK), len(body)) + body)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--weights", required=True)
    parser.add_argument("--output", required=True)
    args = parser.parse_args()
    out = Path(args.output)
    torch.set_num_threads(2)
    net = siglip.load(args.weights)
    options = dict(
        outputs=[ct.TensorType(name="vector", dtype=np.float32)],
        convert_to="mlprogram",
        minimum_deployment_target=ct.target.macOS13,
        compute_precision=ct.precision.FLOAT16,
    )

    picture = torch.zeros(1, 3, siglip.SIDE, siglip.SIDE)
    ids = torch.zeros(1, siglip.TOKENS, dtype=torch.int32)
    with torch.no_grad():
        pictures = torch.jit.trace(siglip.Picture(net).eval(), picture)
        words = torch.jit.trace(siglip.Words(net).eval(), ids)
    save(
        ct.convert(
            pictures,
            inputs=[
                ct.ImageType(
                    name="image",
                    shape=picture.shape,
                    scale=1 / 127.5,
                    bias=[-1, -1, -1],
                    color_layout=ct.colorlayout.RGB,
                )
            ],
            **options,
        ),
        out / "picture.mlpackage",
    )
    words = ct.convert(words, inputs=[ct.TensorType(name="ids", shape=ids.shape, dtype=np.int32)], **options)
    eight = cto.OptimizationConfig(
        global_config=cto.OpLinearQuantizerConfig(
            mode="linear_symmetric", dtype="int8", granularity="per_channel"
        )
    )
    save(cto.linear_quantize_weights(words, config=eight), out / "words.mlpackage")
    words_table(Path(args.weights) / "tokenizer.json", out / "words.table")


if __name__ == "__main__":
    main()
