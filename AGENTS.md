# Spywake: rules for working on this code

Spywake is a network video recorder: a Rust server for Apple Silicon Macs and x86-64 Linux, with a web client and a Mac menu bar app that runs the server. These rules hold for people and for coding agents.

## Hard rules

- **Never re-encode on the record path.** Camera bytes go to disk as they arrive.
- **Licences.** Our own code is AGPL-3.0-only. Everything linked into it or shipped with it has to be under a licence on the list in `tools/licences.toml`: MIT, Apache-2.0, BSD, ISC, Zlib, Unicode and similar. No GPL or AGPL code of others, no non-commercial licences, and no model weights without a clear permissive licence. Never copy code from another recorder that is under the GPL or AGPL.
- **The licence check.** `tools/licences.py` checks every library, font, picture and model, and names what pulled a refused one in. The scripts that build the Mac app and the Linux package run it first and stop when it fails. When it fails, take the library out or find another one: a new licence or exception is the maintainer's decision. A new font, icon, picture or copied source file needs its licence in a `[[file]]` entry. After changing the check, run `python3 tools/test_licences.py`.
- **ffmpeg and MediaMTX are for development only.** Tools and tests may run them as separate programs. The server is never linked with them and never needs them.
- **Privacy.** A request to an outside service holds nothing about the person or the cameras beyond what the feature needs. Development tools use a generic client name.
- **Secrets** and local configuration go into `local/`, which git ignores. Camera passwords, tokens, recordings and pictures of real places never go into the repository, into tests or into an issue.
- **Large files.** Models, recordings and test footage stay out of git. A script fetches or makes them, with source, licence and checksum.

## Layout

- `crates/`: the server. The program is `spywake`, in `crates/sw-server`.
- `web/`: the web client, in Svelte and TypeScript. The server embeds it.
- `apps/mac-server/`: the Mac app Spywake Server. `generate.sh` makes its Xcode project.
- `packaging/linux/`: the Linux package and the container image.
- `tools/`: pretend cameras (`camsim`, `fakecam`), the analysis benchmark, the scripts that make the model packages and fonts, and the licence check.
- `shared-fixtures/`: words, numbers and cases that the web client has in common with the Mac, iPhone and iPad apps. The apps are held to the same files, so a change here has to be made there too.
- `docs/api.md` is the API's contract, and tests compare it with the code.

## Code

- Rust 2024 edition. `cargo fmt`, and `cargo clippy --all-targets -- -D warnings` passes. `anyhow` in programs, `thiserror` in libraries. No `.unwrap()` or `.expect()` outside tests unless a comment says why it cannot fail.
- Keep everything that isn't about Apple's frameworks portable. Code for one system sits behind a trait or a `cfg`.
- Build simple things. If a dependency saves little, leave it out.
- The API's types are in `crates/sw-api`. After a change there, run `cargo run -p sw-api --features schema --example generate` and commit what it writes.

## Tests

- Anything with logic in it has tests, and a fix leaves a small test that fails if the mistake comes back. Before changing or removing something a test holds, find out why it is there.
- Run the tests that cover your change: `cargo test -p <crate> <name>`, or `pnpm --dir web exec vitest run <file>`. The whole workspace runs before a release.
- `pnpm --dir web check` checks types. `pnpm --dir web e2e` runs the browser specs against a server on this computer; they need a server built for tests, `SW_WEB_DIST=web/dist cargo build --locked -p sw-server --bin spywake --features web-ui,sw-serve/test-fixtures,sw-store/test-fixtures`, and ffmpeg.
- No test speaks to a real camera or a real server.

## The web client's two builds

`pnpm --dir web build` is the test build, into `web/dist`. It has the browser specs' probes on `window`. `pnpm --dir web build:release` is the shipped one, into `web/dist-release`, without them. A server built with `--features web-ui` embeds the shipped one unless `SW_WEB_DIST` names another folder. A new probe goes through `web/src/test-hooks.ts` under `if (__SW_TEST_HOOKS__)`, and a unit test fails on one that doesn't.

## Writing

- Plain words, in the interface, in comments and in the docs. Say what something does and nothing it doesn't.
- Never hard-wrap prose in Markdown. One paragraph or bullet is one line.
- A comment says why by itself, without pointing to a conversation or a document that isn't here.
- A measurement says what was measured, how, and on what machine. Mark what you didn't check as unchecked.
