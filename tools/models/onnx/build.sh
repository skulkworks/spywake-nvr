#!/bin/bash
# Builds the Linux package of a model in models.toml: its plain graph as ONNX, in Float16 for graphics cards and in Float32
# for the processor. See README.md beside this file.
#
#   build.sh <name>     downloads the checkpoint (fetch.sh's cache), exports and checks it, and writes
#                       models/linux-onnx/<name>/<version>/ at the repository root
#
# The name, the version and the checkpoint are the ones the Mac's plain package has in models.toml.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd -P)
TOOLS=$(dirname "$HERE")
ROOT=$(cd "$TOOLS/../.." && pwd -P)
CACHE=${SW_MODELS_CACHE:-$ROOT/models/.cache}
[[ $CACHE == /* ]] || CACHE="$PWD/$CACHE"
export UV_CACHE_DIR="$CACHE/uv" UV_PYTHON_INSTALL_DIR="$CACHE/python" UV_PYTHON_BIN_DIR="$CACHE/python/bin"
export UV_PROJECT_ENVIRONMENT="$HERE/.venv" UV_NO_CONFIG=1
export TORCH_HOME="$CACHE/torch" HF_HOME="$CACHE/hf" MPLCONFIGDIR="$CACHE/matplotlib" XDG_CACHE_HOME="$CACHE/xdg"
# Nothing may report home: the export also runs with the network denied, as fetch.sh's conversion does. ONNX Runtime's own
# builds send usage data to Microsoft unless the first of these is set.
export ORT_DISABLE_TELEMETRY=1
export HF_HUB_OFFLINE=1 HF_HUB_DISABLE_TELEMETRY=1 TRANSFORMERS_OFFLINE=1 DO_NOT_TRACK=1
export DISABLE_TELEMETRY=1 RFDETR_DISABLE_TELEMETRY=1

die() { echo "build.sh: $*" >&2; exit 1; }
py() { "$HERE/.venv/bin/python" -I "$@"; }

[[ $# -eq 1 ]] || die "usage: build.sh <name>"
name=$1
[[ $name =~ ^[A-Za-z0-9_-]+$ && $name != *-ane ]] || die "'$name' is not a plain model of models.toml"
command -v uv > /dev/null || die "uv is needed to make the export environment"
(cd "$HERE" && uv sync --locked --offline --quiet --python 3.11.18) 2> /dev/null ||
    (cd "$HERE" && uv sync --locked --quiet --python 3.11.18)

plan=$(py "$TOOLS/package.py" plan "$name") || exit 1
while IFS=$'\t' read -r key a b c; do
    case $key in
        version) version=$a ;;
        converter) [[ $a == rf-detr ]] || die "only RF-DETR models are exported" ;;
        size) size=$a ;;
        input) input=$a ;;
        classes) classes=$a ;;
        download) sha=$a url=$c ;;
    esac
done <<< "$plan"
final="$ROOT/models/linux-onnx/$name/$version"
if [[ -e $final ]]; then
    py "$TOOLS/package.py" check "$name" "$final" || die "$final is there and is not this package: delete it to build it again"
    echo "$name $version is built and verified: $final"
    exit 0
fi

checkpoint=$("$TOOLS/fetch.sh" _download "$sha" "$url")
mkdir -p "$(dirname "$final")"
STAGE=$(mktemp -d "$(dirname "$final")/.build.XXXXXX")
trap 'rm -rf "$STAGE"' EXIT
mkdir "$STAGE/package"
# A neutral name, so that rfdetr never mistakes it for one of its own hosted files.
ln -s "$checkpoint" "$STAGE/checkpoint.pth"
echo "exporting $name"
# Not -I: export.py takes the graph from ../convert.py.
(cd "$STAGE" && sandbox-exec -p '(version 1)(allow default)(deny network*)' nice -n 15 "$HERE/.venv/bin/python" -W ignore \
    "$HERE/export.py" "$STAGE/checkpoint.pth" "$size" "$input" "$STAGE/package") > "$STAGE/export.log" 2>&1 ||
    { tail -n 40 "$STAGE/export.log" >&2; die "the export failed"; }
cp "$classes" "$STAGE/package/classes.toml"
py "$TOOLS/package.py" manifest "$name" "$STAGE/package" > /dev/null
py "$TOOLS/package.py" check "$name" "$STAGE/package"
mv "$STAGE/package" "$final"
echo "built $name $version: $final"
echo "package_sha256 $(py "$TOOLS/package.py" hash "$final")"
