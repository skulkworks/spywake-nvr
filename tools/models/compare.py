"""Compare a built model package's detections with a reference Core ML model on the public COCO images.

Both models get the same input: the image letterboxed into the package's square input with black bars,
as the server prepares a picture. Both outputs are decoded the same way,
as sw-vision does: centre boxes to corners, a score per
query and class, mapped back from the active area to picture fractions and clamped. A detection is a
(query, class) pair. For each image and class, the two models' detections are paired by box distance
(Hungarian assignment), so the order of the queries does not matter; detections down to 0.13 take part,
so a box that crosses 0.15 in only one model still finds its partner. The check passes when every
detection of confidence 0.15 or more, in either model, is paired with one whose box is within 0.01 of
the picture on each corner coordinate and whose confidence is within 0.02.

Usage (from the repository root, with the pinned environment):
  tools/models/.venv/bin/python -I tools/models/compare.py models/rf-detr-small/2026.12.1 REFERENCE.mlmodelc \
      [--images fixtures/public/val2017] [--count 100] [--compute cpu_and_gpu]
Prints a JSON summary and exits 1 when a box is outside the tolerances.
"""

import argparse
import json
import sys
from pathlib import Path

import coremltools as ct
import numpy as np
from PIL import Image
from scipy.optimize import linear_sum_assignment

THRESHOLD = 0.15
BOX_TOLERANCE = 0.01
SCORE_TOLERANCE = 0.02
# COCO category ids in model order; RF-DETR numbers its outputs by these ids, D-FINE by position.
CATEGORIES = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 27, 28,
    31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55,
    56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 67, 70, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 84,
    85, 86, 87, 88, 89, 90,
]
UNITS = {
    "all": ct.ComputeUnit.ALL,
    "cpu_only": ct.ComputeUnit.CPU_ONLY,
    "cpu_and_gpu": ct.ComputeUnit.CPU_AND_GPU,
    "cpu_and_ne": ct.ComputeUnit.CPU_AND_NE,
}


def letterbox(path, side):
    with Image.open(path) as image:
        image = image.convert("RGB")
        width, height = image.size
        scale = side / max(width, height)
        active = (max(1, round(width * scale)), max(1, round(height * scale)))
        canvas = Image.new("RGB", (side, side), (0, 0, 0))
        canvas.paste(image.resize(active, Image.BILINEAR), ((side - active[0]) // 2, (side - active[1]) // 2))
    return canvas, width / height


def decode(out, family, ratio):
    """Returns corner boxes in picture fractions (queries x 4) and scores (queries x classes)."""
    boxes = np.asarray(out["boxes"], dtype=np.float64)[0]
    scores = np.asarray(out["scores"], dtype=np.float64)[0]
    corners = np.concatenate([boxes[:, :2] - boxes[:, 2:] / 2, boxes[:, :2] + boxes[:, 2:] / 2], axis=1)
    # The prototype's unletterbox: the active area's share of the input on each axis.
    extent = np.array([min(ratio, 1.0), min(1.0 / ratio, 1.0)] * 2)
    corners = np.clip((corners - (1 - extent) / 2) / extent, 0.0, 1.0)
    if family == "rf-detr":
        valid = np.zeros(scores.shape[1], dtype=bool)
        valid[[c for c in CATEGORIES if c < scores.shape[1]]] = True
        scores = np.where(valid, scores, 0.0)
    return corners, scores


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("package")
    parser.add_argument("reference")
    parser.add_argument("--images", default="fixtures/public/val2017")
    parser.add_argument("--count", type=int, default=100)
    parser.add_argument("--compute", choices=sorted(UNITS), default="cpu_and_gpu")
    args = parser.parse_args()
    if args.count < 1:
        parser.error("--count must be 1 or more")

    package = Path(args.package)
    manifest = json.loads((package / "manifest.json").read_text())
    side, family = manifest["input"], manifest["family"]
    unit = UNITS[args.compute]
    new = ct.models.CompiledMLModel(str(package / "model.mlmodelc"), compute_units=unit)
    reference = ct.models.CompiledMLModel(args.reference, compute_units=unit)

    images = sorted(Path(args.images).glob("*.jpg"))[: args.count]
    if len(images) < args.count:
        raise SystemExit(f"only {len(images)} images in {args.images}; run tools/models/fetch.sh fixtures")
    compared = failures = 0
    unpaired = []
    worst_box = worst_score = 0.0
    worst_box_at = worst_score_at = None
    for path in images:
        image, ratio = letterbox(path, side)
        new_boxes, new_scores = decode(new.predict({"image": image}), family, ratio)
        ref_boxes, ref_scores = decode(reference.predict({"image": image}), family, ratio)
        if new_scores.shape != ref_scores.shape:
            raise SystemExit(f"output sizes differ: {new_scores.shape} and {ref_scores.shape}")
        floor = THRESHOLD - SCORE_TOLERANCE
        for label in np.nonzero(((new_scores >= THRESHOLD) | (ref_scores >= THRESHOLD)).any(axis=0))[0]:
            a = np.nonzero(new_scores[:, label] >= floor)[0]
            b = np.nonzero(ref_scores[:, label] >= floor)[0]
            box = np.abs(new_boxes[a][:, None, :] - ref_boxes[b][None, :, :]).max(axis=2)
            score = np.abs(new_scores[a, label][:, None] - ref_scores[b, label][None, :])
            # Each difference counts in units of its tolerance, so neither dominates the pairing.
            rows, cols = linear_sum_assignment(box / BOX_TOLERANCE + score / SCORE_TOLERANCE)
            strong_a = new_scores[a, label] >= THRESHOLD
            strong_b = ref_scores[b, label] >= THRESHOLD
            where = f"{path.name} label {label}"
            # Pairs with a detection of 0.15 or more on either side are compared.
            for r, c in zip(rows, cols):
                if not (strong_a[r] or strong_b[c]):
                    continue
                compared += 1
                failures += int(box[r, c] > BOX_TOLERANCE or score[r, c] > SCORE_TOLERANCE)
                if box[r, c] > worst_box:
                    worst_box, worst_box_at = float(box[r, c]), where
                if score[r, c] > worst_score:
                    worst_score, worst_score_at = float(score[r, c]), where
            # A detection of 0.15 or more left without a partner fails.
            lonely = int(strong_a.sum() - strong_a[rows].sum() + strong_b.sum() - strong_b[cols].sum())
            compared += lonely
            failures += lonely
            unpaired.extend([where] * lonely)

    summary = {
        "package": manifest["name"] + "@" + manifest["version"],
        "package_sha256": manifest["package_sha256"],
        "reference": Path(args.reference).name,
        "compute": args.compute,
        "images": len(images),
        "boxes_compared": compared,
        "outside_tolerance": failures,
        "unpaired": len(unpaired),
        "first_unpaired": unpaired[:5],
        "largest_box_difference": round(worst_box, 6),
        "largest_box_difference_at": worst_box_at,
        "largest_confidence_difference": round(worst_score, 6),
        "largest_confidence_difference_at": worst_score_at,
        "tolerances": {"box": BOX_TOLERANCE, "confidence": SCORE_TOLERANCE, "threshold": THRESHOLD},
    }
    print(json.dumps(summary, indent=2))
    sys.exit(1 if failures or not compared else 0)


def compare_detections():
    """The agreement check: a detector's own detections, read from a JSON file, in place of the package model's.

    The JSON (written by sw-vision's ignored agreement test) holds, per image, the detector's detections as
    [left, top, right, bottom, confidence, label] in picture fractions, the picture's aspect, and the path of the
    BGRA input the detector built (side x side x 4 bytes). The reference model gets that same input
    (--reference-input detector, the default), so both see the same pixels; with --reference-input jpeg it gets this
    script's own letterbox of the JPEG (cropped to even sides, as the test's pictures are), which shows what the
    JPEG to NV12 to BGRA path changes. Pairing and tolerances are those of main().

    Usage:
      tools/models/.venv/bin/python -I tools/models/compare.py PACKAGE REFERENCE.mlmodelc --detections FILE.json \
          [--compute cpu_and_gpu] [--reference-input detector|jpeg] [--images DIR]
    """
    parser = argparse.ArgumentParser()
    parser.add_argument("package")
    parser.add_argument("reference")
    parser.add_argument("--detections", required=True)
    parser.add_argument("--images", default="fixtures/public/val2017")
    parser.add_argument("--compute", choices=sorted(UNITS), default="cpu_and_gpu")
    parser.add_argument("--reference-input", choices=["detector", "jpeg"], default="detector")
    args = parser.parse_args()

    package = Path(args.package)
    manifest = json.loads((package / "manifest.json").read_text())
    side, family = manifest["input"], manifest["family"]
    reference = ct.models.CompiledMLModel(args.reference, compute_units=UNITS[args.compute])
    entries = json.loads(Path(args.detections).read_text())["images"]
    if not entries:
        raise SystemExit(f"no images in {args.detections}")

    compared = failures = detections = 0
    unpaired = []
    worst_box = worst_score = 0.0
    worst_box_at = worst_score_at = None
    for entry in entries:
        if args.reference_input == "detector":
            raw = Path(entry["input"]).read_bytes()
            image = Image.frombytes("RGBA", (side, side), raw, "raw", "BGRA").convert("RGB")
        else:
            with Image.open(Path(args.images) / entry["image"]) as source:
                source = source.convert("RGB")
                width, height = source.size
                source = source.crop((0, 0, width - width % 2, height - height % 2))
                width, height = source.size
                scale = side / max(width, height)
                active = (max(1, round(width * scale)), max(1, round(height * scale)))
                image = Image.new("RGB", (side, side), (0, 0, 0))
                image.paste(source.resize(active, Image.BILINEAR), ((side - active[0]) // 2, (side - active[1]) // 2))
        ref_boxes, ref_scores = decode(reference.predict({"image": image}), family, entry["aspect"])
        found = np.asarray(entry["detections"], dtype=np.float64).reshape(-1, 6)
        detections += len(found)
        labels = found[:, 5].astype(int)
        if (labels < 0).any() or (labels >= ref_scores.shape[1]).any():
            raise SystemExit(f"{entry['image']}: a label outside the reference's {ref_scores.shape[1]} columns")
        new_boxes = found[:, :4]
        new_scores = np.zeros((len(found), ref_scores.shape[1]))
        new_scores[np.arange(len(found)), labels] = found[:, 4]
        floor = THRESHOLD - SCORE_TOLERANCE
        # The detector's rows are its detections, not queries, so the two sides are combined per column.
        for label in np.nonzero((new_scores >= THRESHOLD).any(axis=0) | (ref_scores >= THRESHOLD).any(axis=0))[0]:
            a = np.nonzero(new_scores[:, label] >= floor)[0]
            b = np.nonzero(ref_scores[:, label] >= floor)[0]
            box = np.abs(new_boxes[a][:, None, :] - ref_boxes[b][None, :, :]).max(axis=2)
            score = np.abs(new_scores[a, label][:, None] - ref_scores[b, label][None, :])
            rows, cols = linear_sum_assignment(box / BOX_TOLERANCE + score / SCORE_TOLERANCE)
            strong_a = new_scores[a, label] >= THRESHOLD
            strong_b = ref_scores[b, label] >= THRESHOLD
            where = f"{entry['image']} label {label}"
            for r, c in zip(rows, cols):
                if not (strong_a[r] or strong_b[c]):
                    continue
                compared += 1
                failures += int(box[r, c] > BOX_TOLERANCE or score[r, c] > SCORE_TOLERANCE)
                if box[r, c] > worst_box:
                    worst_box, worst_box_at = float(box[r, c]), where
                if score[r, c] > worst_score:
                    worst_score, worst_score_at = float(score[r, c]), where
            lonely = int(strong_a.sum() - strong_a[rows].sum() + strong_b.sum() - strong_b[cols].sum())
            compared += lonely
            failures += lonely
            unpaired.extend([where] * lonely)

    summary = {
        "package": manifest["name"] + "@" + manifest["version"],
        "package_sha256": manifest["package_sha256"],
        "detector": "sw-vision CoreMlDetector",
        "reference": Path(args.reference).name,
        "reference_input": args.reference_input,
        "compute": args.compute,
        "images": len(entries),
        "detector_detections": detections,
        "boxes_compared": compared,
        "outside_tolerance": failures,
        "unpaired": len(unpaired),
        "first_unpaired": unpaired[:5],
        "largest_box_difference": round(worst_box, 6),
        "largest_box_difference_at": worst_box_at,
        "largest_confidence_difference": round(worst_score, 6),
        "largest_confidence_difference_at": worst_score_at,
        "tolerances": {"box": BOX_TOLERANCE, "confidence": SCORE_TOLERANCE, "threshold": THRESHOLD},
    }
    print(json.dumps(summary, indent=2))
    sys.exit(1 if failures or not compared else 0)


if __name__ == "__main__":
    # The agreement check's mode, with --detections FILE or --detections=FILE; everything else is main()'s.
    if any(a == "--detections" or a.startswith("--detections=") for a in sys.argv[1:]):
        compare_detections()
    else:
        main()
