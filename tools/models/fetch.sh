#!/bin/bash
# Build a model package, or fetch the public test material. See README.md beside this file.
#
#   fetch.sh <name>     download, verify, convert and compile one model of models.toml into
#                       models/<name>/<version>/ at the repository root
#   fetch.sh fixtures   fetch the public COCO images and Commons videos into fixtures/public/
#   fetch.sh list       print the model names
#
# Downloads are kept in $SW_MODELS_CACHE (default: models/.cache at the repository root), named by
# their SHA-256, together with uv's package cache and the pinned Python, so another checkout pointed
# at the same directory builds without the network.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd -P)
ROOT=$(cd "$HERE/../.." && pwd -P)
CACHE=${SW_MODELS_CACHE:-$ROOT/models/.cache}
# A relative cache path is taken from the directory fetch.sh was started in.
[[ $CACHE == /* ]] || CACHE="$PWD/$CACHE"
PYTHON_VERSION=3.11.18

export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
export UV_CACHE_DIR="$CACHE/uv" UV_PYTHON_INSTALL_DIR="$CACHE/python" UV_PYTHON_BIN_DIR="$CACHE/python/bin"
export UV_PROJECT_ENVIRONMENT="$HERE/.venv" UV_NO_CONFIG=1
export TORCH_HOME="$CACHE/torch" HF_HOME="$CACHE/hf" MPLCONFIGDIR="$CACHE/matplotlib" XDG_CACHE_HOME="$CACHE/xdg"
# No telemetry from the tools. The conversion also runs
# in a sandbox that denies the network, so nothing it loads can reach out.
export HF_HUB_OFFLINE=1 HF_HUB_DISABLE_TELEMETRY=1 TRANSFORMERS_OFFLINE=1 DO_NOT_TRACK=1
export DISABLE_TELEMETRY=1 RFDETR_DISABLE_TELEMETRY=1
NO_NETWORK='(version 1)(allow default)(deny network*)'

die() { echo "fetch.sh: $*" >&2; exit 1; }
sha256() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
# Runs a command with the network denied.
offline() { sandbox-exec -p "$NO_NETWORK" "$@"; }

# On a shared development machine, set FETCH_WAIT_FOR to a `pgrep -f` pattern (for example
# playwright) to hold each conversion and compile while a matching process runs, for up to 30 minutes.
wait_quiet() {
    [[ -n ${FETCH_WAIT_FOR:-} ]] || return 0
    local minutes=0
    while pgrep -f "$FETCH_WAIT_FOR" > /dev/null; do
        if ((minutes >= 30)); then
            echo "fetch.sh: '$FETCH_WAIT_FOR' still running after 30 minutes; going on" >&2
            return 0
        fi
        ((minutes == 0)) && echo "fetch.sh: waiting for '$FETCH_WAIT_FOR' to finish" >&2
        sleep 60
        minutes=$((minutes + 1))
    done
}

# Downloads URL into the cache unless a file with that SHA-256 is already there; prints its path.
# Anonymous HTTPS only: no curl config file (-q), a generic User-Agent, no cookies or referrer. It runs
# in its own subshell, so its traps remove a partial download on any exit without touching the caller's.
download() (
    sha=$1 url=$2 dest="$CACHE/downloads/$1" part=
    trap 'rm -f "$part"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    if [[ -f $dest && $(sha256 "$dest") == "$sha" ]]; then
        echo "$dest"
        exit 0
    fi
    [[ $url == https://* ]] || die "refusing a non-HTTPS URL: $url"
    mkdir -p "$CACHE/downloads"
    part=$(mktemp "$CACHE/downloads/.part.XXXXXX")
    curl -q -A curl -fsSL --retry 3 --proto =https --proto-redir =https -o "$part" "$url" || die "download failed: $url"
    actual=$(sha256 "$part")
    [[ $actual == "$sha" ]] ||
        die "checksum mismatch for $url: expected $sha, got $actual. Stopping: the pinned file has changed or moved."
    mv -f "$part" "$dest"
    echo "$dest"
)

# Places a verified copy of a download at DEST (a clone on APFS, so it takes no extra space). Runs as
# its own process (fetch.sh _place, from xargs), so its traps are its own.
place() {
    local sha=$1 url=$2 dest=$3 cached
    if [[ -f $dest && $(sha256 "$dest") == "$sha" ]]; then return 0; fi
    cached=$(download "$sha" "$url") || return 1
    mkdir -p "$(dirname "$dest")" || return 1
    PLACE_TMP=$(mktemp "$(dirname "$dest")/.$(basename "$dest").XXXXXX") || return 1
    trap 'rm -f "$PLACE_TMP"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    cp -c "$cached" "$PLACE_TMP" 2> /dev/null || cp "$cached" "$PLACE_TMP" || return 1
    mv -f "$PLACE_TMP" "$dest"
}

ensure_env() {
    # Offline first, so an environment that is already complete costs no request.
    (cd "$HERE" && uv sync --locked --offline --quiet --python "$PYTHON_VERSION") 2> /dev/null ||
        (cd "$HERE" && uv sync --locked --quiet --python "$PYTHON_VERSION")
}

py() { "$HERE/.venv/bin/python" -I "$@"; }

model_names() {
    awk '/^\[\[model\]\]$/ { m = 1; next } m && /^name = / { print; m = 0 }' "$HERE/models.toml" | cut -d '"' -f 2
}

build() {
    local name=$1 names
    # Cheap checks first, so a typo or a missing tool costs no download.
    names=$(model_names)
    grep -qxF -- "$name" <<< "$names" ||
        die "unknown model '$name'; models.toml lists: $(echo $names). Run: fetch.sh <name>, fetch.sh fixtures or fetch.sh list"
    command -v uv > /dev/null || die "uv is needed to make the conversion environment: install it (for example with Homebrew) and run again"
    [[ -d $DEVELOPER_DIR ]] || die "Xcode is needed at /Applications/Xcode.app for coremlcompiler: install it there and run again"
    ensure_env
    local plan version converter size graph input classes=
    local -a downloads=()
    plan=$(py "$HERE/package.py" plan "$name") || exit 1
    while IFS=$'\t' read -r key a b c; do
        case $key in
            version) version=$a ;;
            converter) converter=$a ;;
            size) size=$a ;;
            graph) graph=$a ;;
            input) input=$a ;;
            classes) classes=$a ;;
            download) downloads+=("$a" "$b" "$c") ;;
        esac
    done <<< "$plan"

    local final="$ROOT/models/$name/$version"
    if [[ -e $final ]]; then
        local status=0
        py "$HERE/package.py" check "$name" "$final" || status=$?
        case $status in
            0) echo "$name $version is built and verified: $final"; return 0 ;;
            1) echo "$name $version is incomplete or damaged; building it again" ;;
            *) exit 1 ;;
        esac
    fi

    local started=$SECONDS
    mkdir -p "$ROOT/models/$name"
    STAGE=$(mktemp -d "$ROOT/models/$name/.build.XXXXXX")
    trap 'rm -rf "$STAGE"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    mkdir "$STAGE/inputs" "$STAGE/package"

    # Inputs, linked from the cache under the names the converter loads. RF-DETR's checkpoint gets a
    # neutral name so rfdetr never mistakes it for one of its own hosted files.
    local i file cached
    for ((i = 0; i < ${#downloads[@]}; i += 3)); do
        file=${downloads[i + 1]}
        if [[ $file == checkpoint ]]; then
            [[ $converter == rf-detr ]] && file=checkpoint.pth || file=$(basename "${downloads[i + 2]}")
        fi
        cached=$(download "${downloads[i]}" "${downloads[i + 2]}")
        ln -s "$cached" "$STAGE/inputs/$file"
    done
    local weights="$STAGE/inputs"
    [[ $converter == rf-detr ]] && weights="$STAGE/inputs/checkpoint.pth"

    # A search model has two halves and a word list, a detector one model and a class map, and Enhance's is one model.
    local -a convert=("$HERE/convert.py" --converter "$converter" ${size:+--size "$size"} --graph "$graph"
        --input "$input" --weights "$weights" --output "$STAGE/model.mlpackage") parts=(model)
    if [[ $converter == siglip2 ]]; then
        convert=("$HERE/search/build.py" --weights "$weights" --output "$STAGE")
        parts=(picture words)
    elif [[ $converter == real-esrgan ]]; then
        convert=("$HERE/enhance/build.py" --weights "$weights" --input "$input" --output "$STAGE")
    fi

    echo "converting $name"
    wait_quiet
    (cd "$STAGE" && offline nice -n 15 "$HERE/.venv/bin/python" -I "${convert[@]}") > "$STAGE/convert.log" 2>&1 ||
        { tail -n 40 "$STAGE/convert.log" >&2; die "conversion failed"; }

    echo "compiling $name"
    wait_quiet
    local part
    for part in "${parts[@]}"; do
        offline nice -n 15 xcrun coremlcompiler compile "$STAGE/$part.mlpackage" "$STAGE/package" > /dev/null
        [[ -d $STAGE/package/$part.mlmodelc ]] || die "coremlcompiler wrote no $part.mlmodelc"
    done
    if [[ $converter == siglip2 ]]; then
        cp "$STAGE/words.table" "$STAGE/package/words.table"
    elif [[ $converter == real-esrgan ]]; then
        # Its licence asks for the text with every copy.
        cp "$HERE/NOTICE.models" "$STAGE/package/NOTICE"
    elif [[ -n $classes ]]; then
        cp "$classes" "$STAGE/package/classes.toml"
    fi
    local compiler
    compiler=$(xcrun coremlcompiler version)
    py "$HERE/package.py" manifest "$name" "$STAGE/package" "$compiler" > /dev/null
    py "$HERE/package.py" check "$name" "$STAGE/package"

    # Swap the finished package in; a damaged one it replaces goes away with the stage directory.
    if [[ -e $final ]]; then mv "$final" "$STAGE/replaced"; fi
    mv "$STAGE/package" "$final"
    rm -rf "$STAGE"
    trap - EXIT INT TERM
    echo "built $name $version in $((SECONDS - started)) s: $final"
    local hash
    hash=$(py "$HERE/package.py" hash "$final")
    echo "package_sha256 $hash"
}

# Makes a 15 fps, 640x360, silent H.264 derivative.
derive_video() {
    local source=$1 dest=$2
    offline nice -n 15 ffmpeg -nostdin -loglevel error -y -i "$source" \
        -vf scale=640:360,fps=15 -c:v h264_videotoolbox -b:v 1M -g 30 \
        -an -pix_fmt yuv420p -bf 0 -f mp4 "$dest"
}

# Checks a video against what the prototype's preparation makes: one H.264 video stream and no other (no audio),
# 640x360 at 15 fps, no B-frames, and the frame count fixtures.txt pins for it (the prototype's filter chain run
# on the verified source). Prints the reason and fails otherwise.
check_video() {
    local file=$1 frames=$2 streams video types count b_frames
    streams=$(offline ffprobe -v error -show_entries stream=codec_type -of csv=p=0 "$file" < /dev/null) ||
        { echo "$file: not a readable video" >&2; return 1; }
    [[ $streams == video ]] || { echo "$file: streams are '${streams//$'\n'/ }', not one video stream alone" >&2; return 1; }
    video=$(offline ffprobe -v error -select_streams v:0 \
        -show_entries stream=codec_name,width,height,r_frame_rate -of csv=p=0 "$file" < /dev/null) || return 1
    [[ $video == "h264,640,360,15/1" ]] || { echo "$file: '$video', not h264, 640x360, 15/1 fps" >&2; return 1; }
    types=$(offline ffprobe -v error -select_streams v:0 \
        -show_entries frame=pict_type -of csv=p=0 "$file" < /dev/null) || { echo "$file: frames unreadable" >&2; return 1; }
    count=$(grep -c . <<< "$types" || true)
    b_frames=$(grep -c '^B' <<< "$types" || true)
    [[ $count == "$frames" ]] || { echo "$file: $count frames, not $frames" >&2; return 1; }
    [[ $b_frames == 0 ]] || { echo "$file: $b_frames B-frames" >&2; return 1; }
}

frames_sha256() {
    offline ffmpeg -nostdin -loglevel error -i "$1" -map 0:v:0 -f hash -hash sha256 - |
        sed -n 's/^SHA256=//p'
}

fixtures() {
    command -v ffmpeg > /dev/null || die "ffmpeg is needed to prepare the videos (a development tool only)"
    local dest="$ROOT/fixtures/public"
    mkdir -p "$dest"
    grep '^file ' "$HERE/fixtures.txt" | cut -d ' ' -f 2- |
        xargs -n 3 -P 8 "$HERE/fetch.sh" _place "$dest" || die "fetching the images failed"

    # A video is pinned by the SHA-256 of its decoded frames: VideoToolbox writes a varying byte into
    # its own SEI message, so the file bytes differ from run to run while the pictures do not. Another
    # Mac's hardware encoder may give other frames, so a frame mismatch is a warning, but only for a
    # video that passes check_video; anything else fails the run and nothing is kept.
    VIDEO_TMP=
    trap 'rm -f "$VIDEO_TMP"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    local kind sha path from frames stamp source actual source_sha source_url
    while read -r kind sha path from frames; do
        [[ $kind == video ]] || continue
        stamp="$dest/.$path.made-from"
        # A missing, damaged or wrong video is made again from the verified source.
        if [[ -f $dest/$path ]] && check_video "$dest/$path" "$frames" 2> /dev/null; then
            actual=$(frames_sha256 "$dest/$path") || actual=
            [[ $actual == "$sha" ]] && continue
            # Made here before from the verified source, and this Mac's encoder gave other frames.
            [[ -n $actual && -f $stamp && $(cat "$stamp") == "$from $sha $actual" ]] && continue
        fi
        read -r _ source_sha _ source_url <<< "$(awk -v n="$from" '$1 == "source" && $3 == n' "$HERE/fixtures.txt")"
        [[ -n $source_url ]] || die "no source line for $from"
        source=$(download "$source_sha" "$source_url")
        echo "preparing $path from $from"
        VIDEO_TMP=$(mktemp "$dest/.$path.XXXXXX")
        derive_video "$source" "$VIDEO_TMP" || die "ffmpeg failed for $path; nothing kept"
        check_video "$VIDEO_TMP" "$frames" || die "$path made from $from failed its checks; nothing kept"
        actual=$(frames_sha256 "$VIDEO_TMP") && [[ -n $actual ]] || die "could not hash the frames of $path"
        mv -f "$VIDEO_TMP" "$dest/$path"
        VIDEO_TMP=
        if [[ $actual == "$sha" ]]; then
            rm -f "$stamp"
        else
            echo "$from $sha $actual" > "$stamp"
            echo "fetch.sh: warning: the frames of $path hash to $actual, not the pinned $sha. It passed every other check and its source was verified; this Mac's hardware encoder gave other pictures." >&2
        fi
    done < "$HERE/fixtures.txt"

    cp "$HERE/NOTICE.fixtures" "$dest/NOTICE"
    local count size
    count=$(grep -Ec '^(file|video) ' "$HERE/fixtures.txt")
    size=$(du -sh "$dest" | awk '{ print $1 }')
    echo "fixtures ready: $count files in $dest ($size)"
}

case ${1:-} in
    fixtures) fixtures ;;
    # xargs stops starting new workers when one exits 255.
    _place) place "$3" "$5" "$2/$4" || exit 255 ;;
    # onnx/build.sh takes the checkpoint from the same cache.
    _download) download "$2" "$3" ;;
    list) model_names ;;
    "" | -h | --help) sed -n '2,11p' "$0" | sed 's/^# \{0,1\}//' ;;
    *) build "$1" ;;
esac
