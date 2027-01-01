# Spywake Server on Linux

The server records your cameras, serves the web client and the Mac, iPhone and iPad apps, and looks for people, cars and animals. It is one program with two libraries beside it. Install it as a service, or run it as a container.

## What you need

- A 64-bit Intel or AMD computer (x86-64).
- For the service: a distribution with systemd and glibc 2.28 or later. That is Debian 10, Ubuntu 18.10, Fedora 29, RHEL 8 and anything newer. For the container: Docker or Podman, on any distribution.
- Disk space for footage. A camera that sends 4 Mbit/s fills about 43 GB a day.

A graphics card isn't required. With one, decoding video and detecting cost the processor much less. Without one, the processor does both. The server then can't look at every camera as often as it would like, so it looks first where something moves, and Settings > Detection says that detection is slowed down.

How far that goes, measured with five cameras (sub streams of 640×360) and the default model on threads of a Ryzen 9 5900XT, with somebody or something passing one camera every two or three minutes:

| Threads | Processor in use, all the time | What it named |
| --- | --- | --- |
| 4 | 2 cores | All 10 visits of people, cars and deer |
| 2 | 1 core | All 10. Somebody who passes in a few seconds can be missed. |

Results come up to 1.5 seconds late. With more cameras, or movement in front of several at once, each gets fewer looks, and more visits are recorded as movement without a name. A slower processor manages less. A small graphics card, the RX 6500 XT, looks about ten times as often as 4 threads.

| Graphics | State |
| --- | --- |
| AMD | Tested with a Radeon RX 6800 and an RX 6500 XT. |
| Intel | Should work. Not tested. |
| NVIDIA | Detecting should work with NVIDIA's own driver. Video is decoded on the processor. Not tested. |

The server uses two system libraries for the card, and starts without them too:

| | Debian and Ubuntu | Fedora | Arch |
| --- | --- | --- | --- |
| Decoding (VA-API), AMD | `libva2 libva-drm2 mesa-va-drivers` | `libva`, and `sudo dnf swap mesa-va-drivers mesa-va-drivers-freeworld` with RPM Fusion turned on: Fedora's own has no H.264 or H.265 | `libva mesa` |
| Decoding (VA-API), Intel | `libva2 libva-drm2 intel-media-va-driver` | `libva intel-media-driver`, the second from RPM Fusion's nonfree part | `libva intel-media-driver` |
| Detecting (Vulkan), AMD and Intel | `libvulkan1 mesa-vulkan-drivers` | `vulkan-loader mesa-vulkan-drivers` | `vulkan-icd-loader`, and `vulkan-radeon` or `vulkan-intel` |

A computer with a desktop usually has them already. The container image has them inside.

With several cards, `SPYWAKE_RENDER_NODE` names the one that decodes video, for example `/dev/dri/renderD129`; `none` leaves decoding to the processor. For the service, run `sudo systemctl edit spywake` and add the lines `[Service]` and `Environment=SPYWAKE_RENDER_NODE=/dev/dri/renderD129`, then restart it. For the container, add `-e SPYWAKE_RENDER_NODE=/dev/dri/renderD129`.

## Install it as a service

Download the archive, unpack it and run the installer in it. It says what it will do and asks before it does it. VERSION is the number in the name of the folder that unpacking makes.

```sh
curl -fLO https://updates.skulkworks.dev/spywake-linux/spywake-linux-x86_64.tar.zst
curl -fLO https://updates.skulkworks.dev/spywake-linux/spywake-linux-x86_64.tar.zst.sha256
sha256sum -c spywake-linux-x86_64.tar.zst.sha256
zstd -dc spywake-linux-x86_64.tar.zst | tar -xf -
cd spywake-VERSION-linux-x86_64
sudo ./install.sh
```

Those addresses always have the newest version. Each version also stays at an address of its own, such as `https://updates.skulkworks.dev/spywake-linux/spywake-0.9.5-linux-x86_64.tar.zst`.

If `zstd` isn't found, install the package of that name first.

It takes these options:

| Option | What it sets | Without it |
| --- | --- | --- |
| `--address NAME` | The name or IPv4 address your browser and apps reach this computer at | Its IP address on your network |
| `--port PORT` | The port, from 1024 to 65535 | 8765 |
| `--data FOLDER` | Where settings, events and pictures go | `/var/lib/spywake` |
| `--footage FOLDER` | Where recordings go | `footage` in the data folder |
| `--yes` | Doesn't ask | It asks |

For example, with footage on a second disk that is mounted at `/mnt/footage`:

```sh
sudo ./install.sh --address nvr.local --footage /mnt/footage/spywake
```

Give a new folder on the disk, not the disk's top folder. Mount the disk in `/etc/fstab`, so it is there after a restart. If it isn't, the server keeps running, shows the cameras live and says the folder is missing. It never records into the empty mount folder. Recording goes on within seconds of the disk coming back.

Your browser and apps must use the address you gave. Reserve it for this computer in your router, because an address that changes locks them out until you run the installer again with the new one.

### Sign in the first time

The installer ends with an address, a certificate fingerprint and an invitation that works once, for five minutes. Open the address in a browser, choose "Use an invitation code" and enter the code. In the Spywake app, use the whole invitation.

The browser warns about the certificate, because the server made its own. Compare the fingerprint in the browser's certificate details with the one the installer printed, then go on.

If the five minutes are over, `spywake setup` prints a new invitation until somebody has signed in, and `spywake invite` after that. `spywake sign-in-link` prints a link that signs your browser in. The link works for one minute.

### Open the firewall

Other devices need TCP port 8765, or the one you chose. The installer prints the command for firewalld and ufw when one of them is on. It doesn't change the firewall itself.

### Commands

`spywake` runs the server's commands with the right data folder and account, and asks for your password with `sudo`:

```sh
spywake status            # what the server is doing, as JSON
spywake storage show      # the footage folder and the space in use
spywake camera list
spywake --help
```

The service itself is managed with systemd:

```sh
systemctl status spywake
sudo systemctl restart spywake
journalctl -u spywake -f
```

A command that reads a file, like `spywake config import FILE`, reads it as the `spywake` account, so put the file where that account can read it, like `/tmp`.

### Update

The server doesn't look for new versions on Linux yet. Download the archive again as above, unpack it and run its `install.sh`, without options. Your settings, cameras, address, port and footage stay. Recording stops for a few seconds.

To change the address or the port, run `install.sh` again with only that option. Change footage folders in the settings, under Storage. A folder on another disk must belong to the `spywake` account: `sudo install -d -m 700 -o spywake -g spywake /mnt/disk/spywake`.

### Uninstall

```sh
sudo ./install.sh --uninstall
```

This stops the service and removes the program and the `spywake` command. It never deletes recordings, settings, events or pictures: it prints where they are. Installing again carries on with them. To remove those too, delete the folders yourself, then `/etc/spywake`, then the account with `sudo userdel spywake`.

### What it puts where

| Path | What |
| --- | --- |
| `/opt/spywake` | The program, its licence, its libraries in `lib/`, and the licences of what it includes |
| `/usr/local/bin/spywake` | The `spywake` command |
| `/etc/spywake/spywake.conf` | The data folder, address and port |
| `/etc/systemd/system/spywake.service` | The service. Every update replaces it: make changes with `sudo systemctl edit spywake` |
| `/var/lib/spywake` | Settings, passwords of cameras, events, pictures and, unless you chose another folder, footage |

The server runs under its own account, `spywake`, which can't sign in. systemd keeps it from changing the system, from other devices than the graphics card, and from gaining more rights. It may write wherever the `spywake` account may, so that you can add footage folders on other disks.

The data folder can't be moved yet, because the server remembers the full path of its footage index. Choose it at the first install.

## Run it as a container

There is no image to download yet. `packaging/linux/build.sh` in the [source code](https://github.com/skulkworks/spywake-nvr) makes it, and the archive, on an x86-64 computer with Podman or Docker. VERSION below is the version it printed.

Load the image and start it with Docker. With Podman as root, write `podman` for `docker`.

```sh
gunzip -c spywake-VERSION-image.tar.gz | docker load
sudo mkdir -p /mnt/footage/spywake
docker run -d --name spywake --restart unless-stopped --stop-timeout 30 --pull never \
  --network host \
  --device /dev/dri \
  -e SPYWAKE_ADDRESS=192.168.1.10 \
  -e TZ=Europe/London \
  -v spywake-data:/var/lib/spywake \
  -v /mnt/footage/spywake:/var/lib/spywake/footage:Z \
  localhost/spywake:VERSION
docker exec spywake spywake setup
```

With Podman under your own account, make the folder yourself, and pass on your groups so that the server may use the card:

```sh
gunzip -c spywake-VERSION-image.tar.gz | podman load
mkdir -p ~/spywake-footage
podman run -d --name spywake --restart unless-stopped --stop-timeout 30 --pull never \
  --network host \
  --device /dev/dri --group-add keep-groups \
  -e SPYWAKE_ADDRESS=192.168.1.10 \
  -e TZ=Europe/London \
  -v spywake-data:/var/lib/spywake \
  -v ~/spywake-footage:/var/lib/spywake/footage:Z \
  localhost/spywake:VERSION
podman exec spywake spywake setup
```

The last command prints the certificate fingerprint and the first invitation, which works for five minutes. Open `https://192.168.1.10:8765` and enter its `code`.

| Part | Why |
| --- | --- |
| `--network host` | Finding cameras uses messages that reach only the computer's own network. Without it, publish the port (`-p 8765:8765`) and add cameras by their address. |
| `--device /dev/dri` | The graphics card. Leave it out on a computer without one: Docker refuses to start otherwise. |
| `SPYWAKE_ADDRESS` | The name or IPv4 address your browser and apps use. Required. |
| `SPYWAKE_PORT` | Another port than 8765, from 1024 to 65535. With `-p`, use the same number on both sides. |
| `TZ` | Your time zone, for schedules and the times in notifications. Without it the server uses UTC. |
| `/var/lib/spywake` | Settings, events and pictures. Keep this volume. |
| `/var/lib/spywake/footage` | Recordings. A folder on a disk with room, new or empty the first time. `:Z` lets the container in on systems with SELinux, like Fedora, and does nothing on others. |

Commands work as they do for the service, inside the container: `docker exec spywake spywake status`. `compose.yaml` in `packaging/linux/container` has the same settings for Compose.

With Docker or Podman running as root, the server runs under an account of its own in the container, number 999, and an empty footage folder is given to it at the first start. When Docker or Podman runs under your own account, so does the server, and the files belong to you. Your account must be able to use the card: `ls -l /dev/dri/renderD128` shows its group.

To choose the account yourself, add `--user 1000:1000`. The data and footage folders must then be folders on the computer that belong to that account, the data folder with mode 700 (`-v /srv/spywake:/var/lib/spywake:Z`), because a new volume belongs to number 999. Add `--group-add` with the number of the card's group.

To update, load the new image, stop and remove the container, and start it again with the new version's number:

```sh
docker stop -t 30 spywake
docker rm spywake
```

The volumes stay. `docker volume rm spywake-data` deletes the settings and events, and nothing brings those back.

## When something is wrong

- **The service doesn't start.** `journalctl -u spywake -n 50` has its last messages.
- **"data and credential directories must be owner-only (0700)".** The data folder belongs to another account or others can read it: `sudo chown spywake:spywake /var/lib/spywake && sudo chmod 700 /var/lib/spywake`.
- **The browser can't reach it from another device.** Check the firewall, and that the address is the one you gave the installer.
- **No cameras are found.** They must be on the same network as the server, not behind another router or on a separate guest network. You can always add one by its address.
- **It doesn't use the graphics card.** Check that `/dev/dri/renderD128` exists and that the libraries in the table above are installed.

## Licence and source code

Spywake Server is under the GNU Affero General Public License, version 3 only: see `LICENSE` in the archive. The source code of each version is at [github.com/skulkworks/spywake-nvr](https://github.com/skulkworks/spywake-nvr). Software by others that it includes is listed in `THIRD-PARTY-NOTICES.txt` and in `lib/`.
