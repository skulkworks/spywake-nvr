"""What asking cameras for their sound costs the server while nobody listens, as JSON: `python3 -I sound_cost.py <mediamtx>`.

Nine cameras, main and sub each, all of them one pretend camera (ffmpeg, served by MediaMTX), connected to at the same
moment through the product's own supervisor. First how long the pictures take to come, sound off and live in turns, from a
stream that is all key pictures, so that no wait for one is in it. Then a while with ordinary pictures: the processor
time of each, and how much sound there is. Needs `cargo build --release -p sw-ingest --example sound_cost`.
"""
import json, resource, statistics, subprocess, sys, tempfile, time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
TOOL = ROOT / "target/release/examples/sound_cost"
PORT, CAMERAS, STARTS, SECONDS = 18690, 9, 6, 12
SOUNDS = {"aac": ["-c:a", "aac", "-b:a", "32k", "-max_delay", "60000"], "ulaw": ["-c:a", "pcm_mulaw"]}
PATHS = {"start": ("aac", 1), "aac": ("aac", 40), "ulaw": ("ulaw", 40)}


def publisher(path):
    sound, keys = PATHS[path]
    rate = 16000 if sound == "aac" else 8000
    # Noise, so that the encoder has as much to say as with a real room.
    return ["ffmpeg", "-nostdin", "-loglevel", "fatal", "-re", "-f", "lavfi", "-i", "testsrc2=s=640x360:r=20", "-re", "-f", "lavfi",
            "-i", f"anoisesrc=r={rate}:a=0.1", "-ac", "1", "-c:v", "h264_videotoolbox", "-realtime", "1", "-bf", "0", "-g", str(keys), "-b:v", "1500k",
            "-pix_fmt", "yuv420p", *SOUNDS[sound], "-f", "rtsp", "-rtsp_transport", "tcp", f"rtsp://127.0.0.1:{PORT}/{path}"]


def run(path, seconds, mode):
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    out = subprocess.run([TOOL, f"rtsp://127.0.0.1:{PORT}/{path}", str(CAMERAS), str(seconds), mode], check=True, capture_output=True, text=True).stdout
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    cpu = after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime
    return {**json.loads(out), "cpu_s": cpu}


children = []
with tempfile.TemporaryDirectory() as tmp:
    config = Path(tmp) / "mtx.yml"
    config.write_text(f"logLevel: warn\nrtspAddress: 127.0.0.1:{PORT}\nrtspTransports: [tcp]\nrtmp: no\nhls: no\nwebrtc: no\nsrt: no\nmoq: no\npaths:\n  all_others:\n")
    try:
        children.append(subprocess.Popen([sys.argv[1], str(config)], stdout=subprocess.DEVNULL))
        time.sleep(1)
        children += [subprocess.Popen(publisher(path)) for path in PATHS]
        time.sleep(4)
        starts = {"off": [], "live": []}
        for _ in range(STARTS):
            for mode in starts:
                got = run("start", 2, mode)
                assert got["with_picture"] == got["streams"] == CAMERAS * 2, got
                assert (got["sound_blocks"] > 0) == (mode == "live"), got
                starts[mode].append(got["first_picture_ms"][-1])
        result = {"cameras": CAMERAS, "last_first_picture_ms": {mode: {"median": round(statistics.median(ms), 1), "all": [round(v, 1) for v in ms]} for mode, ms in starts.items()}}
        for path in ("aac", "ulaw"):
            off, live = run(path, SECONDS, "off"), run(path, SECONDS, "live")
            result[path] = {"cpu_percent_of_one_core": {"off": round(off["cpu_s"] / SECONDS * 100, 2), "live": round(live["cpu_s"] / SECONDS * 100, 2)},
                            "sound_kbit_s_per_stream": round(live["sound_bytes"] * 8 / SECONDS / 1000, 1), "blocks_s_per_stream": round(live["sound_blocks"] / SECONDS, 1)}
        print(json.dumps(result, indent=1))
    finally:
        for child in reversed(children):
            child.terminate()
        for child in children:
            child.wait()
