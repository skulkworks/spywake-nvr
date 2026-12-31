#!/bin/bash
# Checks that a Neural Engine package finds things as well as the plain package of the same checkpoint does on the GPU,
# and records it in accuracy/<name>-<version>.json, which publish.sh asks for. See README.md beside this file.
#
#   accuracy.sh <name> PICTURES ANNOTATIONS
#
# <name> is a models.toml entry that lists `ane`; both packages must be built (fetch.sh). PICTURES is COCO val2017's
# folder and ANNOTATIONS its instances_val2017.json. All 5,000 pictures: a few minutes. RESULTS_DIR keeps the bench's own
# files (default: a temporary folder).
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd -P)
ROOT=$(cd "$HERE/../.." && pwd -P)
[[ $# -eq 3 ]] || { sed -n '2,9p' "$0" >&2; exit 2; }
name=$1 pictures=$2 annotations=$3
plain=${name%-ane}
[[ $plain != "$name" ]] || { echo "accuracy.sh: $name is not a Neural Engine entry" >&2; exit 2; }
version() {
    awk -v want="$1" '
        /^\[\[model\]\]/ { n = ""; next }
        /^name = / { split($0, a, "\""); n = a[2] }
        /^version = / && n == want { split($0, a, "\""); print a[2]; exit }
    ' "$HERE/models.toml"
}
out=${RESULTS_DIR:-$(mktemp -d)}
mkdir -p "$out" "$HERE/accuracy"
(cd "$ROOT" && cargo build --release --locked --offline -p analysis-bench)
score() { # score NAME POLICY
    "${CARGO_TARGET_DIR:-$ROOT/target}/release/analysis-bench" policies --model "$ROOT/models/$1/$(version "$1")" \
        --pictures "$pictures" --annotations "$annotations" --parts accuracy --policies "$2" --reference "$2" \
        --output "$out/$1.json" 2> "$out/$1.log" || { cat "$out/$1.log" >&2; exit 1; }
}
score "$plain" gpu
score "$name" ane
python3 -I "$HERE/accuracy.py" "$out/$plain.json" "$out/$name.json" "$HERE/accuracy/$name-$(version "$name").json"
