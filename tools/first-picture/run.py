#!/usr/bin/env python3
"""How soon a client far away gets its first live pictures, and the snapshot, from one or more builds of the server.

  tools/first-picture/run.py [--runs 7] [--cameras 9] [--connections 3] [--local] [--watch 5] NAME=path/to/spywake [NAME=path ...]

Nine 4K HEVC cameras (one key picture every 4 s, 100 to 900 KB, made with ffmpeg) are served by MediaMTX to every
build, each running as a server of its own with its own data. The client runs in a container whose network adds 70 ms
each way and brings what it receives down to 54 Mb/s, below TCP, so this Mac's own TCP stack does what it does on a
real line. The builds take turns, starting at the same moments of the cameras' four seconds. `--local` runs the client
here without the line. Results are printed as a table and written to local/first-picture/results.json.

Needs ffmpeg (libx265), docker with a Linux VM that reaches this Mac at 192.168.64.1, and MediaMTX in .tools/ (see
`tools/camsim/camsim.py prepare`). All of it is development only. Nothing but what is started here is spoken to.
"""
import argparse, json, os, pathlib, secrets, shutil, signal, ssl, statistics, subprocess as sp, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
import http.client

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]
WORK = ROOT / "local/first-picture"
KEYS_KB = [560, 110, 300, 880, 160, 380, 700, 220, 460]
IMAGE = "first-picture-client"


def clips(count):
    """One four-second loop per camera: grey with a band of noise, as high as gives its key picture its size, and two
    small things that move, so that each picture between is a few KB."""
    (WORK / "clips").mkdir(parents=True, exist_ok=True)

    def made(i):
        clip = WORK / f"clips/{i + 1}-{KEYS_KB[i]}.mp4"
        if not clip.exists():
            part, high = clip.with_suffix(".part.mp4"), round((KEYS_KB[i] - 25) / 1.377 / 2) * 2
            sp.run(["ffmpeg", "-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "color=gray:s=3840x2160:r=20",
                    "-f", "lavfi", "-i", f"color=gray:s=3840x{high}:r=20,noise=alls=24:all_seed=5",
                    "-f", "lavfi", "-i", "testsrc=s=160x120:r=20", "-f", "lavfi", "-i", "color=gray:s=640x16:r=20,noise=alls=24:allf=t",
                    "-filter_complex", "[0][1]overlay=y=0[a];[a][2]overlay=x='200+n*8':y=1800[b];[b][3]overlay=y=2000",
                    "-frames:v", "80", "-pix_fmt", "yuv420p", "-c:v", "libx265", "-preset", "ultrafast", "-x265-params",
                    "qp=30:keyint=80:min-keyint=80:scenecut=0:bframes=0:log-level=error", "-tag:v", "hvc1", part], check=True)
            part.replace(clip)
        return clip

    with ThreadPoolExecutor(4) as pool:
        return list(pool.map(made, range(count)))


class Processes:
    def __init__(self):
        self.all = []

    def start(self, args, **kw):
        p = sp.Popen([str(a) for a in args], stdin=sp.DEVNULL, start_new_session=True, **kw)
        self.all.append(p)
        return p

    def stop(self):
        for p in reversed(self.all):
            if p.poll() is None:
                p.terminate()
        for p in self.all:
            try:
                p.wait(8)
            except sp.TimeoutExpired:
                p.kill()


def request(address, port, method, path, token=None, body=None):
    c = http.client.HTTPSConnection(address, port, timeout=10, context=ssl._create_unverified_context())
    head = {"Content-Type": "application/json", "Idempotency-Key": secrets_id()}
    if token:
        head["Authorization"] = "Bearer " + token
    c.request(method, path, json.dumps(body) if body is not None else None, head)
    r = c.getresponse()
    text = r.read()
    if r.status >= 300:
        raise SystemExit(f"{method} {path}: {r.status} {text[:200]}")
    return json.loads(text)


def secrets_id():
    h = secrets.token_hex(16)
    return f"{h[:8]}-{h[8:12]}-4{h[13:16]}-8{h[17:20]}-{h[20:]}"


def server(procs, name, binary, address, port, count, rtsp):
    data = pathlib.Path(tempfile.mkdtemp(prefix="sfp-", dir="/tmp"))
    os.chmod(data, 0o700)
    log = open(data / "server.log", "w")
    procs.start([binary, "--data-dir", data, "run", "--listen", f"{address}:{port}"], stdout=log, stderr=log)
    run = lambda *a: sp.run([str(binary), "--data-dir", str(data), *a], capture_output=True, text=True, stdin=sp.DEVNULL)
    for _ in range(200):
        out = run("setup")
        if out.returncode == 0:
            break
        time.sleep(0.05)
    else:
        raise SystemExit(f"{name} did not start: {out.stderr}\n{(data / 'server.log').read_text()}")
    code = json.loads(out.stdout)["invitation"]["payload"]["code"]
    token = request(address, port, "POST", "/v0/pairings/redeem", body={"code": code, "name": "Bench", "delivery": "bearer"})["token"]
    for i in range(count):
        out = run("camera", "add", f"cam{i + 1}", "--main", f"{rtsp}/cam{i + 1}", "--sub", f"{rtsp}/cam{i + 1}")
        if out.returncode:
            raise SystemExit(out.stderr)
    return {"name": name, "port": port, "token": token, "data": data}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("builds", nargs="+")
    ap.add_argument("--runs", type=int, default=7)
    ap.add_argument("--cameras", type=int, default=9)
    ap.add_argument("--connections", type=int, default=3)
    ap.add_argument("--watch", type=float, default=0, help="also play for so many seconds and say how late the pictures are")
    ap.add_argument("--local", action="store_true")
    ap.add_argument("--out", default=str(WORK / "results.json"))
    a = ap.parse_args()
    address = "127.0.0.1" if a.local else "192.168.64.1"
    mtx = next((p for p in [ROOT / ".tools/mediamtx-v1.22.1", os.environ.get("MEDIAMTX")] if p and os.path.exists(p)), None)
    if not mtx:
        raise SystemExit("MediaMTX is missing: `tools/camsim/camsim.py prepare` makes .tools/mediamtx-v1.22.1, or set MEDIAMTX")
    if not a.local:
        sp.run(["docker", "build", "-q", "-t", IMAGE, HERE], check=True, stdout=sp.DEVNULL)
    made = clips(a.cameras)
    procs, servers = Processes(), []
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    try:
        config = {"rtspTransports": ["tcp"], "rtspAddress": "127.0.0.1:18954", "writeQueueSize": 4096, "logLevel": "error",
                  "rtmp": False, "hls": False, "webrtc": False, "srt": False, "moq": False, "paths": {"all_others": {}}}
        WORK.mkdir(parents=True, exist_ok=True)
        (WORK / "mediamtx.yml").write_text(json.dumps(config))
        procs.start([mtx, WORK / "mediamtx.yml"])
        time.sleep(0.5)
        began = time.time()
        for i, clip in enumerate(made):  # The cameras' key pictures come at different moments, as they do.
            time.sleep(max(0, began + i * 4 / len(made) - time.time()))
            procs.start(["ffmpeg", "-nostdin", "-loglevel", "error", "-re", "-stream_loop", "-1", "-i", clip, "-c", "copy",
                         "-f", "rtsp", "-rtsp_transport", "tcp", f"rtsp://127.0.0.1:18954/cam{i + 1}"])
        time.sleep(1)
        for n, build in enumerate(a.builds):
            name, _, binary = build.partition("=")
            servers.append(server(procs, name, pathlib.Path(binary).resolve(), address, 18901 + n, a.cameras, "rtsp://127.0.0.1:18954"))
        time.sleep(6)  # Every camera has sent a key picture.
        plan = {"address": address, "began": began, "runs": a.runs, "cameras": a.cameras, "connections": a.connections, "watch": a.watch, "sizes": KEYS_KB[:a.cameras],
                "servers": [{k: s[k] for k in ("name", "port", "token")} for s in servers]}
        client = [sys.executable, str(HERE / "client.py")]
        if not a.local:
            client = ["docker", "run", "--rm", "-i", "--cap-add", "NET_ADMIN", IMAGE]
        out = sp.run(client, input=json.dumps(plan), text=True, stdout=sp.PIPE)
        if out.returncode:
            raise SystemExit("the client failed")
        runs = json.loads(out.stdout)
    finally:
        procs.stop()
        for s in servers:
            shutil.rmtree(s["data"], ignore_errors=True)
    pathlib.Path(a.out).write_text(json.dumps(runs, indent=1))
    columns = [k for k in runs[0] if k != "server"]
    print("| build (middle / worst) | " + " | ".join(columns) + " |\n|" + " --- |" * (len(columns) + 1))
    for s in servers:
        mine = [r for r in runs if r["server"] == s["name"]]
        cells = [f"{statistics.median(r[c] for r in mine):g} / {max(r[c] for r in mine):g}" for c in columns]
        print(f"| {s['name']} ({len(mine)}) | " + " | ".join(cells) + " |")


main()
