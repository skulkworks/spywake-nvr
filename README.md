# Spywake

Spywake records your network cameras on your own computer. The server takes the video of each camera as it arrives and writes it to disk without encoding it again. It looks for people, vehicles and animals on the same computer, keeps what it finds as events, and serves a web client to watch live and recorded video, search events and change settings.

This repository holds the server, the web client, the Mac menu bar app Spywake Server that runs the server, and what makes the Linux package. The Mac, iPhone and iPad apps for watching are separate programs, and their code isn't here.

## What it runs on

- **Mac:** Apple Silicon with macOS 26 or later.
- **Linux:** 64-bit Intel or AMD with systemd, or as a container. [Download the newest version](https://updates.skulkworks.dev/spywake-linux/spywake-linux-x86_64.tar.zst); [docs/linux.md](docs/linux.md) says how to install it and what has been tested. The container image isn't a download yet: the scripts in `packaging/linux` build it.
- **Cameras:** H.264 or H.265 over RTSP. The server finds cameras that speak ONVIF on your network, and others can be added by their address.

## Install on a Mac

Download [Spywake Server](https://updates.skulkworks.dev/spywake-server/Spywake-Server.dmg), open the disk image and drag the app to Applications. When you open it, it sets up the server and shows how to sign in with a browser. The app looks for updates once a day unless you turn that off in its settings.

## What the server asks for outside your network

Recording, detecting and the web client all run on your computer. The server does contact these addresses of ours:

- `models.spywake.com` for the models that detect, search and enhance. Each file is checked against a checksum in this repository.
- `names.spywake.com` for a free address under `spywake.me` with a certificate that browsers trust, and for alerts to the iPhone, iPad and Mac apps. You can go on without either.
- A relay, when watching from away is turned on. The video goes through it encrypted from the server to the app.

The code of the names service and of the relay isn't in this repository. What you set up yourself, such as email, MQTT or online storage for backups, is contacted too.

## Build it

You need Rust 1.100 or later, Node 24 and pnpm (the version is in `web/package.json`). On a Mac you need Xcode too.

```sh
pnpm --dir web install --frozen-lockfile
pnpm --dir web build:release
cargo build --release --locked -p sw-server --features web-ui
```

The program is `target/release/spywake`. Start it with a data folder of its own, and ask it for the first invitation from another terminal:

```sh
target/release/spywake --data-dir "$HOME/spywake-data" run
target/release/spywake --data-dir "$HOME/spywake-data" setup
```

Then open the address it prints and choose "Use an invitation code". [crates/sw-server/README.md](crates/sw-server/README.md) has the other commands.

**The Mac app.** It needs [XcodeGen](https://github.com/yonaskolb/XcodeGen) as well. The build compiles the web client and the server itself, without the network, so fetch their packages first. Without a Developer ID certificate, sign it for your own Mac only:

```sh
pnpm --dir web install --frozen-lockfile && cargo fetch --locked
apps/mac-server/generate.sh
xcodebuild -project apps/mac-server/SpywakeServer.xcodeproj -scheme SpywakeServer -configuration Release \
  -derivedDataPath local/build/mac-server CODE_SIGN_IDENTITY=- ENABLE_HARDENED_RUNTIME=NO build
```

To sign with your own team, put `DEVELOPMENT_TEAM = …` into `apps/mac-server/Config/Team.xcconfig`, which git ignores, and leave out the last two settings. A copy you built yourself still looks for updates at our address, which is `SUFeedURL` in `apps/mac-server/project.yml`.

**The Linux package.** `packaging/linux/build.sh` makes the archive and the container image on an x86-64 machine with Podman or Docker.

## Documentation

| | |
| --- | --- |
| [docs/linux.md](docs/linux.md) | Installing and running the server on Linux |
| [docs/mqtt.md](docs/mqtt.md) | Alerts over MQTT, and Home Assistant |
| [docs/keys.md](docs/keys.md) | The keys of the web client |
| [docs/api.md](docs/api.md) | The server's API |
| [docs/release.md](docs/release.md) | Versions, updates and where they come from |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Reporting a problem, and code from others |
| [SECURITY.md](SECURITY.md) | Reporting a weakness |

## Licence

Copyright (C) 2026 Trilby Media. Spywake is under the GNU Affero General Public License, version 3 only: see [LICENSE](LICENSE). If you change the server and let others use it over a network, the licence asks you to offer them your source. The address that Settings and the Mac app show is in `web/src/ui/source.ts` and `apps/mac-server/SpywakeServer/ServerAppDelegate.swift`.

Software by others keeps its own licence. `tools/licences.py` checks each library, font and picture against `tools/licences.toml`, and every release comes with their notices.

**The name and the logo aren't covered.** The licence is for the code. It gives no right to the name Spywake, or to the ship and the other artwork in `brand/` as a mark for something else. If you hand out a changed version, give it a name and a logo of its own. You may say that it is based on Spywake.
