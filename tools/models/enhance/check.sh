#!/bin/bash
# Checks the package of Enhance's model that fetch.sh built against its checkpoint, and writes the record publish.sh asks for,
# tools/models/accuracy/<name>-<version>.json (see check.py). About a minute.
#
#   check.sh <name>
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd -P)
TOOLS=$(dirname "$HERE")
ROOT=$(cd "$TOOLS/../.." && pwd -P)
[[ $# -eq 1 ]] || { echo "usage: check.sh <name>" >&2; exit 1; }
py() { "$TOOLS/.venv/bin/python" -I "$@"; }
# Also makes the Python environment, and builds the package if it isn't there.
"$TOOLS/fetch.sh" "$1"
plan=$(py "$TOOLS/package.py" plan "$1")
version=$(awk -F '\t' '$1 == "version" { print $2 }' <<< "$plan")
read -r sha url <<< "$(awk -F '\t' '$1 == "download" { print $2, $4 }' <<< "$plan")"
checkpoint=$("$TOOLS/fetch.sh" _download "$sha" "$url")
py "$HERE/check.py" "$ROOT/models/$1/$version" "$checkpoint" "$ROOT/fixtures/public/val2017" "$TOOLS/accuracy/$1-$version.json"
