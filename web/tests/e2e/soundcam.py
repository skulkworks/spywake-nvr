"""A pretend camera with sound, for sound.spec.ts: `python3 -I soundcam.py <port> <mediamtx> <kind>...`.

Once a second the picture is white for one frame and a 1 kHz tone sounds for 60 ms, both starting on the second, so a
client's picture and sound can be compared by what is in them. ffmpeg makes it and MediaMTX serves it, as separate
programs. Every stream is served as `rtsp://127.0.0.1:<port>/<kind>`; `silent` has no sound track.
"""
import signal, subprocess, sys, tempfile, time
from pathlib import Path

KINDS = {
    # One block to a packet, as cameras send them: ffmpeg otherwise packs 0.7 s of them together.
    "aac": (16000, ["-c:a", "aac", "-b:a", "32k", "-max_delay", "60000"]),
    "ulaw": (8000, ["-c:a", "pcm_mulaw"]),
    "opus": (48000, ["-c:a", "libopus", "-b:a", "32k", "-application", "lowdelay"]),
    "silent": (0, []),
}


def publisher(kind, port):
    rate, codec = KINDS[kind]
    picture = "color=c=0x202020:s=1280x720:r=20,drawbox=c=white:t=fill:enable='eq(mod(n\\,20)\\,0)'"
    tone = f"aevalsrc='if(lt(mod(t,1),0.06),0.5*sin(2*PI*1000*t),0)':s={rate}:c=mono"
    sound = ["-re", "-f", "lavfi", "-i", tone] if rate else []
    video = ["-c:v", "h264_videotoolbox", "-realtime", "1", "-bf", "0", "-g", "40", "-b:v", "1500k", "-pix_fmt", "yuv420p"]
    return ["ffmpeg", "-nostdin", "-loglevel", "error", "-re", "-f", "lavfi", "-i", picture, *sound, *video, *codec,
            "-f", "rtsp", "-rtsp_transport", "tcp", f"rtsp://127.0.0.1:{port}/{kind}"]


port, mediamtx, kinds = int(sys.argv[1]), sys.argv[2], sys.argv[3:]
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
children = []
with tempfile.TemporaryDirectory() as tmp:
    config = Path(tmp) / "mtx.yml"
    config.write_text(f"logLevel: warn\nrtspAddress: 127.0.0.1:{port}\nrtspTransports: [tcp]\nrtmp: no\nhls: no\nwebrtc: no\nsrt: no\nmoq: no\npaths:\n  all_others:\n")
    try:
        children.append(subprocess.Popen([mediamtx, str(config)], stdout=subprocess.DEVNULL))
        time.sleep(1)
        children += [subprocess.Popen(publisher(kind, port)) for kind in kinds]
        while all(child.poll() is None for child in children):
            time.sleep(0.5)
        sys.exit("a child ended")
    finally:
        for child in children:
            if child.poll() is None:
                child.terminate()
        for child in children:
            child.wait()
