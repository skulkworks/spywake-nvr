#!/bin/bash
# Makes the 4K main-stream fixture the tile cases decode: fixtures/public/main-4k.mp4, 20 s of
# 3840×2160 HEVC at 20 frames a second and about 8 Mbit/s with a key every 2 s and no B-frames, as the owner's 4K
# cameras send. The public clip day.mp4 (fetched by tools/models/fetch.sh fixtures; its source and licence are in
# fixtures/public/NOTICE) is scaled up with noise added, so the decoder has a camera's amount of data to work through;
# nothing in it is worth detecting. ffmpeg is a development tool here: the bundle carries the made file.
#
#   tools/analysis-bench/main-fixture.sh
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd -P)
fixtures=${SW_FIXTURES:-$repo/fixtures/public}
[[ -f $fixtures/day.mp4 ]] || { echo "main-fixture.sh: missing $fixtures/day.mp4: run tools/models/fetch.sh fixtures" >&2; exit 1; }
part=$(mktemp "$fixtures/.main-4k.XXXXXX")
trap 'rm -f "$part"' EXIT
sandbox-exec -p '(version 1)(allow default)(deny network*)' ffmpeg -nostdin -y -loglevel error -stream_loop -1 \
    -i "$fixtures/day.mp4" -t 20 -an \
    -vf "fps=20,scale=3840:2160:flags=bicubic,noise=alls=6:allf=t,format=nv12" \
    -c:v hevc_videotoolbox -b:v 8M -g 40 -bf 0 -tag:v hvc1 -movflags +faststart -f mp4 "$part"
mv -f "$part" "$fixtures/main-4k.mp4"
ffprobe -v error -select_streams v:0 -show_entries stream=codec_name,width,height,r_frame_rate,has_b_frames,nb_frames,bit_rate \
    -of default=nw=1 "$fixtures/main-4k.mp4"
