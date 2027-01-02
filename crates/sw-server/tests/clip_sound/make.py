#!/usr/bin/env python3
"""Footage in which the picture is white for one frame and a tone begins at the same moment, once a second, for clip_sound.rs.

    python3 -I crates/sw-server/tests/clip_sound/make.py OUT

OUT/pictures gets H.264 at 20 pictures a second, and OUT/<kind>.sound each kind of sound as a camera sends it. ffmpeg makes
them, as a separate program. A file is: the sample entry or the codec's configuration behind its length in 4 bytes, then each
block with when it begins and how long it lasts in microseconds (8 bytes each), 1 for a key picture, its length in 4 bytes,
and its bytes."""
import struct, subprocess as sp, sys
from pathlib import Path

SECONDS = 12
# The sound begins this much after the first picture, which is no whole number of blocks.
LATE = 0.037
KINDS = {
    "aac": (16000, ["-c:a", "aac", "-b:a", "32k"]),
    "aac8": (8000, ["-c:a", "aac", "-b:a", "16k"]),
    "opus": (48000, ["-c:a", "libopus", "-b:a", "32k", "-application", "lowdelay"]),
    "ulaw": (8000, ["-c:a", "pcm_mulaw"]),
    "alaw": (8000, ["-c:a", "pcm_alaw"]),
}

def boxes(data, at=0, end=None):
    end = len(data) if end is None else end
    while at + 8 <= end:
        size, name = struct.unpack(">I4s", data[at:at + 8])
        yield name, at, at + 8, at + size
        at += size

def find(data, path, at=0, end=None):
    for name, start, inside, until in boxes(data, at, end):
        if name == path[0]:
            return (start, inside, until) if len(path) == 1 else find(data, path[1:], inside, until)

def samples(mp4):
    """Each sample of a file with one track and one sample in each fragment: its bytes and how long it lasts."""
    fragment = None
    for name, start, inside, until in boxes(mp4):
        if name == b"moof":
            _, tfhd, _ = find(mp4, [b"traf", b"tfhd"], inside, until)
            _, trun, _ = find(mp4, [b"traf", b"trun"], inside, until)
            flags, has = (struct.unpack(">I", mp4[at:at + 4])[0] & 0xffffff for at in (tfhd, trun))
            at = tfhd + 8 + (8 if flags & 1 else 0) + (4 if flags & 2 else 0)
            ticks = struct.unpack(">I", mp4[at:at + 4])[0] if flags & 8 else 0
            if has & 0x100:
                at = trun + 8 + (4 if has & 1 else 0) + (4 if has & 4 else 0)
                ticks = struct.unpack(">I", mp4[at:at + 4])[0]
            fragment = ticks
        elif name == b"mdat" and fragment is not None:
            yield mp4[inside:until], fragment

def ffmpeg(*args):
    return sp.run(["ffmpeg", "-nostdin", "-v", "error", *args, "-"], check=True, stdout=sp.PIPE).stdout

def write(path, head, blocks):
    with open(path, "wb") as out:
        out.write(struct.pack(">I", len(head)) + head)
        for at, long, key, data in blocks:
            out.write(struct.pack(">qqBI", round(at), round(long), key, len(data)) + data)

def main():
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    fragments = ["-movflags", "frag_every_frame+empty_moov+default_base_moof", "-f", "mp4"]
    film = ffmpeg("-f", "lavfi", "-i", f"color=c=0x202020:s=1280x720:r=20:d={SECONDS},"
                  "drawbox=c=white:t=fill:enable='eq(mod(n\\,20)\\,10)'",
                  "-c:v", "libx264", "-preset", "fast", "-bf", "0", "-g", "20", "-sc_threshold", "0", "-pix_fmt", "yuv420p", *fragments)
    _, inside, _ = find(film, [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd"])
    entry = film[inside + 8:inside + 8 + struct.unpack(">I", film[inside + 8:inside + 12])[0]]
    pictures = [(n * 50_000, 50_000, n % 20 == 0, data) for n, (data, _) in enumerate(samples(film))]
    assert len(pictures) == SECONDS * 20
    write(out / "pictures", entry, pictures)
    for kind, (rate, codec) in KINDS.items():
        # Time 0 of the sound is LATE after the first picture, and a tone begins with each white one, on the half second.
        tone = f"aevalsrc='if(lt(mod(t+{LATE}+0.5,1),0.06),0.5*sin(2*PI*1000*(t+{LATE}+0.5)),0)':s={rate}:c=mono:d={SECONDS - 0.1}"
        if "law" in kind:
            data = ffmpeg("-f", "lavfi", "-i", tone, *codec, "-f", "mulaw" if kind == "ulaw" else "alaw")
            size = rate // 25
            blocks = [(LATE * 1e6 + n * 1e6 / rate, 40_000, 1, data[n:n + size]) for n in range(0, len(data) - size, size)]
            write(out / f"{kind}.sound", b"", blocks)
            continue
        made = ffmpeg("-f", "lavfi", "-i", tone, *codec, *fragments)
        if kind == "opus":
            at = made.index(b"dOps") + 6
            lead, head = struct.unpack(">H", made[at:at + 2])[0], b""
        else:
            # What an encoder puts before the sound, which a player that starts in the middle can't know of.
            lead, at = 1024, made.index(b"esds")
            at = made.index(b"\x05\x80\x80\x80", at) + 4
            head = made[at + 1:at + 1 + made[at]]
        blocks, at = [], -lead
        for data, ticks in samples(made):
            if at >= 0:
                blocks.append((LATE * 1e6 + at * 1e6 / rate, ticks * 1e6 / rate, 1, data))
            at += ticks
        write(out / f"{kind}.sound", head, blocks)
    # The same by ffmpeg alone, to see what a player itself is off by.
    tone = f"aevalsrc='if(lt(mod(t+0.5,1),0.06),0.5*sin(2*PI*1000*(t+0.5)),0)':s=48000:c=mono:d={SECONDS}"
    sp.run(["ffmpeg", "-nostdin", "-v", "error", "-y", "-f", "mp4", "-i", "pipe:0", "-f", "lavfi", "-i", tone, "-c:v", "copy",
            "-c:a", "aac", out / "reference.mp4"], input=film, check=True)
    print(f"{out}: {len(pictures)} pictures")

main()
