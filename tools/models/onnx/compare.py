"""Compares what two runs of detect_stills found on the same stills, detection by detection.

  compare.py REFERENCE.jsonl OTHER.jsonl [OTHER.jsonl ...]     needs numpy and scipy

Per picture and class, the two runs' detections of 0.3 or more in either are paired by box and confidence (Hungarian), down
to 0.2 for the partner. Printed for each run: the detections compared, the largest and the 99th percentile difference of a
box's edges (as a share of the picture) and of the confidence, detections without a partner, and those on the other side of
0.5, the server's default threshold.
"""

import json
import sys
from collections import defaultdict

import numpy as np
from scipy.optimize import linear_sum_assignment


def read(path):
    found = defaultdict(list)
    with open(path) as lines:
        for line in lines:
            picture, label, confidence, box = json.loads(line)
            if confidence >= 0.2:
                found[picture, label].append((confidence, box))
    return found


def compare(reference, other):
    boxes, scores, lonely, crossed, at_half = [], [], 0, 0, 0
    for key in sorted(set(reference) | set(other)):
        a, b = reference.get(key, []), other.get(key, [])
        if max(c for c, _ in a + b) < 0.3:
            continue
        paired = set(), set()
        if a and b:
            r, o = np.array([c for c, _ in a]), np.array([c for c, _ in b])
            box = np.abs(np.array([x for _, x in a])[:, None] - np.array([x for _, x in b])[None]).max(axis=2)
            score = np.abs(r[:, None] - o[None])
            for x, y in zip(*linear_sum_assignment(box / 0.01 + score / 0.02)):
                paired[0].add(x), paired[1].add(y)
                if max(r[x], o[y]) >= 0.3:
                    boxes.append(box[x, y])
                    scores.append(score[x, y])
                    at_half += bool(r[x] >= 0.5)
                    crossed += bool((r[x] >= 0.5) != (o[y] >= 0.5))
        for side, all_of_it in zip(paired, (a, b)):
            lonely += sum(c >= 0.3 for i, (c, _) in enumerate(all_of_it) if i not in side)
    p99 = lambda v: round(float(np.percentile(v, 99)), 4)  # noqa: E731
    return {
        "detections": len(boxes), "at_half": at_half, "box_p99": p99(boxes), "box_max": round(float(max(boxes)), 3),
        "score_p99": p99(scores), "score_max": round(float(max(scores)), 3), "without_partner": lonely,
        "crossed_half": crossed,
    }


reference = read(sys.argv[1])
for path in sys.argv[2:]:
    print(json.dumps({"run": path.rsplit("/", 1)[-1], **compare(reference, read(path))}))
