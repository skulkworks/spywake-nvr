#!/usr/bin/env python3
"""Checks the licence of everything Spywake links or ships against the one list, tools/licences.toml.

usage: tools/licences.py [PART ...]      all parts when none is named

  server-mac     the Mac server and its app, with the web client and the models it offers
  server-linux   the Linux server, with the same and ONNX Runtime

Fails (1) with the library, its version, its licence and what pulled it in. Reads only what is on this machine; cargo
downloads a library when the lock file names one that isn't here yet, as a build would. What cargo answers is kept in
local/build/licences until a lock file or manifest changes; everything is judged again each time.
"""

import fnmatch
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from collections import namedtuple
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

try:
    import tomllib
except ImportError:
    sys.exit("error: licences.py needs Python 3.11 or later")

ROOT = Path(__file__).resolve().parents[1]
LIST = tomllib.loads((ROOT / "tools/licences.toml").read_text())
PARTS = ["server-mac", "server-linux"]
SERVER = ["-p", "sw-server", "--features", "web-ui"]
# (name for people, folder of the lock file, target, what is built)
RUST = {
    "server-mac": [("the Mac server", ".", "aarch64-apple-darwin", SERVER)],
    "server-linux": [("the Linux server", ".", "x86_64-unknown-linux-gnu", SERVER)],
}
SERVER_FILES = ["web/src", "crates/*/src", "brand"]
FILES = {
    "server-mac": [*SERVER_FILES, "apps/mac-server"],
    "server-linux": SERVER_FILES,
}
# Folders with a crate of ours that aren't in crates/.
OURS = []
# Libraries of ours that an app links ready built.
BUILT = []
# Work for parts that another program adds: a part's name, and what gives its work for a folder.
MORE = {}
# Not text of our own by their kind. Our web code is TypeScript and our programs are Rust and Swift.
KINDS = set("ttf otf woff woff2 svg png jpg jpeg webp gif ico icns pdf mp3 wav caf m4a aiff mp4 mov wasm dylib so a o "
            "table dat bin onnx js mjs cjs c cc cpp m mm h".split())
NOTICE = re.compile(rb"copyright (\(c\)|\xc2\xa9|[0-9]{4})|SPDX-License-Identifier|licensed under the", re.I)
COMPILERS = {"cc", "cmake"}

# `by` is the chain that pulled it in, `sha256` only for a file that is pinned.
Item = namedtuple("Item", "kind name version licence by sha256", defaults=("", None))


class Problem(Exception):
    """Something that can't be read, so it can't be called allowed either."""


def allowed(expression, more=(), licences=None):
    """Whether an SPDX expression can be met with allowed licences only, `more` among them. An unknown form is not."""
    good = set(LIST["allowed"] if licences is None else licences) | set(more)
    words = re.findall(r"\(|\)|[^\s()]+", (expression or "").replace("/", " OR "))
    words = " ".join(words).replace(" WITH ", "~WITH~").split()

    def either():
        ok = both()
        while words and words[0] == "OR":
            words.pop(0)
            ok = both() or ok
        return ok

    def both():
        ok = one()
        while words and words[0] == "AND":
            words.pop(0)
            ok = one() and ok
        return ok

    def one():
        word = words.pop(0)
        if word == "(":
            ok = either()
            if words.pop(0) != ")":
                raise ValueError
            return ok
        return word.replace("~", " ") in good

    try:
        return either() and not words
    except (IndexError, ValueError):  # it ends too early, or isn't one
        return False


def exception(item, exceptions=None):
    """The entry that is meant for exactly this item, if there is one."""
    for entry in LIST["exception"] if exceptions is None else exceptions:
        if (entry["name"] == item.name and fnmatch.fnmatchcase(item.version, entry["version"])
                and entry.get("sha256") == item.sha256):
            return entry
    return None


def permitted(item, exceptions=None):
    """(whether it may go in, the exception that was needed for it)"""
    if item.licence == "own":
        return True, None
    if item.kind == "model":
        return item.licence in LIST["models"], None
    if allowed(item.licence):
        return True, None
    entry = exception(item, exceptions)
    ok = entry is not None and allowed(item.licence, [entry["licence"]])
    return ok, entry if ok else None


def refusal(item, exceptions=None):
    said = f"is under {item.licence}, which isn't allowed" if item.licence else "declares no licence"
    text = f"error: {item.name} {item.version} ({item.kind}) {said}"
    near = [e for e in (LIST["exception"] if exceptions is None else exceptions) if e["name"] == item.name]
    if near:
        text += "\n    the exception for it is only for " + ", ".join(
            f"version {e['version']} under {e['licence']}" + (" with the approved checksum" if "sha256" in e else "") for e in near)
    return text + (f"\n    pulled in by: {item.by}" if item.by else "")


# Rust


def cargo_tree(root, folder, target, what):
    """What `cargo tree` says, kept until a manifest or a lock file changes."""
    manifests = sorted([*root.glob("Cargo.*"), *root.glob("*/*/Cargo.*"), *root.glob("*/*/*/Cargo.toml"),
                        *root.glob(".cargo/config.toml")])
    command = ["tree", "--locked", *what, "--target", target, "-e", "normal,build", "--prefix", "depth",
               "-f", "\t{p}\t{l}\t"]
    key = hashlib.sha256(json.dumps([str(root), folder, command]).encode())
    for path in manifests:
        key.update(f"\0{path}\0".encode() + path.read_bytes())
    kept = root / "local/build/licences" / (hashlib.sha256(f"{folder} {target} {what}".encode()).hexdigest()[:16] + ".txt")
    head = key.hexdigest() + "\n"
    if kept.is_file() and (text := kept.read_text()).startswith(head):
        return text[len(head):]
    for offline in (["--offline"], []):
        run = subprocess.run(["cargo", *command, *offline], cwd=root / folder, capture_output=True, text=True)
        if run.returncode == 0:
            break
    else:
        raise Problem(f"cargo can't list the libraries for {target}:\n{run.stderr.strip()}")
    kept.parent.mkdir(parents=True, exist_ok=True)
    fresh = kept.with_suffix(f".{os.getpid()}-{time.monotonic_ns()}")
    fresh.write_text(head + run.stdout)
    fresh.replace(kept)
    return run.stdout


def rust(text, where, root, inside=None):
    """The libraries in `cargo tree`'s answer. Our own crates are left out, by where they are and not by their licence."""
    known = {entry["library"]: entry for entry in (LIST["inside"] if inside is None else inside)}
    above, found = [], []
    for line in text.splitlines():
        if not line.strip():
            continue
        depth, package, licence = line.split("\t")[:3]
        name, version, *rest = package.split(" ", 2)
        version = version.removeprefix("v")
        above = above[:int(depth)]
        by = " > ".join([where, *(f"{n} {v}" for n, v in above)])
        if name in COMPILERS and above and above[-1][0] not in COMPILERS:
            parent, its = above[-1]
            entry = known.get(parent)
            if entry is None:
                raise Problem(f"{parent} {its} compiles C code whose licence isn't written down.\n    pulled in by: {by}\n"
                              "    Look at that code's licence and add an [[inside]] entry to tools/licences.toml.")
            found.append(Item("C code", entry["holds"], its, entry["licence"], by))
        above.append((name, version))
        path = re.search(r"\((/[^)]*)\)", rest[0]) if rest else None
        ours = path and (name.startswith("sw-") and Path(path[1]).parent == root / "crates" or Path(path[1]) in {root / folder for folder in OURS})
        if not ours:
            found.append(Item("Rust", name, version, licence, by))
    if not found and not above:
        raise Problem(f"cargo listed nothing for {where}")
    return found


# JavaScript

IMPORT = re.compile(r"""^\s*(?:@?import\s+|(?:import|export)\b(?!\s+type\b)[^'"();=]*\bfrom\s*)['"]([^'"\n]+)['"]"""
                    r"""|\bimport\(\s*['"]([^'"\n]+)['"]\s*\)""", re.M)


def imported(folder):
    """The packages that the source files in a folder name."""
    names = {}
    for path in walk(folder):
        if path.suffix in (".ts", ".js", ".mjs", ".svelte", ".css"):
            for match in IMPORT.finditer(path.read_text(errors="replace")):
                name = match[1] or match[2]
                if not re.match(r"[./$#]|(node|virtual|cloudflare|https?|data):", name):
                    names.setdefault("/".join(name.split("/")[:2 if name[0] == "@" else 1]), path)
    return names


def javascript(root, folder, where, bundlers=()):
    """What is in a bundle: `dependencies` and whatever the source imports, with all they need. `devDependencies` that no
    source file imports are build tools and stay out, but for the bundlers that add code of their own."""
    home = root / folder
    wanted = json.loads((home / "package.json").read_text()).get("dependencies", {})
    roots = {**{name: f"{folder}/package.json" for name in wanted},
             **{name: str(path.relative_to(root)) for name, path in imported(home / "src").items() if name not in wanted}}
    if not roots:
        return []
    lock = (home / "pnpm-lock.yaml").read_text() if (home / "pnpm-lock.yaml").is_file() else ""
    install = f"Run: pnpm --dir {folder} install --frozen-lockfile"
    found, seen = [], set()

    def visit(name, start, by, needed=True, alone=False):
        for place in [start, *start.parents]:
            if (at := place / "node_modules" / name / "package.json").is_file():
                break
        else:
            if needed:
                raise Problem(f"{name}, which {by} needs, isn't installed. {install}")
            return
        at = at.resolve()
        if at in seen:
            return
        seen.add(at)
        package = json.loads(at.read_text())
        version = package["version"]
        if not re.search(rf"(?<![\w/-]){re.escape(name)}@{re.escape(version)}(?![\w.])", lock):
            raise Problem(f"{name} {version} is installed but not in {folder}/pnpm-lock.yaml. {install}")
        licence = package.get("license") or package.get("licenses") or ""
        if isinstance(licence, dict):
            licence = [licence]
        if isinstance(licence, list):
            licence = " OR ".join(each["type"] if isinstance(each, dict) else each for each in licence)
        found.append(Item("web package", name, version, licence, by))
        if alone:
            return
        for kind in ("dependencies", "peerDependencies", "optionalDependencies"):
            for each in package.get(kind, {}):
                visit(each, at.parent, f"{by} > {name} {version}", kind == "dependencies"
                      and each not in package.get("optionalDependencies", {}))

    for name, source in roots.items():
        visit(name, home, f"{where} > {source}")
    for name in bundlers:
        visit(name, home, f"{where}, as its bundler", alone=True)
    return found


def backup_page(root):
    """The page beside backup copies is committed as built. It names each package inside, from esbuild's own account."""
    path = "crates/sw-backup/page/open-a-backup.html"
    page = (root / path).read_text()
    found = [Item("web package", *match, path) for match in re.findall(r"^(@?[\w./-]+) (\d\S*) \((.+)\)$", page, re.M)]
    if not found:
        raise Problem(f"{path} doesn't say which packages are inside")
    return found


# Swift


def written(text):
    """The SPDX name of a licence file, all of them when it holds several, or nothing when it is an unknown one."""
    flat = " ".join(text.split())
    found = []
    if re.search(r"Apache License,? Version 2\.0", flat, re.I):
        found.append("Apache-2.0")
    if "Permission is hereby granted, free of charge" in flat:
        found.append("MIT")
    if "Permission to use, copy, modify, and" in flat:
        found.append("ISC")
    if "Redistribution and use in source and binary forms" in flat:
        found.append("BSD-3-Clause" if re.search(r"Neither the name|may not be used to endorse", flat, re.I) else "BSD-2-Clause")
    for words, name in (("GNU AFFERO GENERAL PUBLIC LICENSE", "AGPL"), ("GNU LESSER GENERAL PUBLIC LICENSE", "LGPL"),
                        ("GNU GENERAL PUBLIC LICENSE", "GPL"), ("Mozilla Public License", "MPL"),
                        ("Eclipse Public License", "EPL"), ("Commons Clause", "Commons-Clause"),
                        ("NonCommercial", "CC-BY-NC")):
        if words.lower() in flat.lower():
            found.append(name)
    return " AND ".join(found)


def swift(root, lock, manifests, who, hint):
    """The Swift packages in a lock file, each by the licence file of exactly the commit that is locked. `manifests` are
    the Package.swift and project.yml files that name them: what they name has to be in it."""
    pins = json.loads((root / lock).read_text())["pins"]
    texts = [(root / path).read_text() for path in manifests]
    named = [url for text in texts for url in re.findall(r"\.package\([^)]*url:\s*\"([^\"]+)\"", text)
             + re.findall(r"^\s+(?:url|github):\s*(\S+)", text, re.M)]
    address = lambda url: url.strip("\"'").lower().removesuffix(".git").removeprefix("https://github.com/")
    locked = {address(pin["location"]) for pin in pins}
    for url in named:
        if address(url) not in locked:
            raise Problem(f"the Swift package {url} isn't in {lock}, so its licence can't be checked")
    # A library that comes ready built has no lock file. One of our own is checked with the Rust ones.
    built = [f for text in texts for f in re.findall(r"^\s*-?\s*(?:framework|carthage):\s*(\S+)", text, re.M) if f not in BUILT]
    if built or any("binaryTarget" in text for text in texts):
        raise Problem(f"{who} links a library that comes ready built ({', '.join(built) or 'a binaryTarget'}): its licence can't be read")
    folders = [folder for pattern in ("apps/*/*/.build/%s", "local/build/*/SourcePackages/%s")
               for kind in ("repositories", "checkouts") for folder in root.glob(pattern % kind + "/*")]
    if given := os.environ.get("SPYWAKE_SOURCE_PACKAGES"):  # where Xcode has them, during a build
        folders += [folder for kind in ("repositories", "checkouts") for folder in Path(given, kind).glob("*")]
    folders += Path.home().glob("Library/Caches/org.swift.swiftpm/repositories/*")

    def read(pin):
        name, state = pin["identity"], pin["state"]
        for folder in folders:
            if not folder.name.lower().startswith(address(pin["location"]).split("/")[-1]):
                continue
            git = lambda *args: subprocess.run(["git", "-C", folder, *args], capture_output=True, text=True, errors="replace")
            tree = git("ls-tree", "--name-only", state["revision"])
            if tree.returncode:
                continue
            files = [f for f in tree.stdout.splitlines() if re.match(r"(licen[cs]e|copying)(\.\w+)?$", f, re.I)]
            licences = [written(git("show", f"{state['revision']}:{f}").stdout) for f in files]
            needs = re.findall(r"url:\s*\"([^\"]+)\"", git("show", f"{state['revision']}:Package.swift").stdout)
            return pin, " AND ".join(licences) if licences and all(licences) else "", {address(url) for url in needs}
        raise Problem(f"the Swift package {name} isn't on this machine yet, so its licence can't be read. "
                      f"Run: {hint}")

    with ThreadPoolExecutor() as pool:
        packages = list(pool.map(read, pins))
    direct = {address(url) for url in named}
    found = []
    for pin, licence, _ in packages:
        mine = address(pin["location"])
        by = [other["identity"] for other, _, needs in packages if mine in needs]
        found.append(Item("Swift", pin["identity"], pin["state"].get("version", pin["state"]["revision"][:12]), licence,
                          who + ("" if mine in direct else " > " + " or ".join(by or ["another package"]))))
    return found


# Files, models and ONNX Runtime


def walk(folder):
    for place, folders, files in os.walk(folder):
        # What a release script made was checked as it was built.
        made = ("build",) if Path(place).name in ("ServerRelease", "MacRelease") else ()
        folders[:] = [f for f in folders if f not in ("node_modules", ".build", "test-results", *made)]
        yield from (Path(place) / name for name in files if name != ".DS_Store")


def files(root, patterns, entries=None):
    """Fonts, pictures and other people's source: each needs a [[file]] entry."""
    entries = LIST["file"] if entries is None else entries
    found, missing = {}, []
    for folder in sorted({folder for pattern in patterns for folder in root.glob(pattern)}):
        for path in walk(folder):
            name = path.relative_to(root).as_posix()
            if path.suffix.lower().lstrip(".") not in KINDS and "/vendor/" not in name and not NOTICE.search(path.read_bytes()):
                continue
            entry = next((e for e in entries if any(fnmatch.fnmatchcase(name, p) for p in e["paths"])), None)
            if entry:
                found[entry["name"]] = Item("file", entry["name"], entry.get("version", ""), entry["licence"], name)
            elif not name.endswith(".d.ts"):
                missing.append(name)
    if missing:
        raise Problem("no licence is written down for\n" + "".join(f"    {name}\n" for name in sorted(missing)) +
                      '    Add it to a [[file]] entry in tools/licences.toml: licence = "own" only for what was made for Spywake.')
    return list(found.values())


def models(root):
    """The models the server offers, and those tools/models can build."""
    return [Item("model", model["name"], model["version"], model.get("licence", ""), path)
            for path in ("crates/sw-server/src/model_pull/catalogue.toml", "tools/models/models.toml")
            for model in tomllib.loads((root / path).read_text()).get("model", [])]


def onnxruntime(root):
    """The libraries that tools/onnxruntime/fetch.sh pins, with the version in the wheel's name."""
    path = "tools/onnxruntime/fetch.sh"
    script = (root / path).read_text()
    wheels = {name.lower(): version for name, version in re.findall(r"^(\w+)_URL=\S*/[a-z_]+-([\d.]+)-", script, re.M)}
    found = [Item("ONNX Runtime", name, wheels.get(wheel, "unknown"), "MIT AND MPL-2.0", path, sha256)
             for name, sha256, wheel in re.findall(r"^(\S+\.so\S*) ([0-9a-f]{64}) (\w+) ", script, re.M)]
    if not found:
        raise Problem(f"{path} pins no library any more: licences.py has to learn how ONNX Runtime comes now")
    return found


def lists_agree(root):
    """The programs that hold a list of licences themselves have the same one."""
    quoted = lambda text: set(re.findall(r"[\"']([^\"']+)[\"']", text))
    want, problems = set(LIST["models"]), []
    for path, pattern, read in (
            ("crates/sw-vision/src/package.rs", r"ALLOWED_LICENCES[^=]*=\s*\[(.*?)\]", quoted),
            ("tools/models/package.py", r"^LICENCES = \{(.*?)\}", quoted),
            ("tools/models/publish.sh", r"case \$licence in\s*(.*?)\)", lambda text: set(re.split(r"[\s|]+", text)))):
        match = re.search(pattern, (root / path).read_text(), re.S | re.M)
        if not match or read(match[1]) != want:
            problems.append(f"{path} has another list of licences for models than tools/licences.toml")
    if not want <= set(LIST["allowed"]):
        problems.append("tools/licences.toml allows a licence for models that isn't allowed in general")
    if problems:
        raise Problem("\n    ".join(problems))
    return []


def jobs(parts, root):
    """Each piece of work once, whichever parts need it."""
    work = {}
    for part in parts:
        for where, folder, target, what in RUST.get(part, []):
            work[where, target] = lambda a=(where, folder, target, what): rust(cargo_tree(root, *a[1:]), a[0], root)
        if part.startswith("server"):
            work["web"] = lambda: javascript(root, "web", "the web client", LIST["bundlers"])
            work["page"] = lambda: backup_page(root)
            work["models"] = lambda: models(root)
            work["lists"] = lambda: lists_agree(root)
        if part == "server-linux":
            work["onnxruntime"] = lambda: onnxruntime(root)
        if part == "server-mac":
            work["updater"] = lambda: swift(
                root, "apps/mac-server/Config/Sparkle.resolved",
                ["apps/mac-server/project.yml", "apps/mac-server/ServerStatus/Package.swift"], "Spywake Server",
                "apps/mac-server/generate.sh && xcodebuild -resolvePackageDependencies -project apps/mac-server/SpywakeServer.xcodeproj")
        if part in MORE:
            work |= MORE[part](root)
    folders = sorted({folder for part in parts for folder in FILES.get(part, [])})
    if folders:
        work["files"] = lambda: files(root, folders)
    return work


def main(arguments, root=ROOT):
    if any(part not in PARTS for part in arguments):
        print(__doc__ + "\nHere the parts are: " + ", ".join(PARTS))
        return 0 if arguments in (["--help"], ["-h"]) else 2
    started = time.monotonic()
    parts = arguments or PARTS
    for entry in LIST["exception"]:
        if "reason" not in entry or not ("settle" in entry or {"approved", "by"} <= entry.keys()):
            print(f"error: the exception for {entry['name']} doesn't say why, or who approved it and when", file=sys.stderr)
            return 1
    items, problems = [], []
    with ThreadPoolExecutor() as pool:
        for job in [pool.submit(work) for work in jobs(parts, root).values()]:
            try:
                items += job.result()
            except Problem as problem:
                problems.append(f"error: {problem}")
    used, refused = {}, {}
    for item in items:
        ok, entry = permitted(item)
        if not ok:
            refused.setdefault((item.kind, item.name, item.version), item)
        elif entry:
            used.setdefault(entry["name"], (entry, item))
    problems += [refusal(item) for item in refused.values()]

    for entry, item in used.values():
        if "settle" not in entry:
            print(f"exception: {item.name} {item.version}, {entry['licence']}, approved by {entry['by']} on {entry['approved']}")
    settle = [(item.name, entry["settle"]) for entry, item in used.values() if "settle" in entry]
    present = {item.name for item in items}
    settle += [(entry["name"], entry["settle"]) for entry in LIST["open"] if fnmatch.filter(present, entry["name"])]
    for name, text in settle:
        print(f"to settle before the first release: {name}. {text}")
    if set(parts) == set(PARTS) and not problems:
        stale = [f"exception for {e['name']} {e['version']}" for e in LIST["exception"] if e["name"] not in used]
        stale += [f"[[inside]] entry for {e['library']}" for e in LIST["inside"] if e["holds"] not in present]
        stale += [f"[[file]] entry for {e['name']}" for e in LIST["file"] if e["name"] not in present]
        stale += [f"[[open]] entry for {e['name']}" for e in LIST["open"] if not fnmatch.filter(present, e["name"])]
        for name in stale:
            print(f"note: the {name} matches nothing any more: take it out of tools/licences.toml")

    if problems:
        print("\n".join(problems), file=sys.stderr)
        if refused:
            print("Don't add an exception or a licence to the list on your own: ask first (AGENTS.md).", file=sys.stderr)
        return 1
    counts = {}
    for item in {(i.kind, i.name, i.version) for i in items}:
        counts[item[0]] = counts.get(item[0], 0) + 1
    print(f"licences: {', '.join(parts)}: all allowed (" + ", ".join(f"{kind} {n}" for kind, n in sorted(counts.items())) +
          f"), {time.monotonic() - started:.1f} s")
    return 0


# A checkout with more in it than the server names its parts in a licences_more.py beside this file.
if (Path(__file__).with_name("licences_more.py")).is_file():
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import licences_more
    licences_more.add(sys.modules[__name__])


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
