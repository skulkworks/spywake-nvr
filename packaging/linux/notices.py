#!/usr/bin/env python3
"""Write the notices of everything compiled into the program, and stop at a licence that may not be.

usage: notices.py CHECKOUT CARGO_TARGET_TRIPLE WEB_LICENCES_JSON > THIRD-PARTY-NOTICES.txt
       notices.py CHECKOUT CARGO_TARGET_TRIPLE WEB_LICENCES_JSON SPARKLE_FOLDER > …    (the Mac's server app)
       notices.py CHECKOUT CARGO_TARGET_TRIPLE --tunnel > AwayTunnel-NOTICES.txt    (the apps' tunnel library)

Rust packages come from `cargo tree` (what the program links, not its build or test tools), the web client's from
`pnpm licenses list --prod --json`. The list of allowed licences is tools/licences.toml, which tools/licences.py reads and
checks before a build. This only makes sure once more of what it writes down.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

# No tools/__pycache__: the workspace takes every folder in tools/ for a crate.
sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "tools"))
from licences import Item, permitted

FILES = re.compile(r"^(licen[cs]e|copying|notice|copyright|patents|unlicense)", re.I)
MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""
BSD = """Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its contributors may be used to endorse or promote products derived from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE."""
# For a package published without its licence file: the text of the licence it declares.
STANDARD = {"MIT": MIT, "BSD-3-Clause": BSD}


def texts(folder):
    """The licence files of a package, and of C code it brings along (libwebp)."""
    found = [p for p in sorted(folder.iterdir()) if FILES.match(p.name) and p.is_file()]
    found += [p for p in sorted(folder.glob("vendor/*")) if FILES.match(p.name) and p.is_file()]
    return [p.read_text(errors="replace").strip() for p in found]


def rust(checkout, target, *program):
    run = lambda *args: subprocess.run(
        ["cargo", *args], cwd=checkout, check=True, capture_output=True, text=True
    ).stdout
    tree = run("tree", "--locked", *program, "--target", target,
               "-e", "normal", "--prefix", "none", "-f", "{p}")
    linked = {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}
    metadata = json.loads(run("metadata", "--locked", "--format-version", "1"))
    for package in metadata["packages"]:
        if package["source"] and (package["name"], "v" + package["version"]) in linked:
            yield (package["name"], package["version"], package["license"] or "none given",
                   package["repository"] or "https://crates.io/crates/" + package["name"],
                   package["authors"], Path(package["manifest_path"]).parent)


def web(listing):
    for licence, packages in json.loads(Path(listing).read_text()).items():
        for package in packages:
            for version, path in zip(package["versions"], package["paths"]):
                yield (package["name"], version, licence,
                       "https://www.npmjs.com/package/" + package["name"],
                       [package["author"]] if package.get("author") else [], Path(path))


def main():
    checkout, target, listing, *sparkle = sys.argv[1:]
    checkout = Path(checkout)
    if listing == "--tunnel":
        found = rust(checkout, target, "-p", "sw-away")
    else:
        found = [*rust(checkout, target, "-p", "sw-server", "--features", "web-ui"), *web(listing)]
    for folder in map(Path, sparkle):
        lock = json.loads((checkout / "apps/mac-server/Config/Sparkle.resolved").read_text())["pins"][0]
        found.append(("Sparkle", lock["state"]["version"], "MIT", lock["location"], [], folder))
    packages = sorted(found, key=lambda p: (p[0].lower(), p[1]))
    refused = [p for p in packages if not permitted(Item("package", *p[:3]))[0]]
    for name, version, licence, *_ in refused:
        print(f"notices.py: {name} {version} is under {licence}, which is not allowed", file=sys.stderr)
    if refused or not packages:
        return 1
    print("Spywake includes the packages below. Each is followed by the number of its licence text at the end.\n")
    numbers, bodies = {}, []
    for name, version, licence, home, authors, folder in packages:
        # A part of a larger project may be published without the licence file that the project's other package has.
        own = texts(folder) or next(
            (t for p in packages if p[2:4] == (licence, home) and (t := texts(p[5]))), [])
        if not own:
            by = ", ".join(re.sub(r"\s*<[^>]*>", "", a) for a in authors) or f"the {name} authors"
            named = next((t for spdx, t in STANDARD.items() if spdx in licence), None)
            own = [f"Copyright (c) {by}\n\n{named}"] if named else []
        if not own:
            print(f"notices.py: {name} {version} ({licence}) has no licence text", file=sys.stderr)
            return 1
        for text in own:
            if text not in numbers:
                numbers[text] = len(numbers) + 1
                bodies.append(text)
        refs = ", ".join(str(numbers[t]) for t in own)
        print(f"{name} {version}\n    {licence}; {home}; text {refs}")
    if listing != "--tunnel":
        # The rounded letters of camera text (tools/fonts/rounded.py).
        bodies.append((checkout / "web/src/assets/fonts/OFL.txt").read_text().strip())
        print(f"Nunito 3.602, cut down\n    OFL-1.1; https://github.com/googlefonts/nunito; text {len(bodies)}")
    for number, text in enumerate(bodies, 1):
        print(f"\n{'=' * 80}\nText {number}\n\n{text}")
    print(f"notices.py: {len(packages)} packages, {len(bodies)} licence texts", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
