#!/bin/sh
set -eu
if [ "$(id -u)" != 0 ] || [ "$#" != 2 ]; then
    echo "usage: sudo install.sh RELEASE_BINARY SERVICE_ACCOUNT" >&2
    exit 2
fi
binary=$1
account=$2
id "$account" >/dev/null
[ "$(id -u "$account")" != 0 ] || { echo "choose an unprivileged service account" >&2; exit 2; }
[ -x "$binary" ] || { echo "release binary missing" >&2; exit 2; }
base=$(cd "$(dirname "$0")" && pwd)
dest='/Library/LaunchDaemons/org.spywake.recorder.plist'
state='/Library/Application Support/Spywake'
install -d -m 0755 /usr/local/libexec
install -m 0755 -o root -g wheel "$binary" /usr/local/libexec/spywake
install -d -m 0700 -o "$account" -g "$(id -gn "$account")" "$state"
tmp=$(mktemp /Library/LaunchDaemons/.sw-install.XXXXXX)
trap 'rm -f "$tmp"' EXIT
cp "$base/org.spywake.recorder.plist" "$tmp"
/usr/bin/plutil -replace UserName -string "$account" "$tmp"
/usr/bin/plutil -lint "$tmp"
chown root:wheel "$tmp"
chmod 0644 "$tmp"
mv -f "$tmp" "$dest"
if launchctl print system/org.spywake.recorder >/dev/null 2>&1; then
    launchctl bootout system/org.spywake.recorder
fi
touch "$state/recorder.log"
chown "$account" "$state/recorder.log"
chmod 0600 "$state/recorder.log"
launchctl bootstrap system "$dest"
