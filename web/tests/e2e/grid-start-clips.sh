#!/bin/sh
# Makes the clips grid-start.bench.ts plays, in the folder given:
#   web/tests/e2e/grid-start-clips.sh /tmp/clips [Mb/s]
# main-h265.mp4 is what a 4K camera sends: 3840x2160, 20 pictures a second, about 1.2 Mb/s, a key picture of 250 kB
# every 4 s (a still, slightly grainy scene with something moving in it). It is made with ffmpeg's libx265, as a separate
# development tool. With a number of Mb/s it has a patch of moving noise as well and comes out at about that. The other three are the browser tests' own, from media/clips (tools/camsim/camsim.py makes them).
set -eu
to=${1:?"a folder for the clips"}
root=$(cd "$(dirname "$0")/../../.." && pwd)
mkdir -p "$to"
for clip in main-h264 sub-h264 sub-h265; do cp "$root/media/clips/$clip.mp4" "$to/"; done
part=$(mktemp -d "$to/part.XXXXXX")
trap 'rm -rf "$part"' EXIT
if [ -n "${2:-}" ]; then rate="-b:v ${2}M"; more="[a];color=c=gray:s=1920x960:r=20,noise=alls=24:allf=t[b];[a][b]overlay=1600:1000"; else rate="-crf 33"; more=""; fi
ffmpeg -nostdin -y -v error -f lavfi -i "color=c=gray:s=3840x2160:r=20,noise=alls=6" -f lavfi -i "testsrc2=s=960x540:r=20" \
  -filter_complex "[0][1]overlay=400:400$more" -frames:v 320 -pix_fmt yuv420p -c:v libx265 -preset fast -tag:v hvc1 $rate \
  -x265-params "keyint=80:min-keyint=80:scenecut=0:bframes=0:open-gop=0:log-level=error" "$part/all.mp4"
# Without the first 8 s, whose key pictures are small while the encoder finds its feet.
ffmpeg -nostdin -y -v error -ss 8 -i "$part/all.mp4" -c copy -tag:v hvc1 "$part/main-h265.mp4"
mv "$part/main-h265.mp4" "$to/"
ffprobe -v error -select_streams v:0 -show_entries stream=codec_name,width,height,bit_rate -of default=noprint_wrappers=1 "$to/main-h265.mp4"
