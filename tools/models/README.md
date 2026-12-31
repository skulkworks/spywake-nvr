# Model packages and public fixtures

Model weights, compiled models and test media never go into git. This directory holds what is needed to make them on a Mac: `models.toml` (every model the server may use), the class maps in `classes/`, the locked Python environment the conversion runs in (`pyproject.toml`, `uv.lock`), and `fetch.sh`, the one command that builds a model package or fetches the public test material. The package format is the one `sw-vision`'s `load_package` reads.

## Commands

Run from anywhere; paths are relative to the repository root.

- `tools/models/fetch.sh list` prints the model names.
- `tools/models/fetch.sh <name>` builds `models/<name>/<version>/`: it downloads the checkpoint, checks its SHA-256 against `models.toml`, converts it to Core ML in the pinned environment, compiles it with `xcrun coremlcompiler` (with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`), copies the class map in as `classes.toml` and writes `manifest.json` with `package_sha256`. The package is built in a hidden directory beside its final place and renamed into place only when it is complete and checks out, so a failed or interrupted run leaves no package behind. When the package is already there and its hash and fields match `models.toml`, the command does nothing and makes no request. A package that is damaged is built again; a valid package that no longer matches `models.toml` (a changed class map, URL or field without a version bump) is refused with a message: bump `version` in `models.toml`, or delete the package.
- `tools/models/fetch.sh fixtures` fills `fixtures/public/`: 500 COCO val2017 images (`val2017/`), `day.mp4`, `night.mp4` and `walk.mp4` made from three Wikimedia Commons videos (640×360, 15 fps, H.264 from VideoToolbox, no audio), and a `NOTICE` with their attributions and licences. A second run makes no request. It needs `ffmpeg`, a development tool that is never part of the server.
- `tools/models/.venv/bin/python -I tools/models/compare.py models/<name>/<version> OTHER.mlmodelc` compares a package's detections with another Core ML model on the public images (default 100 images): every box of confidence 0.15 or more must be within 0.01 of the picture and its confidence within 0.02. It prints a JSON summary and exits 1 on a difference.
- `tools/models/.venv/bin/python -I tools/models/package.py hash models/<name>/<version>` prints a package's hash; `package.py selftest` checks the hash code against the values `sw-vision`'s tests pin.
- `tools/models/accuracy.sh <name> PICTURES ANNOTATIONS` checks a Neural Engine package (a name ending in `-ane`) against the plain package of the same checkpoint: both look at the 5,000 pictures of COCO val2017, the plain one on the GPU and the rewrite on the Neural Engine, through the server's own detector (`analysis-bench policies`), and the rewrite's average precision must be at most 0.3 points lower, over all classes, for person and for vehicle. It takes a few minutes and writes `accuracy/<name>-<version>.json` with both packages' hashes, the figures, the Mac and whether it passed; commit that file. A build with other bytes needs a new check.
- `tools/models/publish.sh <name>` makes the download archive of a package `fetch.sh` built, for servers to pull (`spywake models pull`, and a server's own pull of its default model). It checks the package first (its files must hash to the manifest's `package_sha256`, computed in the shell the way `sw-vision` computes it; only `manifest.json`, `classes.toml` and `model.mlmodelc/`, regular files and directories with plain names; exactly one licence the server accepts; and for a package that lists `ane`, a passed accuracy check in `accuracy/` of a package with this very hash), writes `models/.publish/macos-arm64-coreml/<name>/<version>.tar` (a POSIX ustar written by `bsdtar` from an mtree spec: entries sorted by their bytes, owner and times 0, no extended attributes or Mac metadata, so the same package gives the same archive), and prints its size, its SHA-256 and the entry to paste into `crates/sw-server/src/model_pull/catalogue.toml` (for a Neural Engine package with its `checkpoint_sha256`, by which a server finds it for the plain package it has). `min_os` comes from `MIN_OS` or else from the compiled model's Core ML specification version in `model.mlmodelc/metadata.json`; that reading is unverified on a real compiled model so far (the tests use a hand-written `metadata.json`), so check the printed `min_os` against the converter's deployment target the first time, and give `MIN_OS` if they differ. It holds no credentials and uploads nothing: copy the archive to the download host, at the path the entry gives, with our own login, and mark one entry per platform `default = true` for a fresh server to pull without a command.

The Linux packages are made and published with the tools in `onnx/`, see the README there.

## The search package

`siglip2-b16-224` is of another kind (`kind = "search"` in `models.toml` and in its manifest; a package without it is a detector). It holds `picture.mlmodelc` (a 224-pixel picture to a vector, 16-bit weights, for the Neural Engine), `words.mlmodelc` (a line of 64 token numbers to a vector, 8-bit weights, for the processor) and `words.table` (the tokenizer's word list), and its manifest has the vector's length, the two cut-offs and the wording put round a search. `fetch.sh siglip2-b16-224` builds it with the scripts in `search/`: `siglip.py` is the model, `build.py` converts both halves and writes the word list, and `lines.py` makes the tokenizer's test lines for `sw-vision`.

- `search/check.py` compares the package with the original model over the 500 public COCO pictures and the lines, and writes `accuracy/siglip2-b16-224-<version>.json`. `publish.sh` refuses the package without a passed check of this very build: agreement of at least 0.99 on average and 0.98 at worst. Commit that file.
- A server tells vectors apart by the package's hash, which leaves the manifest out. A new version with other cut-offs or another wording and the same models keeps every vector; one with other models makes every server go through its events again.
- The archive is 473 MB. `cf r2 objects put` takes 300 MB at most, so it goes up through R2's S3 API, in parts.
- **Licence.** The weights and the word list come from `google/siglip2-base-patch16-224`, which is Apache-2.0. The word list is the one made for Gemma, whose models have terms of their own; whoever checks licences before a release should look at it once.

## The Enhance package

`real-esrgan-x4plus` is of a third kind (`kind = "enhance"`). It holds `model.mlmodelc`, which takes one picture of 208 × 208 pixels and gives it 4 times as large, with 16-bit weights, for the Neural Engine and the graphics chip. `fetch.sh real-esrgan-x4plus` downloads the original weights from the project's own release, checks them and builds the package with the scripts in `enhance/`: `esrgan.py` is the network and `build.py` converts it. How the server uses it, a second pass for small lettering included, is in `crates/sw-vision/src/enhance.rs`. `SW_ENHANCE_PACKAGE=<package> cargo test --release -p sw-vision -- --ignored --nocapture how_long_a_part_takes` measures it on the Mac at hand (`SW_ENHANCE_OUT=<folder>` gets the numbers as JSON), and `small_lettering` in its place checks that lettering of 5 pixels can still be read.

1. **Make it:** `tools/models/fetch.sh real-esrgan-x4plus`. The package is then in `models/real-esrgan-x4plus/2026.12.1/`.
2. **Check it:** `tools/models/enhance/check.sh real-esrgan-x4plus` compares it with the original model on 40 public pictures, on the Neural Engine and on the graphics chip (it needs `fetch.sh fixtures`), and writes `accuracy/real-esrgan-x4plus-<version>.json`. Commit that file. `publish.sh` refuses the package without a passed check of this very build.
3. **Publish it:** `tools/models/publish.sh real-esrgan-x4plus` writes the archive, 34 MB, and prints its size and SHA-256 for the server's catalogue. Upload `models/.publish/macos-arm64-coreml/real-esrgan-x4plus/2026.12.1.tar` like the others, to `macos-arm64-coreml/real-esrgan-x4plus/2026.12.1.tar`. The manifest holds the day it was built, so a package built on another day is another archive: publish the one the catalogue names, or put the new one's figures in the catalogue.

**By hand, without a download:** put the package's folder on the server as `<data directory>/models/real-esrgan-x4plus/2026.12.1/`, holding `manifest.json`, `NOTICE` and `model.mlmodelc/`, with the command line and not with Finder (see the end of this page), or run `spywake models install <folder>` there. The next press on Enhance finds it, without a restart.

There is no ONNX file of it: a server on Linux has no Enhance yet.

## Licences and notices

Each model's licence, its source and its checksum are in `models.toml` and in the package's `manifest.json`. `NOTICE.models` holds the text of the licences that ask for it with every copy (so far Real-ESRGAN's BSD-3-Clause). `fetch.sh` puts it into that package as `NOTICE`, and `publish.sh` refuses the package without it. It isn't part of `package_sha256`, so a package made before it had one is still the same model, and a server goes on using it. The text also goes with whatever document lists the notices of a release.

## The models

| Name | Input | Compute | Graph | Licence | Checkpoint |
| --- | --- | --- | --- | --- | --- |
| `rf-detr-small` | 512 | gpu | plain | Apache-2.0 | `repo.roboflow.com/rfdetr/small_coco/checkpoint_best_regular.pth`, 386 MB |
| `rf-detr-small-ane` | 512 | ane, all | Neural Engine rewrite | Apache-2.0 | the same checkpoint as `rf-detr-small` |
| `rf-detr-medium` | 576 | gpu | plain | Apache-2.0 | `repo.roboflow.com/rfdetr/medium_coco/checkpoint_best_regular.pth`, 405 MB |
| `rf-detr-medium-ane` | 576 | ane, all | Neural Engine rewrite | Apache-2.0 | the same checkpoint as `rf-detr-medium` |
| `rf-detr-large` | 704 | gpu | plain | Apache-2.0 | `repo.roboflow.com/rfdetr/rf-detr-large-2026.pth` (the 704-pixel 2026 release), 136 MB |
| `rf-detr-large-ane` | 704 | ane, all | Neural Engine rewrite | Apache-2.0 | the same checkpoint as `rf-detr-large` |
| `d-fine-s` | 640 | gpu | (one graph) | Apache-2.0 | `huggingface.co/ustc-community/dfine-small-coco` at revision `f79e65b5`, `model.safetensors` 41 MB and `config.json` |
| `siglip2-b16-224` | 224 | ane, gpu | search, two halves | Apache-2.0 | `huggingface.co/google/siglip2-base-patch16-224`, `model.safetensors` 1.5 GB |
| `real-esrgan-x4plus` | 208 | ane, gpu | enhance | BSD-3-Clause | `github.com/xinntao/Real-ESRGAN/releases/download/v0.1.0/RealESRGAN_x4plus.pth`, 67 MB |

Every checkpoint has its URL and SHA-256 in `models.toml`. The licences are stated at https://rfdetr.roboflow.com/latest/learn/pretrained/ and on the D-FINE model card. Only Apache-2.0, MIT, BSD and ISC weights are allowed; RF-DETR Nano, the YOLO models and RF-DETR XL are not carried.

A package holds one graph, and `compute` lists only the policies that graph was built and measured for. RF-DETR has two graphs of one checkpoint: the plain graph, for the GPU, and the Neural Engine rewrite. They do not give the same detections within the comparison's tolerances, so `fetch.sh` builds the rewrite when `compute` includes `ane` and the plain graph otherwise.

`convert.py` does the conversion. coremltools' free-form metadata (its version, the source framework and the conversion date) is left out of the model, because coremltools and coremlcompiler write it in a different order on every run. Without it, building the same checkpoint again gives the same package hash on the same Mac; the manifest's `converter` and `built` fields carry that information instead. The Neural Engine rewrite has a second change since 2026.12.3: the decoder's four samplings of the feature map run on the Neural Engine too (`sample_padded` in `convert.py`), where they were the only operations left on the CPU and most of a prediction's CPU time. That needs Core ML's iOS 16 operations, so these packages need macOS 13; the plain ones still run on macOS 12. Builds on another Mac or with another Xcode may still give other bytes, which is why the checkpoint hash is the reproducibility anchor and the package hash identifies what a server ran.

## Class maps

`classes/coco.toml` is the class map for models that number their outputs by COCO category id (RF-DETR: 1 is person, 3 is car, 16 is bird). `classes/coco80.toml` maps the same classes for models that number their 80 outputs 0 to 79 in COCO order (D-FINE: 0 is person, 2 is car, 14 is bird). Every label not listed is ignored. The class map is part of the package hash, so changing one means bumping the version of every model that uses it.

## Downloads and the network

Every download is `curl -q -A curl -fsSL --retry 3` over HTTPS only (no curl configuration file, a generic User-Agent, no cookies, credentials or referrer), and each file is checked against its pinned SHA-256 before it is used. If a pinned URL has moved or a checksum no longer matches, the command stops; it never looks elsewhere. The hosts are:

- `repo.roboflow.com`: the three RF-DETR checkpoints (927 MB together).
- `huggingface.co`: the D-FINE S weights and configuration (41 MB).
- `github.com`, which sends on to its own download host: Real-ESRGAN's weights (67 MB).
- `s3.amazonaws.com/images.cocodataset.org`: the 500 COCO images (78 MB). COCO's terms: https://cocodataset.org/#termsofuse; the images come from Flickr and their rights vary by image.
- `upload.wikimedia.org`: the three Commons videos (49 MB): *Street traffic* by Editor (CC BY 3.0), *Cars Passing by at Night* by Maximilian Schönherr (CC BY-SA 4.0), *Calle preciados* by OsvaldoGago (CC BY-SA 3.0).
- Through `uv`: the packages of `uv.lock` from the Python package index (`pypi.org` and `files.pythonhosted.org`; uv's cache holds about 820 MB afterwards), and Python 3.11.18 from uv's own release host, `releases.astral.sh` (77 MB once unpacked). That host is the one beyond the list above, and only `uv` contacts it: on the first run when the cache holds no Python 3.11.18, never again once the cache has it, and never from a checkout that shares a cache that has it.

The conversion, the compile and the video preparation run under `sandbox-exec` with the network denied, so nothing they load can make a request, and with these telemetry switches set (`HF_HUB_OFFLINE`, `HF_HUB_DISABLE_TELEMETRY`, `TRANSFORMERS_OFFLINE`, `DO_NOT_TRACK`, `DISABLE_TELEMETRY`, `RFDETR_DISABLE_TELEMETRY`).

## The cache, and a second checkout

Downloads are kept in the directory named by `SW_MODELS_CACHE`, by default `models/.cache` at the repository root (ignored by git): `downloads/` holds each file under its SHA-256, `uv/` is uv's package cache and `python/` the pinned Python. Point another checkout at the same directory, for example `SW_MODELS_CACHE=/path/to/first/checkout/models/.cache tools/models/fetch.sh rf-detr-small`, and it builds its environment, packages and fixtures without the network.

The environment itself is `tools/models/.venv` (ignored by git). It is for conversion and comparison on a development Mac only: nothing in it is linked into or shipped with the server. Its packages are under permissive licences except these: `certifi` (MPL-2.0), `tqdm` (MPL-2.0 and MIT) and the `av` wheel (BSD-3-Clause itself, but it bundles FFmpeg built with `libx264` and `libx265`, which are GPL, so that build of FFmpeg is GPL as a whole; `supervision`, a dependency of `rfdetr`, needs it). Because of that, nothing from this environment may be copied into anything that ships. The `ffmpeg` that `fetch.sh fixtures` runs is a development tool too. On a shared development machine, set `FETCH_WAIT_FOR` to a `pgrep -f` pattern to make each conversion and compile wait, up to 30 minutes, while a matching process runs.

## Time and disk

Measured on a MacBook Pro (M5 Max), with other work running on the machine, so treat the times as rough:

- First `fetch.sh rf-detr-small`, including the environment and the download: under a minute here on a fast connection, mostly the 386 MB download. From the cache: about 20 s. Medium, Large and D-FINE S take under 10 s each from the cache (the plain graph converts faster than the rewrite).
- First `fetch.sh fixtures`: about 50 s; again: about 2 s.
- Disk: the cache about 1.9 GB (1.1 GB of downloads, 0.8 GB of uv packages, 77 MB of Python), the environment about 0.9 GB as `du` counts it (on APFS its files are clones of uv's cache and take little extra space), the packages 20 to 58 MB each, the fixtures 87 MB.

## Copying a package

Copy a package with the command line (`cp -R`, `rsync`, `ditto`, or `spywake models install`), never in Finder. Finder writes a `.DS_Store` into folders it shows, and an extra file under `model.mlmodelc/` (or a changed `classes.toml`) makes the package fail the server's hash check.
