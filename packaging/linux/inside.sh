#!/bin/bash
# The part of build.sh that runs in the build container: the web client, the program, its notices.
#   /work/src  a copy of the checkout    /work  caches and results
set -euo pipefail
export HOME=/work/home CARGO_HOME=/work/cargo CARGO_TARGET_DIR=/work/target
mkdir -p "$HOME"
cd /work/src
jobs=${1:?}
out=/work/out
rm -rf "$out"
mkdir -p "$out"

pnpm --dir web install --frozen-lockfile --store-dir /work/pnpm-store
# Before anything is built: the licence of everything this release holds.
python3 tools/licences.py server-linux
pnpm --dir web build:release
pnpm --dir web licenses list --prod --json > /work/web-licences.json
unset SW_WEB_DIST
cargo build --release --locked -j "$jobs" -p sw-server --bin spywake --features web-ui
install -m 755 "$CARGO_TARGET_DIR/release/spywake" "$out/spywake"
cp "$CARGO_TARGET_DIR/release/spywake.dwp" /work/spywake.dwp
python3 packaging/linux/notices.py . x86_64-unknown-linux-gnu /work/web-licences.json > "$out/THIRD-PARTY-NOTICES.txt"

# What a release must be, whatever went before.
wrong() { echo "build.sh: $*" >&2; exit 1; }
version=$("$out/spywake" --version)
[[ $version == *"web application: embedded"* ]] || wrong "the web client is not in the program: $version"
[[ $version != *"test hooks"* && $version != *"test fixture"* ]] || wrong "this is a test build: $version"
newest=$(objdump -T "$out/spywake" | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1)
[[ $(printf '%s\n' "$newest" GLIBC_2.28 | sort -V | tail -1) == GLIBC_2.28 ]] || wrong "the program needs $newest, newer than 2.28"
needed=$(objdump -p "$out/spywake" | awk '$1 == "NEEDED" { print $2 }')
others=$(grep -vE '^(libc|libm|libdl|libpthread|librt|libgcc_s|ld-linux-x86-64)\.so\.[0-9]+$' <<< "$needed" || true)
[[ -z $others ]] || wrong "the program is linked against $others: libraries are opened at run time"
echo "program: $(head -1 <<< "$version"), up to $newest, linked against ${needed//$'\n'/ }"
