"""Run the existing synthetic simulator with scratch storage outside local/."""
from argparse import Namespace
import importlib.util
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
from fractions import Fraction

source = Path(__file__).resolve().parents[3] / "tools/camsim/camsim.py"
spec = importlib.util.spec_from_file_location("synthetic_camsim", source)
sim = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sim)


class FixtureRoot:
    def __truediv__(self, name):
        if name == "local":
            return Path(sys.argv[3]) / "sim"
        return source.parents[2] / name


def stop(*_):
    raise KeyboardInterrupt


signal.signal(signal.SIGTERM, stop)
if fixture_clips := os.getenv("SW_FIXTURE_CLIPS"):
    sim.CLIPS = Path(fixture_clips)
required = [sim.MTX, *(sim.CLIPS / f"{profile}-{codec}.mp4"
                      for profile in ("main", "sub") for codec in ("h264", "h265"))]
if not all(path.is_file() for path in required):
    raise SystemExit("Loopback tests require preinstalled MediaMTX and synthetic clips.")
sim.ROOT = FixtureRoot()
mix = sys.argv[4]
control = {}
if mix == "h264-control":
    mix = "h264"
    clips = Path(sys.argv[3]).parent
    for profile, fps, bitrate in (("main", 20, "6M"), ("sub", 15, "500k")):
        output = clips / f"{profile}-h264-no-reorder.mp4"
        if not output.exists():
            temporary = output.with_suffix(".tmp.mp4")
            subprocess.run([
                "ffmpeg", "-nostdin", "-y", "-v", "error", "-i", str(sim.CLIPS / f"{profile}-h264.mp4"),
                "-c:v", "libx264", "-profile:v", "main", "-preset", "ultrafast", "-tune", "zerolatency",
                "-threads", "2", "-pix_fmt", "yuv420p", "-bf", "0", "-refs", "1", "-g", str(fps * 2),
                "-b:v", bitrate, "-x264-params", "cabac=1:scenecut=0", str(temporary),
            ], check=True)
            temporary.replace(output)
        control[profile] = output
if mix == "h264-damaged":
    # One 8 s clip for both streams (a doorbell with one stream), 15 pictures a second and a key every 2 s, whose slice
    # data is overwritten in ten pictures, one or more in every second, among them a key (4 s) and two in a row (6.7 s), as a
    # bridge over a poor network passes them on. In every second, so that a view taking them for a slow computer steps down.
    # Chrome's hardware decoder fails on each and takes nothing more but a key.
    mix = "h264"
    output = Path(sys.argv[3]) / "damaged-h264.mp4"
    subprocess.run([
        "ffmpeg", "-nostdin", "-y", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=15", "-frames:v", "120",
        "-c:v", "libx264", "-profile:v", "high", "-preset", "ultrafast", "-tune", "zerolatency", "-threads", "2",
        "-pix_fmt", "yuv420p", "-bf", "0", "-refs", "1", "-g", "30", "-b:v", "2M", "-x264-params", "cabac=1:scenecut=0",
        str(output),
    ], check=True)
    packets = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pos,size,flags", "-of", "json", str(output),
    ]))["packets"]
    if "K" not in packets[60]["flags"]:
        raise SystemExit("The damaged clip has no key where one is damaged.")
    with output.open("r+b") as clip:
        for index in (8, 22, 36, 50, 60, 74, 88, 100, 101, 114):
            size = int(packets[index]["size"])
            clip.seek(int(packets[index]["pos"]) + size // 2)
            # No start code and no emulation prevention byte can appear in it.
            clip.write(b"\xa5" * (size - size // 2))
    control["main"] = control["sub"] = output
if mix == "h264-vui":
    mix = "h264"
    clips = Path(sys.argv[3]).parent
    for profile, fps, size, bitrate, level in (
        ("main", 20, "3840x2160", "6M", "5.1"),
        ("sub", 15, "640x480", "500k", "3.0"),
    ):
        output = clips / f"{profile}-h264-main-vui.mp4"
        if not output.exists():
            raw = Path(sys.argv[3]) / f"{profile}-restricted.h264"
            patched = Path(sys.argv[3]) / f"{profile}-main-vui.h264"
            temporary = output.with_suffix(".tmp.mp4")
            subprocess.run([
                "ffmpeg", "-nostdin", "-y", "-v", "error", "-i", str(sim.CLIPS / f"{profile}-h264.mp4"),
                "-s", size, "-c:v", "libx264", "-profile:v", "main", "-level:v", level, "-preset", "ultrafast",
                "-tune", "zerolatency", "-threads", "2", "-pix_fmt", "yuv420p", "-bf", "0", "-refs", "1",
                "-g", str(fps * 2), "-b:v", bitrate, "-x264-params",
                "cabac=1:scenecut=0:colorprim=bt709:transfer=bt709:colormatrix=bt709", "-f", "h264", str(raw),
            ], check=True)
            subprocess.run([
                "node", str(Path(__file__).with_name("remove-avc-restriction.mjs")),
                str(raw), str(patched),
            ], check=True)
            subprocess.run([
                "ffmpeg", "-nostdin", "-y", "-v", "error", "-framerate", str(fps),
                "-i", str(patched), "-c:v", "copy", str(temporary),
            ], check=True)
            temporary.replace(output)
        control[profile] = output
captures = source.parents[2].parent.parent / "spywake" / "media" / "clips"
private = mix in ("camera-h264", "camera-hevc")
args = Namespace(
    bind="127.0.0.1", port=int(sys.argv[1]), cameras=int(sys.argv[2]),
    mix=mix, digest=False, drop=None, skip_keyframes=False, in_phase="--in-phase" in sys.argv[5:],
    direct_clips=captures if mix == "camera-hevc" else None,
    camera_clips=captures if mix == "camera-h264" else None,
    main_h264=control.get("main"), main_h265=None,
    sub_h264=sim.CLIPS / "sub-h264.mp4" if mix == "camera-h264" else control.get("sub"), sub_h265=None,
)


def properties(clip):
    selected = subprocess.check_output([
        "ffprobe", "-v", "quiet", "-protocol_whitelist", "file,pipe", "-select_streams", "v:0", "-show_entries",
        "stream=codec_name,profile,width,height,avg_frame_rate,bit_rate,duration:packet=size,flags",
        "-of", "json", clip,
    ], stderr=subprocess.DEVNULL)
    data = json.loads(selected)
    video = data["streams"][0]
    packets = data["packets"]
    return {
        "codec": video["codec_name"], "profile": video["profile"], "width": video["width"], "height": video["height"],
        "fps": float(Fraction(video["avg_frame_rate"])),
        "mean_bitrate_bps": int(video["bit_rate"]) if "bit_rate" in video else round(8 * sum(int(packet["size"]) for packet in packets) / float(video["duration"])),
        "largest_key_bytes": max(int(packet["size"]) for packet in packets if "K" in packet["flags"]),
    }


try:
    clips = sim.sources(args)
    if private:
        known = {}
        manifest = {}
        for alias, clip in clips.items():
            if not Path(clip).is_relative_to(captures.resolve()):
                continue
            if clip not in known:
                known[clip] = properties(clip)
            manifest[alias] = known[clip]
        (Path(sys.argv[3]) / "capture-properties.json").write_text(json.dumps(manifest))
    sim.serve(args, clips)
except KeyboardInterrupt:
    pass
except Exception:
    if not private:
        raise
    raise SystemExit("The private loopback fixture could not start.") from None
