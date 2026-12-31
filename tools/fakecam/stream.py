"""Loopback RTSP/TCP fixture serving synthetic compressed video without an external daemon."""

import base64
import functools
import json
import os
import re
import socket
import socketserver
import struct
import subprocess
import threading
import time
import urllib.parse
import urllib.request


@functools.lru_cache(maxsize=16)
def encode(codec, size, fps, gop):
    """Generate one complete repeating GOP using ffmpeg as a development-only subprocess."""
    hevc = codec == "H265"
    encoder = "libx265" if hevc else "libx264"
    params = (
        f"aud=1:repeat-headers=1:keyint={gop}:min-keyint={gop}:scenecut=0:bframes=0"
    )
    if hevc:
        params += ":pools=none:frame-threads=1:log-level=error"
    raw = subprocess.run(
        [
            "ffmpeg",
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            f"color=c=navy:s={size}:r={fps}",
            "-frames:v",
            str(gop),
            "-threads",
            "1",
            "-c:v",
            encoder,
            "-preset",
            "ultrafast",
            "-x265-params" if hevc else "-x264-params",
            params,
            "-f",
            "hevc" if hevc else "h264",
            "pipe:1",
        ],
        capture_output=True,
        timeout=10,
        check=True,
    ).stdout
    frames, frame, headers = [], [], {}
    for nal in re.split(b"\x00\x00(?:\x00)?\x01", raw):
        if not nal:
            continue
        kind = (nal[0] >> 1) & 63 if hevc else nal[0] & 31
        if kind == (35 if hevc else 9):
            if frame:
                frames.append(frame)
            frame = []
        elif kind in ((32, 33, 34) if hevc else (7, 8)):
            headers[kind] = base64.b64encode(nal).decode()
            frame.append(nal)
        elif kind < (32 if hevc else 6):
            frame.append(nal)
    if frame:
        frames.append(frame)
    return headers, frames


def packetize(frame, codec):
    hevc = codec == "H265"
    header = 2 if hevc else 1
    # Parameter sets in one aggregation packet. FU the first VCL and large NALs.
    parameters = [
        n
        for n in frame
        if ((n[0] >> 1) & 63 in (32, 33, 34) if hevc else n[0] & 31 in (7, 8))
    ]
    result = []
    if parameters:
        result.append(
            (bytes([96, 1]) if hevc else bytes([120]))
            + b"".join(struct.pack("!H", len(n)) + n for n in parameters)
        )
    for n in frame:
        if n in parameters:
            continue
        kind = (n[0] >> 1) & 63 if hevc else n[0] & 31
        if len(n) < 1100 and not (
            len(n) > header + 2 and (kind < 32 if hevc else kind in (1, 5))
        ):
            result.append(n)
            continue
        payload = n[header:]
        step = min(1050, max(1, len(payload) // 2))
        for offset in range(0, len(payload), step):
            fu = (
                kind
                | (128 if offset == 0 else 0)
                | (64 if offset + step >= len(payload) else 0)
            )
            prefix = (
                bytes([(n[0] & 129) | 98, n[1], fu])
                if hevc
                else bytes([(n[0] & 224) | 28, fu])
            )
            result.append(prefix + payload[offset : offset + step])
    return result


BACK_CHANNEL = "www.onvif.org/ver20/backchannel"
# What the talk track of a camera with a speaker says. `aac` is a real camera's, which gives no fmtp line; `many` is a
# published answer of another one. Its number is 5, so its channels are 10 and 11.
SPEAKERS = {
    "aac": "m=audio 0 RTP/AVP 104\r\na=control:trackID=5\r\na=rtpmap:104 MPEG4-GENERIC/16000\r\n",
    "alaw": "m=audio 0 RTP/AVP 8\r\na=control:trackID=5\r\na=rtpmap:8 PCMA/8000\r\n",
    "g726": "m=audio 0 RTP/AVP 96\r\na=control:trackID=5\r\na=rtpmap:96 G726-16/8000\r\n",
    "many": "m=audio 0 RTP/AVP 97 100 8 0 104\r\na=control:trackID=5\r\na=rtpmap:97 L16/8000\r\na=rtpmap:100 L16/16000\r\n"
    "a=rtpmap:8 PCMA/8000\r\na=rtpmap:0 PCMU/8000\r\na=rtpmap:104 MPEG4-GENERIC/16000\r\n",
}


def talk_log(app, **line):
    """Writes down what the speaker was asked and sent. It plays nothing."""
    if app.args.talk_log:
        with app.lock, open(app.args.talk_log, "a", encoding="ascii") as out:
            print(json.dumps({"t": time.time(), **line}), file=out)


def auth_scheme(header):
    if not header:
        return "anonymous"
    scheme = header.partition(" ")[0].lower()
    return scheme if scheme in ("basic", "digest") else "unknown"


def alternate_origin(url):
    parsed = urllib.parse.urlsplit(url)
    host = parsed.hostname
    if ":" in host:
        host = "[" + host + "]"
    port = parsed.port
    if port is None:
        host += ":554"
    elif port != 554:
        host += f":{port}"
    return "RTSP://" + host.upper()


class Server(socketserver.ThreadingTCPServer):
    daemon_threads = True

    def handle_error(self, request, client_address):
        pass


class Rtsp(socketserver.StreamRequestHandler):
    def handle(self):
        app = self.server.app
        stopped = threading.Event()
        lock = threading.Lock()
        worker = None
        stream = None
        video = False
        metadata = False
        me = self.client_address[1]
        try:
            while True:
                marker = self.rfile.read(1)
                if not marker:
                    break
                if marker == b"$":
                    header = self.rfile.read(3)
                    if len(header) != 3:
                        break
                    length = int.from_bytes(header[1:], "big")
                    packet = self.rfile.read(length)
                    if len(packet) != length:
                        break
                    talk_log(app, connection=me, channel=header[0], packet=packet.hex())
                    continue
                line = marker + self.rfile.readline(8191)
                method, url, _ = line.decode().strip().split(" ")
                headers = {}
                while (line := self.rfile.readline(8192)).strip():
                    k, v = line.decode().split(":", 1)
                    headers[k.lower()] = v.strip()
                body, extra, code = "", {}, "200 OK"
                back = BACK_CHANNEL in headers.get("require", "")
                mode = (
                    "basic"
                    if app.args.late_basic and method == "SETUP"
                    else app.args.rtsp_auth
                )
                app.audit(
                    "rtsp-" + method + "-" + auth_scheme(headers.get("authorization"))
                )
                if mode != "none":
                    auth = headers.get("authorization", "")
                    with app.lock:
                        if app.failed >= app.args.lock_after:
                            status = 423
                        elif not auth:
                            status = 401
                        else:
                            basic = (
                                "Basic "
                                + base64.b64encode(
                                    f"{app.user}:{app.password}".encode()
                                ).decode()
                            )
                            valid = (
                                app.check_digest(method, url, auth)
                                if mode != "basic"
                                else auth == basic
                            )
                            if app.args.rtsp_reject or not valid:
                                app.failed += 1
                                status = (
                                    423
                                    if app.failed >= app.args.lock_after
                                    else app.args.reject_status
                                )
                            elif method == "SETUP" and app.args.fault in (
                                "refuse-setup",
                                "lock-setup",
                            ):
                                # The pair was accepted on DESCRIBE; SETUP refuses or locks it.
                                status = 403 if app.args.fault == "refuse-setup" else 423
                            else:
                                status = 200
                                if mode != "basic":
                                    user = urllib.request.parse_keqv_list(
                                        urllib.request.parse_http_list(auth[7:])
                                    ).get("username")
                                    app.audit("rtsp-as-" + str(user))
                    if status != 200:
                        challenges = (
                            "".join(
                                f"WWW-Authenticate: {v}\r\n"
                                for v in app.challenges(mode)
                            )
                            if status == 401
                            else ""
                        )
                        with lock:
                            self.connection.sendall(
                                f"RTSP/1.0 {status} Authentication\r\nCSeq: {headers['cseq']}\r\n{challenges}Content-Length: 0\r\n\r\n".encode()
                            )
                        continue
                if method == "TEARDOWN" and app.args.teardown != "normal":
                    if app.args.teardown == "close":
                        break
                    code = (
                        "423 Locked" if app.args.teardown == "lock" else "403 Forbidden"
                    )
                elif method == "DESCRIBE":
                    if back:
                        talk_log(app, connection=me, asked="speaker")
                    if back and app.args.speaker == "none":
                        code = "404 Not Found"
                    elif app.args.viewer_limit:
                        code = "453 Not Enough Bandwidth"
                    elif app.stopped:
                        code = "503 Service Unavailable"
                    else:
                        query = urllib.parse.parse_qs(urllib.parse.urlsplit(url).query)
                        index = int(query.get("subtype", ["0"])[0])
                        if query.get("channel") == ["2"]:
                            index = 1
                        codec, sets, stream = self.open_stream(index)
                        fmtp = (
                            f"sprop-vps={sets[32]};sprop-sps={sets[33]};sprop-pps={sets[34]}"
                            if codec == "H265"
                            else f"packetization-mode=1;sprop-parameter-sets={sets[7]},{sets[8]}"
                        )
                        body = f"v=0\r\no=- 0 0 IN IP4 {app.host}\r\ns={app.maker}\r\nt=0 0\r\na=control:*\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 {codec}/90000\r\na=fmtp:96 {fmtp}\r\na=control:track1\r\n"
                        if back and app.args.speaker:
                            body += SPEAKERS[app.args.speaker] + "a=sendonly\r\n"
                        body += self.metadata_media(query)
                        extra["Content-Type"] = "application/sdp"
                        if app.args.alternate_origin:
                            origin = alternate_origin(url)
                            extra["Content-Base"] = origin
                            extra["Content-Location"] = origin + "/"
                            body = body.replace(
                                "a=control:*", f"a=control:{origin}/"
                            ).replace("a=control:track1", f"a=control:{origin}/track1")
                elif method == "SETUP" and "trackID=5" in url:
                    # Twice the track's number, whatever was asked for.
                    extra.update(
                        {
                            "Session": "speaker;timeout=60",
                            "Transport": "RTP/AVP/TCP;unicast;interleaved=10-11",
                        }
                    )
                    talk_log(app, connection=me, set_up="speaker")
                    if app.args.speaker_evicts:
                        with app.lock:
                            gone, app.viewers = app.viewers, []
                        for other in gone:
                            other.shutdown(socket.SHUT_RDWR)
                elif method == "SETUP" and "trackID=4" in url:
                    # As real cameras do: 8 and 9, whatever was asked for.
                    metadata = True
                    extra.update(
                        {
                            "Session": "fixture;timeout=60",
                            "Transport": "RTP/AVP/TCP;unicast;interleaved=8-9",
                        }
                    )
                elif method == "SETUP":
                    video = True
                    with app.lock:
                        app.viewers.append(self.connection)
                    talk_log(app, connection=me, set_up="picture")
                    extra.update(
                        {
                            "Session": "fixture;timeout=60",
                            "Transport": "RTP/AVP/TCP;unicast;interleaved=0-1;ssrc=0000002a",
                        }
                    )
                elif method == "PLAY":
                    if app.args.fault == "play-timeout":
                        time.sleep(1.1)
                    seq, stamp = self.first_packet(stream)
                    extra["Session"] = "fixture"
                    if video:
                        extra["RTP-Info"] = (
                            f"url={alternate_origin(url) + '/track1' if app.args.alternate_origin else url};seq={seq};rtptime={stamp}"
                        )
                else:
                    extra["Public"] = (
                        "OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN, GET_PARAMETER"
                    )
                response = (
                    f"RTSP/1.0 {code}\r\nCSeq: {headers['cseq']}\r\n"
                    + "".join(f"{k}: {v}\r\n" for k, v in extra.items())
                    + f"Content-Length: {len(body)}\r\n\r\n{body}"
                )
                with lock:
                    self.connection.sendall(response.encode())
                if method == "PLAY" and stream and video:
                    worker = threading.Thread(
                        target=self.send_video,
                        args=(*stream, lock, stopped),
                        daemon=True,
                    )
                    worker.start()
                if method == "PLAY" and metadata:
                    # Nothing may be sent for a long time, so whoever says nothing for a minute is taken to be gone.
                    self.connection.settimeout(70)
                    threading.Thread(target=self.send_metadata, args=(lock, stopped), daemon=True).start()
                if method == "TEARDOWN":
                    break
        except TimeoutError:
            pass
        finally:
            stopped.set()
            with app.lock:
                if self.connection in app.viewers:
                    app.viewers.remove(self.connection)
            talk_log(app, connection=me, over=True)
            if worker:
                worker.join(timeout=1)

    def open_stream(self, index):
        """The codec, its parameter sets by NAL type, and what `send_video` is given for the main (0) or sub (1) stream."""
        app = self.server.app
        v = app.video(index)
        codec, fps = v["Compression"], int(v["FPS"])
        gop = int(v["GOP"]) * (3 if app.args.fault == "skip" else 1)
        if app.writes == 1:
            if app.args.fault == "wire-fps":
                fps = max(2, fps // 2)
            if app.args.fault == "wire-size":
                v["Width"], v["Height"] = 160, 120
            if app.args.fault == "wire-codec":
                codec = "H265" if codec == "H264" else "H264"
            if app.args.fault == "wire-cap":
                v["BitRate"] = int(v["BitRate"]) * 2
        gaps = None
        if index == 0 and getattr(app.args, "main_key_gaps", None):
            multiples = tuple(
                int(part.strip())
                for part in app.args.main_key_gaps.split(",")
                if part.strip()
            )
            if not multiples or any(m < 1 for m in multiples):
                raise ValueError("invalid --main-key-gaps")
            gaps = multiples
        if gaps:
            gops = []
            sets = None
            for m in gaps:
                g_sets, g_frames = encode(
                    codec, f"{v['Width']}x{v['Height']}", fps, gop * m
                )
                if sets is None:
                    sets = g_sets
                gops.append(g_frames)
            frames = gops
        else:
            sets, g_frames = encode(
                codec, f"{v['Width']}x{v['Height']}", fps, gop
            )
            frames = [g_frames]
        stream = (
            frames,
            fps,
            codec,
            int(v["BitRate"]) if v["BitRateControl"] == "CBR" else 0,
            app.args.sub_start_file if index == 1 else None,
            app.args.main_picture_limit if index == 0 else None,
        )
        return codec, sets, stream

    def metadata_media(self, query):
        """The lines of the description that offer metadata to an address with this query; none by default."""
        return ""

    def send_metadata(self, lock, stopped):
        """Sends the metadata until it is stopped."""

    def first_packet(self, stream):
        """The sequence number and timestamp `send_video` begins with, for the answer to PLAY."""
        return 65530, 4294958296

    def send_video(self, gops, fps, codec, cap, start_file, picture_limit, lock, stopped):
        while start_file and not os.path.exists(start_file):
            if stopped.wait(0.05):
                return
        start = time.monotonic()
        seq, i = 65530, 0
        gop_idx, pos = 0, 0
        try:
            while not stopped.is_set():
                frames = gops[gop_idx]
                index = pos
                fault = self.server.app.args.fault
                if (
                    index == 0
                    and i >= len(frames) * 2
                    and fault == "open-gap"
                    and self.server.app.writes == 1
                ):
                    index = 1
                if (
                    fault == "rtp-loss"
                    and index == 0
                    and i in (len(frames), 2 * len(frames))
                ):
                    seq += 1
                    index = 1
                frame = list(frames[index])
                avg = cap * 1000 / (fps * 8)
                # Preserve total GOP bytes while assigning half the budget to the key.
                target = round(avg * (len(frames) + 1) / 2 if index == 0 else avg / 2)
                remaining = target - sum(len(nal) + 4 for nal in frame)
                # Legal AVC/HEVC filler NAL units keep the CBR fixture near its target.
                header = bytes([76, 1]) if codec == "H265" else bytes([12])
                while remaining > len(header) + 5:
                    length = min(remaining - 4, 16000)
                    frame.append(
                        header
                        + bytes([255]) * (length - len(header) - 1)
                        + bytes([128])
                    )
                    remaining -= length + 4
                packets = packetize(frame, codec)
                for j, nal in enumerate(packets):
                    header = struct.pack(
                        "!BBHII",
                        128,
                        96 | (128 if j == len(packets) - 1 else 0),
                        seq & 65535,
                        (4294958296 + round(i * 90000 / fps)) & 0xFFFFFFFF,
                        42,
                    )
                    packet = header + nal
                    with lock:
                        self.connection.sendall(
                            struct.pack("!BBH", 36, 0, len(packet)) + packet
                        )
                    seq += 1
                i += 1
                if i == picture_limit:
                    stopped.wait()
                    break
                pos += 1
                if pos >= len(frames):
                    pos = 0
                    gop_idx = (gop_idx + 1) % len(gops)
                stopped.wait(max(0, start + i / fps - time.monotonic()))
        except OSError:
            pass
