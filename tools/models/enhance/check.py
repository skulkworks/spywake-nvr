"""Checks the package of Enhance's model against the checkpoint it was made from, and records it in
accuracy/<name>-<version>.json, which publish.sh asks for: over 40 public pictures (fetch.sh fixtures' COCO ones) what the
package makes on the Neural Engine and on the GPU must be the original's, by a peak signal-to-noise ratio of at least 50 dB on
average and 45 dB at worst. The time for one piece is written down too, for this Mac.

Usage: check.py PACKAGE CHECKPOINT PICTURES RECORD      check.sh runs it
"""

import json
import platform
import subprocess
import sys
import time
from pathlib import Path

import coremltools as ct
import numpy as np
import torch
from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import esrgan
from package import package_hash

PICTURES, MEAN, WORST = 40, 50.0, 45.0


def main():
    package, checkpoint, pictures, record = map(Path, sys.argv[1:])
    manifest = json.loads((package / "manifest.json").read_text())
    if package_hash(package) != manifest["package_sha256"]:
        raise SystemExit(f"{package}: its files are not its manifest's")
    side = manifest["input"]
    files = sorted(pictures.glob("*.jpg"))
    if len(files) < PICTURES:
        raise SystemExit(f"{pictures} holds {len(files)} pictures: run fetch.sh fixtures")
    pieces = []
    for file in files:
        picture = Image.open(file).convert("RGB")
        left, top = (picture.width - side) // 2, (picture.height - side) // 2
        if min(left, top) >= 0 and len(pieces) < PICTURES:
            pieces.append(picture.crop((left, top, left + side, top + side)))
    device = "mps" if torch.backends.mps.is_available() else "cpu"
    net = esrgan.load(checkpoint).to(device)
    theirs = []
    with torch.no_grad():
        for piece in pieces:
            x = torch.from_numpy(np.array(piece)).permute(2, 0, 1)[None].float().div(255).to(device)
            theirs.append(net(x).clamp(0, 1)[0].permute(1, 2, 0).mul(255).cpu().numpy())
    agree = {}
    for name, units in (("ane", ct.ComputeUnit.CPU_AND_NE), ("gpu", ct.ComputeUnit.CPU_AND_GPU)):
        model = ct.models.CompiledMLModel(str(package / "model.mlmodelc"), units)
        model.predict({"image": pieces[0]})
        ratios, times = [], []
        for piece, original in zip(pieces, theirs):
            started = time.perf_counter()
            ours = model.predict({"image": piece})["enlarged"]
            times.append(time.perf_counter() - started)
            off = np.asarray(ours.convert("RGB"), dtype=np.float32) - original
            ratios.append(20 * np.log10(255 / max(1e-6, float(np.sqrt((off**2).mean())))))
        mean, worst = float(np.mean(ratios)), float(np.min(ratios))
        agree[name] = {
            "mean_db": round(mean, 1),
            "worst_db": round(worst, 1),
            "piece_ms": round(float(np.median(times)) * 1000),
            "passed": mean >= MEAN and worst >= WORST,
        }
    result = {
        "package": {key: manifest[key] for key in ("name", "version", "package_sha256")},
        "original": manifest["checkpoint_sha256"],
        "pictures": len(pieces),
        "set": f"the middle {side} x {side} of COCO val2017 pictures, the first of fetch.sh fixtures",
        "machine": {
            "chip": subprocess.run(
                ["/usr/sbin/sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, text=True
            ).stdout.strip(),
            "macos": platform.mac_ver()[0],
        },
        "agreement": agree,
        "least": {"mean_db": MEAN, "worst_db": WORST},
        "passed": all(a["passed"] for a in agree.values()),
    }
    record.write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result["agreement"]))
    sys.exit(not result["passed"])


if __name__ == "__main__":
    main()
