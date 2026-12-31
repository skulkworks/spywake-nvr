#!/bin/sh
# 70 ms each way, and 54 Mb/s with a queue of 2000 packets towards the client. Only this container's own network.
set -e
ethtool -K eth0 gro off lro off >/dev/null 2>&1 || true
ip link add ifb0 type ifb
# As on a real line, the packets come one by one: a Mac hands a VM up to 64 KB as one.
ethtool -K ifb0 tso off gso off gro off tx-udp-segmentation off >/dev/null 2>&1 || true
ip link set ifb0 up
tc qdisc add dev eth0 ingress
tc filter add dev eth0 parent ffff: protocol all u32 match u32 0 0 action mirred egress redirect dev ifb0
tc qdisc add dev ifb0 root netem delay 70ms rate 54mbit limit 2000
tc qdisc add dev eth0 root netem delay 70ms
exec python3 /client.py
