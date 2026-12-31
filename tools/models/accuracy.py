"""Compares a Neural Engine package's accuracy with its plain graph's, and writes the record publish.sh asks for.

    accuracy.py PLAIN_RESULTS.json REWRITE_RESULTS.json OUTPUT.json

Both results come from `analysis-bench policies --parts accuracy`: the plain package on `gpu` and the rewrite on `ane`, on
the same labelled pictures. The rewrite passes when its AP is no more than LIMIT points under the plain graph's, over every
class, for person and for vehicle (the mean over the vehicle classes of classes/coco.toml). Exits 1 when it does not. Needs
nothing beyond Python; accuracy.sh runs it.
"""

import json
import sys

LIMIT = 0.3
PERSON = ["person"]
VEHICLES = ["bicycle", "car", "motorcycle", "bus", "truck"]
FULL = 5000


def scores(results, policy):
    found = results["accuracy"]["policies"][policy]["precision"]
    by_class = found["by_class"]

    def mean(classes):
        return sum(by_class[c] for c in classes) / len(classes)

    return {
        "all_classes": found["all_classes"]["ap"],
        "server_classes": found["server_classes"]["ap"],
        "person": mean(PERSON),
        "vehicle": mean(VEHICLES),
    }


def compare(plain, rewrite):
    for name, results in (("plain", plain), ("rewrite", rewrite)):
        if not results["complete"]:
            raise SystemExit(f"the {name} results are not complete")
    if plain["accuracy"]["pictures"] != rewrite["accuracy"]["pictures"]:
        raise SystemExit("the two were not scored on the same pictures")
    a, b = scores(plain, "gpu"), scores(rewrite, "ane")
    change = {k: b[k] - a[k] for k in a}

    def package(results, policy):
        return {**{k: results["model"][k] for k in ("name", "version", "package_sha256")}, "compute": policy}

    return {
        "package": package(rewrite, "ane"),
        "plain": package(plain, "gpu"),
        "pictures": plain["accuracy"]["pictures"],
        "set": "COCO val2017",
        "machine": rewrite["machine"],
        "ap": {k: {"plain": round(a[k], 3), "neural_engine": round(b[k], 3), "change": round(change[k], 3)} for k in a},
        "most_ap_lost": LIMIT,
        # Decided on the unrounded figures, and only on the whole set.
        "passed": plain["accuracy"]["pictures"] == FULL
        and all(change[k] >= -LIMIT for k in ("all_classes", "person", "vehicle")),
    }


def main():
    if len(sys.argv) != 4:
        raise SystemExit(__doc__)
    with open(sys.argv[1]) as f, open(sys.argv[2]) as g:
        record = compare(json.load(f), json.load(g))
    with open(sys.argv[3], "w") as f:
        json.dump(record, f, indent=2)
        f.write("\n")
    for name, ap in record["ap"].items():
        print(f"{name:15} plain {ap['plain']:.2f}  Neural Engine {ap['neural_engine']:.2f}  {ap['change']:+.2f}")
    print("passed" if record["passed"] else f"FAILED: more than {LIMIT} AP lost, or not the whole picture set")
    sys.exit(0 if record["passed"] else 1)


if __name__ == "__main__":
    main()
