"""Check the built camera example's stderr against independent loopback request records."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

# The trace grammar leaves no free text for URLs, credentials, headers or payloads.
LINE = re.compile(
    r"protocol=(http|rtsp) step=([A-Za-z][A-Za-z0-9_]*) auth=(anonymous|token|digest|basic) "
    r"status=(\d{3}|timeout|closed)(?: offered=([a-z,]+))?(?: transport=(timeout|closed))? elapsed_ms=(\d+) outcome=([a-z_]+)"
)


def check(binary, fault, trace, extra=()):
    with tempfile.TemporaryDirectory() as tmp:
        audit = Path(tmp) / "events"
        env = dict(
            os.environ,
            CAMERA_USERNAME="trace-fixture-user",
            CAMERA_PASSWORD="trace-fixture-secret",
            FAKECAM_USERNAME="trace-fixture-user",
            FAKECAM_PASSWORD="trace-fixture-secret",
            FAKECAM_AUDIT=str(audit),
        )
        with subprocess.Popen(
            [
                sys.executable,
                str(Path(__file__).with_name("camera.py")),
                "--single-stream",
                *(["--wsse-only"] if fault != "challenge-body-timeout" else []),
                "--fault",
                fault,
                *extra,
            ],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        ) as fixture:
            try:
                ports = json.loads(fixture.stdout.readline())
                args = [
                    binary,
                    "probe",
                    "127.0.0.1:" + str(ports["http"]),
                    "2",
                    "--rtsp-port",
                    str(ports["rtsp"]),
                ]
                if trace:
                    args.append("--trace")
                run = subprocess.run(
                    args, capture_output=True, text=True, env=env, timeout=30
                )
            finally:
                fixture.terminate()
                fixture.wait()
        lines = run.stderr.splitlines()
        if fault == "anonymous-body-timeout":
            assert (
                run.returncode == 1
                and run.stdout == ""
                and lines.pop() == "device unavailable"
            )
        else:
            assert (
                run.returncode == 0
                and json.loads(run.stdout)["streams"][0]["state"] == "live"
            )
        if not trace:
            assert not lines
            return
        observed = []
        for line in lines:
            match = LINE.fullmatch(line)
            assert match, "unexpected content in stderr"
            protocol, step, auth, status, offered, end, elapsed, outcome = (
                match.groups()
            )
            if status in ("401", "403"):
                assert offered and all(
                    name in {"digest", "basic", "none"} for name in offered.split(",")
                )
            else:
                assert offered is None
            if (
                fault == "challenge-body-timeout"
                and step == "GetDeviceInformation"
                and auth == "anonymous"
            ):
                names = "digest,basic" if "dual" in extra else "digest"
                assert (status, offered, end, outcome) == (
                    "401",
                    names,
                    "timeout",
                    "try_digest",
                )
                assert int(elapsed) < 2000
            if protocol == "rtsp" and status == "401" and "dual" in extra:
                assert offered == "digest,basic"
            if (
                fault.startswith("anonymous-")
                and step == "GetDeviceInformation"
                and auth == "anonymous"
            ):
                if fault == "anonymous-body-timeout":
                    assert (status, end, outcome) == ("200", "timeout", "offline")
                else:
                    assert (status, end, outcome) == (
                        "timeout",
                        None,
                        "authentication_required",
                    )
                assert int(elapsed) >= 4500
            if "--teardown" in extra and step == "TEARDOWN" and auth == "digest":
                assert (status, outcome) == ("closed", "teardown_unconfirmed")
            if step in {"Encode", "GetConfigCaps", "NTP", "VideoWidget"}:
                step = "cgi"
            observed.append(("rtsp-" if protocol == "rtsp" else "") + step + "-" + auth)
        # caps-N is a fixture-side capability selection within a CGI request.
        requests = [
            e for e in audit.read_text().splitlines() if not e.startswith("caps-")
        ]
        assert observed == requests, "trace differs from fixture wire requests"


if __name__ == "__main__":
    check(sys.argv[1], "anonymous-timeout-reuse", True)
    check(sys.argv[1], "anonymous-body-timeout", True)
    check(sys.argv[1], "challenge-body-timeout", True)
    check(
        sys.argv[1],
        "challenge-body-timeout",
        True,
        ["--http-auth", "dual", "--rtsp-auth", "dual"],
    )
    check(sys.argv[1], "none", True, ["--teardown", "close"])
    check(sys.argv[1], "none", False)
    print(
        "Camera CLI trace matched the fixture on success and timeout, and stayed silent by default."
    )
