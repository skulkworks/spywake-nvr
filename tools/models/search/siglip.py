"""The SigLIP 2 checkpoint as torch modules, its reference tokenizer, and the package's parameters, shared by build.py and
check.py. Everything loads from local files; fetch.sh runs both with the network denied."""

from pathlib import Path

import numpy as np
import torch
from PIL import Image

# What the model was trained with: 224 x 224 pictures, 64 tokens a line, lower case.
SIDE = 224
TOKENS = 64


def load(weights):
    """The whole model, from DIR/model.safetensors."""
    from safetensors.torch import load_file
    from transformers import SiglipConfig, SiglipModel

    config = SiglipConfig(
        text_config={"vocab_size": 256000}, vision_config={"patch_size": 16, "image_size": SIDE}
    )
    config._attn_implementation = "eager"
    net = SiglipModel(config)
    loaded = net.load_state_dict(load_file(Path(weights) / "model.safetensors"), strict=False)
    if loaded.unexpected_keys or not all("position_ids" in key for key in loaded.missing_keys):
        raise SystemExit(f"the checkpoint does not fit the model: {loaded}")
    return net.eval()


def tokenizer(weights):
    """The reference tokenizer: lines cut to 64 tokens with the end token kept, padded with <pad> (0)."""
    from tokenizers import Tokenizer

    reference = Tokenizer.from_file(str(Path(weights) / "tokenizer.json"))
    reference.enable_truncation(TOKENS)
    reference.enable_padding(length=TOKENS, pad_id=0, pad_token="<pad>")
    return lambda lines: np.array(
        [encoded.ids for encoded in reference.encode_batch([line.lower() for line in lines])], np.int32
    )


def unit(y):
    return y / torch.sqrt((y * y).sum(dim=-1, keepdim=True) + 1e-6)


class Picture(torch.nn.Module):
    """A picture in [-1, 1] to its unit vector."""

    def __init__(self, net):
        super().__init__()
        self.vision = net.vision_model

    def forward(self, image):
        return unit(self.vision(pixel_values=image).pooler_output)


class Words(torch.nn.Module):
    """A line's token numbers to its unit vector."""

    def __init__(self, net):
        super().__init__()
        self.text = net.text_model

    def forward(self, ids):
        return unit(self.text(input_ids=ids).pooler_output)


def square(path):
    """A picture file squashed to the model's square, as the server does it."""
    return Image.open(path).convert("RGB").resize((SIDE, SIDE), Image.BILINEAR)


def tensor(picture):
    values = np.asarray(picture, np.float32) / 127.5 - 1
    return torch.from_numpy(values.transpose(2, 0, 1)[None].copy())
