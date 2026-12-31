#!/bin/bash
# Makes the clips of the decoder's picture test, and next to each the SHA-256 of every picture as ffmpeg's own software
# decoder gives it (packed NV12, in the order
# shown, samples as they are whatever their range). Nothing here comes from a camera: the pictures are ffmpeg's test
# sources. Needs ffmpeg with libx264 and libx265, and Python. The committed files are its output; run it only to change them:
# ffmpeg's noise is not the same in every run, so a clip and its hashes belong together.
set -euo pipefail
cd "$(dirname "$0")"
# Something that moves in detail, over noise that changes with every picture.
source() { echo "testsrc2=s=$1:r=20,noise=alls=12:allf=t:all_seed=7,format=${2:-yuv420p}"; }
make() { # name, size, pixel format, encoder arguments...
    local name=$1 size=$2 format=$3
    shift 3
    ffmpeg -v error -y -f lavfi -i "$(source "$size" "$format")" -frames:v "${FRAMES:-24}" -an "$@" \
        -fflags +bitexact -movflags +faststart "$name.mp4"
    ffmpeg -v error -y -i "$name.mp4" -sws_dither none -vf "scale=in_range=tv:out_range=tv,format=nv12" -f framehash -hash sha256 - | sed -n 's/.*, *//;/^[0-9a-f]\{64\}$/p' >"$name.sha256"
}
plain="scenecut=0:bframes=0:keyint=12:min-keyint=12"
x265=(-c:v libx265 -tag:v hvc1 -preset fast)
# Sub streams as cameras send them: no reordering, one of them in several slices.
make sub-h264 640x480 yuv420p -c:v libx264 -profile:v main -crf 34 -x264-params "$plain:slices=3"
make sub-h265 704x480 yuv420p "${x265[@]}" -crf 36 -x265-params "log-level=error:$plain"
# At the analysis size, and not a whole number of blocks high, so the decoder has to crop.
make wide-h264 640x360 yuv420p -c:v libx264 -profile:v high -crf 34 -x264-params "$plain"
make wide-h265 640x360 yuv420p "${x265[@]}" -crf 36 -x265-params "log-level=error:$plain"
# Full-range samples, and 10 bits.
make full-h264 320x240 yuvj420p -c:v libx264 -crf 34 -x264-params "$plain:fullrange=on"
make deep-h265 320x240 yuv420p10le "${x265[@]}" -crf 36 -x265-params "log-level=error:$plain"
# Rounded to 8 bits, which ffmpeg's own conversion does another way.
ffmpeg -v error -i deep-h265.mp4 -f rawvideo -pix_fmt yuv420p10le - | python3 -c '
import array, hashlib, sys
raw = array.array("H", sys.stdin.buffer.read())
y, c = 320 * 240, 320 * 240 // 4
for at in range(0, len(raw), y + 2 * c):
    p = bytes(min((s + 2) >> 2, 255) for s in raw[at : at + y + 2 * c])
    uv = bytes(s for pair in zip(p[y : y + c], p[y + c :]) for s in pair)
    print(hashlib.sha256(p[:y] + uv).hexdigest())' >deep-h265.sha256
# Pictures out of order, in H.265 with groups that later pictures lead into (CRA).
make order-h264 320x240 yuv420p -c:v libx264 -crf 34 -x264-params "scenecut=0:bframes=3:b-pyramid=normal:keyint=12:min-keyint=12"
make order-h265 320x240 yuv420p "${x265[@]}" -crf 36 -x265-params "log-level=error:scenecut=0:bframes=3:keyint=12:min-keyint=12:open-gop=1"
# What neither decoder takes: interlaced H.264, and H.264 in 4:2:2. Every picture is a key; no hashes, as none comes out.
FRAMES=3 make woven-h264 320x240 yuv420p -c:v libx264 -crf 40 -flags +ildct+ilme -x264-params "scenecut=0:bframes=0:keyint=1:tff=1"
FRAMES=3 make chroma-h264 320x240 yuv422p -c:v libx264 -crf 40 -x264-params "scenecut=0:bframes=0:keyint=1"
rm woven-h264.sha256 chroma-h264.sha256
