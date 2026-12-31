"""Loopback wire fixtures for durable camera login and in-session key deadlines."""

import contextlib
import json
import os
import socket
import socketserver
import sqlite3
import subprocess as sp
import threading
import time
from pathlib import Path


class Server(socketserver.ThreadingTCPServer):
    daemon_threads = True


def login_wire(f, args):
    from recorder import until

    attempts = []
    timed_out = threading.Event()
    timeout_mode = threading.Event()
    fail = threading.Event()
    fail.set()
    database = f.data / "config.db"

    def stored():
        with contextlib.closing(sqlite3.connect(database)) as db:
            row = db.execute("SELECT state FROM camera_auth LIMIT 1").fetchone()
        return json.loads(row[0]) if row else {}

    def start():
        f.start()

        def ready():
            try:
                return f.status()
            except OSError:
                return False

        until(ready)

    class Camera(socketserver.StreamRequestHandler):
        def handle(self):
            while line := self.rfile.readline():
                headers = {}
                while (field := self.rfile.readline()) not in (b"", b"\r\n"):
                    k, v = field.split(b":", 1)
                    headers[k.lower()] = v.strip()
                if timed_out.is_set():
                    self.wfile.write(
                        b"RTSP/1.0 453 Not Enough Bandwidth\r\nCSeq: "
                        + headers[b"cseq"]
                        + b"\r\nContent-Length: 0\r\n\r\n"
                    )
                    return
                if timeout_mode.is_set():
                    self.request.settimeout(20)
                    with contextlib.suppress(OSError):
                        self.request.recv(32)
                    timed_out.set()
                    return
                if b"authorization" in headers:
                    attempts.append(
                        (self.server.server_address[1], line.split()[1].split(b"/")[-1])
                    )
                    if fail.is_set():
                        fail.clear()
                        with contextlib.closing(sqlite3.connect(database)) as db:
                            db.execute(
                                "CREATE TRIGGER unavailable BEFORE INSERT ON camera_auth BEGIN SELECT RAISE(FAIL,'fixture busy'); END"
                            )
                            db.commit()
                self.wfile.write(
                    b'RTSP/1.0 401 Unauthorized\r\nWWW-Authenticate: Digest realm="fixture", nonce="abcd"\r\nCSeq: '
                    + headers[b"cseq"]
                    + b"\r\nContent-Length: 0\r\n\r\n"
                )

    with (
        Server(("127.0.0.1", 0), Camera) as peer,
        Server(("127.0.0.1", 0), Camera) as moved,
    ):
        for server in (peer, moved):
            threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            f.configure()
            # A removed camera's key stays retired: the camera comes back under a new key.
            sp.run(
                ["script", "-q", "/dev/null", f.binary, "--data-dir", f.data, "camera", "remove", "--purge", "cam01"],
                input=b"y\n",
                check=True,
                stdout=sp.DEVNULL,
            )
            base = f"rtsp://127.0.0.1:{peer.server_address[1]}/cam01/"
            sp.run(
                [
                    f.binary,
                    "--data-dir",
                    f.data,
                    "camera",
                    "add",
                    "cam01-auth",
                    "--main",
                    base + "main",
                    "--sub",
                    base + "sub",
                    "--username",
                    "fixture",
                ],
                input=b"fixture-only\n",
                check=True,
            )
            start()
            until(lambda: len(attempts) == 1)
            until(
                lambda: all(
                    v["state"] == "authentication_failed"
                    for v in f.status()["streams"].values()
                )
            )
            assert stored()["failures"] == 1
            # The second request remains blocked even after the retry delay.
            time.sleep(31)
            assert len(attempts) == 1
            f.rec.kill()
            f.rec.wait()
            start()
            until(lambda: f.status()["streams"])
            assert len(attempts) == 1
            with contextlib.closing(sqlite3.connect(database)) as db:
                db.execute("DROP TRIGGER unavailable")
                db.commit()
            until(lambda: len(attempts) == 2, 15)
            until(
                lambda: all(
                    v["state"] == "authentication_failed"
                    for v in f.status()["streams"].values()
                )
            )
            assert attempts[0] == attempts[1]
            f.stop()
            start()
            until(
                lambda: all(
                    v["state"] == "authentication_failed"
                    for v in f.status()["streams"].values()
                )
            )
            assert len(attempts) == 2
            f.stop()
            cfg = Path(f.work / "moved.toml")
            cfg.write_text(
                f.cli("config", "export").replace(
                    f":{peer.server_address[1]}/", f":{moved.server_address[1]}/"
                )
            )
            f.cli("config", "import", cfg)
            start()
            until(lambda: len(attempts) == 3)
            assert attempts[-1][0] == moved.server_address[1]
            f.stop()
            timeout_mode.set()
            start()
            until(lambda: (f.data / "control.sock").exists())
            f.cli("camera", "retry", "cam01-auth")
            until(
                lambda: any(
                    v["state"] == "stalled" for v in f.status()["streams"].values()
                ),
                25,
            )
            until(lambda: timed_out.is_set() and stored().get("failures") == 0)
            f.stop()
            assert stored()["failures"] == 0 and len(attempts) == 3
        finally:
            peer.shutdown()
            moved.shutdown()
    return {
        "credentialed_logins_before_suspension": 2,
        "same_stream": True,
        "save_failure_survived_kill": True,
        "new_address_logins": 1,
        "timeout_refusals": 0,
    }


def idr(payload):
    """Classify single NAL, FU-A and STAP-A H.264 payloads from the fixture."""
    if not payload:
        return False
    kind = payload[0] & 31
    if kind == 28:
        return len(payload) > 1 and payload[1] & 31 == 5
    if kind == 24:
        at = 1
        while at + 2 < len(payload):
            size = int.from_bytes(payload[at : at + 2], "big")
            if not size or at + 2 + size > len(payload):
                break
            if payload[at + 2] & 31 == 5:
                return True
            at += 2 + size
    return kind == 5


def key_deadline(f, args):
    from recorder import ROOT

    f.simulate("--mix", "h264")

    def trial(mode):
        armed = f.work / f"{mode}-live"
        counts = {"predicted_packets": 0, "withheld_idr_packets": 0}

        class Relay(socketserver.BaseRequestHandler):
            def handle(self):
                with socket.create_connection(("127.0.0.1", f.rtsp)) as up:

                    def upstream():
                        try:
                            while data := self.request.recv(65536):
                                up.sendall(data)
                        except OSError:
                            pass
                        finally:
                            with contextlib.suppress(OSError):
                                up.shutdown(socket.SHUT_WR)

                    threading.Thread(target=upstream, daemon=True).start()
                    with up.makefile("rb") as src:
                        try:
                            while first := src.read(1):
                                if first != b"$":
                                    header = first + src.readline()
                                    length = 0
                                    while (line := src.readline()) not in (
                                        b"\r\n",
                                        b"",
                                    ):
                                        header += line
                                        if line.lower().startswith(b"content-length:"):
                                            length = int(line.split(b":", 1)[1])
                                    self.request.sendall(
                                        header + line + src.read(length)
                                    )
                                    continue
                                header = src.read(3)
                                if len(header) != 3:
                                    break
                                packet = bytearray(
                                    src.read(int.from_bytes(header[1:], "big"))
                                )
                                if (
                                    header[0] == 0
                                    and len(packet) > 12
                                    and (mode == "initial" or armed.exists())
                                ):
                                    off = 12 + 4 * (packet[0] & 15)
                                    if packet[0] & 16:
                                        off += 4 + 4 * int.from_bytes(
                                            packet[off + 2 : off + 4], "big"
                                        )
                                    if idr(packet[off:]):
                                        counts["withheld_idr_packets"] += 1
                                        continue
                                    counts["predicted_packets"] += 1
                                    if mode == "reacquire":
                                        tick = (
                                            int.from_bytes(packet[4:8], "big") + 900000
                                        ) & 0xFFFFFFFF
                                        packet[4:8] = tick.to_bytes(4, "big")
                                self.request.sendall(first + header + packet)
                        except OSError:
                            return

        with Server(("127.0.0.1", 0), Relay) as proxy:
            threading.Thread(target=proxy.serve_forever, daemon=True).start()
            try:
                sp.run(
                    [
                        "cargo",
                        "test",
                        "--locked",
                        "-p",
                        "sw-ingest",
                        "fixture_session_key_deadline",
                        "--",
                        "--ignored",
                    ],
                    cwd=ROOT,
                    env={
                        **os.environ,
                        "SW_KEY_FIXTURE_MODE": mode,
                        "SW_KEY_FIXTURE_READY": str(armed),
                        "SW_KEY_FIXTURE_PORT": str(proxy.server_address[1]),
                    },
                    check=True,
                )
                assert counts["predicted_packets"] and counts["withheld_idr_packets"], (
                    counts
                )
            finally:
                proxy.shutdown()
        return counts

    return {mode: trial(mode) for mode in ("initial", "reacquire")}


CASES = {"login-wire": login_wire, "key-deadline": key_deadline}
