#!/bin/bash
# Builds a Linux release (x86-64) from this checkout, with podman or docker:
#   packaging/linux/build.sh [--jobs N] [--no-image]
# Results, in local/linux-release/:
#   spywake-VERSION-linux-x86_64.tar.zst   the program, its libraries and install.sh, with its .sha256
#   spywake-VERSION-image.tar.gz           the container image, for `podman load` or `docker load`
#   spywake-VERSION-linux-x86_64.dwp       symbols, for reading a crash; not for users
# Nothing is published. Caches stay in local/linux-build, so the next build is faster. Tools built from the network:
# see Containerfile.build, and tools/onnxruntime/fetch.sh for the two ONNX Runtime libraries.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
root=$PWD work=$PWD/local/linux-build release=$PWD/local/linux-release
jobs=$(nproc) image=yes
while (($#)); do
  case $1 in
    --jobs) jobs=${2:?--jobs needs a number}; shift 2 ;;
    --no-image) image=no; shift ;;
    *) sed -n '2,9s/^# \{0,1\}//p' "${BASH_SOURCE[0]}"; exit 2 ;;
  esac
done
say() { echo "== $*"; }
engine=${ENGINE:-$(command -v podman || command -v docker)} || { echo "build.sh: podman or docker is needed" >&2; exit 1; }
[[ $(uname -m) == x86_64 ]] || { echo "build.sh: run this on an x86-64 machine" >&2; exit 1; }
mkdir -p "$work/src" "$release"
# Our own images are only ever local ones (localhost/, --pull never): a missing one must not be asked for at a registry.
load=()
if [[ $("$engine" --version) != *podman* ]]; then load=(--load); fi

say "build container"
pnpm=$(sed -n 's/.*"packageManager": "pnpm@\([0-9.]*\).*/\1/p' web/package.json)
[[ -n $pnpm ]] || { echo "build.sh: web/package.json names no pnpm version" >&2; exit 1; }
"$engine" build -q "${load[@]}" -t localhost/spywake-build --build-arg "PNPM=$pnpm" -f packaging/linux/Containerfile.build packaging/linux

say "copy of the checkout"
# Only what git tracks: the web build takes in any file it finds, so a stray or private one would be shipped. Without
# git, everything but what .gitignore names and .env files. A copy, so the build never writes into the checkout.
list=$work/files
if git rev-parse --is-inside-work-tree > /dev/null 2>&1; then
  git ls-files -c -- . ':!docs' ':!apps'
else
  find . \( -name .git -o -name '.env*' -o -name .tools -o -name .venv -o -name .cache -o -name target \
    -o -name node_modules -o -name 'dist*' -o -name local -o -name data -o -name recordings \
    -o -name models ! -path ./tools/models -o -name media ! -path './crates/*/src/media' \
    -o -path ./fixtures -o -path ./docs -o -path ./apps \) -prune -o \( -type f -o -type l \) \
    ! -name '._*' ! -name '*.onnx' ! -name '*.pt' ! -name '*.pth' -printf '%P\n'
fi | while IFS= read -r file; do if [[ -e $file || -L $file ]]; then printf '%s\n' "$file"; fi; done > "$list"
fresh=$work/src.new
rm -rf "$fresh"
mkdir "$fresh"
tar -cf - -T "$list" | tar -xf - -C "$fresh"
# Installed web packages are kept; files no longer in the checkout go.
if [[ -d $work/src/web/node_modules ]]; then mv "$work/src/web/node_modules" "$fresh/web/"; fi
rm -rf "$work/src"
mv "$fresh" "$work/src"

say "program and web client ($jobs jobs)"
# In rootless podman the container's root is this account. Docker is told to be this account.
user=()
if [[ $("$engine" --version) != *podman* ]]; then user=(--user "$(id -u):$(id -g)"); fi
"$engine" run --rm --pull never "${user[@]}" --security-opt label=disable -v "$work:/work" localhost/spywake-build \
  nice -n 15 bash /work/src/packaging/linux/inside.sh "$jobs"
version=$("$work/out/spywake" --version | sed -n '1s/^spywake //p')

say "libraries for detection"
rm -rf "${work:?}/lib"
tools/onnxruntime/fetch.sh "$work/lib"

say "archive"
name=spywake-$version-linux-x86_64
stage=$work/stage/$name
rm -rf "$work/stage"
mkdir -p "$stage/lib"
cp -R "$work/lib/." "$stage/lib/"
install -m 755 "$work/out/spywake" packaging/linux/install.sh "$stage/"
install -m 644 "$work/out/THIRD-PARTY-NOTICES.txt" packaging/linux/spywake.service "$stage/"
install -m 644 docs/linux.md "$stage/README.md"
install -m 644 LICENSE "$stage/"
install -m 755 packaging/linux/spywake-command "$stage/spywake-command"
if find "$stage" -name '._*' | grep -q .; then echo "build.sh: macOS files in the archive" >&2; exit 1; fi
chmod -R u=rwX,go=rX "$stage"
cp "$work/spywake.dwp" "$release/$name.dwp"
pack() { nice zstd -q -f -T"$jobs" -19 -o "$1"; }
if ! command -v zstd > /dev/null; then
  pack() { nice "$engine" run --rm -i --pull never --security-opt label=disable localhost/spywake-build zstd -q -T"$jobs" -19 -c > "$1"; }
fi
tar -C "$work/stage" --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 -cf - "$name" | pack "$release/$name.tar.zst"
(cd "$release" && sha256sum "$name.tar.zst" > "$name.tar.zst.sha256")

if [[ $image == yes ]]; then
  say "container image"
  # gzip, because every system can unpack it: not every Docker loads a compressed file by itself.
  cp packaging/linux/container/* "$work/stage/"
  "$engine" build -q "${load[@]}" -t "localhost/spywake:$version" -f "$work/stage/Containerfile" --build-arg "NAME=$name" "$work/stage"
  "$engine" save "localhost/spywake:$version" | gzip -c > "$release/spywake-$version-image.tar.gz"
  "$engine" image inspect "localhost/spywake:$version" --format 'image: localhost/spywake:'"$version"', {{.Size}} bytes'
fi
cd "$root"
du -h "$release"/spywake-"$version"-* | sed "s|$root/||"
