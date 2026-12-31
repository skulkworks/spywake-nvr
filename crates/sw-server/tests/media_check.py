"""Check the released recorder's index and unchanged video against the camsim source files."""

import hashlib
import json
import subprocess as sp
from pathlib import Path


def probe(file):
    data = json.loads(
        sp.check_output(
            [
                "ffprobe",
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=codec_name:packet=pts,pos,size,duration,flags",
                "-of",
                "json",
                file,
            ]
        )
    )
    return data["streams"][0]["codec_name"], data["packets"]


def digest(source, packet, codec):
    source.seek(int(packet["pos"]))
    size = int(packet["size"])
    data = source.read(size)
    assert len(data) == size
    result = hashlib.sha256()
    offset = 0
    while offset < len(data):
        n = int.from_bytes(data[offset : offset + 4], "big")
        end = offset + 4 + n
        assert n > 0 and end <= len(data)
        kind = (
            (data[offset + 4] >> 1) & 63 if codec == "hevc" else data[offset + 4] & 31
        )
        # Retina emits hvc1/avc1 parameter sets in the sample entry.
        if kind not in ((32, 33, 34) if codec == "hevc" else (7, 8)):
            result.update(data[offset:end])
        offset = end
    return result.digest()


def verify(f):
    manifest = json.loads((f.work / "sources.json").read_text())
    references = {}
    total = 0
    for segment, name, rel, origin in f.rows(
        "SELECT id,stream,path,rtp FROM segments ORDER BY stream,wall"
    ):
        fixture = Path(manifest[name])
        path = f.footage / rel
        if fixture not in references:
            codec, packets = probe(fixture)
            with fixture.open("rb") as source:
                hashes = [digest(source, p, codec) for p in packets]
            references[fixture] = hashes
        hashes = references[fixture]
        codec, packets = probe(path)
        rows = f.rows(
            "SELECT tick,off,size,duration,key FROM frames WHERE segment=? ORDER BY wall,off",
            (segment,),
        )
        assert packets and "K" in packets[0]["flags"]
        with path.open("rb") as source:
            for i, (p, row) in enumerate(zip(packets, rows, strict=True)):
                assert (
                    int(p["pts"]) + origin,
                    int(p["pos"]),
                    int(p["size"]),
                    int(p["duration"]),
                    "K" in p["flags"],
                ) == row, (rel, i, row, p)
                actual = digest(source, p, codec)
                if i == 0:
                    base = hashes.index(actual)
                assert hashes[(base + i) % len(hashes)] == actual, (rel, i)
                total += 1
    return total
