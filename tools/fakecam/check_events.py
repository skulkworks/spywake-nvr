"""Check Fakecam's ONVIF PullPoint event service (timeline, renew, expiry, unsubscribe, auth refuse, no events)."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import xml.etree.ElementTree as ET

CAMERA_PY = str(Path(__file__).with_name("camera.py"))
SOAP_ENV = "http://www.w3.org/2003/05/soap-envelope"
EVENTS_NS = "http://www.onvif.org/ver10/events/wsdl"
DEVICE_NS = "http://www.onvif.org/ver10/device/wsdl"
WSNT_NS = "http://docs.oasis-open.org/wsn/b-2"


def local(e):
    return e.tag.split("}")[-1]


def find_text(root, name):
    return next((el.text for el in root.iter() if local(el) == name), None)


def soap_post(url, ns, op, body="", user="fixture", password="fixture-secret", timeout=5.0):
    payload = (
        f'<s:Envelope xmlns:s="{SOAP_ENV}" xmlns:m="{ns}" xmlns:wsnt="{WSNT_NS}">'
        f"<s:Body><m:{op}>{body}</m:{op}></s:Body></s:Envelope>"
    ).encode("utf-8")
    mgr = urllib.request.HTTPPasswordMgrWithDefaultRealm()
    mgr.add_password(None, url, user, password)
    opener = urllib.request.build_opener(urllib.request.HTTPDigestAuthHandler(mgr))
    req = urllib.request.Request(
        url,
        data=payload,
        headers={"Content-Type": f'application/soap+xml; charset=utf-8; action="{ns}/{op}"'},
        method="POST",
    )
    try:
        with opener.open(req, timeout=timeout) as resp:
            return resp.status, resp.read().decode("utf-8")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode("utf-8", errors="replace")


def start_fakecam(extra_args, tmp):
    audit = Path(tmp) / "audit"
    env = dict(
        os.environ,
        FAKECAM_USERNAME="fixture",
        FAKECAM_PASSWORD="fixture-secret",
        FAKECAM_AUDIT=str(audit),
    )
    proc = subprocess.Popen(
        [sys.executable, CAMERA_PY, "--single-stream", *extra_args],
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    line = proc.stdout.readline()
    if not line:
        err = proc.stderr.read()
        proc.wait()
        raise RuntimeError(f"fakecam failed to start: {err}")
    ports = json.loads(line)
    return proc, f"http://127.0.0.1:{ports['http']}", audit


def test_timeline_renew_unsubscribe():
    with tempfile.TemporaryDirectory() as tmp:
        events = [
            {
                "at_ms": 50,
                "topic": "tns1:RuleEngine/CellMotionDetector/Motion",
                "operation": "Changed",
                "data": [{"name": "IsMotion", "value": "true"}],
            },
            {
                "at_ms": 400,
                "topic": "tns1:RuleEngine/CellMotionDetector/Motion",
                "operation": "Changed",
                "data": [{"name": "IsMotion", "value": "false"}],
            },
        ]
        events_path = Path(tmp) / "events.json"
        events_path.write_text(json.dumps(events))
        proc, origin, audit = start_fakecam(
            ["--events-file", str(events_path), "--events-termination-s", "1.0"], tmp
        )
        try:
            status, body = soap_post(
                f"{origin}/onvif/device_service",
                DEVICE_NS,
                "GetCapabilities",
                "<m:Category>Events</m:Category>",
            )
            assert status == 200, (status, body)
            root = ET.fromstring(body)
            events_el = next((el for el in root.iter() if local(el) == "Events"), None)
            assert events_el is not None, f"no Events in GetCapabilities: {body}"
            events_url = find_text(events_el, "XAddr")
            assert events_url == f"{origin}/onvif/event_service", events_url

            status, body = soap_post(events_url, EVENTS_NS, "GetServiceCapabilities")
            assert status == 200 and "WSPullPointSupport" in body, (status, body)

            status, body = soap_post(events_url, EVENTS_NS, "GetEventProperties")
            assert status == 200 and "CellMotionDetector" in body, (status, body)

            status, body = soap_post(
                events_url,
                EVENTS_NS,
                "CreatePullPointSubscription",
                "<m:InitialTerminationTime>PT1S</m:InitialTerminationTime>",
            )
            assert status == 200, (status, body)
            sub_root = ET.fromstring(body)
            sub_url = find_text(sub_root, "Address")
            assert sub_url and sub_url.startswith(f"{origin}/onvif/pullpoint/"), sub_url

            # Pull first event
            status, body = soap_post(
                sub_url,
                EVENTS_NS,
                "PullMessages",
                "<m:Timeout>PT1S</m:Timeout><m:MessageLimit>10</m:MessageLimit>",
            )
            assert status == 200 and "IsMotion" in body and "true" in body, (status, body)

            # Renew before expiry
            time.sleep(0.5)
            status, body = soap_post(
                sub_url,
                WSNT_NS,
                "Renew",
                "<m:TerminationTime>PT2S</m:TerminationTime>",
            )
            assert status == 200 and "RenewResponse" in body, (status, body)

            # Pull second event after original 1.0s would have expired if not renewed
            time.sleep(0.7)
            status, body = soap_post(
                sub_url,
                EVENTS_NS,
                "PullMessages",
                "<m:Timeout>PT1S</m:Timeout><m:MessageLimit>10</m:MessageLimit>",
            )
            assert status == 200 and "false" in body, (status, body)

            # Unsubscribe
            status, body = soap_post(sub_url, WSNT_NS, "Unsubscribe")
            assert status == 200 and "UnsubscribeResponse" in body, (status, body)

            # Pull after unsubscribe fails with fault
            status, body = soap_post(
                sub_url,
                EVENTS_NS,
                "PullMessages",
                "<m:Timeout>PT1S</m:Timeout><m:MessageLimit>10</m:MessageLimit>",
            )
            assert status == 500 and "Fault" in body, (status, body)
        finally:
            proc.terminate()
            proc.wait()


def test_termination_enforced():
    with tempfile.TemporaryDirectory() as tmp:
        proc, origin, _ = start_fakecam(["--events-termination-s", "0.3"], tmp)
        try:
            events_url = f"{origin}/onvif/event_service"
            status, body = soap_post(
                events_url,
                EVENTS_NS,
                "CreatePullPointSubscription",
                "<m:InitialTerminationTime>PT1S</m:InitialTerminationTime>",
            )
            assert status == 200, (status, body)
            sub_url = find_text(ET.fromstring(body), "Address")
            time.sleep(0.45)
            status, body = soap_post(
                sub_url,
                EVENTS_NS,
                "PullMessages",
                "<m:Timeout>PT1S</m:Timeout><m:MessageLimit>10</m:MessageLimit>",
            )
            assert status == 500 and "Fault" in body, (status, body)
        finally:
            proc.terminate()
            proc.wait()


def test_auth_refuse_and_no_events():
    with tempfile.TemporaryDirectory() as tmp:
        proc, origin, _ = start_fakecam(["--no-events"], tmp)
        try:
            status, body = soap_post(
                f"{origin}/onvif/device_service",
                DEVICE_NS,
                "GetCapabilities",
                "<m:Category>Events</m:Category>",
            )
            assert status == 200 and "event_service" not in body, (status, body)
            status, _ = soap_post(f"{origin}/onvif/event_service", EVENTS_NS, "GetEventProperties")
            assert status == 404, status
        finally:
            proc.terminate()
            proc.wait()

    with tempfile.TemporaryDirectory() as tmp:
        proc, origin, _ = start_fakecam(["--events-auth-refuse"], tmp)
        try:
            status, _ = soap_post(
                f"{origin}/onvif/event_service", EVENTS_NS, "GetServiceCapabilities"
            )
            assert status in (401, 403), status
        finally:
            proc.terminate()
            proc.wait()


def test_round2_fault_modes():
    # 401 with no challenge after auth
    with tempfile.TemporaryDirectory() as tmp:
        proc, origin, audit = start_fakecam(["--events-401-no-challenge"], tmp)
        try:
            status, _ = soap_post(
                f"{origin}/onvif/event_service", EVENTS_NS, "GetServiceCapabilities"
            )
            assert status == 401, status
            lines = audit.read_text().splitlines()
            assert any(l.endswith("-digest") for l in lines), lines
        finally:
            proc.terminate()
            proc.wait()

    # 401 with changed challenge after auth (urllib auto-retries once against ChangedRealm -> 403)
    with tempfile.TemporaryDirectory() as tmp:
        proc, origin, audit = start_fakecam(["--events-401-changed-challenge"], tmp)
        try:
            status, _ = soap_post(
                f"{origin}/onvif/event_service", EVENTS_NS, "GetServiceCapabilities"
            )
            assert status in (401, 403), status
            lines = audit.read_text().splitlines()
            assert any(l.endswith("-digest") for l in lines), lines
        finally:
            proc.terminate()
            proc.wait()

    # --events-fail-pull and sub-live audit
    with tempfile.TemporaryDirectory() as tmp:
        proc, origin, audit = start_fakecam(["--events-fail-pull"], tmp)
        try:
            status, body = soap_post(
                f"{origin}/onvif/event_service",
                EVENTS_NS,
                "CreatePullPointSubscription",
                "<m:InitialTerminationTime>PT5S</m:InitialTerminationTime>",
            )
            assert status == 200, (status, body)
            sub_url = find_text(ET.fromstring(body), "Address")
            status, body = soap_post(
                sub_url,
                EVENTS_NS,
                "PullMessages",
                "<m:Timeout>PT1S</m:Timeout><m:MessageLimit>4</m:MessageLimit>",
            )
            assert status == 500 and "Fault" in body, (status, body)
            status, _ = soap_post(sub_url, WSNT_NS, "Unsubscribe")
            assert status == 200, status
            lines = audit.read_text().splitlines()
            assert "sub-live=1" in lines and "sub-live=0" in lines, lines
        finally:
            proc.terminate()
            proc.wait()

    # --events-pull-fail-after 1
    with tempfile.TemporaryDirectory() as tmp:
        proc, origin, _ = start_fakecam(["--events-pull-fail-after", "1"], tmp)
        try:
            status, body = soap_post(
                f"{origin}/onvif/event_service",
                EVENTS_NS,
                "CreatePullPointSubscription",
                "<m:InitialTerminationTime>PT5S</m:InitialTerminationTime>",
            )
            assert status == 200, (status, body)
            sub_url = find_text(ET.fromstring(body), "Address")
            status, _ = soap_post(
                sub_url,
                EVENTS_NS,
                "PullMessages",
                "<m:Timeout>PT0.1S</m:Timeout><m:MessageLimit>4</m:MessageLimit>",
            )
            assert status == 200, status
            status, _ = soap_post(
                sub_url,
                EVENTS_NS,
                "PullMessages",
                "<m:Timeout>PT0.1S</m:Timeout><m:MessageLimit>4</m:MessageLimit>",
            )
            assert status == 500, status
        finally:
            proc.terminate()
            proc.wait()

    # --events-refuse-after-pull 1
    with tempfile.TemporaryDirectory() as tmp:
        proc, origin, _ = start_fakecam(["--events-refuse-after-pull", "1"], tmp)
        try:
            status, body = soap_post(
                f"{origin}/onvif/event_service",
                EVENTS_NS,
                "CreatePullPointSubscription",
                "<m:InitialTerminationTime>PT5S</m:InitialTerminationTime>",
            )
            assert status == 200, (status, body)
            sub_url = find_text(ET.fromstring(body), "Address")
            status, _ = soap_post(
                sub_url,
                EVENTS_NS,
                "PullMessages",
                "<m:Timeout>PT0.1S</m:Timeout><m:MessageLimit>4</m:MessageLimit>",
            )
            assert status == 200, status
            status, _ = soap_post(
                sub_url,
                EVENTS_NS,
                "PullMessages",
                "<m:Timeout>PT0.1S</m:Timeout><m:MessageLimit>4</m:MessageLimit>",
            )
            assert status == 403, status
        finally:
            proc.terminate()
            proc.wait()

    # --events-deep-topics and --events-wide-topics
    with tempfile.TemporaryDirectory() as tmp:
        proc, origin, _ = start_fakecam(["--events-deep-topics", "24"], tmp)
        try:
            status, body = soap_post(
                f"{origin}/onvif/event_service", EVENTS_NS, "GetEventProperties"
            )
            assert status == 200 and "<n23>" in body and "Leaf" in body, (status, body[:200])
        finally:
            proc.terminate()
            proc.wait()

    with tempfile.TemporaryDirectory() as tmp:
        proc, origin, _ = start_fakecam(["--events-wide-topics", "600"], tmp)
        try:
            status, body = soap_post(
                f"{origin}/onvif/event_service", EVENTS_NS, "GetEventProperties"
            )
            assert status == 200 and "Item599" in body, (status, body[:200])
        finally:
            proc.terminate()
            proc.wait()


if __name__ == "__main__":
    test_timeline_renew_unsubscribe()
    test_termination_enforced()
    test_auth_refuse_and_no_events()
    test_round2_fault_modes()
    print("Fakecam PullPoint event service checks passed.")
