#!/bin/bash
# Makes SpywakeServer.xcodeproj from project.yml. Needs XcodeGen (`brew install xcodegen`).
# The build itself checks the licences of what goes in and compiles the server: Scripts/bundle-server.sh.
set -euo pipefail
cd "$(dirname "$0")"
xcodegen generate
lock=SpywakeServer.xcodeproj/project.xcworkspace/xcshareddata/swiftpm
mkdir -p "$lock"
# The updater at its locked version.
cp Config/Sparkle.resolved "$lock/Package.resolved"
