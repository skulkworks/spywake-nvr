#!/bin/bash
set -euo pipefail

export PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$PATH"
cd "$SRCROOT/../.."
export CARGO_TARGET_DIR="${SPYWAKE_CARGO_TARGET_DIR:-$PROJECT_TEMP_DIR/server-cargo}"
# `trial` builds a small change in seconds, and is never handed out.
profile="${SPYWAKE_CARGO_PROFILE:-release}"
unset SW_WEB_DIST
nice -n 15 pnpm --offline --dir web install --frozen-lockfile
# Where Xcode has put the updater, so that its licence can be read.
packages="${BUILD_DIR%Build/*}SourcePackages"
SPYWAKE_SOURCE_PACKAGES="$packages" python3 tools/licences.py server-mac
nice -n 15 pnpm --offline --dir web build:release
nice -n 15 cargo build --profile "$profile" --offline --locked -j 4 -p sw-server --bin spywake --features web-ui

app="$TARGET_BUILD_DIR/$CONTENTS_FOLDER_PATH"
agent="$app/Library/LaunchAgents"
install -d "$agent" "$app/MacOS" "$app/Resources" "$DERIVED_FILE_DIR"
install -m 644 "$SRCROOT/Config/com.spywake.server.plist" "$agent/"
install -m 644 brand/Server/SpywakeServer.icns "$app/Resources/"
install -m 644 brand/Server/SpywakeServerShip@{1,2}x.png "$app/Resources/"
if [[ $profile == release ]]; then
    # What we hand out names the work of others that is in it (About Spywake Server).
    pnpm --offline --dir web licenses list --prod --json > "$DERIVED_FILE_DIR/web-licences.json"
    python3 packaging/linux/notices.py . aarch64-apple-darwin "$DERIVED_FILE_DIR/web-licences.json" \
        "$packages/checkouts/Sparkle" > "$app/Resources/THIRD-PARTY-NOTICES.txt"
fi
install -m 755 "$CARGO_TARGET_DIR/$profile/spywake" "$app/MacOS/spywake"
if [[ -n "${EXPANDED_CODE_SIGN_IDENTITY:-}" ]]; then
    codesign --force --options runtime --identifier com.spywake.server \
        --sign "$EXPANDED_CODE_SIGN_IDENTITY" "$app/MacOS/spywake"
fi
