"""Read thread time and hardware decoder sessions for benchmark browser processes."""

from collections import Counter
import ctypes as c
import json
import plistlib
import subprocess
import sys


class ThreadInfo(c.Structure):
    _fields_ = [
        ("user_ns", c.c_uint64),
        ("system_ns", c.c_uint64),
        ("scheduler_fields", c.c_int32 * 8),
        ("name", c.c_char * 64),
    ]


PROC_PIDTHREADINFO = 5
PROC_PIDLISTTHREADS = 6


def read_threads(pid, proc_pidinfo):
    handles = (c.c_uint64 * 2048)()
    size = proc_pidinfo(pid, PROC_PIDLISTTHREADS, 0, handles, c.sizeof(handles))
    threads = []
    for handle in handles[: size // c.sizeof(c.c_uint64)]:
        info = ThreadInfo()
        result = proc_pidinfo(pid, PROC_PIDTHREADINFO, handle, c.byref(info), c.sizeof(info))
        if result == c.sizeof(info):
            threads.append({
                "id": str(handle),
                "name": info.name.decode(errors="replace"),
                "time_ms": (info.user_ns + info.system_ns) / 1_000_000,
            })
    return threads


def read_decoders(pids):
    records = plistlib.loads(subprocess.check_output([
        "ioreg", "-a", "-r", "-c", "AppleAVDUserClient", "-d", "1", "-w", "0",
    ]))
    configurations = Counter(
        (record["FrameWidth"], record["FrameHeight"], record["CodecType"])
        for record in records
        if record.get("ClientPID") in pids and "FrameWidth" in record
    )
    return [{"width": width, "height": height, "codec_type": codec, "sessions": count}
            for (width, height, codec), count in sorted(configurations.items())]


if __name__ == "__main__":
    mode, *pids = sys.argv[1:]
    if mode == "decoders":
        print(json.dumps(read_decoders(set(map(int, pids)))))
    else:
        proc_pidinfo = c.CDLL("/usr/lib/libSystem.B.dylib").proc_pidinfo
        proc_pidinfo.argtypes = [c.c_int, c.c_int, c.c_uint64, c.c_void_p, c.c_int]
        proc_pidinfo.restype = c.c_int
        print(json.dumps({pid: read_threads(int(pid), proc_pidinfo) for pid in pids}))
