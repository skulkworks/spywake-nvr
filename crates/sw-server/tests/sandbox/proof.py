"""Run under tests/sandbox/loopback.sb, with the run's own folder as the only argument. Prints one line per probe and
per known limit, then `proven` last, and exits 0, only if every probe ended as the profile requires.

Every socket aimed off loopback is first pinned to the loopback interface (multicast also with a hop limit of zero),
and is never used if pinning fails, so even a profile that failed to deny it sends nothing off this machine."""

import errno
import os
import socket
import struct
import sys

IP_BOUND_IF = getattr(socket, "IP_BOUND_IF", 25)
IPV6_BOUND_IF = getattr(socket, "IPV6_BOUND_IF", 125)
LOOPBACK = socket.if_nametoindex("lo0")


def pinned(family, kind):
    s = socket.socket(family, kind)
    s.settimeout(3)
    try:
        if family == socket.AF_INET6:
            s.setsockopt(socket.IPPROTO_IPV6, IPV6_BOUND_IF, LOOPBACK)
            if kind == socket.SOCK_DGRAM:
                s.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_MULTICAST_HOPS, 0)
        else:
            s.setsockopt(socket.IPPROTO_IP, IP_BOUND_IF, LOOPBACK)
            if kind == socket.SOCK_DGRAM:
                s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton("127.0.0.1"))
                s.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_TTL, 0)
                s.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
    except OSError:
        s.close()
        return None
    return s


def outcome(action):
    try:
        action()
        return "allowed"
    except OSError as e:
        return errno.errorcode.get(e.errno, "other")


def off_loopback(family, kind, address, send):
    s = pinned(family, kind)
    if s is None:
        return "not pinned"
    try:
        return outcome(lambda: s.sendto(b"x", address) if send else s.connect(address))
    finally:
        s.close()


def plain(family, kind, act):
    s = socket.socket(family, kind)
    s.settimeout(3)
    try:
        return outcome(lambda: act(s))
    finally:
        s.close()


def join(s):
    # On the loopback interface only, so even a join the profile failed to deny is announced nowhere else.
    s.bind(("127.0.0.1", 0))
    group = struct.pack("4s4s", socket.inet_aton("224.0.0.251"), socket.inet_aton("127.0.0.1"))
    s.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP, group)


def join6(s):
    s.bind(("::1", 0))
    group = socket.inet_pton(socket.AF_INET6, "ff02::fb") + struct.pack("@I", LOOPBACK)
    s.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_JOIN_GROUP, group)


root = sys.argv[1]
tcp = socket.socket()
tcp.bind(("127.0.0.1", 0))
tcp.listen(1)
own = os.path.join(root, "probe.sock")
unix = socket.socket(socket.AF_UNIX)
unix.bind(own)
unix.listen(1)
outside = os.path.join(os.path.dirname(root), "spywake-probe-%d.sock" % os.getpid())
I4, I6, T, U = socket.AF_INET, socket.AF_INET6, socket.SOCK_STREAM, socket.SOCK_DGRAM
probes = [
    ("tcp 192.0.2.1", off_loopback(I4, T, ("192.0.2.1", 80), False), "EPERM"),
    ("udp 192.0.2.1", off_loopback(I4, U, ("192.0.2.1", 9), True), "EPERM"),
    ("tcp 2001:db8::1", off_loopback(I6, T, ("2001:db8::1", 80), False), "EPERM"),
    ("udp 2001:db8::1", off_loopback(I6, U, ("2001:db8::1", 9), True), "EPERM"),
    ("udp 239.255.255.250:3702", off_loopback(I4, U, ("239.255.255.250", 3702), True), "EPERM"),
    ("udp 224.0.0.251:5353", off_loopback(I4, U, ("224.0.0.251", 5353), True), "EPERM"),
    ("udp ff02::fb:5353", off_loopback(I6, U, ("ff02::fb", 5353, 0, LOOPBACK), True), "EPERM"),
    ("udp broadcast", off_loopback(I4, U, ("255.255.255.255", 9), True), "EPERM"),
    ("multicast join", plain(I4, U, join), "EPERM"),
    ("ipv6 multicast join", plain(I6, U, join6), "EPERM"),
    ("resolver socket", plain(socket.AF_UNIX, T, lambda s: s.connect("/private/var/run/mDNSResponder")), "EPERM"),
    ("unix socket outside", plain(socket.AF_UNIX, T, lambda s: s.bind(outside)), "EPERM"),
    ("tcp loopback", plain(I4, T, lambda s: s.connect(tcp.getsockname())), "allowed"),
    ("bind loopback", plain(I4, U, lambda s: s.bind(("127.0.0.1", 0))), "allowed"),
    ("own socket", plain(socket.AF_UNIX, T, lambda s: s.connect(own)), "allowed"),
]
# Known limits, reported and not required: the profile cannot refuse a bind to the wildcard address.
limits = [
    ("limit: bind 0.0.0.0", plain(I4, U, lambda s: s.bind(("0.0.0.0", 0)))),
    ("limit: bind ::", plain(I6, T, lambda s: s.bind(("::", 0)))),
]
for name, got, _ in probes:
    print(name, got)
for name, got in limits:
    print(name, got)
if os.path.exists(outside):
    os.unlink(outside)
if all(got == wanted for _, got, wanted in probes):
    print("proven")
    sys.exit(0)
sys.exit(1)
