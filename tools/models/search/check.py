"""Checks a search package against the model it was made from, and records it in accuracy/<name>-<version>.json, which
publish.sh asks for: over PICTURES (fetch.sh fixtures' 500 COCO pictures) the vectors of the picture half on the Neural
Engine and on the GPU must agree with the original's (cosine) by at least 0.99 on average and 0.98 at worst, and those of the
words half on the processor by 0.99 and 0.98 over the lines of tokens.tsv.

Usage: check.py PACKAGE WEIGHTS PICTURES RECORD      WEIGHTS holds model.safetensors and tokenizer.json
"""

import csv
import json
import platform
import subprocess
import sys
from pathlib import Path

import coremltools as ct
import numpy as np
import torch

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import siglip
from package import package_hash

LINES = Path(__file__).resolve().parents[3] / "crates/sw-vision/src/search/tokens.tsv"
MEAN, WORST = 0.99, 0.98


def agreement(ours, theirs):
    cosine = (ours * theirs).sum(1) / np.linalg.norm(ours, axis=1) / np.linalg.norm(theirs, axis=1)
    mean, worst = float(cosine.mean()), float(cosine.min())
    return {"mean": round(mean, 5), "worst": round(worst, 5), "passed": mean >= MEAN and worst >= WORST}


def main():
    package, weights, pictures, record = map(Path, sys.argv[1:])
    manifest = json.loads((package / "manifest.json").read_text())
    if package_hash(package) != manifest["package_sha256"]:
        raise SystemExit(f"{package}: its files are not its manifest's")
    files = sorted(pictures.glob("*.jpg"))
    if len(files) < 500:
        raise SystemExit(f"{pictures} holds {len(files)} pictures, not 500: run fetch.sh fixtures")
    device = "mps" if torch.backends.mps.is_available() else "cpu"
    net = siglip.load(weights).to(device)
    squares = [siglip.square(f) for f in files]
    with torch.no_grad():
        original = siglip.Picture(net)
        batches = [torch.cat([siglip.tensor(p) for p in squares[k : k + 25]]) for k in range(0, len(squares), 25)]
        theirs = np.concatenate([original(b.to(device)).float().cpu().numpy() for b in batches])
    agree = {}
    for name, units in (("ane", ct.ComputeUnit.CPU_AND_NE), ("gpu", ct.ComputeUnit.CPU_AND_GPU)):
        model = ct.models.CompiledMLModel(str(package / "picture.mlmodelc"), units)
        agree[name] = agreement(np.stack([model.predict({"image": p})["vector"][0] for p in squares]), theirs)

    with LINES.open(newline="", encoding="utf-8") as f:
        rows = list(csv.reader(f, delimiter="\t", quoting=csv.QUOTE_NONE))
    lines = [json.loads(row[0]) for row in rows]
    ids = siglip.tokenizer(weights)(lines)
    with torch.no_grad():
        theirs = siglip.Words(net)(torch.from_numpy(ids).to(device)).float().cpu().numpy()
    model = ct.models.CompiledMLModel(str(package / "words.mlmodelc"), ct.ComputeUnit.CPU_ONLY)
    agree["words"] = agreement(np.stack([model.predict({"ids": i[None]})["vector"][0] for i in ids]), theirs)

    result = {
        "package": {key: manifest[key] for key in ("name", "version", "package_sha256")},
        "original": manifest["checkpoint_sha256"],
        "pictures": len(files),
        "set": "COCO val2017, the 500 of fetch.sh fixtures",
        "lines": len(lines),
        "machine": {
            "chip": subprocess.run(
                ["/usr/sbin/sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, text=True
            ).stdout.strip(),
            "macos": platform.mac_ver()[0],
        },
        "agreement": agree,
        "least": {"mean": MEAN, "worst": WORST},
        "passed": all(a["passed"] for a in agree.values()),
    }
    record.write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result["agreement"]))
    sys.exit(not result["passed"])


if __name__ == "__main__":
    main()
