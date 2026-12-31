#!/usr/bin/env python3
"""Loop fixture or user-supplied clips on independent RTSP paths."""

import argparse
import hashlib
from functools import cache
import ipaddress
import json
import os
import re
import secrets
import signal
import socket
from statistics import median
import subprocess as sp
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MTX = ROOT / ".tools/mediamtx-v1.22.1"
URL = "https://github.com/bluenviron/mediamtx/releases/download/v1.22.1/mediamtx_v1.22.1_darwin_arm64.tar.gz"
SHA = "eb73011e3fc8ad2e709bf962e7101417cfcf700d465125d55686bbe6a50e85ce"
CLIPS = ROOT / "media/clips"


def prepare():
    MTX.parent.mkdir(exist_ok=True)
    if not MTX.exists():
        with tempfile.TemporaryDirectory(dir=MTX.parent) as tmp:
            archive = Path(tmp) / "fixture.tgz"
            sp.run(
                [
                    "curl",
                    "-fsSL",
                    "--retry",
                    "3",
                    "-A",
                    "rtsp-fixture",
                    URL,
                    "-o",
                    archive,
                ],
                check=True,
            )
            if hashlib.sha256(archive.read_bytes()).hexdigest() != SHA:
                raise ValueError("MediaMTX checksum mismatch")
            sp.run(["tar", "-xzf", archive, "-C", tmp, "mediamtx"], check=True)
            (Path(tmp) / "mediamtx").replace(MTX)
    CLIPS.mkdir(parents=True, exist_ok=True)
    for name, size, fps, rate, codec in [
        ("main-h265", "3840x2160", 20, "6M", "hevc"),
        ("main-h264", "3840x2160", 20, "6M", "h264"),
        ("sub-h264", "640x360", 15, "500k", "h264"),
        ("sub-h265", "640x360", 15, "500k", "hevc"),
    ]:
        clip = CLIPS / (name + ".mp4")
        if clip.exists():
            continue
        sp.run(
            ["cargo", "build", "--locked", "--release", "-p", "camsim"],
            cwd=ROOT,
            check=True,
        )
        with tempfile.TemporaryDirectory(dir=CLIPS) as tmp:
            movie = Path(tmp) / clip.name
            with sp.Popen(
                [
                    Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
                    / "release/camsim",
                    str(fps),
                    "8",
                ],
                stdout=sp.PIPE,
            ) as overlay:
                sp.run(
                    [
                        "ffmpeg",
                        "-nostdin",
                        "-loglevel",
                        "error",
                        "-f",
                        "lavfi",
                        "-i",
                        f"testsrc2=s={size}:r={fps}",
                        "-f",
                        "rawvideo",
                        "-pixel_format",
                        "gray",
                        "-video_size",
                        "256x24",
                        "-framerate",
                        str(fps),
                        "-i",
                        "pipe:0",
                        "-filter_complex",
                        "overlay=16:16:shortest=1",
                        "-frames:v",
                        str(fps * 8),
                        "-pix_fmt",
                        "yuv420p",
                        "-c:v",
                        codec + "_videotoolbox",
                        "-bf",
                        "0",
                        "-g",
                        str(fps * 2),
                        "-b:v",
                        rate,
                        "-tag:v",
                        "hvc1" if codec == "hevc" else "avc1",
                        movie,
                    ],
                    stdin=overlay.stdout,
                    check=True,
                )
            movie.replace(clip)
        print(clip.name, hashlib.sha256(clip.read_bytes()).hexdigest(), flush=True)


def long_gop_clip():
    """Repeat a 12 s GOP followed by a 30 s GOP. Each IDR carries 2 MB."""
    clip = CLIPS / "skipped-keys.mp4"
    if clip.exists():
        return clip
    with tempfile.TemporaryDirectory(dir=CLIPS) as tmp:
        raw = Path(tmp) / "clip.h264"
        ffmpeg = ["ffmpeg", "-nostdin", "-loglevel", "error"]
        sp.run(ffmpeg + ["-f", "lavfi", "-i", "testsrc2=size=640x360:rate=20",
               "-frames:v", "840", "-c:v", "libx264", "-threads", "1", "-preset", "ultrafast",
               "-bf", "0", "-g", "1000", "-sc_threshold", "0", "-force_key_frames", "0,12",
               "-x264-params", "aud=1", "-f", "h264", raw], check=True)
        data = raw.read_bytes()
        # x264 emits a four-byte Annex B start code for each access-unit delimiter.
        units = data.split(bytes.fromhex("0000000109"))[1:]
        if len(units) != 840:
            raise ValueError("unexpected access-unit count")
        with raw.open("wb") as out:
            for unit in units:
                au = bytes.fromhex("0000000109") + unit
                out.write(au)
                if any((unit[m.end()] & 31) == 5 for m in re.finditer(b"\x00\x00\x01", unit)):
                    # H.264 filler_data NAL, including rbsp_trailing_bits.
                    out.write(bytes.fromhex("000000010c") + b"\xff" * (2_000_000 - len(au) - 6) + b"\x80")
        movie = Path(tmp) / clip.name
        sp.run(ffmpeg + ["-r", "20", "-i", raw, "-c", "copy", movie], check=True)
        movie.replace(clip)
    return clip


def capture_files(directory, suffix):
    for parent, children, names in os.walk(directory):
        children[:] = [name for name in children if name != "local" and not (Path(parent) / name).is_symlink()]
        for name in names:
            path = Path(parent) / name
            if path.suffix == suffix and not path.is_symlink() and path.is_file():
                yield path


@cache
def gop_seconds(clip):
    result = sp.check_output(
        ["ffprobe", "-v", "quiet", "-protocol_whitelist", "file,pipe", "-select_streams", "v:0",
         "-show_entries", "packet=pts_time,flags:stream=duration", "-of", "json", clip],
        stderr=sp.DEVNULL,
    )
    source = json.loads(result)
    keys = sorted({float(packet["pts_time"]) for packet in source.get("packets", ())
                   if "K" in packet.get("flags", "") and "pts_time" in packet})
    gaps = [end - start for start, end in zip(keys, keys[1:])]
    # A single key repeats at the clip boundary when the publisher loops.
    period = median(gaps) if gaps else float(source["streams"][0].get("duration", 0))
    if not keys or period <= 0:
        raise ValueError("Could not read a key-picture interval from the video stream")
    return period


def launch_schedule(cameras, clips, in_phase):
    return sorted((0 if in_phase else index * gop_seconds(clips[f"cam{index + 1:02}/main"]) / cameras, index + 1)
                  for index in range(cameras))


def sources(args):
    if args.skip_keyframes:
        return {f"cam{i:02}/{kind}": str(long_gop_clip() if kind == "main" else CLIPS / "sub-h264.mp4")
                for i in range(1, args.cameras + 1) for kind in ("main", "sub")}
    if args.mix == "camera-hevc":
        if not args.direct_clips:
            raise ValueError("camera-hevc requires --direct-clips")
        directory = args.direct_clips.resolve()
        clips = sorted(capture_files(directory, ".mp4"))
        # Direct captures share a timestamp and a _main / _sub suffix. Match
        # the timestamp and directory. Use every matching pair before repeating.
        pairs = [
            (main, main.with_name(main.stem.removesuffix("_main") + "_sub.mp4"))
            for main in clips
            if main.stem.endswith("_main")
        ]
        pairs = sorted((main, sub) for main, sub in pairs if sub.is_file() and not sub.is_symlink())
        if not pairs and len(clips) == 2:
            pairs = [tuple(clips)]
        selected = []
        for left, right in pairs:
            streams = []
            for clip in (left, right):
                tracks = json.loads(
                    sp.check_output(
                        [
                            "ffprobe",
                            "-v",
                            "error",
                            "-protocol_whitelist",
                            "file,pipe",
                            "-select_streams",
                            "v:0",
                            "-show_entries",
                            "stream=codec_name,width,height",
                            "-of",
                            "json",
                            clip,
                        ],
                        stderr=sp.DEVNULL,
                    )
                )["streams"]
                if len(tracks) != 1 or tracks[0]["codec_name"] != "hevc":
                    break
                streams.append((tracks[0]["width"] * tracks[0]["height"], str(clip)))
            if len(streams) == 2 and streams[0][0] != streams[1][0]:
                sub, main = [path for _, path in sorted(streams)]
                selected.append((main, sub))
        if not selected:
            raise ValueError(
                "expected a matched HEVC main/sub MP4 pair in the capture directory"
            )
        return {
            f"cam{i:02}/{kind}": path
            for i in range(1, args.cameras + 1)
            for kind, path in zip(("main", "sub"), selected[(i - 1) % len(selected)])
        }
    if args.mix == "camera-h264":
        if not args.camera_clips:
            raise ValueError("camera-h264 requires --camera-clips")
        # Select one capture from each camera before taking a second from any camera.
        groups = {}
        for clip in sorted(capture_files(args.camera_clips.resolve(), ".m4v")):
            codec = sp.check_output([
                "ffprobe", "-v", "quiet", "-protocol_whitelist", "file,pipe", "-select_streams", "v:0",
                "-show_entries", "stream=codec_name", "-of", "csv=p=0", clip,
            ], stderr=sp.DEVNULL).strip()
            if codec != b"h264":
                continue
            camera = clip.relative_to(args.camera_clips.resolve()).parts[0]
            groups.setdefault(camera, []).append(clip)
        if not groups:
            raise ValueError("no local .m4v camera captures")
        ordered = [
            clips[round_index]
            for round_index in range(max(map(len, groups.values())))
            for clips in groups.values()
            if round_index < len(clips)
        ]
        if not args.sub_h264:
            cache = ROOT / "media/private-subs"
            cache.mkdir(parents=True, exist_ok=True)
    paths = {}
    for i in range(1, args.cameras + 1):
        if args.mix == "camera-h264":
            main = ordered[(i - 1) % len(ordered)]
            if args.sub_h264:
                paths[f"cam{i:02}/main"] = str(main.resolve())
                paths[f"cam{i:02}/sub"] = str(args.sub_h264.resolve())
                continue
            key = hashlib.sha256(main.read_bytes()).hexdigest()
            sub = cache / (key + ".mp4")
            if not sub.exists():
                with tempfile.TemporaryDirectory(dir=cache) as tmp:
                    output = Path(tmp) / "sub.mp4"
                    sp.run(
                        [
                            "ffmpeg",
                            "-nostdin",
                            "-loglevel",
                            "error",
                            "-i",
                            main,
                            "-map",
                            "0:v:0",
                            "-an",
                            "-vf",
                            "fps=15,scale=640:360",
                            "-c:v",
                            "h264_videotoolbox",
                            "-pix_fmt",
                            "yuv420p",
                            "-bf",
                            "0",
                            "-g",
                            "30",
                            "-b:v",
                            "500k",
                            "-map_metadata",
                            "-1",
                            output,
                        ],
                        check=True,
                    )
                    output.replace(sub)
        else:
            main_codec = (
                "h264"
                if args.mix == "h264" or args.mix == "mixed" and i % 2 == 0
                else "h265"
            )
            sub_codec = "h265" if args.mix == "all-hevc" else "h264"
            main = (
                getattr(args, "main_" + main_codec) or CLIPS / f"main-{main_codec}.mp4"
            )
            sub = getattr(args, "sub_" + sub_codec) or CLIPS / f"sub-{sub_codec}.mp4"
        paths[f"cam{i:02}/main"] = str(main.resolve())
        paths[f"cam{i:02}/sub"] = str(sub.resolve())
    return paths


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(4)
        except sp.TimeoutExpired:
            process.kill()
            process.wait()


def serve(args, clips):
    address = ipaddress.ip_address(args.bind)
    publisher = (
        ipaddress.ip_address("::1" if address.version == 6 else "127.0.0.1")
        if address.is_unspecified
        else address
    )
    listen_host = f"[{address}]" if address.version == 6 else str(address)
    rtsp_host = f"[{publisher}]" if publisher.version == 6 else str(publisher)
    with socket.socket(
        socket.AF_INET6 if address.version == 6 else socket.AF_INET
    ) as probe:
        probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        probe.bind((str(address), args.port))
    local = ROOT / "local"
    local.mkdir(exist_ok=True)
    password = os.environ.get("CAMSIM_PASSWORD") or secrets.token_hex(12)
    with tempfile.TemporaryDirectory(dir=local) as tmp:
        config = {
            # A one-megabyte camera IDR can burst across more than 700 RTP packets.
            "writeQueueSize": 4096
            if args.skip_keyframes or args.mix in ("camera-h264", "camera-hevc")
            or any((args.main_h264, args.main_h265, args.sub_h264, args.sub_h265))
            else 512,
            "rtspTransports": ["tcp"],
            "rtspAddress": f"{listen_host}:{args.port}",
            "rtmp": False,
            "hls": False,
            "webrtc": False,
            "srt": False,
            "moq": False,
            "paths": {"all_others": {}},
            "authInternalUsers": [
                {
                    "user": "any",
                    "ips": [str(publisher)],
                    "permissions": [{"action": "publish"}],
                },
                {
                    "user": "viewer" if args.digest else "any",
                    "pass": password if args.digest else "",
                    "permissions": [{"action": "read"}],
                },
            ],
        }
        if args.digest:
            config["rtspAuthMethods"] = ["digest"]
        cfg = Path(tmp) / "server.yml"
        cfg.write_text(json.dumps(config))
        server = sp.Popen([MTX, cfg], cwd=tmp)
        pubs = {}

        def publish(i, kind):
            path = f"cam{i:02}/{kind}"
            clip = clips[path]
            return sp.Popen(
                [
                    "ffmpeg",
                    "-nostdin",
                    "-loglevel",
                    "error",
                    "-re",
                    "-stream_loop",
                    "-1",
                    "-protocol_whitelist",
                    "file,pipe",
                    "-i",
                    clip,
                    "-map",
                    "0:v:0",
                    *(["-an"] if args.mix.startswith("camera-") else ["-map", "0:a?"]),
                    "-c",
                    "copy",
                    "-f",
                    "rtsp",
                    "-rtsp_transport",
                    "tcp",
                    f"rtsp://{rtsp_host}:{args.port}/{path}",
                ]
            )

        try:
            for _ in range(100):
                if server.poll() is not None:
                    raise RuntimeError("MediaMTX exited")
                try:
                    with socket.create_connection((str(publisher), args.port), 0.2):
                        break
                except OSError:
                    time.sleep(0.05)
            else:
                raise RuntimeError("MediaMTX did not become ready")
            schedule = launch_schedule(args.cameras, clips, args.in_phase)
            first = time.monotonic()
            for offset, i in schedule:
                if offset:
                    time.sleep(max(0, first + offset - time.monotonic()))
                for kind in ("main", "sub"):
                    pubs[i, kind] = publish(i, kind)
            if args.digest and not os.environ.get("CAMSIM_PASSWORD"):
                print(f"viewer password for this run: {password}", flush=True)
            start = time.monotonic()
            dropped = returned = False
            while True:
                if server.poll() is not None or any(
                    p.poll() is not None for p in pubs.values()
                ):
                    raise RuntimeError("RTSP fixture process exited")
                elapsed = time.monotonic() - start
                if args.drop and not dropped and elapsed >= args.drop[1]:
                    for kind in ("main", "sub"):
                        stop(pubs.pop((args.drop[0], kind)))
                    dropped = True
                if dropped and not returned and elapsed >= sum(args.drop[1:]):
                    for kind in ("main", "sub"):
                        pubs[args.drop[0], kind] = publish(args.drop[0], kind)
                    returned = True
                time.sleep(0.1)
        finally:
            for p in pubs.values():
                stop(p)
            stop(server)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("action", choices=["prepare", "serve"], default="serve", nargs="?")
    p.add_argument("--cameras", type=int, default=10)
    p.add_argument("--in-phase", action="store_true", help="launch publishers together for synchronized key-picture bursts")
    p.add_argument("--skip-keyframes", action="store_true", help="simulate 2 MB main-stream keyframes with alternating 12 and 30 second gaps")
    p.add_argument("--port", type=int, default=18554)
    p.add_argument("--bind", default="127.0.0.1")
    p.add_argument(
        "--mix",
        choices=["h265", "h264", "mixed", "all-hevc", "camera-h264", "camera-hevc"],
        default="h265",
    )
    p.add_argument(
        "--camera-clips",
        type=Path,
        help="local camera/date collection of private H.264 .m4v files",
    )
    p.add_argument(
        "--manifest",
        type=Path,
        help="save the source map under local/ for packet verification",
    )
    p.add_argument(
        "--direct-clips",
        type=Path,
        help="directory containing a matched HEVC main/sub MP4 pair",
    )
    p.add_argument("--digest", action="store_true")
    p.add_argument("--drop", nargs=3, type=int, metavar=("CAM", "AT_SEC", "FOR_SEC"))
    for option in ("main-h264", "main-h265", "sub-h264", "sub-h265"):
        p.add_argument("--" + option, type=Path)
    a = p.parse_args()

    def terminate(*_):
        raise KeyboardInterrupt

    signal.signal(signal.SIGTERM, terminate)
    try:
        if a.cameras < 1 or (
            a.drop and not (1 <= a.drop[0] <= a.cameras and min(a.drop[1:]) >= 0)
        ):
            p.error("invalid camera count or drop schedule")
        prepare()
        clips = sources(a)
        if a.manifest:
            if not a.manifest.resolve().is_relative_to(ROOT / "local"):
                p.error("source manifests belong in local/")
            a.manifest.parent.mkdir(parents=True, exist_ok=True)
            a.manifest.write_text(json.dumps(clips))
        if a.action == "serve":
            serve(a, clips)
    except KeyboardInterrupt:
        pass
