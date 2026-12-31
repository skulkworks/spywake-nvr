#!/bin/bash
# Tries the container image with two simulated cameras: starts it, records, stops it and starts a new container on the
# same folders. Works with podman and docker (ENGINE=docker). Takes under a minute.
#   packaging/linux/check-image.sh IMAGE [DEVICE]     DEVICE is /dev/dri, or nothing on a machine without one
set -euo pipefail
image=${1:?the image, for instance localhost/spywake:0.1.0} device=${2:-}
cd "$(dirname "$0")"
# Our own images are only ever local ones: a missing one must not be asked for at a registry.
own=(--pull never)
engine=${ENGINE:-podman} id=spywake-check-image-$$ port=18780
run=$("$engine" image inspect "$image" --format '{{.Id}}')
wrong() { echo "FAILED: $*" >&2; "$engine" logs "$id" 2>&1 | tail -20 >&2; exit 1; }
clean() {
  status=$?
  # The server first: its network is the cameras'.
  for it in "$id" "$id-cameras"; do "$engine" rm -f -v "$it" > /dev/null 2>&1 || true; done
  "$engine" volume rm "$id-data" "$id-footage" "$id-link" > /dev/null 2>&1 || true
  if [[ -n $folder ]]; then rm -rf "$folder"; fi
  exit "$status"
}
trap clean EXIT
# Footage in a folder of this machine, as the guide has it. With Docker as root this account couldn't delete it: a volume.
folder='' footage="$id-footage"
if [[ $("$engine" --version) == *podman* ]]; then folder=$(mktemp -d) footage="$folder:/var/lib/spywake/footage:Z"
else footage+=:/var/lib/spywake/footage; fi
step() { echo "$((SECONDS)) s: $*"; }
devices=()
if [[ -n $device ]]; then devices=(--device "$device"); fi

# Cameras and server share one network, as on a machine with --network host. The cameras' own image has ffmpeg, a tool
# for tests; the server's has not.
load=()
if [[ $("$engine" --version) != *podman* ]]; then load=(--load); fi
"$engine" build -q ${load[@]+"${load[@]}"} -t localhost/spywake-check-debian - > /dev/null << 'END'
FROM docker.io/library/debian:trixie
RUN apt-get update -q && apt-get install -y -q --no-install-recommends systemd systemd-sysv dbus iproute2 sudo zstd python3 ffmpeg kmod
RUN systemctl mask -- systemd-udevd.service systemd-logind.service getty.target console-getty.service || true
CMD ["/sbin/init"]
END
# A new server downloads its detector model by itself; not at every check (check-card.sh does).
"$engine" run -d --init --name "$id-cameras" --add-host models.spywake.com:127.0.0.1 --user nobody --security-opt label=disable -v "$PWD/check.py:/check/check.py:ro" \
  -v "$PWD/../../tools/fakecam:/check/fakecam:ro" "${own[@]}" localhost/spywake-check-debian sh -c 'exec python3 /check/check.py cameras 2 > /tmp/cameras' > /dev/null
check() { "$engine" exec -i "$id-cameras" python3 /check/check.py "$@"; }
start() {
  "$engine" run -d --name "$id" --network "container:$id-cameras" "${own[@]}" ${devices[@]+"${devices[@]}"} -e SPYWAKE_ADDRESS=127.0.0.1 -e SPYWAKE_PORT=$port \
    -v "$id-data:/var/lib/spywake" -v "$footage" "$run" > /dev/null
  for _ in $(seq 60); do "$engine" exec "$id" spywake status > /dev/null 2>&1 && return; sleep 0.5; done
  wrong "the server doesn't answer"
}
footage() { "$engine" exec "$id" sh -c 'find /var/lib/spywake/footage -name "*.mp4" | wc -l'; }

step "it says what is missing without an address"
if said=$("$engine" run --rm "${own[@]}" "$run" 2>&1); then wrong "it started without an address"; fi
[[ $said == *SPYWAKE_ADDRESS* ]] || wrong "$said"
for bad in ADDRESS=fd00::10 ADDRESS=https://nvr.local PORT=443; do
  if said=$("$engine" run --rm "${own[@]}" -e SPYWAKE_ADDRESS=nvr.local -e "SPYWAKE_$bad" "$run" 2>&1); then wrong "it took $bad"; fi
  [[ $said == *"SPYWAKE_${bad%%=*} is a "* ]] || wrong "$bad: $said"
done

step "a link where footage belongs is refused, and its target left alone"
"$engine" run --rm "${own[@]}" -v "$id-link:/var/lib/spywake" --entrypoint ln "$run" -s /usr/local/bin /var/lib/spywake/footage
if said=$("$engine" run --rm "${own[@]}" -v "$id-link:/var/lib/spywake" -e SPYWAKE_ADDRESS=nvr.local "$run" 2>&1); then wrong "it followed the link"; fi
[[ $said == *"is a link"* ]] || wrong "$said"

step "start"
start
"$engine" exec "$id" sh -c 'grep -E "^(Uid|Groups|CapEff|CapBnd|NoNewPrivs)" /proc/1/status | tr "\n\t" "; "; echo; tr "\0" " " < /proc/1/cmdline; echo'
"$engine" exec "$id" grep -q '^CapEff:.0000000000000000$' /proc/1/status || wrong "the server has capabilities"
token=$("$engine" exec "$id" spywake setup | sed 's/.*"payload":\({[^}]*}\).*/\1/' | check pair "https://127.0.0.1:$port")
n=0
for rtsp in $("$engine" exec "$id-cameras" sed -n 's/.*"rtsp": \([0-9]*\).*/\1/p' /tmp/cameras); do
  n=$((n + 1))
  url="rtsp://127.0.0.1:$rtsp/cam/realmonitor?channel=1&subtype="
  printf fixture-secret | "$engine" exec -i "$id" spywake camera add "cam0$n" --main "${url}0" --sub "${url}1" --username fixture
done
((n == 2)) || wrong "$n simulated cameras"
check works "https://127.0.0.1:$port" "$token" 2
before=$(footage)

step "stop"
at=$(date +%s)
"$engine" stop -t 30 "$id" > /dev/null
(($(date +%s) - at < 20)) || wrong "it had to be killed"
"$engine" rm "$id" > /dev/null

step "a new container on the same folders"
start
check works "https://127.0.0.1:$port" "$token" 2
after=$(footage)
((before >= 4 && after > before)) || wrong "recordings: $before, then $after"
step "passed ($before, then $after recordings)"
