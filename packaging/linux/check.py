#!/usr/bin/env python3
"""Check a running Spywake server from outside, with simulated cameras: sign-in, web client, recording, live view.

usage: check.py pair ORIGIN < INVITATION > TOKEN        redeem the invitation that `spywake setup` printed
       check.py cameras COUNT                           run loopback cameras until stopped, one JSON line each
       check.py answer                                  answer camera searches on this network, as a camera would
       check.py finds ORIGIN TOKEN                      a search for cameras finds the one that answers
       check.py card ORIGIN TOKEN                       the detector's model arrives and it runs on the graphics card
       check.py works ORIGIN TOKEN CAMERAS              every camera records both streams and shows live

Standard library only, so it runs in any container that has python3. For check-install.sh and check-image.sh.
"""

import base64
import json
import os
import ssl
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from pathlib import Path

# The server's certificate is its own. What a client checks is the pin, tested elsewhere.
TLS = ssl.create_default_context()
TLS.check_hostname = False
TLS.verify_mode = ssl.CERT_NONE


def call(method, url, token=None, body=None):
    headers = {"Content-Type": "application/json", "Idempotency-Key": str(uuid.uuid4())}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(url, data, headers, method=method)
    with urllib.request.urlopen(request, context=TLS, timeout=10) as reply:
        return reply.status, reply.read()


def pair(origin):
    code = json.load(sys.stdin)["code"]
    status, reply = call("POST", f"{origin}/v0/pairings/redeem",
                         body={"code": code, "name": "Check", "delivery": "bearer"})
    assert status == 201, status
    print(json.loads(reply)["token"])


def cameras(count):
    script = Path(__file__).resolve().parent / "fakecam/camera.py"
    running = []
    try:
        for _ in range(count):
            audit = tempfile.mkdtemp()
            env = {**os.environ, "FAKECAM_AUDIT": f"{audit}/events", "FAKECAM_USERNAME": "fixture",
                   "FAKECAM_PASSWORD": "fixture-secret"}
            camera = subprocess.Popen([sys.executable, str(script)], env=env, stdout=subprocess.PIPE, text=True)
            running.append(camera)
            print(camera.stdout.readline().strip(), flush=True)
        for camera in running:
            camera.wait()
    finally:
        for camera in running:
            camera.kill()


def live(origin, token, camera):
    """Open the live socket on the camera's main stream and return the bytes of the first ten messages of video."""
    import socket

    url = urllib.parse.urlsplit(origin)
    lanes = {"request": 1, "lanes": [{"lane": 1, "camera_id": camera, "stream": "main", "source": {"kind": "live"},
                                      "tracks": False, "codecs": ["avc", "hevc"]}]}
    query = urllib.parse.urlencode({"instance": str(uuid.uuid4()), "purpose": "live", "initial": json.dumps(lanes)})
    raw = socket.create_connection((url.hostname, url.port), timeout=10)
    with TLS.wrap_socket(raw, server_hostname=url.hostname) as s:
        key = base64.b64encode(os.urandom(16)).decode()
        s.sendall((f"GET /v0/media?{query} HTTP/1.1\r\nHost: {url.netloc}\r\nAuthorization: Bearer {token}\r\n"
                   f"Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n"
                   f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Protocol: sw.media.v0\r\n\r\n").encode())
        f = s.makefile("rb")
        status = f.readline().decode()
        assert " 101 " in status, status
        while f.readline().strip():
            pass
        messages, video = 0, 0
        while messages < 10:
            head = f.read(2)
            size = head[1] & 127
            if size > 125:
                size = int.from_bytes(f.read(2 if size == 126 else 8), "big")
            body = f.read(size)
            if head[0] & 15 == 2:
                messages, video = messages + 1, video + len(body)
        return video


def answer():
    import re
    import socket
    import struct

    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.bind(("", 3702))
    s.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP,
                 struct.pack("4sl", socket.inet_aton("239.255.255.250"), socket.INADDR_ANY))
    while True:
        probe, peer = s.recvfrom(65535)
        asked = re.search(rb"<a:MessageID>([^<]+)<", probe)
        if not asked:
            continue
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as way:
            way.connect(peer)
            here = way.getsockname()[0]
        s.sendto(f"""<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:a="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery"><s:Header><a:RelatesTo>{asked[1].decode()}</a:RelatesTo></s:Header><s:Body><d:ProbeMatches><d:ProbeMatch><a:EndpointReference><a:Address>urn:uuid:00000000-0000-4000-8000-00000000000c</a:Address></a:EndpointReference><d:Scopes>onvif://www.onvif.org/hardware/Check</d:Scopes><d:XAddrs>http://{here}/onvif/device_service</d:XAddrs></d:ProbeMatch></d:ProbeMatches></s:Body></s:Envelope>""".encode(), peer)


def finds(origin, token):
    _, reply = call("POST", f"{origin}/v0/discoveries", token, {"methods": ["onvif"]})
    search = json.loads(reply)["id"]
    deadline = time.time() + 30
    while time.time() < deadline:
        _, reply = call("GET", f"{origin}/v0/discoveries/{search}", token)
        job = json.loads(reply)
        job = job.get("value", job)
        if job["state"] not in ("pending", "running"):
            break
        time.sleep(0.5)
    found = [c["address"] for c in job["candidates"]]
    assert found, reply
    print(f"found a camera by searching: {len(found)}")


def card(origin, token):
    deadline, place = time.time() + 100, None
    while time.time() < deadline:
        _, reply = call("GET", f"{origin}/v0/status", token)
        found = json.loads(reply)["cameras"]
        place = (found[0]["value"].get("analysis") or {}).get("detector") if found else None
        if place and place["on"] == "card":
            print(f"the detector runs on: {place}")
            return
        time.sleep(0.5)
    sys.exit(f"the detector doesn't run on the card: {place}")


def works(origin, token, count):
    status, page = call("GET", origin + "/")
    assert status == 200 and b"<html" in page.lower() and b"test-fixture" not in page, page[:200]
    deadline, last = time.time() + 40, None
    while time.time() < deadline:
        _, reply = call("GET", f"{origin}/v0/status", token)
        state = json.loads(reply)
        found = state["cameras"]
        last = [(s["state"], s["recording"]) for c in found for s in c["value"]["streams"].values()]
        if len(last) == 2 * count and all(seen == ("live", True) for seen in last):
            break
        time.sleep(0.5)
    else:
        sys.exit(f"not every stream is live and recording: {last}")
    for camera in found:
        video = live(origin, token, camera["id"])
        assert video > 1000, video
        print(f"live: ten messages, {video} bytes")


if __name__ == "__main__":
    what, *rest = sys.argv[1:]
    if what == "pair":
        pair(*rest)
    elif what == "cameras":
        cameras(int(rest[0]))
    elif what == "answer":
        answer()
    elif what == "finds":
        finds(*rest)
    elif what == "card":
        card(*rest)
    elif what == "works":
        works(rest[0], rest[1], int(rest[2]))
    else:
        sys.exit(__doc__)
