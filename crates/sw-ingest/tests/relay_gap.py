#!/usr/bin/env python3
"""Measure the recording gap when a relay's source ends, against a real go2rtc.

It stands in for ring-mqtt: go2rtc runs a publisher on demand through an `exec:` source, the publisher needs a moment to
start (Ring's session set-up), a lock file refuses a second publisher while the first is being torn down, and the
publisher dies when its session ends. ffmpeg makes the test picture. Both are separate development processes.

    GOBIN=$PWD/.tools go install github.com/AlexxIT/go2rtc@v1.9.14    # MIT; the version in ring-mqtt 5.9.3
    crates/sw-ingest/tests/relay_gap.py --out gap.json

Run it from the repository root. `--watcher` runs another build of the stream_gaps example, to compare two.
"""

import argparse
import json
import os
import platform
import re
import signal
import socket
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
# start-stream.sh in ring-mqtt works this way: 0.1 s and exit 1 while the lock is held; on a signal it sends its stop
# messages (0.1 to 0.2 s in the trial's log) and only then removes the lock.
PUBLISHER = """#!/bin/bash
lock={dir}/lock
if test -f $lock; then sleep .1; exit 1; fi
touch $lock
finish() {{ kill $(jobs -pr) 2>/dev/null; sleep .15; rm -f $lock {dir}/publisher; exit 0; }}
trap finish INT TERM EXIT
sleep {startup} & wait $!
ffmpeg -nostdin -loglevel error -re -f lavfi -i testsrc2=s=640x360:r=20 -c:v libx264 -preset ultrafast \\
  -tune zerolatency -g 40 -an -f rtsp -rtsp_transport tcp "$1" &
echo $! > {dir}/publisher
wait $!
"""


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


SETTLE = 60  # seconds a stream has to come back


def outage_gaps(events, ended):
    """Each stream's first gap that finished after the source ended. An earlier pause is not the outage's."""
    gaps = {}
    for e in events:
        if "gap_s" in e and e["at_us"] > ended:
            gaps.setdefault(e["stream"], round(e["gap_s"], 2))
    return gaps


def outage(args):
    """One relay with one path: let it record, end its source once, and wait for both streams to come back."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        script = tmp / "publish.sh"
        script.write_text(PUBLISHER.format(dir=tmp, startup=args.startup))
        script.chmod(0o755)
        port = free_port()
        (tmp / "go2rtc.yaml").write_text(
            f'api: {{listen: ""}}\nwebrtc: {{listen: ""}}\nlog: {{level: debug, rtsp: trace, format: text}}\n'
            f"rtsp: {{listen: 127.0.0.1:{port}}}\n"
            f"streams: {{cam: 'exec:{script} {{output}}#killsignal=15'}}\n"
        )
        with open(tmp / "go2rtc.log", "w") as log:
            relay = subprocess.Popen([args.go2rtc, "-config", tmp / "go2rtc.yaml"], stdout=log, stderr=log)
        watcher, events = None, []
        try:
            time.sleep(1)
            watcher = subprocess.Popen(
                [args.watcher, f"rtsp://127.0.0.1:{port}/cam", str(int(args.steady) + SETTLE + 60)],
                stdout=subprocess.PIPE,
            )
            os.set_blocking(watcher.stdout.fileno(), False)
            pending = b""

            def read_for(limit, done=lambda: False):
                nonlocal pending
                end = time.monotonic() + limit
                while time.monotonic() < end and not done():
                    pending += watcher.stdout.read() or b""
                    *lines, pending = pending.split(b"\n")
                    events.extend(json.loads(line) for line in lines)
                    time.sleep(0.02)
                return done()

            if not read_for(30, lambda: sum("first_picture" in e for e in events) == 2):
                raise RuntimeError("no picture from the relay")
            read_for(args.steady)
            ended = time.time_ns() // 1000
            os.kill(int((tmp / "publisher").read_text()), signal.SIGKILL)
            back = read_for(SETTLE, lambda: outage_gaps(events, ended).keys() == {"main", "sub"})
        finally:
            for child in (watcher, relay):
                if child:
                    child.terminate()
                    child.wait()
        after = [e for e in events if e["at_us"] > ended]
        log = (tmp / "go2rtc.log").read_text()
        return {
            "both_came_back": back,
            "gap_s": outage_gaps(events, ended),
            "states": [f"{(e['at_us'] - ended) / 1e6:.2f} s {e['stream']} {e['state']}" for e in after if "state" in e],
            "refusals": re.findall(r"^RTSP/1\.0 [345].*?$", log, re.M),
        }


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--go2rtc", default=ROOT / ".tools/go2rtc")
    p.add_argument("--watcher", help="a built stream_gaps example (default: build this checkout's)")
    p.add_argument("--outages", type=int, default=3, help="independent relays, run at the same time")
    p.add_argument("--steady", type=float, default=35, help="seconds of video before each outage")
    p.add_argument("--startup", type=float, default=1.5, help="seconds the source needs before it publishes")
    p.add_argument("--out", type=Path)
    args = p.parse_args()
    if not args.watcher:
        subprocess.run(["cargo", "build", "-q", "-p", "sw-ingest", "--example", "stream_gaps"], cwd=ROOT, check=True)
        args.watcher = ROOT / "target/debug/examples/stream_gaps"
    with ThreadPoolExecutor(args.outages) as pool:
        outages = list(pool.map(outage, [args] * args.outages))
    result = {
        "machine": f"{platform.machine()} macOS {platform.mac_ver()[0]}",
        "relay": subprocess.run([args.go2rtc, "-version"], capture_output=True, text=True).stdout.strip(),
        "steady_s": args.steady,
        "source_startup_s": args.startup,
        "outages": outages,
    }
    text = json.dumps(result, indent=1)
    if args.out:
        args.out.write_text(text + "\n")
    print(text)
    sys.exit(not all(o["both_came_back"] for o in outages))


if __name__ == "__main__":
    main()
