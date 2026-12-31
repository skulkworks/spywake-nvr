#!/bin/sh
# Server benchmark: ten synthetic cameras from tools/camsim, live lanes, a stalled and a flooding client beside a writer probe, the live and recorded seam (arrival to playable on a new binding, archive upgrade to first picture, a following lane at the edge), a 50-camera snapshot and a day-long archive.
# Usage: crates/sw-server/tests/benchmark.sh /absolute/path/results.json
# Needs python3, ffmpeg and the camsim clips (python3 tools/camsim/camsim.py prepare). Every fixture lives in a temporary directory that is removed afterwards.
set -eu
[ $# -eq 1 ] || { echo "usage: $0 /absolute/path/results.json" >&2; exit 2; }
case "$1" in /*) ;; *) echo "the results path must be absolute" >&2; exit 2 ;; esac
root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"
export SW_BENCH_JSON="$1"
exec nice -n 15 cargo test --release --locked -p sw-server --features benchmark-fixture --test sign_in benchmark::server_benchmark -- --ignored --exact --test-threads=1
