#!/bin/sh
# Installs, updates or uninstalls the Spywake server as a systemd service. Says what it will do and asks first.
# Safe to run again. Never deletes footage or the data folder.
set -eu

usage() {
    cat << 'TEXT'
usage: sudo ./install.sh [options]        install, or update what is installed
       sudo ./install.sh --uninstall      remove the program and the service; footage and data stay

  --address NAME   the name or IP address your browser and apps reach this machine at (default: its own IP address)
  --port PORT      1024 to 65535 (default 8765)
  --data FOLDER    settings, events and pictures (default /var/lib/spywake); chosen at the first install
  --footage FOLDER where recordings go (default: footage in the data folder); chosen at the first install, later in
                   the settings
  --yes            don't ask
TEXT
}
fail() { echo "install.sh: $*" >&2; exit 1; }
line() { echo "  - $*"; }

here=$(cd "$(dirname "$0")" && pwd)
program=/opt/spywake
command=/usr/local/bin/spywake
unit=/etc/systemd/system/spywake.service
conf=/etc/spywake/spywake.conf
account=spywake

address='' port='' data='' footage='' yes='' uninstall=''
while [ $# -gt 0 ]; do
    case $1 in
        --address | --port | --data | --footage)
            [ $# -ge 2 ] && [ -n "$2" ] || fail "$1 needs a value"
            case $1 in
                --address) address=$2 ;;
                --port) port=$2 ;;
                --data) data=$2 ;;
                --footage) footage=$2 ;;
            esac
            shift 2 ;;
        --yes) yes=1; shift ;;
        --uninstall) uninstall=1; shift ;;
        -h | --help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done

[ "$(id -u)" = 0 ] || fail "run it with sudo"
[ -d /run/systemd/system ] || fail "this system doesn't run systemd. The container image works without it, see README.md"

setting() { if [ -f "$conf" ]; then sed -n "s/^$1=//p" "$conf" | tail -1; fi; }
confirm() {
    [ -z "$yes" ] || return 0
    [ -t 0 ] || fail "nothing was changed. Run it in a terminal to be asked, or with --yes"
    printf 'Go ahead? [y/N] '
    read -r answer || answer=''
    case $answer in y | Y | yes) ;; *) echo "Nothing was changed."; exit 0 ;; esac
}
as_server() { setpriv --reuid "$account" --regid "$account" --clear-groups --inh-caps=-all --no-new-privs "$@"; }
empty() { [ -z "$(ls -A "$1")" ]; }
# Root must not follow a link that somebody put in a folder's place: looked at again right before each change.
real() { [ "$(readlink -m -- "$1")" = "$1" ] || fail "$1 is a link now, or below one. Put the folder itself back"; }
give() { # folder, then -R for all that is in it
    real "$1"
    chown -h ${2:+"$2"} "$account:$account" "$1"
}

if [ -n "$uninstall" ]; then
    data=$(setting SPYWAKE_DATA)
    if [ ! -e "$unit" ] && [ ! -e "$program" ] && [ ! -e "$command" ]; then
        echo "Spywake is not installed. Nothing was changed."
        exit 0
    fi
    kept=''
    if [ -n "$data" ] && [ -x "$program/spywake" ]; then
        kept=$(as_server "$program/spywake" --data-dir "$data" storage show 2> /dev/null | sed -n 's/^directory: //p') || true
    fi
    echo "This will:"
    line "stop the Spywake service and remove it"
    line "delete the program ($program) and the spywake command"
    echo "This stays:"
    line "recordings${kept:+, in $kept}, and any other footage folder"
    line "settings, events and pictures${data:+, in $data}"
    line "$conf and the $account account, so installing again carries on where this stops"
    confirm
    if [ -e "$unit" ]; then
        systemctl disable --now spywake.service || fail "the service didn't stop; nothing was deleted"
        rm -f "$unit"
        systemctl daemon-reload
    fi
    rm -rf "$program" "$program.new" "$program.old"
    rm -f "$command"
    echo "Spywake was removed. Its footage and data are where they were."
    exit 0
fi

# What is needed, checked before anything changes.
[ "$(uname -m)" = x86_64 ] || fail "this build is for x86-64 (Intel and AMD) machines; this one is $(uname -m)"
for tool in useradd setpriv getent readlink sed; do
    command -v "$tool" > /dev/null || fail "the $tool command is missing"
done
for file in spywake spywake-command spywake.service LICENSE THIRD-PARTY-NOTICES.txt lib; do
    [ -e "$here/$file" ] || fail "$file is missing beside install.sh. Unpack the whole archive and run it from there"
done
new=$("$here/spywake" --version 2>&1 | sed -n '1s/^spywake //p') || true
[ -n "$new" ] || fail "the program doesn't run on this system: $("$here/spywake" --version 2>&1 | head -1)"

installed=''
if [ -f "$conf" ]; then installed=1; fi
old=''
if [ -x "$program/spywake" ]; then old=$("$program/spywake" --version 2> /dev/null | sed -n '1s/^spywake //p') || true; fi

was=$(setting SPYWAKE_DATA)
# The real path: /var, /mnt and /home are links on some systems.
if [ -n "$data" ]; then data=$(readlink -m -- "$data"); else data=${was:-$(readlink -m /var/lib/spywake)}; fi
real "$data"
if [ -n "$was" ] && [ "$data" != "$was" ]; then fail "the data folder is $was already. It can't be moved yet"; fi
port=${port:-$(setting SPYWAKE_PORT)}
port=${port:-8765}
address=${address:-$(setting SPYWAKE_ADDRESS)}
if [ -z "$address" ] && command -v ip > /dev/null; then
    # The address this machine uses towards its router. Asking for the route sends nothing.
    address=$(ip -4 route get 192.0.2.1 2> /dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p' | head -1)
fi
[ -n "$address" ] || fail "this machine's address wasn't found. Give it with --address"
case $address in
    *[!A-Za-z0-9.:_-]*) fail "--address is a name or an IP address alone, like 192.168.1.10 or nvr.local" ;;
    *:*) fail "--address is a name or an IPv4 address without a port. IPv6 addresses don't work yet" ;;
esac
address=$(printf %s "$address" | tr '[:upper:]' '[:lower:]')
case $port in *[!0-9]* | ?????? | '') fail "--port is a number from 1024 to 65535" ;; esac
if [ "$port" -lt 1024 ] || [ "$port" -gt 65535 ]; then fail "--port is a number from 1024 to 65535"; fi

folder() { # option, path
    case $2 in
        /*/*) ;;
        *) fail "$1 needs a full path, at least two folders deep" ;;
    esac
    # shellcheck disable=SC1003
    case $2 in *[\"\'\\\$%\|\&]* | *[[:cntrl:]]*) fail "$1 can't have quotes, backslashes, \$, %, | or & in it" ;; esac
    case $2/ in
        /etc/* | /usr/* | /bin/* | /sbin/* | /dev/* | /proc/* | /sys/* | /run/* | /var/run/* | /boot/* | /tmp/* | /var/tmp/* | "$program"/*) fail "$1 can't be $2: that is one of the system's own folders, or is emptied by it" ;;
    esac
}
folder --data "$data"
case $data in *[[:space:]]*) fail "--data can't have spaces in it" ;; esac
data_state=new
if [ -e "$data" ]; then
    [ -d "$data" ] || fail "$data is not a folder"
    if [ -e "$data/config.db" ]; then data_state=used
    elif ! empty "$data"; then fail "$data has other files in it. Choose a new folder with --data"
    fi
fi

note=''
if [ -n "$footage" ] && [ -n "$installed" ] && [ "$data_state" = used ]; then
    note="Footage folders stay as they are: change them in the settings, under Storage."
    footage=''
fi
if [ -n "$footage" ]; then
    footage=$(readlink -m -- "$footage")
    folder --footage "$footage"
    if [ -e "$footage" ]; then
        [ -d "$footage" ] || fail "$footage is not a folder"
        # One a stopped install made already has the server's marker in it, and is the account's.
        if ! empty "$footage" && [ "$(stat -c %U "$footage")" != "$account" ]; then
            fail "$footage has other files in it. Choose a new folder in it, like $footage/spywake"
        fi
    elif [ ! -d "$(dirname "$footage")" ]; then
        fail "$(dirname "$footage") doesn't exist. Is the disk mounted?"
    fi
fi

if [ "$port" != "$(setting SPYWAKE_PORT)" ] && command -v ss > /dev/null && [ -n "$(ss -Hltn "sport = :$port")" ]; then
    fail "another program uses port $port. Choose another with --port"
fi

groups=''
for name in render video; do
    if getent group "$name" > /dev/null; then groups="$groups${groups:+ }$name"; fi
done
owner=''
if [ "$data_state" = used ]; then owner=$(stat -c %U "$data"); fi

if [ -n "$old" ]; then echo "Update Spywake from $old to $new. This will:"; else echo "Install Spywake $new. This will:"; fi
getent passwd "$account" > /dev/null || line "make the $account account, which can't sign in; the server runs under it"
line "put the program in $program and the spywake command in /usr/local/bin"
if [ "$data_state" = new ]; then line "keep settings, events and pictures in $data"
else line "use the settings, events and pictures already in $data"; fi
if [ -n "$owner" ] && [ "$owner" != "$account" ]; then line "give $data and everything in it to the $account account (it is ${owner}'s now)"; fi
if [ -n "$footage" ]; then line "record to $footage ($(df -Ph "$(if [ -d "$footage" ]; then echo "$footage"; else dirname "$footage"; fi)" | awk 'NR == 2 { print $4 " free on " $6 }'))"
elif [ "$data_state" = new ]; then line "record to $data/footage"; fi
if systemctl is-active -q spywake.service; then line "restart the service: recording stops for a few seconds"
else line "start the service now and whenever this machine starts"; fi
line "serve it at https://$address:$port"
if [ -n "$note" ]; then echo "$note"; fi
confirm

# A run that was stopped halfway: the program that was moved aside comes back.
if [ ! -e "$program" ] && [ -e "$program.old" ]; then mv "$program.old" "$program"; fi
rm -rf "$program.new" "$program.old"

if ! getent passwd "$account" > /dev/null; then
    nologin=$(command -v nologin || echo /bin/false)
    useradd --system --user-group --home-dir "$data" --no-create-home --shell "$nologin" "$account"
fi

real "$data"
if [ ! -d "$data" ]; then install -d -m 700 "$data"; fi
if [ "$(stat -c %U "$data")" != "$account" ]; then give "$data" -R; fi
# As the account, which can change only its own.
as_server chmod 700 "$data" || fail "the $account account can't reach $data: a folder above it is closed to other accounts"
if [ -n "$footage" ]; then
    if [ ! -d "$footage" ]; then mkdir "$footage"; fi
    # A disk without owners refuses to change one, also to what it is already.
    if empty "$footage" && [ "$(stat -c %U "$footage")" != "$account" ]; then
        give "$footage" || fail "$footage can't be given to the $account account. A disk without owners (exFAT, NTFS, a network share) must be mounted for it: uid=$(id -u "$account"),gid=$(id -g "$account")"
        as_server chmod 700 "$footage" || true
    fi
    as_server test -w "$footage" || fail "the $account account can't write to $footage: a folder above it is closed to other accounts, or the disk is read-only"
fi

install -d -m 755 "$program.new" "$program.new/lib"
cp -R "$here/lib/." "$program.new/lib/"
cp "$here/spywake" "$here/LICENSE" "$here/THIRD-PARTY-NOTICES.txt" "$program.new/"
chown -R root:root "$program.new"
chmod -R u=rwX,go=rX "$program.new"
chmod 755 "$program.new/spywake"

if [ -n "$footage" ]; then
    # The first settings. Later ones are changed in the web client and the apps.
    file=$(mktemp)
    printf '[server]\nfootage = "%s"\nindex = "%s/index.db"\n' "$footage" "$data" > "$file"
    chown "$account" "$file"
    if ! as_server "$program.new/spywake" --data-dir "$data" config import "$file" \
        || ! as_server "$program.new/spywake" --data-dir "$data" init-volume; then
        rm -f "$file"
        # What this run made in a new data folder, so the next one starts afresh.
        if [ "$data_state" = new ]; then
            (cd "$data" && rm -f config.db config.db-wal config.db-shm service.lock && { rmdir secrets 2> /dev/null || true; })
        fi
        fail "$footage couldn't be set up for footage. The service was not changed"
    fi
    rm -f "$file"
elif [ -z "$installed" ] && [ "$data_state" = used ]; then
    # A first run that was cut off after it chose a footage folder and before it set the folder up. Anything else has
    # its folder set up already, or isn't changed by this.
    as_server "$program.new/spywake" --data-dir "$data" init-volume 2> /dev/null || true
fi

# Also when it isn't running: one that keeps failing is started again by systemd at any moment.
if [ -e "$unit" ]; then systemctl stop spywake.service || true; fi
if [ -e "$program" ]; then mv "$program" "$program.old"; fi
mv "$program.new" "$program"
rm -rf "$program.old"
install -d -m 755 /usr/local/bin /etc/spywake
install -m 755 -o root -g root "$here/spywake-command" "$command"
cat > "$conf.new" << TEXT
# Written by Spywake's install.sh. After a change: sudo systemctl restart spywake
SPYWAKE_DATA=$data
SPYWAKE_ADDRESS=$address
SPYWAKE_PORT=$port
TEXT
chmod 644 "$conf.new"
mv "$conf.new" "$conf"
sed -e "s|@DATA@|$data|" -e "s|@GROUPS@|$groups|" "$here/spywake.service" > "$unit.new"
chmod 644 "$unit.new"
mv "$unit.new" "$unit"
if command -v restorecon > /dev/null; then restorecon -RF "$program" "$command" "$conf" "$unit" || true; fi
systemctl daemon-reload
systemctl enable -q spywake.service
systemctl restart spywake.service

tries=0
until "$command" status > /dev/null 2>&1; do
    tries=$((tries + 1))
    if [ "$tries" -gt 60 ]; then
        journalctl -u spywake.service -n 15 --no-pager -o cat >&2 || true
        fail "the service doesn't answer. Its last messages are above, all of them in: journalctl -u spywake"
    fi
    sleep 0.5
done

echo
echo "Spywake $new is running at https://$address:$port"
# The first invitation. A server that somebody signed in to already gives none.
if pairing=$("$command" setup 2> /dev/null); then
    part() { printf '%s\n' "$pairing" | sed -n "$1"; }
    echo
    echo "Pair with Spywake Server"
    echo "Open the address and use the code there, or use the invitation in the Spywake app, within 5 minutes. Keep it private."
    echo "  Certificate fingerprint: $(part 's/.*"certificate_sha256":"\([^"]*\)".*/\1/p')"
    echo "  Invitation code: $(part 's/.*"code":"\([^"]*\)".*/\1/p')"
    echo "  Invitation: $(part 's/.*"payload":\({[^}]*}\).*/\1/p')"
fi
echo "To sign in later, open the link that this prints: spywake sign-in-link"
if command -v firewall-cmd > /dev/null && firewall-cmd -q --state 2> /dev/null; then
    if ! firewall-cmd -q --query-port="$port/tcp" 2> /dev/null; then
        echo "This machine's firewall keeps other devices out until you open the port:"
        echo "  sudo firewall-cmd --permanent --add-port=$port/tcp && sudo firewall-cmd --reload"
    fi
elif command -v ufw > /dev/null && ufw status 2> /dev/null | grep -q '^Status: active'; then
    if ! ufw status | grep -q "^$port"; then
        echo "This machine's firewall keeps other devices out until you open the port:"
        echo "  sudo ufw allow $port/tcp"
    fi
fi
