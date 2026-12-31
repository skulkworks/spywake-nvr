#!/bin/bash
# On a machine with a graphics card: the installed service and the image each download the detector's model, try the card
# in a process of its own, and run the detector on it. Needs podman and the network; under a minute with a fast one.
#   packaging/linux/check-card.sh ARCHIVE.tar.zst IMAGE
set -euo pipefail
archive=$(readlink -f "${1:?the .tar.zst from build.sh}") release=${2:?the image, for instance localhost/spywake:0.1.0}
cd "$(dirname "$0")"
name=spywake-check-card-$$ port=18790
clean() {
  status=$?
  for it in "$name-image" "$name-service"; do podman rm -f -t 1 -v "$it" > /dev/null 2>&1 || true; done
  podman volume rm "$name" > /dev/null 2>&1 || true
  podman network rm "$name" > /dev/null 2>&1 || true
  exit "$status"
}
trap clean EXIT
wrong() { echo "FAILED: $*" >&2; exit 1; }
podman build -q -t localhost/spywake-check-card - > /dev/null << 'END'
FROM docker.io/library/debian:trixie
RUN apt-get update -q && apt-get install -y -q --no-install-recommends systemd systemd-sysv dbus iproute2 sudo zstd python3 ffmpeg kmod ca-certificates libva2 libva-drm2 mesa-va-drivers libvulkan1 mesa-vulkan-drivers
RUN systemctl mask -- systemd-udevd.service systemd-logind.service getty.target console-getty.service || true
CMD ["/sbin/init"]
END
podman network create "$name" > /dev/null
# Privileged: it gets /dev/dri, and systemd can apply the unit's restrictions.
podman run -d --pull never --name "$name-service" --network "$name" --systemd=always --privileged --hostname check \
  -v "$archive:/archive.tar.zst:ro" -v "$PWD/check.py:/check/check.py:ro" -v "$PWD/../../tools/fakecam:/check/fakecam:ro" \
  localhost/spywake-check-card > /dev/null
box() { podman exec -i "$name-service" "$@"; }
for _ in $(seq 40); do box systemctl show -p Version > /dev/null 2>&1 && break; sleep 0.25; done
box mkdir -p /root/new
box sh -c 'zstd -dqc /archive.tar.zst | tar -xf - -C /root/new --strip-components=1'
box /root/new/install.sh --yes --address 127.0.0.1 --port "$port" > /dev/null
# On the service's network, so that both use the same simulated camera.
podman run -d --pull never --name "$name-image" --network "container:$name-service" --device /dev/dri --group-add keep-groups \
  -e SPYWAKE_ADDRESS=127.0.0.1 -e SPYWAKE_PORT=$((port + 1)) -v "$name:/var/lib/spywake" "$release" > /dev/null
podman exec -d "$name-service" sh -c 'exec setpriv --reuid nobody --regid nogroup --clear-groups python3 /check/check.py cameras 1 > /tmp/cameras'
for _ in $(seq 40); do [[ $(box sh -c 'cat /tmp/cameras 2> /dev/null | wc -l') == 1 ]] && break; sleep 0.25; done
rtsp=$(box sed -n 's/.*"rtsp": \([0-9]*\).*/\1/p' /tmp/cameras)
try() { # container, port
  local token url="rtsp://127.0.0.1:$rtsp/cam/realmonitor?channel=1&subtype="
  for _ in $(seq 40); do podman exec "$1" spywake status > /dev/null 2>&1 && break; sleep 0.5; done
  token=$(podman exec "$1" spywake setup | sed 's/.*"payload":\({[^}]*}\).*/\1/' | box python3 /check/check.py pair "https://127.0.0.1:$2")
  printf fixture-secret | podman exec -i "$1" spywake camera add cam01 --main "${url}0" --sub "${url}1" --username fixture
  box python3 /check/check.py card "https://127.0.0.1:$2" "$token" || { podman logs "$1" 2>&1 | tail -8; box journalctl -u spywake -n 12 --no-pager -o cat; return 1; }
  # ONNX Runtime with its telemetry on keeps an ID in the home folder's .cache.
  if podman exec "$1" find / /var/lib/spywake -xdev \( -name DeveloperTools -o -name '.onnxruntime*' \) 2> /dev/null | grep .; then echo "Microsoft's telemetry left files"; return 1; fi
}
try "$name-service" "$port" > >(sed 's/^/service: /') 2>&1 &
service=$!
try "$name-image" $((port + 1)) > >(sed 's/^/image: /') 2>&1 &
wait "$service" || wrong "the service"
wait $! || wrong "the image"
pid=$(box systemctl show -p MainPID --value spywake)
echo "the service under its unit: $(box grep -E '^(CapEff|CapBnd|NoNewPrivs|Seccomp):' "/proc/$pid/status" | tr '\t\n' ' ;')"
for it in "$name-service" "$name-image"; do
  echo "in the data folder: $(podman exec "$it" sh -c 'cd /var/lib/spywake && ls -A . .cache | xargs')"
done
echo "$SECONDS s: passed"
