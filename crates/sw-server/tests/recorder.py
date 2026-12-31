#!/usr/bin/env python3
"""Product recorder system tests. All RTSP traffic uses the checkout's loopback camsim.

Any spywake binary runs only under tests/sandbox/loopback.sb, the profile tests/shipped.rs uses, and only after
tests/sandbox/proof.py has proven it from inside in this run's own folder; otherwise the harness refuses to start."""

import argparse
import contextlib
import hashlib
import json
import os
import platform
import shlex
import signal
import socket
import sqlite3
import statistics
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path

import faults
import media_check
import round3

ROOT = Path(__file__).resolve().parents[3]
SIM = ROOT / "tools/camsim/camsim.py"
SANDBOX = "/usr/bin/sandbox-exec"
PROFILE = Path(__file__).resolve().parent / "sandbox/loopback.sb"
PROOF = Path(__file__).resolve().parent / "sandbox/proof.py"


def sandboxed(work, binary):
    """Prove the loopback-only profile in `work` (a canonical folder), then return a launcher that starts `binary`
    under it and nothing else. Every helper starts the recorder through that launcher."""
    command = [SANDBOX, "-D", f"ROOT={work}", "-f", str(PROFILE)]
    proof = sp.run(
        [*command, "/usr/bin/python3", "-I", str(PROOF), str(work)],
        stdin=sp.DEVNULL,
        capture_output=True,
        text=True,
    )
    if proof.returncode != 0 or proof.stdout.splitlines()[-1:] != ["proven"]:
        sys.exit(
            "refusing to run the recorder: the loopback profile did not hold:\n"
            + proof.stdout
            + proof.stderr
        )
    launcher = work / "spywake-sandboxed"
    launcher.write_text(
        "#!/bin/sh\nexec " + shlex.join([*command, str(binary)]) + ' "$@"\n'
    )
    launcher.chmod(0o700)
    return launcher


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def until(fn, seconds=30, interval=0.05):
    start = time.monotonic()
    while time.monotonic() - start < seconds:
        result = fn()
        if result:
            return result
        time.sleep(interval)
    raise TimeoutError(
        f"condition at line {fn.__code__.co_firstlineno} after {seconds}s"
    )


def stop(process):
    if process is not None and process.poll() is None:
        process.terminate()
        try:
            process.wait(15)
        except sp.TimeoutExpired:
            process.kill()
            process.wait()
            raise


class Fixture:
    def __init__(self, work, binary, count):
        self.work, self.binary, self.count = work, binary, count
        self.data = work / "data"
        self.footage = work / "footage"
        self.index = work / "index.db"
        self.rtsp, self.http = port(), port()
        self.rec = self.sim = None
        self.log = (work / "run.log").open("w")

    def cli(self, *args):
        return sp.check_output([self.binary, "--data-dir", self.data, *args], text=True)

    def configure(self, *, segment=60, main_policy="", sub_policy="", proxy=None):
        self.footage.mkdir(parents=True, exist_ok=True)
        lines = [
            "[server]",
            f"footage={json.dumps(str(self.footage))}",
            f"index={json.dumps(str(self.index))}",
            f'listen="127.0.0.1:{self.http}"',
            f"segment_seconds={segment}",
        ]
        for i in range(1, self.count + 1):
            name = f"cam{i:02}"
            lines += ["[[cameras]]", f'id="{name}"']
            for kind, policy in [("main", main_policy), ("sub", sub_policy)]:
                p = proxy if proxy and i == 1 and kind == "main" else self.rtsp
                lines += [
                    f"[cameras.{kind}]",
                    f'url="rtsp://127.0.0.1:{p}/{name}/{kind}"',
                ]
                if policy:
                    lines += [f"[cameras.{kind}.policy]", policy]
        cfg = self.work / "fixture.toml"
        cfg.write_text("\n".join(lines) + "\n")
        self.cli("config", "import", cfg)
        self.cli("init-volume")

    def simulate(self, *extra):
        log_offset = Path(self.log.name).stat().st_size
        self.sim_started = time.monotonic()
        self.sim = sp.Popen(
            [
                sys.executable,
                SIM,
                "serve",
                "--mix",
                "mixed",
                "--cameras",
                str(self.count),
                "--port",
                str(self.rtsp),
                "--manifest",
                self.work / "sources.json",
                *extra,
            ],
            stdout=self.log,
            stderr=self.log,
        )

        def published():
            if self.sim.poll() is not None:
                raise RuntimeError("camsim exited")
            with Path(self.log.name).open("rb") as output:
                output.seek(log_offset)
                return output.read().count(b"is publishing to path") >= 2 * self.count

        until(published, 120)

    def start(self):
        self.rec = sp.Popen(
            [self.binary, "--data-dir", self.data, "run"],
            stdout=self.log,
            stderr=self.log,
        )

    def first_fragment(self):
        def saved():
            if self.rec.poll() is not None:
                raise RuntimeError("recorder exited")
            return any(
                p.stat().st_size > 4096 for p in self.footage.glob("cam*/*/*/*.mp4")
            )

        until(saved, 120, 0.01)

    def status(self):
        return json.loads(self.cli("status","--diagnostic"))

    def stop(self):
        stop(self.rec)
        assert self.rec.returncode == 0, self.rec.returncode

    def rows(self, sql, args=()):
        with contextlib.closing(sqlite3.connect(self.index)) as db:
            return db.execute(sql, args).fetchall()

    def verify(self):
        rows = self.rows(
            "SELECT stream,path,bytes,(SELECT count(*) FROM frames WHERE segment=s.id),clean FROM segments s"
        )
        assert len({r[0] for r in rows}) == 2 * self.count
        assert all(
            clean and count > 0 and (self.footage / path).stat().st_size == size
            for _, path, size, count, clean in rows
        )
        assert self.rows("PRAGMA integrity_check") == [("ok",)]
        assert not self.rows("PRAGMA foreign_key_check")
        return {
            "streams": len({r[0] for r in rows}),
            "files": len(rows),
            "frames": sum(r[3] for r in rows),
        }

    def close(self):
        try:
            stop(self.rec)
        finally:
            stop(self.sim)
            self.log.close()


def crash(f, args):
    f.configure()
    f.simulate()
    f.start()
    f.first_fragment()
    # Let a shared index batch commit, then kill with newer media still uncommitted.
    until(
        lambda: (
            f.rows("SELECT count(DISTINCT segment) FROM frames")[0][0] == 2 * f.count
        )
    )
    frame_sql = """SELECT s.path,f.wall,f.tick,f.off,f.size,f.duration,f.key
                   FROM frames f JOIN segments s ON s.id=f.segment"""
    committed = set(f.rows(frame_sql))
    previous = {f.footage / row[0] for row in committed}
    victim = next(f.footage.glob("cam01/main/*/*.mp4"))
    watermark = f.rows(
        "SELECT bytes FROM segments WHERE path=?", (str(victim.relative_to(f.footage)),)
    )[0][0]
    until(lambda: victim.stat().st_size > watermark)
    f.rec.kill()
    f.rec.wait()
    length = victim.stat().st_size
    with victim.open("ab") as file:
        file.write(b"\x00\x00\x02\x00moofpartial")
    foreign = victim.with_name("1_0.mp4")
    foreign.write_bytes(b"broken MP4")
    f.start()
    until(lambda: victim.stat().st_size == length and not foreign.exists())

    def resumed_streams():
        return {
            p.parent.parent
            for p in f.footage.glob("cam*/*/*/*.mp4")
            if p not in previous and p.stat().st_size > 4096
        }

    until(lambda: len(resumed_streams()) == 2 * f.count)
    f.stop()
    assert any((f.footage / "quarantine").rglob("1_0.mp4"))
    assert committed.issubset(f.rows(frame_sql))
    return dict(
        torn_tail_removed=True,
        quarantined=True,
        preserved_committed_rows=len(committed),
        resumed_streams=len(resumed_streams()),
        **f.verify(),
    )


def sample(pid):
    t, rss = sp.check_output(
        ["ps", "-o", "time=,rss=", "-p", str(pid)], text=True
    ).split()
    cpu = 0.0
    for part in t.split(":"):
        cpu = cpu * 60 + float(part)
    return time.monotonic(), cpu, int(rss) / 1024


def benchmark(f, args):
    f.configure()
    f.simulate()
    time.sleep(max(0, f.sim_started + 2 - time.monotonic()))
    sample_load = os.getloadavg()
    start = time.monotonic()
    f.start()
    samples = [sample(f.rec.pid)]
    f.first_fragment()
    first = time.monotonic() - start
    while samples[-1][0] - samples[0][0] < args.seconds:
        time.sleep(1)
        samples.append(sample(f.rec.pid))
    status = f.status()
    assert all(v["state"] == "live" for v in status["streams"].values()), status
    assert status["storage"][0]["storage_errors"] == 0, status
    assert status["storage"][0]["queue_overflows"] == 0, status
    start = time.monotonic()
    f.rec.send_signal(signal.SIGTERM)
    # Popen.wait(timeout) sleeps progressively; poll at 1 ms for stop latency.
    until(lambda: f.rec.poll() is not None, 15, 0.001)
    elapsed = time.monotonic() - start
    assert f.rec.returncode == 0
    seconds = samples[-1][0] - samples[0][0]
    return dict(
        cpu_percent_one_core=100 * (samples[-1][1] - samples[0][1]) / seconds,
        rss_mean_mib=statistics.mean(s[2] for s in samples),
        rss_peak_mib=max(s[2] for s in samples),
        first_fragment_s=first,
        stop_s=elapsed,
        sample_seconds=seconds,
        sample_load_start=sample_load,
        sample_load_end=os.getloadavg(),
        verified_payloads=media_check.verify(f),
        **f.verify(),
    )


def campaign(f, args):
    result = benchmark(f, args)
    stop(f.sim)
    nested = f.work / "archive-start"
    nested.mkdir()
    archive = Fixture(nested, f.binary, 1)
    try:
        result["archive"] = faults.archive_start(archive, args)
    finally:
        archive.close()
    return result


CASES = {
    "crash": crash,
    "benchmark": benchmark,
    "campaign": campaign,
    **faults.CASES,
    **round3.CASES,
}


def product_source_digest():
    """Identify the exact product sources independently of report-only commit changes."""
    sources = [ROOT / "Cargo.toml", ROOT / "Cargo.lock"]
    for name in ("sw-media", "sw-store", "sw-ingest", "sw-server"):
        crate = ROOT / "crates" / name
        sources.append(crate / "Cargo.toml")
        sources.extend(p for p in (crate / "src").rglob("*") if p.is_file())
    digest = hashlib.sha256()
    for path in sorted(sources):
        digest.update(str(path.relative_to(ROOT)).encode() + b"\0")
        digest.update(hashlib.sha256(path.read_bytes()).digest())
    return digest.hexdigest()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("case", choices=CASES)
    p.add_argument("--seconds", type=int, default=90)
    p.add_argument("--binary", type=Path)
    p.add_argument("--json", type=Path, help="also write the result here")
    args = p.parse_args()
    if os.getpriority(os.PRIO_PROCESS, 0) < 15:
        os.setpriority(os.PRIO_PROCESS, 0, 15)
    binary = args.binary
    if not binary:
        sp.run(
            ["cargo", "build", "--offline", "--locked", "--release", "-p", "sw-server"],
            cwd=ROOT,
            check=True,
        )
        binary = ROOT / "target/release/spywake"
    revision = sp.check_output(
        ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True
    ).strip()
    source_digest = product_source_digest()
    with binary.open("rb") as file:
        binary_sha256 = hashlib.file_digest(file, "sha256").hexdigest()
    # A folder of its own under local/, where camsim requires its source manifest. The profile confines Unix sockets
    # to it; the short prefix keeps a socket path inside it under the system's length limit.
    local = ROOT / "local"
    local.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="m", dir=local) as tmp:
        work = Path(tmp).resolve()
        f = Fixture(
            work,
            sandboxed(work, binary.resolve()),
            10
            if args.case in ("benchmark", "campaign", "crash")
            else 2
            if args.case == "drop"
            else 1,
        )
        load = os.getloadavg()
        try:
            result = CASES[args.case](f, args)
        except BaseException:
            # The simulator log can contain an ephemeral authentication challenge.
            if args.case != "authentication":
                print(Path(f.log.name).read_text()[-4000:], file=sys.stderr)
            raise
        finally:
            f.close()
    result.update(
        case=args.case,
        machine=platform.platform(),
        load_start=load,
        load_end=os.getloadavg(),
        revision=revision,
        binary_sha256=binary_sha256,
        product_source_sha256=source_digest,
    )
    data = json.dumps(result, indent=2) + "\n"
    print(data, end="")
    if args.json:
        args.json.write_text(data)


if __name__ == "__main__":
    main()
