#!/bin/bash
# Tries install.sh in a container that runs systemd, with two simulated cameras: install, record, update, uninstall,
# install again. Needs podman; takes about a minute once its image exists.
#   packaging/linux/check-install.sh ARCHIVE.tar.zst [debian|almalinux8]
set -euo pipefail
archive=$(readlink -f "${1:?the .tar.zst from build.sh}") system=${2:-debian}
cd "$(dirname "$0")"
name=spywake-check-$system-$$ image=localhost/spywake-check-$system
port=18770
case $system in
  debian) base=docker.io/library/debian:trixie
    packages='apt-get update -q && apt-get install -y -q --no-install-recommends systemd systemd-sysv dbus iproute2 sudo zstd python3 ffmpeg kmod' ;;
  almalinux8) base=docker.io/library/almalinux:8
    # The oldest glibc there is a build for. No ffmpeg there: its cameras' video comes from the debian image.
    packages='dnf install -y -q systemd iproute sudo zstd python39' ;;
  *) echo "unknown system $system" >&2; exit 2 ;;
esac
podman build -q -t "$image" - > /dev/null << END
FROM $base
RUN $packages
RUN systemctl mask -- systemd-udevd.service systemd-logind.service getty.target console-getty.service || true
CMD ["/sbin/init"]
END
clean() { podman rm -f -t 1 -v "$name" "$name-camera" > /dev/null 2>&1 || true; podman network rm "$name" > /dev/null 2>&1 || true; }
trap clean EXIT
# A network of its own: the search for cameras below reaches the simulated one and nothing real.
podman network create "$name" > /dev/null
# Privileged, so that systemd can apply all of the unit's restrictions; under rootless podman that is still only this
# account's own rights.
# A new server downloads its detector model by itself; not at every check (check-card.sh does).
podman run -d --pull never --name "$name" --network "$name" --add-host models.spywake.com:127.0.0.1 --systemd=always --privileged --hostname check \
  -v "$archive:/archive.tar.zst:ro" -v "$PWD/check.py:/check/check.py:ro" -v "$PWD/../../tools/fakecam:/check/fakecam:ro" \
  --tmpfs /mnt/disk "$image" > /dev/null
box() { podman exec -i "$name" "$@"; }
step() { echo "$((SECONDS)) s: $*"; }
wrong() { echo "FAILED: $*" >&2; box journalctl -u spywake -n 20 --no-pager >&2 || true; exit 1; }
for _ in $(seq 40); do box systemctl show -p Version > /dev/null 2>&1 && break; sleep 0.25; done
box mkdir -p /root/new
box sh -c 'zstd -dc /archive.tar.zst | tar -xf - -C /root/new --strip-components=1'
install=(/root/new/install.sh --yes --port "$port" --address 127.0.0.1 --footage /mnt/disk/footage)
footage() { box sh -c 'find /mnt/disk/footage -name "*.mp4" | wc -l'; }

step "without a terminal or --yes nothing changes"
if box /root/new/install.sh < /dev/null; then wrong "it installed without asking"; fi
box test ! -e /opt/spywake -a ! -e /etc/spywake || wrong "it changed something without asking"

step "what it refuses, before it changes anything"
refuses() { # words of the message, options...
  local words=$1 out
  shift
  if out=$(box /root/new/install.sh --yes "$@" 2>&1); then wrong "it took $*"; fi
  [[ $out == *"$words"* ]] || wrong "$* gave: $out"
}
box sh -c 'mkdir -p /srv/used /mnt/disk/used && touch /srv/used/file /mnt/disk/used/file && ln -s /etc /srv/link'
refuses "1024 to 65535" --port 80
refuses "other files" --data /srv/used
refuses "other files" --footage /mnt/disk/used
refuses "Is the disk mounted" --footage /mnt/gone/footage
refuses "system's own" --footage /srv/link/footage
refuses "two folders deep" --data /data
refuses "system's own" --data /run/spywake
refuses "system's own" --data /boot/spywake
refuses "can't have" --data '/srv/a|b'
refuses "a name or an IP address" --address https://nvr.local
refuses "IPv6 addresses don't work" --address fd00::10
box test ! -e /opt/spywake -a ! -e /etc/spywake || wrong "a refusal changed something"

step "install"
said=$(box "${install[@]}")
grep -v '^  Invitation' <<< "$said"
[[ $(box systemctl show -p User --value spywake) == spywake ]] || wrong "not its own account"
pid=$(box systemctl show -p MainPID --value spywake)
[[ $(box stat -c %U "/proc/$pid") == spywake ]] || wrong "the server runs as another account"
box grep -q '^CapEff:.0000000000000000$' "/proc/$pid/status" || wrong "the server has capabilities"
box stat -c '%n %U %a' /var/lib/spywake /mnt/disk/footage

if [[ $system != debian ]]; then
  box spywake storage show
  box "${install[@]}" > /dev/null
  box /root/new/install.sh --uninstall --yes
  box test -e /var/lib/spywake/config.db || wrong "the data is gone"
  step "passed on $system (no cameras there)"
  exit 0
fi

step "sign-in, cameras, recording, live view"
token=$(sed -n 's/^  Invitation: //p' <<< "$said" | box python3 /check/check.py pair "https://127.0.0.1:$port")
podman exec -d "$name" sh -c 'exec setpriv --reuid nobody --regid nogroup --clear-groups python3 /check/check.py cameras 2 > /tmp/cameras'
for _ in $(seq 40); do [[ $(box sh -c 'cat /tmp/cameras 2> /dev/null | wc -l') == 2 ]] && break; sleep 0.25; done
n=0
for rtsp in $(box sed -n 's/.*"rtsp": \([0-9]*\).*/\1/p' /tmp/cameras); do
  n=$((n + 1))
  url="rtsp://127.0.0.1:$rtsp/cam/realmonitor?channel=1&subtype="
  printf fixture-secret | box spywake camera add "cam0$n" --main "${url}0" --sub "${url}1" --username fixture
done
box python3 /check/check.py works "https://127.0.0.1:$port" "$token" 2
podman run -d --init --pull never --name "$name-camera" --network "$name" --security-opt label=disable \
  -v "$PWD/check.py:/check/check.py:ro" "$image" python3 /check/check.py answer > /dev/null
sleep 1
box python3 /check/check.py finds "https://127.0.0.1:$port" "$token"
before=$(footage)
((before >= 4)) || wrong "only $before recordings"

step "update: the same command again"
box "${install[@]}"
box python3 /check/check.py works "https://127.0.0.1:$port" "$token" 2
[[ $(box spywake camera list | xargs) == "cam01 cam02" ]] || wrong "the cameras are gone"
updated=$(footage)
((updated > before)) || wrong "it doesn't record after the update ($before, then $updated)"

step "another port, after an update that was cut off halfway, with systemd trying to start the service again and again"
box systemctl stop spywake
box mv /opt/spywake /opt/spywake.old
box systemctl start spywake 2> /dev/null || true
sleep 0.5
[[ $(box systemctl show -p SubState --value spywake) == auto-restart ]] || wrong "the service isn't waiting to be started again"
refuses "data folder is" --data /srv/other
port=$((port + 1))
box /root/new/install.sh --yes --port "$port" > /dev/null
box python3 /check/check.py works "https://127.0.0.1:$port" "$token" 2
box test ! -e /opt/spywake.old || wrong "the old program stayed"

step "the spywake command as an ordinary account"
box sh -c 'useradd person && echo "person ALL=(ALL) NOPASSWD: ALL" > /etc/sudoers.d/person'
[[ $(podman exec -i --user person "$name" spywake camera list | xargs) == "cam01 cam02" ]] || wrong "it needs root"

step "uninstall, twice"
kept=$(footage)
box /root/new/install.sh --uninstall --yes
box /root/new/install.sh --uninstall --yes
[[ $(footage) == "$kept" ]] || wrong "footage changed: $kept, then $(footage)"
box test -e /var/lib/spywake/config.db || wrong "the data is gone"
box test ! -e /opt/spywake -a ! -e /etc/systemd/system/spywake.service -a ! -e /usr/local/bin/spywake || wrong "something stayed"

step "install again: it carries on"
box /root/new/install.sh --yes
box python3 /check/check.py works "https://127.0.0.1:$port" "$token" 2

step "the data folder gone, footage that can't be set up, then again"
box /root/new/install.sh --uninstall --yes > /dev/null
box sh -c 'rm -rf /var/lib/spywake && ln -s /srv/used /var/lib/spywake'
if out=$(box "${install[@]}" 2>&1); then wrong "it followed a link in the data folder's place"; fi
[[ $out == *"is a link now"* && $(box stat -c '%U %a' /srv/used) == "root 755" ]] || wrong "a link: $out"
box rm /var/lib/spywake
box sh -c 'install -d -o spywake /mnt/disk/second && touch /mnt/disk/second/.sw-volume && chmod 000 /mnt/disk/second/.sw-volume'
second=(/root/new/install.sh --yes --footage /mnt/disk/second)
if out=$(box "${second[@]}" 2>&1); then wrong "it set up a footage folder it can't"; fi
[[ $out == *"couldn't be set up"* ]] || wrong "$out"
left=$(box ls -A /var/lib/spywake)
[[ -z $left ]] || wrong "the failed run left $left"
box rm -f /mnt/disk/second/.sw-volume
box "${second[@]}" > /dev/null
[[ $(box spywake storage show) == *"directory: /mnt/disk/second"* ]] || wrong "footage isn't in the folder given"
box systemd-analyze security --no-pager spywake 2> /dev/null | tail -1 || true
step "passed"
