#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["fonttools==4.60.1", "brotli==1.1.0", "uharfbuzz==0.51.4"]
# ///
"""Makes the rounded letters of camera text, from Nunito.

usage: tools/fonts/rounded.py            writes the web client's two files (woff2), their licence and SHA256SUMS
       tools/fonts/rounded.py --check    makes them again and compares them with the ones here
       With --ttf FOLDER, also the same two as ttf with their licence, for apps.

Nunito 3.602 is under the SIL Open Font License 1.1 (`OFL.txt` beside the fonts), with no reserved name, so a changed
copy may keep its name. Two weights are cut from its variable file, with accented Latin and no other script. A
clock must not move as it counts, so this stops unless every time and date comes out as wide as every other.
"""

import argparse
import hashlib
import io
import sys
import urllib.request
from pathlib import Path

import uharfbuzz
from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont

ROOT = Path(__file__).resolve().parents[2]
COMMIT = "8b0a1d0f5983c89bc2b93f1b5fb55f9e252744b5"
SOURCE = f"https://raw.githubusercontent.com/google/fonts/{COMMIT}/ofl/nunito/"
FONT = ("Nunito%5Bwght%5D.ttf", "bb55a5ca5c2042335b3991af27c4d0705d0ef41cac6164ac737fd8f2a1e85207")
LICENCE = ("OFL.txt", "580df76c95a1ec5ab878ceb25bb3d85c6a076804e9c970c8c6972aea775fdf65")
# What is asked for as regular and as bold. Over a moving picture Nunito's own Regular is thin.
WEIGHTS = {"Nunito-Medium": 500, "Nunito-ExtraBold": 800}
WEB = ROOT / "web/src/assets/fonts"
# Latin with its accents, Vietnamese included, marks to combine, punctuation, the euro and a few signs.
CHARACTERS = [*range(0x20, 0x7F), *range(0xA0, 0x250), *range(0x300, 0x370), *range(0x1E00, 0x1F00),
              *range(0x2010, 0x2028), *range(0x2030, 0x2040), 0x20AC, 0x2116, 0x2122, 0x2212]


def fetch(name, checksum):
    request = urllib.request.Request(SOURCE + name, headers={"User-Agent": "font-build"})
    data = urllib.request.urlopen(request, timeout=60).read()
    if hashlib.sha256(data).hexdigest() != checksum:
        sys.exit(f"{name} isn't the file expected: {hashlib.sha256(data).hexdigest()}")
    return data


def cut(source, name, weight):
    font = instantiateVariableFont(TTFont(io.BytesIO(source)), {"wght": weight}, updateFontNames=True)
    options = subset.Options()
    options.layout_features = ["ccmp", "locl", "kern", "mark", "mkmk"]
    options.hinting = False
    options.name_IDs = [0, 1, 2, 3, 4, 5, 6, 13, 14, 16, 17]
    options.notdef_outline = True
    cutter = subset.Subsetter(options)
    cutter.populate(unicodes=CHARACTERS)
    cutter.subset(font)
    font["name"].setName(name, 6, 3, 1, 0x409)
    font["head"].modified = font["head"].created
    font.recalcTimestamp = False
    return font


def saved(font, flavor):
    font.flavor = flavor
    out = io.BytesIO()
    font.save(out)
    return out.getvalue()


def check(data, name):
    """Every clock and date is as wide as every other."""
    font = uharfbuzz.Font(uharfbuzz.Face(data))

    def width(text):
        buffer = uharfbuzz.Buffer()
        buffer.add_str(text)
        buffer.guess_segment_properties()
        uharfbuzz.shape(font, buffer)
        return sum(each.x_advance for each in buffer.glyph_positions)

    for like in ("00:00:00", "0000-00-00", "00.00.0000", "00/00"):
        widths = {width("".join(b if c == "0" and i % 2 else a if c == "0" else c for i, c in enumerate(like)))
                  for a in "0123456789" for b in "0123456789"}
        if len(widths) != 1:
            sys.exit(f"{name}: {like} is of different widths: {sorted(widths)}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--ttf", type=Path)
    asked = parser.parse_args()
    source, licence = fetch(*FONT), fetch(*LICENCE)
    files, apps = {WEB / "OFL.txt": licence}, {}
    for name, weight in WEIGHTS.items():
        font = cut(source, name, weight)
        ttf = saved(font, None)
        check(ttf, name)
        apps[f"{name}.ttf"] = ttf
        files[WEB / f"{name}.woff2"] = saved(font, "woff2")
    sums = "".join(f"{hashlib.sha256(data).hexdigest()}  {path.relative_to(ROOT)}\n" for path, data in files.items())
    files[Path(__file__).resolve().with_name("SHA256SUMS")] = sums.encode()
    if asked.ttf:
        files |= {asked.ttf.resolve() / name: data for name, data in {**apps, "Nunito-OFL.txt": licence}.items()}
    for path, data in files.items():
        if asked.check:
            if not path.exists() or path.read_bytes() != data:
                sys.exit(f"{path} isn't what this makes")
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        print(f"{path}: {len(data)} bytes")


if __name__ == "__main__":
    main()
