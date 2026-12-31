#!/bin/bash
# Make the download archive of a model package that fetch.sh built, and print the catalogue entry for it. See
# README.md beside this file.
#
#   publish.sh <name>   archive models/<name>/<version>/ (the version from models.toml) into
#                       models/.publish/macos-arm64-coreml/<name>/<version>.tar and print its size, its SHA-256 and the
#                       entry to paste into crates/sw-server/src/model_pull/catalogue.toml
#   publish.sh --linux <name>
#                       the same for the Linux package onnx/build.sh made, from models/linux-onnx/<name>/<version>/ into
#                       models/.publish/linux-onnx/<name>/<version>.tar
#
# A search package (`kind = "search"` in models.toml) is archived in the same way, with picture.mlmodelc/, words.mlmodelc/
# and words.table in place of classes.toml and model.mlmodelc/, and its check is search/check.py's. Enhance's (`kind =
# "enhance"`) has no classes.toml, and its check is enhance/check.sh's. It has a NOTICE, the text its licence asks for with
# every copy, which is not part of the hash.
#
# The archive is a POSIX ustar of the package's contents (manifest.json, classes.toml, model.mlmodelc/), entries sorted
# by their bytes, owner and times 0, no extended attributes or Mac metadata: the same package always gives the same
# archive. The package is checked first: its hash is computed here as sw-vision's load_package computes it, and
# only regular files and directories with plain names are archived.
#
# This script holds no credentials and uploads nothing: copying the archive to the download host, at the path the
# entry gives, is done separately with our own login.
#
# MIN_OS sets the entry's min_os (the oldest macOS the compiled model runs on); without it, it is read from the
# compiled model's metadata.json. SW_MODELS_DIR (default: models/ at the repository root) and SW_MODELS_TOML (default:
# models.toml beside this script) point the script elsewhere, as its test does; so does SW_MODELS_ACCURACY (accuracy/ beside
# it), where accuracy.sh keeps its records.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd -P)
ROOT=$(cd "$HERE/../.." && pwd -P)
MODELS=${SW_MODELS_DIR:-$ROOT/models}
TOML=${SW_MODELS_TOML:-$HERE/models.toml}
ACCURACY=${SW_MODELS_ACCURACY:-$HERE/accuracy}
PLATFORM=macos-arm64-coreml
# What holds the model, and where the packages are.
MODEL=(model.mlmodelc)
FROM=$MODELS BUILDER=tools/models/fetch.sh
if [[ ${1:-} == --linux ]]; then
    shift
    PLATFORM=linux-onnx
    MODEL=(model-fp16.onnx model-fp32.onnx)
    FROM=$MODELS/linux-onnx BUILDER=tools/models/onnx/build.sh
fi

die() { echo "publish.sh: $*" >&2; exit 1; }

[[ $# -eq 1 ]] || die "usage: publish.sh [--linux] <name>"
name=$1
[[ $name =~ ^[A-Za-z0-9_-][A-Za-z0-9._-]{0,63}$ ]] || die "'$name' is not a model name"

# The version models.toml gives the model.
version=$(awk -v want="$name" '
    /^\[\[model\]\]/ { n = ""; next }
    /^name = / { split($0, a, "\""); n = a[2] }
    /^version = / && n == want { split($0, a, "\""); print a[2]; exit }
' "$TOML")
[[ -n $version ]] || die "'$name' is not in $TOML"
package="$FROM/$name/$version"
[[ -d $package && ! -L $package ]] || die "$package is not there: build it with $BUILDER $name"

# One field of the manifest, as plain text.
field() { plutil -extract "$1" raw -o - "$package/manifest.json" 2> /dev/null || die "manifest.json has no $1"; }
[[ $(field name) == "$name" && $(field version) == "$version" ]] \
    || die "the manifest in $package names $(field name)@$(field version), not $name@$version"
licence=$(field licence)
# Exactly one of the licences the server accepts (sw_vision::ALLOWED_LICENCES), never a list holding one.
case $licence in
    Apache-2.0 | MIT | BSD-2-Clause | BSD-3-Clause | ISC) ;;
    *) die "licence $licence is not one the server accepts" ;;
esac
package_sha256=$(field package_sha256)
checkpoint=$(field checkpoint_sha256)

# A Neural Engine package is published only once accuracy.sh has found this very package as good as its plain one.
# What the package is for: `detector` where the manifest doesn't say.
kind=$(plutil -extract kind raw -o - "$package/manifest.json" 2> /dev/null || echo detector)
CLASSES=(classes.toml) NOTICE=() CHECK="tools/models/accuracy.sh $name" kind_line=
case $kind in
    detector) ;;
    search)
        [[ $PLATFORM == macos-arm64-coreml ]] || die "there is no Linux search package yet"
        MODEL=(picture.mlmodelc words.mlmodelc words.table) CLASSES=()
        CHECK="tools/models/search/check.py (README.md)" kind_line="kind = \"search\""$'\n'
        ;;
    enhance)
        [[ $PLATFORM == macos-arm64-coreml ]] || die "there is no Linux package of Enhance's model yet"
        CLASSES=() NOTICE=(NOTICE) CHECK="tools/models/enhance/check.sh" kind_line="kind = \"enhance\""$'\n'
        ;;
    *) die "the manifest's kind is $kind, which is none the server knows" ;;
esac

compute=$(plutil -extract compute xml1 -o - "$package/manifest.json" 2> /dev/null) || die "manifest.json has no compute"
[[ $compute == *"<array>"*"<string>"* ]] || die "manifest.json's compute lists nothing"
if [[ $compute == *"<string>ane</string>"* ]]; then
    record="$ACCURACY/$name-$version.json"
    [[ -f $record ]] || die "$name has no accuracy record: run $CHECK"
    kept() { plutil -extract "$1" raw -o - "$record" 2> /dev/null || true; }
    [[ $(kept package.package_sha256) == "$package_sha256" ]] \
        || die "the accuracy record is of another build of $name: run $CHECK again"
    [[ $(kept passed) == true ]] || die "$name loses too much accuracy: see $record"
fi

# So is a Linux package, against the Mac's plain package of the same checkpoint (onnx/accuracy.py).
if [[ $PLATFORM == linux-onnx ]]; then
    record="$ACCURACY/$name-$version-linux.json"
    [[ -f $record ]] || die "$name has no accuracy record for Linux: see tools/models/onnx/README.md"
    kept() { plutil -extract "$1" raw -o - "$record" 2> /dev/null || true; }
    [[ $(kept package.package_sha256) == "$package_sha256" ]] \
        || die "the accuracy record is of another build of $name: score it again"
    [[ $(kept passed) == true ]] || die "$name loses too much accuracy: see $record"
fi

# What the archive holds: only manifest.json, classes.toml and model.mlmodelc/, regular files and directories, with
# names of letters, digits and . _ + - so the mtree spec below needs no escaping.
cd "$package"
for top in * .*; do
    case $top in
        . | .. | manifest.json) ;;
        '*') ;;
        *) [[ " ${CLASSES[*]-} ${NOTICE[*]-} ${MODEL[*]} " == *" $top "* ]] || die "$package holds $top, which is not part of a package (remove it; a Finder .DS_Store, say)" ;;
    esac
done
for part in manifest.json ${CLASSES[@]+"${CLASSES[@]}"} ${NOTICE[@]+"${NOTICE[@]}"} "${MODEL[@]}"; do
    if [[ $part == *.mlmodelc ]]; then
        [[ -d $part && ! -L $part ]] || die "$part must be a directory"
    else
        [[ -f $part && ! -L $part ]] || die "$part must be a regular file"
    fi
done
odd=$(find "${MODEL[@]}" ! -type f ! -type d)
[[ -z $odd ]] || die "${MODEL[*]} holds something that is neither a file nor a directory: $(echo $odd)"
entries=$( { printf '%s\n' manifest.json ${CLASSES[@]+"${CLASSES[@]}"} ${NOTICE[@]+"${NOTICE[@]}"}; find "${MODEL[@]}"; } | LC_ALL=C sort)
while IFS= read -r path; do
    [[ $path =~ ^[A-Za-z0-9._+/-]+$ ]] || die "'$path' has a character the archive does not take"
    # ustar keeps a path of up to 100 bytes in its name field, or splits a longer one at a '/' into a prefix of up to
    # 155 bytes and a name of up to 100. A directory's entry ends with '/'.
    entry=$path
    [[ -d $path ]] && entry="$path/"
    if ((${#entry} > 100)); then
        fits=
        rest=${entry%/}
        while [[ $rest == */* ]]; do
            prefix=${rest%/*}
            tail=${entry#"$prefix"/}
            if ((${#prefix} <= 155 && ${#tail} <= 100)); then fits=1; break; fi
            rest=$prefix
        done
        [[ -n $fits ]] || die "'$path' is too long for a ustar archive"
    fi
done <<< "$entries"

# The package hash, as sw-vision computes it: every file but manifest.json, sorted by their
# bytes, each as its path, a NUL byte, its length as a little-endian u64, then its bytes.
le64() {
    local n=$1 i
    for i in 0 1 2 3 4 5 6 7; do printf "\\$(printf '%03o' $(((n >> (8 * i)) & 255)))"; done
}
computed=$(
    { printf '%s' ${CLASSES[@]+"${CLASSES[@]/%/$'\n'}"}; find "${MODEL[@]}" -type f; } | LC_ALL=C sort | while IFS= read -r path; do
        printf '%s\0' "$path"
        le64 "$(stat -f %z "$path")"
        cat "$path"
    done | shasum -a 256 | cut -d ' ' -f 1
)
[[ $computed == "$package_sha256" ]] \
    || die "the package's files hash to $computed, not to the manifest's $package_sha256: build it again with $BUILDER"

# min_os: given, or from the compiled model's Core ML specification version. Only a Mac's package has one.
os_line=
if [[ $PLATFORM != linux-onnx ]]; then
    if [[ -z ${MIN_OS:-} ]]; then
        metadata=${MODEL[0]}/metadata.json
        spec=$(plutil -extract 0.specificationVersion raw -o - "$metadata" 2> /dev/null \
            || plutil -extract specificationVersion raw -o - "$metadata" 2> /dev/null || true)
        case $spec in
            4) MIN_OS=10.15 ;;
            5) MIN_OS=11.0 ;;
            6) MIN_OS=12.0 ;;
            7) MIN_OS=13.0 ;;
            8) MIN_OS=14.0 ;;
            9) MIN_OS=15.0 ;;
            *) die "the compiled model's specification version is ${spec:-not in $metadata}; set MIN_OS to the oldest macOS it runs on" ;;
        esac
    fi
    [[ $MIN_OS =~ ^[0-9]{1,9}(\.[0-9]{1,9}){0,3}$ ]] || die "MIN_OS $MIN_OS is not a version such as 12.0"
    os_line="min_os = \"$MIN_OS\""$'\n'
fi

# The archive, from an mtree spec that gives every entry its type, mode, owner and time, in order.
path="$PLATFORM/$name/$version.tar"
out="$MODELS/.publish/$path"
mkdir -p "$(dirname "$out")"
work=$(mktemp -d "$MODELS/.publish/.work.XXXXXX")
trap 'rm -rf "$work"' EXIT
{
    echo '#mtree'
    echo '/set uid=0 gid=0 uname= gname= time=0.0'
    inside=
    while IFS= read -r entry; do
        # A name without a slash belongs to the last directory named that way, until ".." leaves it.
        if [[ $entry != */* && -n $inside ]]; then
            echo ..
            inside=
        fi
        if [[ -d $entry ]]; then
            if [[ $entry != */* ]]; then inside=yes; fi
            echo "$entry type=dir mode=0755"
        else
            echo "$entry type=file mode=0644 contents=$entry"
        fi
    done <<< "$entries"
} > "$work/spec"
COPYFILE_DISABLE=1 bsdtar -cf "$work/archive.tar" --format ustar --no-xattrs --no-mac-metadata --no-acls --no-fflags \
    "@$work/spec" || die "bsdtar could not write the archive"
[[ $(bsdtar -tf "$work/archive.tar" | sed 's,/$,,') == "$entries" ]] || die "the archive doesn't hold the package's entries at their places"
mv "$work/archive.tar" "$out"
size=$(stat -f %z "$out")
sha256=$(shasum -a 256 "$out" | cut -d ' ' -f 1)

cat << EOF
archive: $out
size: $size
sha256: $sha256

Upload it to $path under the download host (MODELS_BASE), then paste this entry into
crates/sw-server/src/model_pull/catalogue.toml (add default = true on the one detector a fresh server should use):

[[model]]
${kind_line}name = "$name"
version = "$version"
platform = "$PLATFORM"
path = "$path"
size = $size
sha256 = "$sha256"
package_sha256 = "$package_sha256"
licence = "$licence"
${os_line}checkpoint_sha256 = "$checkpoint"
EOF
