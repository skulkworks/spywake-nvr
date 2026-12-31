"""Writes the tokenizer's test material for sw-vision from the model's own tokenizer.json: tokens.tsv, 40 fixed lines in
several languages with the reference's token numbers, and tokens.table, the part of the word list those lines can touch
(every piece that occurs in one of them), in the form of a package's words.table. With only these few pieces the result is
the same as with the whole list, because the tokenizer only ever looks up pieces of the line. And pinned.tsv: the original
model's vectors, as whole numbers, for a picture made by a rule and for "red car" in the package's wording.

Usage: lines.py WEIGHTS WORDS_TABLE      writes into crates/sw-vision/src/search/
"""

import json
import struct
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import numpy as np
import siglip
import torch

OUT = Path(__file__).resolve().parents[3] / "crates/sw-vision/src/search"
PHRASES = """red car|white pickup truck|person walking a dog|someone in a red jacket|two people walking together
car with its headlights on at night|christmas lights|bicycles in a garage|someone carrying a box|cat|a horse|school bus
roter lieferwagen|eine person mit hund|weißer pickup in der einfahrt|camionnette rouge|quelqu'un qui porte un carton
furgoneta roja|niño con mochila|犬を散歩させる人|赤い車|빨간 차|красная машина|رجل يحمل صندوق|κόκκινο αυτοκίνητο"""
OTHERS = [
    "", " ", "a", "Red CAR", "🐕 dog", "ups truck!!", "a  b", "naïve café", "e\u0301", "\ufb01x", "𓀀", "\u0001x", "1234567890",
    "someone (tall) & a dog, by the gate; 7:45pm - driveway/garage #2",
    "a very long line about a person who walks slowly past the house with a large brown dog on a lead " * 4,
]


def pinned(weights):
    """The picture is the one apple/search.rs makes: a hill of each colour."""
    x, y = np.meshgrid(np.arange(siglip.SIDE), np.arange(siglip.SIDE))
    hill = lambda cx, cy: np.maximum(0, 255 - np.abs(x - cx) - np.abs(y - cy)).astype(np.uint8)
    picture = np.stack([hill(60, 60), hill(160, 90), hill(110, 180)], axis=-1)
    net = siglip.load(weights)
    ids = torch.from_numpy(siglip.tokenizer(weights)(["this is a photo of red car."]))
    with torch.no_grad():
        vectors = [siglip.Picture(net)(siglip.tensor(picture))[0], siglip.Words(net)(ids)[0]]
    return "".join(" ".join(str(int(v)) for v in (y * 10000).round()) + "\n" for y in vectors)


def main():
    weights, table = Path(sys.argv[1]), Path(sys.argv[2]).read_bytes()
    lines = [f"this is a photo of {p}." for p in PHRASES.replace("\n", "|").split("|")] + OTHERS
    assert len(lines) == 40, len(lines)
    ids = siglip.tokenizer(weights)(lines)
    rows = [f"{json.dumps(line)}\t{' '.join(map(str, row))}\n" for line, row in zip(lines, ids)]
    (OUT / "tokens.tsv").write_text("".join(rows), encoding="utf-8")
    texts = [line.lower().replace(" ", "\u2581").encode() for line in lines]
    kept, at = bytearray(), 0
    while at < len(table):
        length = struct.unpack_from("<IIB", table, at)[2]
        entry = table[at : at + 9 + length]
        if any(entry[9:] in text for text in texts):
            kept += entry
        at += 9 + length
    (OUT / "tokens.table").write_bytes(kept)
    (OUT / "pinned.tsv").write_text(pinned(weights))
    print(len(lines), "lines,", len(kept), "bytes of the word list")


if __name__ == "__main__":
    main()
