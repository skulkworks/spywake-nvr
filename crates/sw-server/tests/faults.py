"""Black-box failures for a recorder connected exclusively to the local simulator."""

import contextlib
import datetime
import errno
import itertools
import os
import plistlib
import shutil
import socket
import socketserver
import sqlite3
import subprocess as sp
import threading
import time
from pathlib import Path


def camera_drop(f, args):
    from recorder import until

    f.configure(segment=2)
    f.simulate("--drop", "1", "8", "5")
    f.start()
    f.first_fragment()

    def recovered():
        streams = f.status()["streams"]
        return (
            len(streams) == 2 * f.count
            and all(v["state"] == "live" for v in streams.values())
            and streams["cam01/main"]["reconnect_count"] > 0
        )

    until(recovered, 90)
    health = f.status()["streams"]
    assert health["cam02/main"]["reconnect_count"] == 0
    f.stop()

    def gap(stream):
        rows = f.rows("SELECT gap_end-gap_start FROM gaps WHERE stream=?", (stream,))
        return max([r[0] / 1e6 for r in rows] + [0.0])

    blackout = f.rows(
        "SELECT gap_start,gap_end FROM gaps WHERE stream='cam01/main' ORDER BY gap_end-gap_start DESC LIMIT 1"
    )[0]
    assert gap("cam01/main") >= 4
    assert (
        f.rows(
            "SELECT count(*) FROM frames JOIN segments ON id=segment WHERE stream='cam02/main' AND frames.wall BETWEEN ? AND ?",
            blackout,
        )[0][0]
        > 0
    )
    return dict(
        recovered_gap_s=gap("cam01/main"), healthy_gap_s=gap("cam02/main"), **f.verify()
    )


def silent(f, args):
    from recorder import until

    mute = threading.Event()
    teardown = threading.Event()

    class Relay(socketserver.BaseRequestHandler):
        def handle(self):
            with socket.create_connection(("127.0.0.1", f.rtsp)) as up:

                def copy(source, target, incoming):
                    prefix = b""
                    try:
                        while data := source.recv(65536):
                            if not incoming:
                                if b"TEARDOWN rtsp://" in prefix + data:
                                    teardown.set()
                                prefix = data[-16:]
                            if not incoming or not mute.is_set():
                                target.sendall(data)
                    except OSError:
                        pass
                    finally:
                        with contextlib.suppress(OSError):
                            target.shutdown(socket.SHUT_WR)

                tx = threading.Thread(
                    target=copy, args=(self.request, up, False), daemon=True
                )
                tx.start()
                copy(up, self.request, True)
                tx.join(2)

    class Server(socketserver.ThreadingTCPServer):
        daemon_threads = True

    with Server(("127.0.0.1", 0), Relay) as relay:
        threading.Thread(target=relay.serve_forever, daemon=True).start()
        try:
            f.configure(segment=2, proxy=relay.server_address[1])
            f.simulate()
            f.start()
            f.first_fragment()
            until(lambda: f.status()["streams"]["cam01/main"]["state"] == "live")
            if args.case == "teardown":
                f.stop()
                assert teardown.wait(2), "clean stop did not send RTSP TEARDOWN"
                return dict(teardown_received=True, **f.verify())
            start = time.monotonic()
            mute.set()
            until(lambda: f.status()["streams"]["cam01/main"]["state"] == "stalled", 20)
            detected = time.monotonic() - start
            assert f.status()["streams"]["cam01/sub"]["state"] == "live"
            mute.clear()
            until(lambda: f.status()["streams"]["cam01/main"]["reconnect_count"] >= 1)
            f.stop()
        finally:
            relay.shutdown()
    return dict(silence_detected_s=detected, **f.verify())


def incidents(f, args):
    from recorder import until

    f.configure(
        segment=2,
        main_policy='mode="incidents_only"\npre_seconds=3\npost_seconds=2',
        sub_policy='mode="off"',
    )
    f.simulate()
    f.start()
    until(lambda: (f.data / "control.sock").exists())
    until(lambda: f.status()["streams"]["cam01/main"]["state"] == "live")
    time.sleep(4)
    assert not list(f.footage.rglob("*.mp4"))
    start = time.time_ns() // 1000
    f.cli("trigger", "cam01/main", "start")
    started = time.time_ns() // 1000
    time.sleep(1)
    f.cli("trigger", "cam01/main", "end")
    extended = time.time_ns() // 1000
    f.cli("trigger", "cam01/main", "extend")
    acknowledged = time.time_ns() // 1000
    time.sleep(3)
    f.stop()
    spans = f.rows(
        "SELECT min(wall),max(end_us),min(incident),max(incident) FROM segments"
    )
    a, b, low, high = spans[0]
    assert (
        low == high == 1
        and start - 6_000_000 < a < started - 2_000_000
        and extended + 1_500_000 < b < acknowledged + 2_600_000
    ), spans
    assert f.rows("SELECT distinct stream FROM segments") == [("cam01/main",)]
    assert not f.rows(
        "SELECT id FROM segments s WHERE (SELECT key FROM frames WHERE segment=s.id ORDER BY wall,off LIMIT 1)!=1"
    )
    return {
        "pre_roll_s": (start - a) / 1e6,
        "extended_post_roll_s": (b - extended) / 1e6,
    }


def long_gop(f, args):
    from recorder import until

    f.configure(segment=2)
    f.simulate("--skip-keyframes")
    f.start()
    f.first_fragment()

    def observed():
        g = f.status()["streams"]["cam01/main"]["longest_keyframe_gap_s"]
        return g and g >= 29

    until(observed, 140)
    f.stop()
    gaps = f.rows(
        "SELECT max((end_us-wall)/1000000.) FROM segments WHERE stream='cam01/main'"
    )
    assert gaps[0][0] >= 29
    assert not f.rows(
        "SELECT id FROM segments s WHERE (SELECT key FROM frames WHERE segment=s.id ORDER BY wall,off LIMIT 1)!=1"
    )
    return dict(longest_segment_s=gaps[0][0], **f.verify())


@contextlib.contextmanager
def image(f):
    target = f.work / "scratch.dmg"
    mount = f.work / "mount"
    device = None
    sp.run(
        [
            "hdiutil",
            "create",
            "-quiet",
            "-size",
            "288m",
            "-fs",
            "APFS",
            "-volname",
            "RecorderFixture",
            target,
        ],
        check=True,
    )

    def attach():
        nonlocal device
        assert device is None
        mount.mkdir(exist_ok=True)
        info = plistlib.loads(
            sp.check_output(
                [
                    "hdiutil",
                    "attach",
                    "-plist",
                    "-nobrowse",
                    "-mountpoint",
                    mount,
                    target,
                ]
            )
        )
        device = info["system-entities"][0]["dev-entry"]
        assert os.path.ismount(mount)

    def detach():
        nonlocal device
        assert device is not None
        sp.run(["hdiutil", "detach", device, "-force"], check=True, stdout=sp.DEVNULL)
        device = None

    try:
        attach()
        f.footage = mount / "footage"
        yield mount, attach, detach
    finally:
        if device is not None:
            detach()


def drive(f, args):
    from recorder import until

    with image(f) as (mount, attach, detach):
        f.configure(segment=2)
        f.simulate()
        if args.case == "detach":
            detach()
            f.start()
            until(lambda: (f.data / "control.sock").exists())
            assert not f.status()["storage"][0]["online"] and not f.footage.exists()
            attach()
        else:
            f.start()
        f.first_fragment()
        old = None
        if args.case == "full":
            # Clone a real recent segment into an older date on this same image.
            f.stop()
            with contextlib.closing(sqlite3.connect(f.index)) as db:
                sid, stream, rel, wall, rtp, end = db.execute(
                    "SELECT id,stream,path,wall,rtp,end_us FROM segments WHERE stream='cam01/main' AND end_us IS NOT NULL LIMIT 1"
                ).fetchone()
                shift = 3 * 3600 * 1_000_000
                start = wall - shift
                day = (
                    datetime.datetime.fromtimestamp(start / 1e6, datetime.UTC)
                    .date()
                    .isoformat()
                )
                old = f.footage / stream / day / f"{start}_{rtp}.mp4"
                old.parent.mkdir(parents=True, exist_ok=True)
                data = bytearray((f.footage / rel).read_bytes())
                pos = 0
                while pos < len(data):
                    size = int.from_bytes(data[pos : pos + 4], "big")
                    assert size >= 8
                    if data[pos + 4 : pos + 12] == b"freeswwc":
                        for off in range(pos + 12, pos + size, 8):
                            stamp = (
                                int.from_bytes(data[off : off + 8], "big", signed=True)
                                - shift
                            )
                            data[off : off + 8] = stamp.to_bytes(8, "big", signed=True)
                    pos += size
                old.write_bytes(data)
                row = db.execute(
                    "INSERT INTO segments(stream,path,wall,rtp,bytes,clean,end_us) VALUES(?,?,?,?,?,1,?)",
                    (
                        stream,
                        str(old.relative_to(f.footage)),
                        start,
                        rtp,
                        len(data),
                        end - shift,
                    ),
                )
                db.execute(
                    "INSERT INTO frames(segment,off,size,tick,wall,duration,key) SELECT ?,off,size,tick,wall-?,duration,key FROM frames WHERE segment=?",
                    (row.lastrowid, shift, sid),
                )
                db.commit()
            f.start()
            until(lambda: (f.data / "control.sock").exists())
        initial = {p.relative_to(f.footage) for p in f.footage.rglob("*.mp4")}
        if old is not None:
            initial.discard(old.relative_to(f.footage))
        if args.case == "detach":
            detach()
            until(lambda: not f.status()["storage"][0]["online"])
            time.sleep(3)
            assert not f.footage.exists()
            attach()
            result = {"missing_at_start": True, "no_fallback_writes": True}
        else:
            assert os.path.ismount(mount)
            filler = mount / "pressure"
            block = os.urandom(128 * 1024)
            with filler.open("wb", buffering=0) as file:
                try:
                    while file.tell() < 320 * 1024 * 1024:
                        file.write(block)
                except OSError as e:
                    if e.errno != errno.ENOSPC:
                        raise
                else:
                    raise AssertionError("scratch image never filled")
            until(lambda: f.status()["storage"][0]["enospc"] > 0, 60)
            until(lambda: not old.exists(), 45)
            assert all((f.footage / p).exists() for p in initial)
            result = {
                "enospc": True,
                "recorder_enospc": f.status()["storage"][0]["enospc"],
                "old_recording_pruned": True,
                "protected_recent_segments": len(initial),
                "free_bytes_after_fill": shutil.disk_usage(mount).free,
            }
            filler.unlink()
        resume = time.monotonic()
        baseline = {p for p in f.footage.rglob("*.mp4")}
        until(
            lambda: any(
                p.stat().st_size > 4096
                for p in set(f.footage.rglob("*.mp4")) - baseline
            ),
            45,
        )
        result["resume_s"] = time.monotonic() - resume
        until(lambda: f.status()["storage"][0]["recovery_pending"] == 0, 30)
        f.stop()
        return {**result, **f.verify()}


def archive_start(f, args):
    from recorder import stop, until

    f.configure()
    f.simulate()
    f.start()
    f.first_fragment()
    f.stop()
    stop(f.sim)
    # Each of 500 older dates has 1,000 distinct paths. Group hardlinks bound physical storage.
    count = 500000
    rows = 0
    with contextlib.closing(sqlite3.connect(f.index)) as db:
        first = datetime.date(2020, 1, 1)
        for daynum in range(501):
            day = first + datetime.timedelta(days=daynum)
            folder = f.footage / "archive/main" / day.isoformat()
            folder.mkdir(parents=True)
            seed = f.work / f"seed-{daynum}"
            seed.write_bytes(b"x")
            values = []
            for n in range(1000 if daynum < 500 else 1):
                wall = (day - datetime.date(1970, 1, 1)).days * 86400000000 + n
                path = folder / f"{wall}_0.mp4"
                os.link(seed, path)
                values.append((str(path.relative_to(f.footage)), wall, wall + 1))
            db.executemany(
                "INSERT INTO segments(stream,path,wall,rtp,bytes,clean,end_us) VALUES('archive/main',?,?,0,1,1,?)",
                values,
            )
            first_id = (
                db.execute("SELECT max(id) FROM segments").fetchone()[0]
                - len(values)
                + 1
            )
            db.executemany(
                "INSERT INTO frames(segment,off,size,tick,wall,duration,key) VALUES(?,0,1,0,?,4500,1)",
                [(first_id + i, v[1]) for i, v in enumerate(values)],
            )
            db.commit()
            rows += len(values)
        assert rows == count + 1
    f.simulate()
    time.sleep(max(0, f.sim_started + 3 - time.monotonic()))
    old = set(f.footage.glob("cam01/*/*/*.mp4"))
    start = time.monotonic()
    f.start()
    until(lambda: (f.data / "control.sock").exists(), 30, 0.005)
    ready = time.monotonic() - start
    until(
        lambda: any(
            p.stat().st_size > 4096
            for p in set(f.footage.glob("cam01/*/*/*.mp4")) - old
        ),
        30,
        0.01,
    )
    elapsed = time.monotonic() - start
    until(lambda: f.status()["storage"][0]["recovery_pending"] == 0)
    folders = f.status()["storage"][0]["recovery_days_listed"]["archive/main"]
    assert folders == 2, folders
    f.stop()
    # A full walk with no floors must also cancel promptly while new pictures can drain.
    with contextlib.closing(sqlite3.connect(f.index)) as db:
        db.execute("UPDATE recovery SET walk=1")
        db.commit()
    f.start()
    until(lambda: (f.data / "control.sock").exists())

    def walking_and_recording():
        stats = f.status()["storage"][0]
        return (
            stats["recovery_entries_examined"] > 500
            and stats["recovery_pending"] > 0
            and stats["bytes_written"] > 4096
        )

    until(walking_and_recording, 30, 0.01)
    start = time.monotonic()
    f.rec.terminate()
    until(lambda: f.rec.poll() is not None, 15, 0.001)
    assert f.rec.returncode == 0
    return {
        "older_paths": count,
        "days_listed": folders,
        "control_ready_s": ready,
        "first_fragment_s": elapsed,
        "full_walk_stop_s": time.monotonic() - start,
    }


CASES = {
    "drop": camera_drop,
    "silent": silent,
    "teardown": silent,
    "long-gop": long_gop,
    "full": drive,
    "detach": drive,
    "archive": archive_start,
    "incident": incidents,
}


def refused(f, args):
    from recorder import until

    # A busy RTSP peer responds normally but refuses an additional session.
    attempts = []

    class Busy(socketserver.StreamRequestHandler):
        def handle(self):
            request = self.rfile.readline()
            if not request:
                return
            headers = {}
            while line := self.rfile.readline():
                if line == b"\r\n":
                    break
                key, val = line.split(b":", 1)
                headers[key.lower()] = val.strip()
            attempts.append(time.monotonic())
            self.wfile.write(
                b"RTSP/1.0 453 Not Enough Bandwidth\r\nCSeq: "
                + headers[b"cseq"]
                + b"\r\nContent-Length: 0\r\n\r\n"
            )

    with socketserver.ThreadingTCPServer(("127.0.0.1", 0), Busy) as peer:
        threading.Thread(target=peer.serve_forever, daemon=True).start()
        try:
            f.configure(proxy=peer.server_address[1])
            f.simulate()
            f.start()
            f.first_fragment()
            until(lambda: f.status()["streams"]["cam01/main"]["state"] == "refused")
            until(lambda: len(attempts) >= 2, 40)
            delay = attempts[1] - attempts[0]
            assert (
                29.9 <= delay < 36
                and f.status()["streams"]["cam01/sub"]["state"] == "live"
            )
            f.stop()
        finally:
            peer.shutdown()
    return {"refusal_backoff_s": delay}


def purge(f, key):
    """`camera remove --purge` answered "y" at a terminal (`script` gives it one): the CLI's one way to remove."""
    sp.run(
        ["script", "-q", "/dev/null", f.binary, "--data-dir", f.data, "camera", "remove", "--purge", key],
        input="y\n",
        text=True,
        check=True,
        stdout=sp.DEVNULL,
    )


def authentication(f, args):
    import secrets

    from recorder import until

    password = secrets.token_hex(16)
    f.configure()
    with contextlib.ExitStack() as clean:
        old = os.environ.get("CAMSIM_PASSWORD")
        os.environ["CAMSIM_PASSWORD"] = password
        clean.callback(
            lambda: (
                os.environ.pop("CAMSIM_PASSWORD", None)
                if old is None
                else os.environ.update(CAMSIM_PASSWORD=old)
            )
        )
        f.simulate("--digest")
    f.start()
    until(lambda: (f.data / "control.sock").exists())
    until(
        lambda: f.status()["streams"]["cam01/main"]["state"] == "authentication_failed"
    )

    # The config database records which stream consumed the shared login budget.
    def budget():
        import json

        with contextlib.closing(sqlite3.connect(f.data / "config.db")) as db:
            row = db.execute(
                "SELECT state FROM camera_auth WHERE camera='cam01'"
            ).fetchone()
            return json.loads(row[0]) if row else {}

    first = budget()
    assert first["failures"] == 1
    until(lambda: budget().get("failures") == 2, 50)
    second = budget()
    assert (
        second["owner"] == first["owner"]
        and second["retry_at"] >= first["retry_at"] + 29_000
    )
    f.stop()
    f.start()
    until(lambda: (f.data / "control.sock").exists())
    until(
        lambda: all(
            s["state"] == "authentication_failed"
            for s in f.status()["streams"].values()
        )
    )
    assert budget() == second
    f.cli("camera", "retry", "cam01")
    until(lambda: budget().get("failures") == 1)
    f.stop()
    # A removed camera's key stays retired, so the camera comes back under a new key.
    purge(f, "cam01")
    base = f"rtsp://127.0.0.1:{f.rtsp}/cam01"
    sp.run(
        [
            f.binary,
            "--data-dir",
            f.data,
            "camera",
            "add",
            "cam01-auth",
            "--main",
            base + "/main",
            "--sub",
            base + "/sub",
            "--username",
            "viewer",
        ],
        input=password + "\n",
        text=True,
        check=True,
    )
    assert password not in f.cli("config", "export")
    f.start()
    f.first_fragment()
    until(lambda: all(s["state"] == "live" for s in f.status()["streams"].values()))
    assert password not in f.cli("status")
    f.stop()
    assert password not in Path(f.log.name).read_text()
    secret = next((f.data / "secrets").iterdir())
    assert secret.stat().st_mode & 0o777 == 0o600
    assert f.cli("camera", "list").strip() == "cam01-auth"
    purge(f, "cam01-auth")
    assert not secret.exists()
    return {
        "shared_failed_attempts_before_suspend": 2,
        "suspension_survived_restart": True,
        "owner_retry": True,
        "authentication_failed_reported": True,
        "authenticated_recording": True,
        "credential_redaction": True,
    }


CASES.update(refused=refused, authentication=authentication)


def clock_steps(f, args):
    from recorder import ROOT

    f.simulate()
    sp.run(
        [
            "cargo",
            "test",
            "--locked",
            "-p",
            "sw-ingest",
            "step_arrival_clock_during_rtsp_recording",
            "--",
            "--ignored",
        ],
        check=True,
        cwd=ROOT,
        env={**os.environ, "SW_CLOCK_FIXTURE_PORT": str(f.rtsp), "TMPDIR": str(f.work)},
    )
    return {
        "wall_step_forward_s": 3600,
        "wall_step_backward_s": 7200,
        "indexed_slew_bound_ppm": 20000,
        "indexed_slew_later_ppm": 2000,
    }


CASES["clock"] = clock_steps


def isolation(f, args):
    import re

    from recorder import ROOT

    with image(f) as (mount, _, _):
        assert os.path.ismount(mount)
        block = os.urandom(256 * 1024)
        with (mount / "pressure").open("wb", buffering=0) as file:
            while shutil.disk_usage(mount).free > 20 * 1024 * 1024:
                file.write(block)
        (mount / "isolation-fixture").touch()
        output = sp.check_output(
            [
                "cargo",
                "test",
                "--locked",
                "--release",
                "-p",
                "sw-store",
                "append_under_pressure_and_recovery",
                "--",
                "--ignored",
                "--nocapture",
            ],
            cwd=ROOT,
            env={
                **os.environ,
                "SW_ISOLATION_VOLUME": str(mount),
                "TMPDIR": str(f.work),
            },
            text=True,
        )
        print(output, flush=True)
        matches = re.findall(
            r"isolation_(prune|scan)_ms=([0-9.]+) free_bytes=(\d+)", output
        )
        assert len(matches) == 2
        return {
            name: {"peer_append_ms": float(ms), "free_bytes": int(free)}
            for name, ms, free in matches
        }


CASES["isolation"] = isolation


def video_changes(f, args):
    """Publish reordered pictures or changing SPS/PPS in one uninterrupted session."""
    from recorder import until

    ffmpeg = ["ffmpeg", "-nostdin", "-loglevel", "error"]
    changing = args.case == "format-change"
    clip = f.work / ("changing.ts" if changing else "reordered.mp4")
    for width in [640, 320] if changing else [640]:
        output = f.work / f"{width}.h264" if changing else clip
        sp.run(
            ffmpeg
            + [
                "-f",
                "lavfi",
                "-i",
                f"testsrc2=size={width}x{width * 9 // 16}:rate=20",
                "-t",
                "2",
                "-c:v",
                "libx264",
                "-threads",
                "1",
                "-preset",
                "veryfast",
                "-x264-params",
                "keyint=20:min-keyint=20:scenecut=0:repeat-headers=1:b-adapt=0",
                "-bf",
                "0" if changing else "2",
                output,
            ],
            check=True,
        )
    if changing:
        raw = f.work / "joined.h264"
        raw.write_bytes(
            (f.work / "640.h264").read_bytes() + (f.work / "320.h264").read_bytes()
        )
        sp.run(
            ffmpeg + ["-r", "20", "-i", raw, "-c", "copy", "-f", "mpegts", clip],
            check=True,
        )
    else:
        pts = sp.check_output(
            [
                "ffprobe",
                "-v",
                "error",
                "-select_streams",
                "v",
                "-show_entries",
                "packet=pts",
                "-of",
                "csv=p=0",
                clip,
            ],
            text=True,
        )
        times = [int(t) for t in pts.split()]
        assert any(b < a for a, b in itertools.pairwise(times))

    f.configure(segment=60)
    f.simulate("--mix", "h264", "--main-h264", clip)
    f.start()
    f.first_fragment()
    until(lambda: len(list(f.footage.glob("cam01/main/*/*.mp4"))) >= 4)
    assert f.status()["streams"]["cam01/main"]["reconnect_count"] == 0
    f.stop()
    checks = f.verify()
    paths = f.rows("SELECT path FROM segments WHERE stream='cam01/main' ORDER BY wall")
    widths = []
    for (path,) in paths:
        w = sp.check_output(
            [
                "ffprobe",
                "-v",
                "error",
                "-select_streams",
                "v",
                "-show_entries",
                "stream=width",
                "-of",
                "csv=p=0",
                f.footage / path,
            ],
            text=True,
        )
        widths.append(int(w.strip()))
    runs = f.rows("""SELECT s.id, f.key, f.tick FROM frames f JOIN segments s ON s.id=f.segment
                     WHERE s.stream='cam01/main' ORDER BY s.id,f.off""")
    previous = None
    for segment, key, tick in runs:
        if previous and previous[0] == segment:
            assert tick >= previous[1]
        else:
            assert key
        previous = (segment, tick)
    if changing:
        assert set(widths) == {320, 640}, widths
        assert all(a != b for a, b in itertools.pairwise(widths)), widths
    else:
        assert len(runs) < 20 * len(paths), (len(runs), len(paths))
    return dict(
        widths=widths,
        main_pictures=len(runs),
        main_keys=sum(row[1] for row in runs),
        reconnects=0,
        **checks,
    )


CASES.update({"format-change": video_changes, "reordered": video_changes})


def config_cleanup(f, args):
    """A missing first credential does not strand another camera's secret after import."""
    f.configure()
    for name in ("removed-a", "removed-b"):
        sp.run(
            [
                f.binary,
                "--data-dir",
                f.data,
                "camera",
                "add",
                name,
                "--main",
                "rtsp://127.0.0.1:18554/cam01/main",
                "--sub",
                "rtsp://127.0.0.1:18554/cam01/sub",
                "--username",
                "fixture",
            ],
            input=b"fixture-only\n",
            check=True,
        )
    with contextlib.closing(sqlite3.connect(f.data / "config.db")) as db:
        rows = db.execute(
            "SELECT secret FROM cameras WHERE secret IS NOT NULL ORDER BY id"
        ).fetchall()
    assert len(rows) == 2
    (f.data / "secrets" / rows[0][0]).unlink()
    f.cli("config", "import", f.work / "fixture.toml")
    assert not list((f.data / "secrets").iterdir())
    assert f.cli("camera", "list").splitlines() == ["cam01"]
    return {"removed_cameras": 2, "secret_files_remaining": 0}


CASES["config-cleanup"] = config_cleanup
