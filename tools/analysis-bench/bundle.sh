#!/bin/bash
# Builds the analysis bench bundle: one directory that runs on a stock Mac with nothing installed.
#
#   tools/analysis-bench/bundle.sh [DESTINATION]
#
# It holds the release binary, run.sh, every model package under models/ and the public fixtures with their
# NOTICE, as `tools/models/fetch.sh <name>` and `fetch.sh fixtures` left them at the repository root
# (models/<name>/<version>/ and fixtures/public/); SW_MODELS and SW_FIXTURES point elsewhere. Nothing is fetched.
# The destination (default target/analysis-bench-bundle, ignored by git) must not be inside a tracked folder; an
# earlier bundle there is replaced. On the target Mac: ./run.sh --output results.json [--short] [--clips DIR], which
# runs the bench under sandbox-exec with the network denied.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
repo=$(cd "$here/../.." && pwd -P)
models=${SW_MODELS:-$repo/models}
fixtures=${SW_FIXTURES:-$repo/fixtures/public}
destination=${1:-$repo/target/analysis-bench-bundle}
images=100

die() { echo "bundle.sh: $*" >&2; exit 1; }

# Resolve the destination through its nearest existing folder and check it against the repository before
# creating anything.
case "$destination" in
    /*) ;;
    *) destination="$PWD/$destination" ;;
esac
ancestor=$destination
missing=""
while [[ ! -d "$ancestor" ]]; do
    part=$(basename "$ancestor")
    [[ "$part" != "." && "$part" != ".." ]] || die "the destination must not use . or .. in folders that do not exist yet"
    missing="/$part$missing"
    ancestor=$(dirname "$ancestor")
done
destination="$(cd "$ancestor" && pwd -P)$missing"
case "$destination/" in
    "$repo/target/"*) ;;
    "$repo/"*) die "the destination is inside the repository but not under target/" ;;
esac
if [[ -e "$destination" && ! -f "$destination/.analysis-bench-bundle" ]]; then
    die "$destination exists and is not an analysis bench bundle"
fi
for f in day.mp4 night.mp4 walk.mp4 NOTICE; do
    [[ -f "$fixtures/$f" ]] || die "missing fixtures/public/$f: run tools/models/fetch.sh fixtures"
done
# The detector images: the first $images of fixtures/public/val2017 in name order (.jpg in any case).
shopt -s nullglob nocaseglob
jpgs=("$fixtures"/val2017/*.jpg)
shopt -u nullglob nocaseglob
(( ${#jpgs[@]} > 0 )) || die "no .jpg images in fixtures/public/val2017: run tools/models/fetch.sh fixtures"
packages=()
for manifest in "$models"/*/*/manifest.json; do
    [[ -f "$manifest" ]] && packages+=("$(dirname "$manifest")")
done
(( ${#packages[@]} > 0 )) || die "no model packages under $models: run tools/models/fetch.sh <name>"

revision=$(git -C "$repo" rev-parse HEAD)
if ! git -C "$repo" diff --quiet HEAD || [[ -n "$(git -C "$repo" ls-files --others --exclude-standard)" ]]; then
    revision="$revision-dirty"
fi
(
    cd "$repo"
    MACOSX_DEPLOYMENT_TARGET=15.0 ANALYSIS_BENCH_REVISION="$revision" \
        cargo build --release --locked --offline -j 4 -p analysis-bench
)
binary="${CARGO_TARGET_DIR:-$repo/target}/release/analysis-bench"
foreign=$(otool -L "$binary" | awk 'NR > 1 && $1 !~ /^\/(System\/Library|usr\/lib)\// { print $1 }')
[[ -z "$foreign" ]] || die "the binary links libraries that are not part of macOS: $foreign"

mkdir -p "$(dirname "$destination")"
stage=$(mktemp -d "$(dirname "$destination")/.analysis-bench-build.XXXXXX")
trap 'rm -rf "$stage"' EXIT
touch "$stage/.analysis-bench-bundle"
cp "$binary" "$stage/analysis-bench"
cat > "$stage/run.sh" <<'EOF'
#!/bin/sh
# Runs the analysis bench from this directory under macOS's sandbox with every network operation denied, so it
# cannot reach the network whoever runs it; it refuses to run without /usr/bin/sandbox-exec. The binary raises its
# own nice level to at least 15 when it starts, so a recorder on the same Mac keeps priority.
#   ./run.sh --output results.json [--short] [--clips DIR] [--tiles]
set -eu
root=$(CDPATH= cd -P "$(dirname "$0")" && pwd)
if [ ! -x /usr/bin/sandbox-exec ]; then
    echo "run.sh: /usr/bin/sandbox-exec is missing, so the bench cannot be kept off the network; not running" >&2
    exit 1
fi
exec /usr/bin/sandbox-exec -p '(version 1)(allow default)(deny network*)' "$root/analysis-bench" "$@"
EOF
chmod 755 "$stage/run.sh"
for package in "${packages[@]}"; do
    rel=${package#"$models"/}
    mkdir -p "$stage/models/$(dirname "$rel")"
    cp -R "$package" "$stage/models/$rel"
done
mkdir -p "$stage/fixtures/val2017"
cp "$fixtures"/{day,night,walk}.mp4 "$fixtures/NOTICE" "$stage/fixtures/"
# The 4K main stream of the tile cases, when main-fixture.sh has made it (--tiles needs it or --clips).
[[ ! -f "$fixtures/main-4k.mp4" ]] || cp "$fixtures/main-4k.mp4" "$stage/fixtures/"
cp "${jpgs[@]:0:$images}" "$stage/fixtures/val2017/"
echo "$revision" > "$stage/REVISION"
cat > "$stage/README.txt" <<EOF
Spywake analysis bench, built from $revision.
Run ./run.sh --output results.json (add --short for one second per case, --clips DIR for local footage).
Run ./run.sh --tiles --only tiles/decode,tiles/rf-detr-medium --output tiles.json for what close-up looks cost.
It installs nothing and stops after 15 minutes. It makes no network request, and run.sh runs it under macOS's
sandbox with every network operation denied (sandbox-exec), so it cannot reach the network; run.sh refuses to run
if /usr/bin/sandbox-exec is missing. A run that is interrupted (Ctrl-C) leaves its scratch folder in the
temporary folder until the next run, which removes it. The model packages' licences and sources are in each
models/<name>/<version>/manifest.json; the fixtures' sources and licences are in fixtures/NOTICE. Do not
redistribute this directory.
EOF
(
    cd "$stage"
    find . -type f ! -name SHA256SUMS -print0 | sort -z | xargs -0 shasum -a 256 > SHA256SUMS
)
chmod 755 "$stage"
if [[ -e "$destination" ]]; then
    old=$(mktemp -d "$(dirname "$destination")/.analysis-bench-old.XXXXXX")
    mv "$destination" "$old/bundle"
    if ! mv "$stage" "$destination"; then mv "$old/bundle" "$destination"; exit 1; fi
    rm -rf "$old"
else
    mv "$stage" "$destination"
fi
du -sh "$destination"
