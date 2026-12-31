#!/usr/bin/env python3
"""Inventory the server's locked build/runtime crates, including alternate targets."""

import argparse
import json
import re
import subprocess
from pathlib import Path

root = Path(__file__).resolve().parents[3]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--output", required=True, type=Path)
args = parser.parse_args()


def cargo(*args):
    return subprocess.check_output(["cargo", *args, "--locked"], cwd=root, text=True)


metadata = json.loads(cargo("metadata", "--format-version", "1"))
packages = {(p["name"], p["version"]): p for p in metadata["packages"]}
tree = cargo(
    "tree",
    "-p",
    "sw-server",
    "--target",
    "all",
    "--edges",
    "normal,build",
    "--prefix",
    "none",
    "--format",
    "{p}",
)
selected = {m.groups() for m in re.finditer(r"^(\S+) v(\S+)", tree, re.MULTILINE)}
lines = ["package\tversion\tdeclared_license\tsource_archive"]
for name, version in sorted(selected):
    p = packages[name, version]
    if p["source"] is None:
        continue
    assert p["license"] and p["source"].startswith("registry+"), name
    lines.append(
        f"{name}\t{version}\t{p['license']}\thttps://static.crates.io/crates/{name}/{name}-{version}.crate"
    )
args.output.write_text("\n".join(lines) + "\n")
