# Model packages for Linux

A Linux package is the Mac's plain package with the same name, version, checkpoint and class map (`../models.toml`), and in place of `model.mlmodelc/` two files: `model-fp16.onnx` for graphics cards and `model-fp32.onnx` for the processor and for cards that can't use the other. Its hash is made the same way, over `classes.toml` and those two. Everything here runs on the development Mac except the scoring, which needs a Linux machine with a graphics card. None of it ships.

- `build.sh <name>` takes the checkpoint from `../fetch.sh`'s cache (or downloads it), exports the plain graph with the network denied, and writes `models/linux-onnx/<name>/<version>/`. The same checkpoint gives the same bytes again. About 15 s from the cache.
- `../publish.sh --linux <name>` makes the archive `models/.publish/linux-onnx/<name>/<version>.tar` and prints its catalogue entry, which has no `min_os`. It wants a passed accuracy record of this very package in `../accuracy/<name>-<version>-linux.json`. It uploads nothing.

## Scoring a package

1. `stills.py PICTURES 0 5000.nv12` (numpy, Pillow) turns COCO val2017 into what a camera's decoder gives: NV12, video range. 20 s with six processes, 2 GB.
2. `cargo build --release -p sw-vision --example detect_stills` on the Linux machine, then `SPYWAKE_LIB_DIR=... detect_stills PACKAGE 5000.nv12 found.jsonl > result.json`: the server's own detector, letterbox and trial of the card included. Two to three minutes.
3. `accuracy.py result.json found.jsonl 5000.nv12.names instances_val2017.json ../accuracy/<name>-ane-<version>.json <name>-<version>-linux.json` (pycocotools) compares with the Mac's plain package, scored by `../accuracy.sh`, and passes with at most 0.3 AP lost over all classes, for person and for vehicle.

`compare.py MAC.jsonl LINUX.jsonl` compares two runs of `detect_stills` on the same stills detection by detection; `detect_stills` runs on a Mac too, with the Core ML package.

ONNX Runtime reports usage to Microsoft unless `ORT_DISABLE_TELEMETRY=1` is set before it starts; `build.sh` and `detect_stills` set it. Set it yourself for anything else that loads it, on a Mac as well.
