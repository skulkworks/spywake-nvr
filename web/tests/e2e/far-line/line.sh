#!/bin/sh
# Passes connections on to $1 port $2. That way alone is a long line, 70 ms each way: how fast it is and what it loses is set
# with `tc qdisc change dev ifb0 root netem ...`. The loss and the queue are below TCP, so the sender's own TCP deals with them.
set -e
ethtool -K eth0 gro off lro off >/dev/null 2>&1 || true
ip link add ifb0 type ifb
# As on a real line, the packets come one by one: a Mac hands a VM up to 64 KB as one.
ethtool -K ifb0 tso off gso off gro off tx-udp-segmentation off >/dev/null 2>&1 || true
ip link set ifb0 up
tc qdisc add dev ifb0 root netem delay 70ms rate 1000mbit limit 20000
tc qdisc add dev eth0 ingress
tc filter add dev eth0 parent ffff: protocol ip u32 match ip src "$1/32" match ip sport "$2" 0xffff action mirred egress redirect dev ifb0
tc qdisc add dev eth0 root handle 1: prio bands 3 priomap 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0
tc qdisc add dev eth0 parent 1:3 netem delay 70ms limit 20000
tc filter add dev eth0 parent 1: protocol ip u32 match ip dport "$2" 0xffff flowid 1:3
exec python3 /relay.py "$1" "$2"
