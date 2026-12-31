"""The client of run.py: opens as the app does (three checks side by side, then the live connections and the snapshot),
and prints when each thing had arrived. Reads the plan on standard input."""
import base64, gzip, json, os, random, socket, ssl, statistics, struct, sys, threading, time, urllib.parse, uuid


opened, lags = [], []


class Line:
    """One TLS connection that keeps what it has read beyond what was asked for."""

    def __init__(self, plan, server):
        self.server, self.kept, self.got = server, bytearray(), 0
        opened.append(self)
        raw = socket.create_connection((plan["address"], server["port"]), timeout=15)
        raw.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        context = ssl._create_unverified_context()
        context.minimum_version = ssl.TLSVersion.TLSv1_3
        self.socket = context.wrap_socket(raw)

    def more(self):
        data = self.socket.recv(262144)
        if not data:
            raise EOFError("closed")
        self.kept += data
        self.got += len(data)

    def take(self, n):
        while len(self.kept) < n:
            self.more()
        out = bytes(self.kept[:n])
        del self.kept[:n]
        return out

    def head(self):
        while (at := self.kept.find(b"\r\n\r\n")) < 0:
            self.more()
        lines = self.take(at + 4).decode().split("\r\n")
        return int(lines[0].split()[1]), {k.lower(): v.strip() for k, _, v in (l.partition(":") for l in lines[1:] if l)}

    def ask(self, path, extra=""):
        self.socket.sendall((f"GET {path} HTTP/1.1\r\nHost: {self.server['origin']}\r\nAuthorization: Bearer {self.server['token']}\r\n"
                             f"Accept-Encoding: gzip, deflate, br\r\n{extra}\r\n").encode())

    def get(self, path):
        self.ask(path)
        status, head = self.head()
        if head.get("transfer-encoding") == "chunked":
            body = b""
            while size := int(self.line(), 16):
                body += self.take(size)
                self.take(2)
            self.take(2)
        else:
            body = self.take(int(head["content-length"]))
        if status != 200:
            raise RuntimeError(f"{path}: {status} {body[:200]}")
        size = len(body)
        return json.loads(gzip.decompress(body) if head.get("content-encoding") == "gzip" else body), size

    def line(self):
        while (at := self.kept.find(b"\r\n")) < 0:
            self.more()
        return self.take(at + 2)[:-2]


def live(plan, server, instance, number, lanes, seen, stop):
    """Plays until every lane has its key picture. `seen` gets the moment of each camera's, and of the acceptance."""
    line = Line(plan, server)
    q = {"instance": instance, "purpose": "live", "initial": json.dumps({"request": 1, "lanes": lanes}, separators=(",", ":"))}
    if number > 1:
        q["connection"] = number
    line.ask("/v0/media?" + urllib.parse.urlencode(q), "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n"
             f"Sec-WebSocket-Protocol: sw.media.v0\r\nSec-WebSocket-Key: {base64.b64encode(os.urandom(16)).decode()}\r\n")
    status, _ = line.head()
    if status != 101:
        raise RuntimeError(f"/v0/media: {status}")
    cameras = {l["lane"]: l["camera_id"] for l in lanes}
    while not stop.is_set():
        a, b = line.take(2)
        n = b & 127
        n = struct.unpack(">H", line.take(2))[0] if n == 126 else struct.unpack(">Q", line.take(8))[0] if n == 127 else n
        data = line.take(n)
        now = time.monotonic()
        if a & 15 == 1:
            if json.loads(data)["type"] != "accepted":
                raise RuntimeError(data[:200])
            seen["accepted", number] = now
        elif a & 15 == 2 and data[5] == 2:
            camera = cameras[struct.unpack(">H", data[6:8])[0]]
            if camera not in seen:
                if not data[12 + 48] & 1:
                    raise RuntimeError("the first picture is not a key picture")
                seen[camera] = now
            if data[12 + 48] & 8:  # Sent as it came from the camera. The two clocks differ, so only differences count.
                lags.append((time.time() - struct.unpack(">q", data[12 + 24:12 + 32])[0] / 1e6) * 1000)
    line.socket.close()


def packets():
    """TCP packets this network has received, and how many of them came out of order (after one that was lost)."""
    def count(path, start, name):
        try:
            names, values = (l.split() for l in open(path) if l.startswith(start))
            return int(dict(zip(names, values))[name])
        except (OSError, KeyError):
            return 0
    return count("/proc/net/snmp", "Tcp:", "InSegs"), count("/proc/net/netstat", "TcpExt:", "TCPOFOQueue")


def run(plan, server, order):
    opened.clear()
    began = time.monotonic()
    with_errors = []

    def go(f, *a):
        def body():
            try:
                f(*a)
            except Exception as e:
                with_errors.append(repr(e))
        t = threading.Thread(target=body, daemon=True)
        t.start()
        return t

    lines = [None] * 3

    def check(i, path):
        lines[i] = Line(plan, server)
        lines[i].get(path)

    for t in [go(check, i, p) for i, p in enumerate(("/v0/info", "/v0/session", "/v0/connection"))]:
        t.join(15)
    if with_errors:
        raise RuntimeError(with_errors)
    signed = time.monotonic()
    before = packets()
    # The app's own spreading over its connections: the large ones first, each to the connection with the least on it.
    load, place = [0] * plan["connections"], {}
    for c in sorted(order, key=lambda c: -c["size"]):
        i = load.index(min(load))
        load[i] += c["size"]
        place[c["id"]] = i
    seen, stop, instance, shot = {}, threading.Event(), str(uuid.uuid4()), {}

    def snapshot():
        at = time.monotonic()
        page, size = lines[1].get("/v0/snapshot?limit=200")
        shot.update(ms=(time.monotonic() - at) * 1000, bytes=size, items=len(page["items"]))

    threads = [go(snapshot)]
    for i in range(plan["connections"]):
        mine = [c for c in order if place[c["id"]] == i]
        if mine:
            lanes = [{"lane": n + 1, "camera_id": c["id"], "stream": "main", "source": {"kind": "live"}, "codecs": ["hevc", "avc"],
                      "tracks": False} for n, c in enumerate(mine)]
            threads.append(go(live, plan, server, instance, i + 1, lanes, seen, stop))
    while time.monotonic() - signed < 15 and not with_errors and (not shot or any(c["id"] not in seen for c in order)):
        time.sleep(0.002)
    after, watched, megabytes = packets(), {}, round(sum(l.got for l in opened) / 1e6, 2)
    if plan["watch"]:
        lags.clear()
        start, got = packets()[0], sum(l.got for l in opened)
        time.sleep(plan["watch"])
        late, sent, got = sorted(l - min(lags) for l in lags), packets()[0] - start, sum(l.got for l in opened) - got
        watched = {"bytes a packet playing": round(got / sent), "packets a second playing": round(sent / plan["watch"]),
                   "later than the quickest ms": round(statistics.median(late), 1), "95% of them ms": round(late[len(late) * 95 // 100], 1)}
    stop.set()
    for t in threads:
        t.join(2)
    missing = [c["id"] for c in order if c["id"] not in seen]
    if missing or not shot:
        raise RuntimeError(f"missing {missing} {with_errors}")
    at = sorted((seen[c["id"]] - signed) * 1000 for c in order)
    return {"server": server["name"], "signed in ms": round((signed - began) * 1000, 1),
            "accepted ms": round((min(v for k, v in seen.items() if k[0] == "accepted") - signed) * 1000, 1),
            "first picture ms": round(at[0], 1), "mean picture ms": round(statistics.mean(at), 1), "all pictures ms": round(at[-1], 1),
            "snapshot bytes": shot["bytes"], "snapshot ms": round(shot["ms"], 1),
            "packets": after[0] - before[0], "out of order": after[1] - before[1], "MB": megabytes, **watched}


plan = json.load(sys.stdin)
for s in plan["servers"]:
    s["origin"] = f"{plan['address']}:{s['port']}"
    line = Line(plan, s)
    found = line.get("/v0/cameras")[0]["items"]
    s["cameras"] = {c["value"]["name"] if "value" in c else c["name"]: c["id"] for c in found}
    line.socket.close()
results = []
for n in range(plan["runs"]):
    # The same order in the grid and the same moment of the cameras' four seconds for every build, another each time.
    order = list(range(plan["cameras"]))
    random.Random(n).shuffle(order)
    turn = plan["servers"][n % len(plan["servers"]):] + plan["servers"][:n % len(plan["servers"])]
    for s in turn:
        wait = (plan["began"] + 4 * n / plan["runs"] - time.time()) % 4
        time.sleep(wait)
        results.append(run(plan, s, [{"id": s["cameras"][f"cam{i + 1}"], "size": plan["sizes"][i]} for i in order]))
json.dump(results, sys.stdout)
