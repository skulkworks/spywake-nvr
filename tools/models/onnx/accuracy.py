"""Scores a Linux package on COCO val2017 from what detect_stills found, and writes the record publish.sh asks for.

  accuracy.py RESULT.json FOUND.jsonl STILLS.names ANNOTATIONS PLAIN_RECORD.json OUTPUT.json

RESULT.json is the line detect_stills printed, FOUND.jsonl its detections, STILLS.names the list stills.py wrote, and
PLAIN_RECORD.json a record of ../accuracy.sh for the same checkpoint, whose `plain` figures are the Mac's plain package's.
The package passes when its AP is no more than 0.3 points under those, over every class, for person and for vehicle, on all
5,000 pictures. Needs pycocotools (BSD). Exits 1 when it does not pass.
"""

import json
import sys

from pycocotools.coco import COCO
from pycocotools.cocoeval import COCOeval

LIMIT = 0.3
FULL = 5000
CLASSES = {"all_classes": None, "person": [1], "vehicle": [2, 3, 4, 6, 8]}

result_path, found_path, names_path, annotations, plain_path, output = sys.argv[1:]
with open(result_path) as f:
    result = json.load(f)
with open(plain_path) as f:
    plain = json.load(f)
with open(names_path) as f:
    pictures = [(int(name), int(width), int(height)) for name, width, height in map(str.split, f)]
found = []
with open(found_path) as f:
    for line in f:
        at, label, confidence, (left, top, right, bottom) = json.loads(line)
        image, width, height = pictures[at]
        box = [left * width, top * height, (right - left) * width, (bottom - top) * height]
        found.append({"image_id": image, "category_id": label, "bbox": box, "score": confidence})
truth = COCO(annotations)
results = truth.loadRes(found)


def average_precision(classes):
    run = COCOeval(truth, results, "bbox")
    run.params.imgIds = [image for image, _, _ in pictures]
    if classes:
        run.params.catIds = classes
    run.evaluate()
    run.accumulate()
    run.summarize()
    return float(run.stats[0]) * 100


ap = {}
for name, classes in CLASSES.items():
    ours, macs = average_precision(classes), plain["ap"][name]["plain"]
    ap[name] = {"mac_plain": macs, "linux": round(ours, 3), "change": round(ours - macs, 3)}
name, version = result["model"].split("@")
record = {
    "package": {"name": name, "version": version, "package_sha256": result["package_sha256"], "platform": "linux-onnx"},
    "mac_plain": plain["plain"],
    "pictures": len(pictures),
    "set": "COCO val2017",
    "runs_on": result["runs_on"],
    "card": result["card"],
    "ap": ap,
    "most_ap_lost": LIMIT,
    "passed": len(pictures) == result["pictures"] == FULL and all(v["change"] >= -LIMIT for v in ap.values()),
}
with open(output, "w") as f:
    json.dump(record, f, indent=2)
    f.write("\n")
print(json.dumps(record["ap"]), "passed" if record["passed"] else "FAILED")
sys.exit(0 if record["passed"] else 1)
