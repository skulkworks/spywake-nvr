# Versions and updates of Spywake Server for Mac

People download a notarized disk image, and the app finds later versions by itself with [Sparkle](https://sparkle-project.org). Releases are built, signed and published by us from this repository, with scripts that need our signing keys and aren't in it.

## Where things are

| What | Where |
|---|---|
| The newest version | `https://updates.skulkworks.dev/spywake-server/Spywake-Server.dmg` |
| Each version | `https://updates.skulkworks.dev/spywake-server/Spywake-Server-<version>-<build>.dmg`, never changed once published |
| The list the app reads | `https://updates.skulkworks.dev/spywake-server/appcast.xml` |
| What is new in each version | `apps/mac-server/ServerRelease/changelog` |

A version has a number, such as 0.9.4, and a build number that goes up with every release. The number is in `apps/mac-server/project.yml` and in the `Cargo.toml` of `sw-server` and `sw-serve`, and the build number in `project.yml`.

## What an update does

The app looks once a day, unless **Settings > Check for Updates Automatically** is off, and with **Check for Updates…**. It asks our download address for the list and sends its own version with it, nothing else about the person or the cameras. An update is only installed when it is signed with the key whose public half is in the app (`SUPublicEDKey`). When somebody installs an update, the app is replaced and opened again. The server is a separate program that goes on running meanwhile, so the new app restarts it: recording stops for a few seconds.

An app that is opened from the disk image asks to be dragged to Applications first, as the server would otherwise be set up at a place that goes away.

The notices of software by others are made for each release (`packaging/linux/notices.py`) and open from **About Spywake Server…**.

## Models

The server downloads its models from `models.spywake.com`. `crates/sw-server/src/model_pull/catalogue.toml` lists each with its size and checksum, and a file that doesn't match is refused. [tools/models/README.md](../tools/models/README.md) says how they are made.
