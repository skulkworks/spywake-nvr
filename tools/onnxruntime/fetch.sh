#!/bin/bash
# Fetches what the Linux server detects with: ONNX Runtime and its WebGPU provider, taken unchanged out of Microsoft's own
# wheels, with their licence and notices. The server opens them at run time from the folder `lib` beside the program, or
# from the one SPYWAKE_LIB_DIR names; it is never linked with them. See README.md beside this file.
#
#   fetch.sh [FOLDER]     default: .tools/onnxruntime/lib at the repository root
#
# Runs on Linux and on a Mac; needs curl, unzip, and sha256sum or shasum. A second run changes nothing and makes no request.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd -P)
ROOT=$(cd "$HERE/../.." && pwd -P)
out=${1:-$ROOT/.tools/onnxruntime/lib}

die() { echo "fetch.sh: $*" >&2; exit 1; }
sha256() { if command -v sha256sum > /dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d ' ' -f 1; }
is() { [[ -f $1 && $(sha256 "$1") == "$2" ]]; }

# onnxruntime 1.32.0 and onnxruntime-ep-webgpu 0.6.0 for x86-64 Linux with glibc 2.28 or later, from pypi.org.
RUNTIME_URL=https://files.pythonhosted.org/packages/a3/81/55845186c20cba59f614991f4065dea148e48eeb9749893768c85ce64327/onnxruntime-1.32.0-cp312-cp312-manylinux_2_28_x86_64.whl
RUNTIME_WHEEL=99e1074c4b2197accd5073052a465361be17b89c093b8ffb6e6bd8f986c52df8
WEBGPU_URL=https://files.pythonhosted.org/packages/98/57/656e7b4071d754674fc9f749bcd9dc0229efc685b084ca71932a34d7cad4/onnxruntime_ep_webgpu-0.6.0-py3-none-manylinux_2_28_x86_64.whl
WEBGPU_WHEEL=791d991f2779ae23cdd273d4689413e798080cfa4b736012ec53da8cd14a7c79

# Each file: its name here, its SHA-256, the wheel it is in, and its path there. Both wheels carry the same licence and the
# same notices.
FILES="
libonnxruntime.so 6c1585d1bbf45b0712ea4a21b705c5fcb4ba04ff2e30f1fbf81a49faf658638f runtime onnxruntime/capi/libonnxruntime.so.1.32.0
libonnxruntime_providers_webgpu.so 5b711b9dcececc2d08ffb33d3847df4c7d24804c2d1ff93aa26d2d11891c9916 webgpu onnxruntime_ep_webgpu/libonnxruntime_providers_webgpu.so
onnxruntime-LICENSE.txt 2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c runtime onnxruntime/LICENSE
onnxruntime-ThirdPartyNotices.txt d8696258afcf9df7827a5e01d6b6d55ee9b461b4e82020f5f48242deb9cc2270 runtime onnxruntime/ThirdPartyNotices.txt
"

missing=
while read -r name sha _; do
    [[ -z $name ]] || is "$out/$name" "$sha" || missing=1
done <<< "$FILES"
if [[ -z $missing && -f $out/onnxruntime-SOURCES.txt ]]; then
    echo "ONNX Runtime is there and verified: $out"
    exit 0
fi

mkdir -p "$out"
work=$(mktemp -d "$out/.fetch.XXXXXX")
trap 'rm -rf "$work"' EXIT
wheel() { # wheel NAME URL SHA256
    # Anonymous: no curl configuration, a generic name, no cookies.
    curl -q -A curl -fsSL --retry 3 --proto =https --proto-redir =https -o "$work/$1.whl" "$2" || die "download failed: $2"
    is "$work/$1.whl" "$3" || die "checksum mismatch for $2: the pinned file has changed"
}
wheel runtime "$RUNTIME_URL" "$RUNTIME_WHEEL" &
first=$!
wheel webgpu "$WEBGPU_URL" "$WEBGPU_WHEEL"
wait "$first"
while read -r name sha from path; do
    [[ -n $name ]] || continue
    unzip -p "$work/$from.whl" "$path" > "$work/$name"
    is "$work/$name" "$sha" || die "checksum mismatch for $path"
    chmod 0644 "$work/$name"
    mv -f "$work/$name" "$out/$name"
done <<< "$FILES"
cp "$HERE/SOURCES.txt" "$out/onnxruntime-SOURCES.txt"
echo "ONNX Runtime 1.32.0 and its WebGPU provider 0.6.0: $out"
