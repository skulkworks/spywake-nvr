#!/usr/bin/env python3
"""Tests of tools/licences.py: python3 tools/test_licences.py (needs cargo, no network)."""

import sys
import tempfile
import unittest
from pathlib import Path

# No tools/__pycache__: the workspace takes every folder in tools/ for a crate.
sys.dont_write_bytecode = True
import licences
from licences import Item, allowed, permitted, refusal

EXCEPTION = {"name": "eigen", "version": "5.0.*", "licence": "MPL-2.0", "reason": "r", "approved": "d", "by": "me"}


class Expressions(unittest.TestCase):
    def test_a_choice_needs_one_allowed_licence_and_a_sum_needs_all(self):
        for expression, ok in {
            "MIT": True,
            "GPL-3.0-only": False,
            "MIT OR GPL-3.0": True,
            "GPL-3.0 OR MIT": True,
            "MIT AND GPL-3.0": False,
            "MIT/Apache-2.0": True,
            "MIT OR Apache-2.0 AND GPL-3.0": True,  # AND binds tighter
            "GPL-3.0 OR MIT AND LGPL-2.1": False,
            "(MIT OR GPL-3.0) AND Unicode-3.0": True,
            "(MIT OR Apache-2.0) AND GPL-3.0": False,
            "Apache-2.0 WITH LLVM-exception": True,
            "GPL-2.0 WITH Classpath-exception-2.0": False,
            "MIT WITH Something-else": False,
        }.items():
            self.assertEqual(allowed(expression), ok, expression)

    def test_unknown_missing_and_broken_ones_are_refused(self):
        for expression in ("", None, "Custom", "SEE LICENSE IN LICENSE.md", "UNLICENSED", "MIT OR", "MIT Apache-2.0", "(MIT", "MIT)"):
            self.assertFalse(allowed(expression), expression)


class Exceptions(unittest.TestCase):
    def test_one_counts_for_its_library_version_licence_and_file_only(self):
        def ok(name="eigen", version="5.0.1", licence="MIT AND MPL-2.0", sha256=None, entry=EXCEPTION):
            return permitted(Item("Rust", name, version, licence, "", sha256), [entry])[0]
        self.assertTrue(ok())
        self.assertFalse(ok(version="5.1.0"))
        self.assertFalse(ok(name="eigen-sys"))
        self.assertFalse(ok(licence="MPL-2.0 AND GPL-3.0"))
        pinned = {**EXCEPTION, "sha256": "aa"}
        self.assertTrue(ok(sha256="aa", entry=pinned))
        self.assertFalse(ok(sha256="bb", entry=pinned))
        self.assertIn("only for version 5.0.*", refusal(Item("Rust", "eigen", "5.1.0", "MPL-2.0"), [EXCEPTION]))

    def test_another_onnx_runtime_is_refused(self):
        now = licences.onnxruntime(licences.ROOT)
        self.assertEqual([permitted(item)[0] for item in now], [True, True])
        self.assertFalse(permitted(now[0]._replace(version="1.33.0"))[0])
        self.assertFalse(permitted(now[0]._replace(sha256="0" * 64))[0])


class Planted(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()

    def write(self, path, text):
        (self.root / path).parent.mkdir(parents=True, exist_ok=True)
        (self.root / path).write_text(text)

    def crate(self, path, name, more):
        self.write(f"{path}/Cargo.toml", f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2024"\n{more}')
        self.write(f"{path}/src/lib.rs", "")

    def test_a_gpl_library_two_steps_down_is_refused_with_its_way_in(self):
        self.write("Cargo.toml", '[workspace]\nresolver = "3"\nmembers = ["crates/*"]\n')
        # Our own licence is allowed for our own crates only, by where they are.
        self.crate("crates/sw-planted", "sw-planted", 'license = "AGPL-3.0-only"\n[dependencies]\nmiddle = { path = "../../other/middle" }\n'
                   '[dev-dependencies]\nonly-tests = { path = "../../other/only-tests" }\n')
        self.crate("other/middle", "middle", 'license = "MIT"\n[dependencies]\nx264 = { path = "../x264" }\n')
        self.crate("other/x264", "x264", 'license = "GPL-2.0-or-later"\n')
        self.crate("other/only-tests", "only-tests", 'license = "GPL-3.0-only"\n')
        licences.subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=self.root, check=True, capture_output=True)
        tree = licences.cargo_tree(self.root, ".", "aarch64-apple-darwin", ["-p", "sw-planted"])
        refused = [item for item in licences.rust(tree, "the server", self.root) if not permitted(item)[0]]
        self.assertEqual([refusal(item) for item in refused], [
            "error: x264 0.1.0 (Rust) is under GPL-2.0-or-later, which isn't allowed\n"
            "    pulled in by: the server > sw-planted 0.1.0 > middle 0.1.0"])

    def test_c_code_needs_its_licence_written_down(self):
        tree = "0\tsw-planted v0.1.0 (/x/crates/sw-planted)\t\t\n1\tx264-sys v1.0.0\tMIT\t\n2\tcc v1.0.0\tMIT\t\n"
        with self.assertRaisesRegex(licences.Problem, "x264-sys 1.0.0 compiles C code"):
            licences.rust(tree, "the server", Path("/x"), [])

    def test_a_build_tool_is_left_out_until_the_source_imports_it(self):
        self.write("web/package.json", '{"dependencies": {"a": "1"}, "devDependencies": {"tool": "1"}}')
        self.write("web/pnpm-lock.yaml", "packages:\n  a@1.0.0:\n  tool@1.0.0:\n")
        self.write("web/node_modules/a/package.json", '{"name": "a", "version": "1.0.0", "license": "MIT"}')
        self.write("web/node_modules/tool/package.json", '{"name": "tool", "version": "1.0.0", "license": "GPL-3.0"}')
        self.write("web/src/a.ts", "import { a } from 'a';\nimport type { T } from 'tool';\nexport const x = 'tool';\n")
        self.assertEqual([i.name for i in licences.javascript(self.root, "web", "web")], ["a"])
        self.write("web/src/b.ts", "import {\n  b,\n} from 'tool/part';\n")
        found = licences.javascript(self.root, "web", "web")
        self.assertEqual([i.name for i in found if not permitted(i)[0]], ["tool"])

    def test_a_font_without_an_entry_is_refused(self):
        self.write("web/src/new.woff2", "")
        with self.assertRaisesRegex(licences.Problem, "web/src/new.woff2"):
            licences.files(self.root, ["web/src"], [])

    def test_only_what_a_release_script_made_is_passed_over(self):
        self.write("app/ServerRelease/build/new.woff2", "")
        self.assertEqual(licences.files(self.root, ["app"], []), [])
        self.write("app/build/new.woff2", "")
        with self.assertRaisesRegex(licences.Problem, "app/build/new.woff2"):
            licences.files(self.root, ["app"], [])


class Texts(unittest.TestCase):
    def test_a_licence_file_is_named_and_an_unknown_one_is_not(self):
        apache = "Apache License\n   Version 2.0, January 2004"
        self.assertEqual(licences.written(apache), "Apache-2.0")
        self.assertFalse(allowed(licences.written(apache + "\nGNU GENERAL PUBLIC LICENSE")))
        self.assertEqual(licences.written("All rights reserved."), "")


if __name__ == "__main__":
    unittest.main()
