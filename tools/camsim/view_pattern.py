"""Generate four S3 fixtures and identify their frames without decoding in the server."""

import argparse
import hashlib
import json
import math
import os
import subprocess as sp
import tempfile
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DIAGONAL = os.environ.get("VIEW_DIAGONAL") == "1"
ACCELERATING = os.environ.get("VIEW_ACCELERATING") == "1"
MEDIA = ROOT / (
    "media/view-pattern"
    + ("-diag" if DIAGONAL else "")
    + ("-accel" if ACCELERATING else "")
)
WIDTH, HEIGHT, FPS, FRAMES = 640, 360, 20, 160


def x_at(frame, obj):
    phase = frame % 160
    triangle = min(phase, 160 - phase)
    return [32 + triangle, 32 + triangle * 6, 32 + min(40, triangle) * 5][obj]


def geometry(frame, obj):
    t = min(frame % 160, 160 - frame % 160)
    if obj < 3:
        return x_at(frame, obj), 90 + obj * 82, 36, 32
    if obj == 3:
        return 320 + 2 * t, 62 + 2 * t, 36, 32
    if t < 8:
        x = t * t / 4
    elif t < 40:
        x = 16 + 4 * (t - 8)
    elif t < 48:
        x = 144 + 4 * (t - 40) - (t - 40) ** 2 / 4
    else:
        x = 160
    return 310 + math.floor(x + 0.5), 302, 36, 32


def raster(frame, label):
    pixels = bytearray([76]) * (WIDTH * HEIGHT)

    def rect(x, y, w, h, value):
        for row in range(y, y + h):
            start = row * WIDTH + x
            pixels[start : start + w] = bytes([value]) * w

    # Fixed white/black sync cells, then eight little-endian counter bits.
    for bit, value in enumerate([1, 0] + [(frame >> i) & 1 for i in range(8)]):
        rect(16 + 20 * bit, 8, 20, 18, 235 if value else 16)
    for obj in [0, 1, 2] + ([3] if DIAGONAL else []) + ([4] if ACCELERATING else []):
        rect(*geometry(frame, obj), 225)
    for row in range(24):
        start = (40 + row) * WIDTH + 16
        pixels[start : start + 256] = label[row * 256 : (row + 1) * 256]
    return pixels


def read_strip(data, width, height):
    def cell(i):
        return (
            data[(17 * height // HEIGHT) * width + (26 + i * 20) * width // WIDTH] > 128
        )

    if not cell(0) or cell(1):
        raise ValueError("crop to the video rectangle: sync cells absent")
    return sum(int(cell(i + 2)) << i for i in range(8))


def fingerprint(data, hevc):
    slices = []
    while data:
        if len(data) < 4:
            raise ValueError("truncated fixture packet")
        length = int.from_bytes(data[:4], "big")
        if not 0 < length <= len(data) - 4:
            raise ValueError("invalid fixture NAL length")
        nal, data = data[4 : 4 + length], data[4 + length :]
        if (((nal[0] >> 1) & 63) < 32) if hevc else ((nal[0] & 31) in (1, 5)):
            slices.append(nal)
    return zlib.crc32(max(slices, key=len))


def hashes(clip, hevc):
    packets = json.loads(
        sp.check_output(
            [
                "ffprobe",
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_packets",
                "-show_entries",
                "packet=pos,size",
                "-of",
                "json",
                clip,
            ]
        )
    )["packets"]
    index = {}
    with clip.open("rb") as f:
        for frame, packet in enumerate(packets):
            f.seek(int(packet["pos"]))
            data = f.read(int(packet["size"]))
            key = fingerprint(data, hevc)
            if key in index:
                raise ValueError("ambiguous frame fingerprint")
            index[key] = frame
    return index


def prepare():
    MEDIA.mkdir(parents=True, exist_ok=True)
    sp.run(
        ["cargo", "build", "--release", "--locked", "-j2", "-p", "camsim"],
        cwd=ROOT,
        check=True,
    )
    labels = sp.check_output([ROOT / "target/release/camsim", str(FPS), "8"])
    with tempfile.TemporaryDirectory(dir=MEDIA) as tmp:
        raw = Path(tmp) / "pattern.y"
        with raw.open("wb") as f:
            for frame in range(FRAMES):
                f.write(raster(frame, labels[frame * 6144 : (frame + 1) * 6144]))
        for codec in ["h264", "hevc"]:
            for kind, size, rate in [
                ("sub", "640:360", "500k"),
                ("main", "3840:2160", "6M"),
            ]:
                path = MEDIA / f"{kind}-{codec}.mp4"
                if not path.exists():
                    movie = Path(tmp) / path.name
                    sp.run(
                        [
                            "ffmpeg",
                            "-v",
                            "error",
                            "-f",
                            "rawvideo",
                            "-pixel_format",
                            "gray",
                            "-video_size",
                            "640x360",
                            "-framerate",
                            "20",
                            "-i",
                            raw,
                            "-vf",
                            f"scale={size}:flags=neighbor,format=yuv420p,noise=alls=5:allf=t+u",
                            "-c:v",
                            codec + "_videotoolbox",
                            "-g",
                            "40",
                            "-bf",
                            "0",
                            "-b:v",
                            rate,
                            "-tag:v",
                            "avc1" if codec == "h264" else "hvc1",
                            movie,
                        ],
                        check=True,
                    )
                    movie.replace(path)
                path.with_suffix(".json").write_text(
                    json.dumps(hashes(path, codec == "hevc"))
                )
                print(path.name, hashlib.sha256(path.read_bytes()).hexdigest())


def screen(path, crop=None):
    filters = ([f"crop={crop}"] if crop else []) + ["scale=640:360", "format=gray"]
    p = sp.Popen(
        [
            "ffmpeg",
            "-nostdin",
            "-v",
            "error",
            "-i",
            path,
            "-vf",
            ",".join(filters),
            "-f",
            "rawvideo",
            "-",
        ],
        stdout=sp.PIPE,
    )
    try:
        numbers = []
        while frame := p.stdout.read(WIDTH * HEIGHT):
            numbers.append(read_strip(frame, WIDTH, HEIGHT))
        if p.wait():
            raise ValueError("image decode failed")
        return numbers
    finally:
        p.stdout.close()
        if p.poll() is None:
            p.kill()
            p.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--read", type=Path)
    parser.add_argument("--crop", help="video rectangle as width:height:x:y")
    args = parser.parse_args()
    if args.read:
        print(json.dumps(screen(args.read, args.crop)))
    else:
        prepare()
