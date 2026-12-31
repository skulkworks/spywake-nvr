# Running the server

Build from the workspace root with `nice -n 15 cargo build --locked --release -p sw-server`. The executable is `target/release/spywake`. The server has no runtime dependency on FFmpeg, MediaMTX or an Apple media framework.

To serve the web application, build its shipped version first and embed that: `pnpm --dir web install --offline --frozen-lockfile`, `nice -n 15 pnpm --dir web build:release`, then `nice -n 15 cargo build --locked --release -p sw-server --features web-ui`, which embeds `web/dist-release` when `SW_WEB_DIST` is unset (and stops if it has not been built). `web/dist-release` has none of the browser specs' probes on `window`; `pnpm --dir web build` writes the test build to `web/dist`, which has them and is only for the fixture server the specs run.

## First run

Choose an owner-only data directory for the configuration database and secret files. The CLI creates it with mode 0700. Pass the same absolute `--data-dir` to each command. With no configuration, `run` creates an internal footage directory and index under this directory and listens at `127.0.0.1:8765`. The default recording policy is continuous on main and sub. Camera, storage cap, and recording-policy edits take effect while the server is running.

```sh
srv=target/release/spywake
data_dir="$PWD/local/server-data"
"$srv" --data-dir "$data_dir" camera add cam01 --name "Front door" --main rtsp://127.0.0.1:18554/cam01/main --sub rtsp://127.0.0.1:18554/cam01/sub
"$srv" --data-dir "$data_dir" camera list
"$srv" --data-dir "$data_dir" camera list --long
"$srv" --data-dir "$data_dir" camera rename cam01 "Front gate"
"$srv" --data-dir "$data_dir" config export "$PWD/local/settings.toml"
"$srv" --data-dir "$data_dir" run
```

For authenticated cameras, pass `--username VIEWER` to `camera add` and supply the password on standard input from a password manager or protected file. Accepted endpoints use RTSP over TCP and may include numeric channel, subtype, stream and profile query parameters, and the unicast and proto parameters a Dahua-family camera reports (`unicast=true&proto=Onvif`). Put credentials in the secret store. Camera keys name the camera's footage folders, use ASCII letters, digits, underscores and hyphens, and are unique without regard to case. Put a display name with spaces in `--name` (1 to 64 characters after trimming, no control characters; defaults to the key). Use `camera rename KEY NAME` to change only the display name on a running or stopped server. `camera list` prints one key per line; `camera list --long` prints each key, a tab, and its display name.

## Pair a client

Start the server, then run `spywake --data-dir DATA setup` locally as the server owner. It prints the certificate fingerprint and an invitation with the exact HTTPS origin, installation ID, public-key pin, code, and expiry time. Compare the fingerprint before entering the code in a browser. A native client verifies the public-key pin before sending the code. `setup` works once; after the first device signs in, run `spywake --data-dir DATA invite` (with optional `--minutes N`, 1 to 60, default 10) locally on the running server for a new single-use owner sign-in code in the same format, or issue invitations from an admin device through `POST /v0/pairings`.

For LAN access, pass `run --listen IP:PORT --origin https://HOST:PORT`. A wildcard listen address requires an explicit origin. Generated P-256 certificates renew using the same private key. To supply your own chain, put `tls-chain.pem` and an owner-only `tls-key.pem` in the data directory. To plan a replacement, run `stage-pins HASH` for each desired successor in one invocation (up to four arguments). Run `stage-pins` with no arguments to withdraw all of them. Installed certificates are reloaded hourly and on restart. The status, setup, and invite commands use the private Unix socket.

## Storage and footage cap

Run `spywake --data-dir DATA storage show` on a running or stopped server to print the footage directory, the current cap (or `none`), and the bytes in use. Run `spywake --data-dir DATA storage quota SIZE` to change the cap, where `SIZE` is a whole number followed by `MB`, `GB`, or `TB` (powers of 1000, no space, case ignored), or `none` to remove the cap. Caps below 1 GB are refused. Lowering the cap below what is currently in use prints how much is in use and how much oldest footage would be removed and does nothing unless `--yes` is given. On a running server the new cap takes effect on the open archive by the next retention pass without restarting the server or disconnecting cameras.

## Configuration and volumes

The CLI exports complete v0 TOML including server settings (such as the footage cap) and camera keys, and also reads the original `[server]` / `[[cameras]]` format shown below for compatibility. After editing an export, use `spywake --data-dir DATA config import FILE`. Import replaces the configuration atomically and refuses if it would remove any existing cameras or credentials unless `--replace` is given. Local camera secrets are never included in exports, never written by import, and never deleted without `--replace`. Moving a configuration to a new Mac requires supplying its credentials and initializing the footage location there. Export to stdout by omitting the filename. Export to a filename requires a new file. Remove a camera with `camera remove KEY`. Existing footage remains eligible for space-based retention.

```toml
[server]
footage = "/Volumes/Footage/recorder"
index = "/Library/Application Support/Spywake/index.db"
listen = "127.0.0.1:8765"
segment_seconds = 60

[server.defaults]
mode = "continuous"
keep_days = 30

[[cameras]]
id = "cam01"

[cameras.policy]
keep_days = 14

[cameras.main]
url = "rtsp://127.0.0.1:18554/cam01/main"

[cameras.main.policy]
mode = "incidents_only"
pre_seconds = 5
post_seconds = 10
max_bytes = 100000000000

[cameras.sub]
url = "rtsp://127.0.0.1:18554/cam01/sub"
```

The server, camera and individual stream each contribute policy fields in that order. A missing field inherits its previous value. A zero per-stream age or byte limit disables an inherited limit. The defaults for pre-roll and post-roll are five and ten seconds. `off` keeps ingest, health measurements and the live ring active. Set `server.quota_bytes` (or run `storage quota`) to target an overall archive size. Without a cap, the server measures available space. The newest hour is protected even if a byte cap is smaller than what is in use.

Create the external footage directory on the mounted drive and the parent of the index file before starting the service. Run `init-volume` against the chosen data directory once. A random volume marker binds that archive and index to the intended drive. On disconnect, ingest continues and footage that cannot be written is lost. On return, the writer resumes at the next decodable keyframe. A missing or different drive leaves the archive offline. Keep the index on an available volume if the footage drive can be detached. Loss of the index drive itself is outside the tested removable-footage scenario.

## Status, incident recording and stopping

`spywake --data-dir DATA status` reads the running server. The CLI reads the v0 status report over the server-owner Unix socket. Use `status --diagnostic` for the diagnostic counters. Diagnostic stream keys are `camera/main` and `camera/sub`. Bitrate and frame rate are measured over five seconds. Keyframe age and spacing are in seconds. Storage reports footage bytes, free space, measured media bytes per second, an estimated total retention duration, the index/WAL size and recovery progress.

Use `trigger cam01/main start`, `extend` and `end` with the same data directory. Start opens or renews an incident, end starts its post-roll timer, and extend restarts a running post-roll timer. Pre-roll starts on the retained keyframe preceding the requested time, subject to ring capacity. An overlong GOP can supply a marked still before recording resumes on the next keyframe. These commands use an owner-only local Unix socket.

SIGINT and SIGTERM stop ingress, cancel the archive walk, drain storage lanes, seal fragments and commit the index. On restart the archive check resumes from saved per-stream floors. If an index is lost entirely, start with a fresh index and the same initialized footage directory. Interrupting that full walk preserves its outstanding floors. Quarantined files stay under the footage directory at `quarantine/camera/stream/date/`.

## launchd

The installer requires macOS, administrative privileges, a pre-existing unprivileged service account and a release binary for the target architecture. The account needs write access to the data directory, index parent and mounted footage directory. macOS privacy controls and removable-volume access must be verified on the target Mac under that account.

```sh
sudo crates/sw-server/service/install.sh target/release/spywake SERVICE_ACCOUNT
```

The script installs the binary under `/usr/local/libexec`, creates `/Library/Application Support/Spywake` with mode 0700, installs the daemon plist as root under `/Library/LaunchDaemons` and bootstraps the job in the system domain. It replaces an existing installation of the same job. Configure and initialize external storage through the CLI as the service account. The service applies camera, storage cap, and recording changes while running. Changes to the listen address take effect at the next launch. The installer has been syntax checked and its plist linted. Installation and boot-time access remain unverified.

## Linux

The server is installed as a systemd service or run as a container, both made by `packaging/linux/build.sh`. [docs/linux.md](../../docs/linux.md) is the guide.

## Recovery and camera accounts

The two streams of a camera share one login gate. An authentication refusal permits one more handshake on the same stream after 30 seconds. A second refusal suspends both streams across restarts. After correcting the account run `spywake --data-dir DATA camera retry CAMERA`. Changing the stream routes or replacing the credential also starts a fresh budget when configuration is reloaded. Connection-capacity refusals keep their independent backoff.

A failed storage worker is reported by name on local status before the service exits with an error. launchd restarts the whole process so that SQLite, reservations and lane state are rebuilt together. A transient control-socket failure or recovery reseed error is retried in place. The launchd job writes stderr to `recorder.log` in its private data directory. Every five seconds the running job checks the size and rotates at 1 MiB, retaining one previous log. Each file can exceed the target by one checking interval’s output.

A status sample has a two-second response budget. If two previous samples are still waiting on storage, further requests return HTTP 503. Configuration imports accept up to 2 MiB. On a clean stop the server allows up to 250 ms for RTSP teardown across all cameras. A connected source that cannot supply its first decodable keyframe within five minutes reconnects. The same limit applies after loss or a decoder-format change. During that wait an established stream reports `waiting_for_keyframe`. Health also reports the largest keyframe observed in bytes. Retention protects the newest hour relative to each stream’s own latest footage.
