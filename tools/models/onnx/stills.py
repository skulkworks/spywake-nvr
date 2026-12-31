"""Turns pictures into the NV12 stills crates/sw-vision/examples/detect_stills.rs reads, as a camera's decoder gives them.

  stills.py PICTURES_DIR COUNT OUT_FILE     the first COUNT .jpg files by name (0: all); needs numpy and Pillow

Each picture is cut to even sides and turned to video-range BT.601 with chroma halved both ways. OUT_FILE.names lists the
pictures in order with their sizes.
"""

import sys
from multiprocessing import Pool
from pathlib import Path

import numpy as np
from PIL import Image


def nv12(path):
    with Image.open(path) as image:
        rgb = np.asarray(image.convert("RGB"), dtype=np.float32)
    height, width = (n // 2 * 2 for n in rgb.shape[:2])
    r, g, b = np.moveaxis(rgb[:height, :width], 2, 0)
    y = 0.299 * r + 0.587 * g + 0.114 * b
    chroma = np.stack([(b - y) / 1.772, (r - y) / 1.402], axis=2) * (224 / 255) + 128
    chroma = chroma.reshape(height // 2, 2, width // 2, 2, 2).mean(axis=(1, 3))

    def level(v):
        return np.clip(np.rint(v), 0, 255).astype(np.uint8).tobytes()

    return path.stem, width, height, level(y * (219 / 255) + 16), level(chroma)


def main():
    folder, count, out = Path(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
    paths = sorted(folder.glob("*.jpg"))[: count or None]
    with open(out, "wb") as stills, open(f"{out}.names", "w") as names, Pool(6) as pool:
        for name, width, height, y, uv in pool.imap(nv12, paths, 16):
            stills.write(width.to_bytes(4, "little") + height.to_bytes(4, "little") + y + uv)
            print(name, width, height, file=names)


if __name__ == "__main__":
    main()
