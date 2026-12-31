"""Read models.toml for fetch.sh, and write and check model packages in the format sw-vision's load_package reads.

Commands (fetch.sh runs them with the pinned environment's Python):
  plan NAME              print what fetch.sh needs to build NAME, one tab-separated line per item
  check NAME DIR         exit 0 if DIR is a complete package of NAME that matches models.toml,
                         1 if it is missing or damaged (rebuild), 2 if it is valid but was built
                         from a different models.toml entry or class map (bump the version)
  manifest NAME DIR [COMPILER_VERSION]
                         write DIR/manifest.json for the model and classes.toml in DIR; COMPILER_VERSION is coremlcompiler's,
                         for a Mac's package only
  hash DIR               print the package hash of DIR
  selftest               check the hash code against the values sw-vision's tests pin
"""

import datetime
import hashlib
import importlib.metadata
import json
import platform
import sys
import tempfile
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent
MANIFEST_FIELDS = [
    "name",
    "version",
    "family",
    "input",
    "letterbox",
    "compute",
    "licence",
    "source",
    "checkpoint_url",
    "checkpoint_sha256",
    "classes",
]
# The same for a search package (`kind = "search"`), which sw-vision's load_search_package reads.
SEARCH_FIELDS = [
    "kind",
    "name",
    "version",
    "family",
    "input",
    "vector",
    "cut_off",
    "similar_cut_off",
    "wording",
    "compute",
    "licence",
    "source",
    "checkpoint_url",
    "checkpoint_sha256",
]
# The same for the package of Enhance's model (`kind = "enhance"`), which sw-vision's load_enhance_package reads.
ENHANCE_FIELDS = [
    "kind",
    "name",
    "version",
    "family",
    "input",
    "compute",
    "licence",
    "source",
    "checkpoint_url",
    "checkpoint_sha256",
]
# What every manifest.json has besides: the readers refuse unknown fields and need all of theirs.
BUILD_FIELDS = {"converter", "built", "package_sha256"}
FIELDS = {"detector": MANIFEST_FIELDS, "search": SEARCH_FIELDS, "enhance": ENHANCE_FIELDS}
# The licences sw-vision's load_package accepts (ALLOWED_LICENCES in crates/sw-vision/src/package.rs).
LICENCES = {"Apache-2.0", "MIT", "BSD-2-Clause", "BSD-3-Clause", "ISC"}
# The model files of a Linux package, in place of a Mac's model.mlmodelc/.
ONNX = ["model-fp16.onnx", "model-fp32.onnx"]
# What a search package holds in place of classes.toml and the model.
SEARCH_MODELS = ["picture.mlmodelc", "words.mlmodelc"]
WORDS_TABLE = "words.table"
BUFFER = 1 << 20


def entry(name):
    models = tomllib.loads((HERE / "models.toml").read_text())["model"]
    found = [m for m in models if m["name"] == name]
    if len(found) != 1:
        names = ", ".join(m["name"] for m in models)
        raise SystemExit(f"unknown model {name!r}; models.toml lists: {names}")
    model = found[0]
    if model["licence"] not in LICENCES:
        raise SystemExit(f"{name}: licence {model['licence']} is not one the server accepts")
    return model


def has_classes(model):
    """Only a detector has a class map."""
    return model.get("kind", "detector") == "detector"


def fields(model):
    return FIELDS[model.get("kind", "detector")]


def class_map_path(model):
    return HERE / "classes" / f"{model['classes']}.toml"


def feed(hasher, rel, length):
    hasher.update(rel.encode("utf-8"))
    hasher.update(b"\0")
    hasher.update(length.to_bytes(8, "little"))


def hash_entries(entries):
    """entries: (relative path, bytes or Path). Sorted by the path's UTF-8 bytes, as load_package sorts."""
    hasher = hashlib.sha256()
    for rel, source in sorted(entries, key=lambda e: e[0].encode("utf-8")):
        if isinstance(source, Path):
            feed(hasher, rel, source.stat().st_size)
            with source.open("rb") as stream:
                while chunk := stream.read(BUFFER):
                    hasher.update(chunk)
        else:
            feed(hasher, rel, len(source))
            hasher.update(source)
    return hasher.hexdigest()


def is_onnx(directory):
    """Whether it is a Linux package, as sw-vision's PackageForm tells."""
    return not (directory / "model.mlmodelc").exists() and any((directory / name).exists() for name in ONNX)


def is_enhance(directory):
    """Whether the manifest there says it is Enhance's model."""
    try:
        return json.loads((directory / "manifest.json").read_text()).get("kind") == "enhance"
    except (OSError, ValueError, AttributeError):
        return False


def tree(directory, top):
    """Every file under directory/top, as (path in the package, Path)."""
    root = directory / top
    if root.is_symlink() or not root.is_dir():
        raise ValueError(f"{top} must be a real directory")
    entries = []
    for path in root.rglob("*"):
        rel = path.relative_to(directory).as_posix()
        if path.is_symlink() or not (path.is_dir() or path.is_file()):
            raise ValueError(f"unsupported entry {rel}: only files and directories may be there")
        if path.is_file():
            entries.append((rel, path))
    if not entries:
        raise ValueError(f"{top} contains no files")
    return entries


def package_hash(directory):
    """SHA-256 over classes.toml and every file under model.mlmodelc/, or the two ONNX files
    of a Linux package, or the three parts of a search package. Enhance's has no classes.toml."""
    directory = Path(directory)
    if (directory / WORDS_TABLE).exists():
        table = directory / WORDS_TABLE
        if table.is_symlink() or not table.is_file():
            raise ValueError(f"{WORDS_TABLE} must be a regular file")
        return hash_entries([(WORDS_TABLE, table)] + [e for top in SEARCH_MODELS for e in tree(directory, top)])
    if is_onnx(directory):
        for name in ONNX:
            if (directory / name).is_symlink() or not (directory / name).is_file():
                raise ValueError(f"{name} must be a regular file")
        return hash_entries([(name, directory / name) for name in ["classes.toml", *ONNX]])
    entries = tree(directory, "model.mlmodelc")
    if not is_enhance(directory):
        entries.append(("classes.toml", (directory / "classes.toml").read_bytes()))
    return hash_entries(entries)


def selftest():
    # The values crates/sw-vision's tests pin.
    pinned = [
        (
            [("model.mlmodelc/a/b", b"1"), ("model.mlmodelc/a.b", b"2")],
            "3810cecaf21ae30d0aadff43984748b0edb199e0fb855b1e2208b426da9b7701",
        ),
        (
            [("classes.toml", b"[labels]\n0 = 1\n"), ("model.mlmodelc/a", b"1")],
            "3e28192bc5bb17a04be066aa85498ef69823897e1efe8bf08a5809534693610e",
        ),
    ]
    for entries, expected in pinned:
        for order in (entries, entries[::-1]):
            actual = hash_entries(order)
            if actual != expected:
                raise SystemExit(f"package hash self-test failed: {actual} != {expected}")

    # A package on disk, hashed the way check and manifest hash one: a .DS_Store under model.mlmodelc/
    # counts, an empty directory and manifest.json do not, and a file larger than the read buffer is
    # streamed. The expected value is sw-vision's package_sha256 over the same files.
    files = {
        "classes.toml": b"[labels]\n0 = 1\n",
        "model.mlmodelc/.DS_Store": b"finder",
        "model.mlmodelc/c": b"1",
        "model.mlmodelc/a.b": b"2",
        "model.mlmodelc/a/b": b"3",
        "model.mlmodelc/weights/weight.bin": bytes([7]) * (3 * 1024 * 1024 + 5),
    }
    expected = "0f9a65cacac4ae0f4f06b77a8e534e6ffea769375954eae6098062391cceab8a"
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        for rel, data in files.items():
            (root / rel).parent.mkdir(parents=True, exist_ok=True)
            (root / rel).write_bytes(data)
        (root / "model.mlmodelc" / "empty").mkdir()
        (root / "manifest.json").write_text("{}")
        actual = package_hash(root)
    if actual != expected:
        raise SystemExit(f"package hash self-test failed on disk: {actual} != {expected}")


def plan(name):
    model = entry(name)
    build = model["build"]
    out = [
        ("version", model["version"]),
        ("converter", build["converter"]),
        ("size", build.get("size", "")),
        ("graph", "ane" if "ane" in model["compute"] else "plain"),
        ("input", str(model["input"])),
        ("classes", str(class_map_path(model)) if has_classes(model) else ""),
        ("download", model["checkpoint_sha256"], "checkpoint", model["checkpoint_url"]),
    ]
    for extra in build.get("files", []):
        out.append(("download", extra["sha256"], extra["name"], extra["url"]))
    for item in out:
        print("\t".join(item))


def check(name, directory):
    model = entry(name)
    directory = Path(directory)
    try:
        manifest = json.loads((directory / "manifest.json").read_text())
        actual = package_hash(directory)
    except (OSError, ValueError) as err:
        print(f"{directory}: not a complete package ({err})", file=sys.stderr)
        return 1
    if is_enhance(directory) and not (directory / "NOTICE").is_file():
        print(f"{directory}: it has no NOTICE", file=sys.stderr)
        return 1
    if not isinstance(manifest, dict) or set(manifest) != set(fields(model)) | BUILD_FIELDS:
        print(f"{directory}: manifest.json does not hold exactly the fields the server reads", file=sys.stderr)
        return 1
    if manifest.get("package_sha256") != actual:
        print(f"{directory}: package hash does not match its manifest", file=sys.stderr)
        return 1
    stale = [f for f in fields(model) if manifest.get(f) != model[f]]
    if has_classes(model) and (directory / "classes.toml").read_bytes() != class_map_path(model).read_bytes():
        stale.append("class map")
    if stale:
        print(
            f"{directory}: valid, but built from a different models.toml entry ({', '.join(stale)}); "
            f"bump the version in models.toml or delete the package",
            file=sys.stderr,
        )
        return 2
    return 0


def write_manifest(name, directory, compiler=None):
    selftest()
    model = entry(name)
    directory = Path(directory)
    if is_onnx(directory):
        tools = ["torch", "onnx", "onnxconverter-common", "onnxruntime"]
        converter = {"python": platform.python_version()} | {t: importlib.metadata.version(t) for t in tools}
    else:
        converter = {
            "python": platform.python_version(),
            "coremltools": importlib.metadata.version("coremltools"),
            "torch": importlib.metadata.version("torch"),
            "coremlcompiler": compiler,
        }
    if model["build"]["converter"] == "rf-detr":
        converter["rfdetr"] = importlib.metadata.version("rfdetr")
    elif model["build"]["converter"] != "real-esrgan":
        converter["transformers"] = importlib.metadata.version("transformers")
    manifest = {field: model[field] for field in fields(model)}
    manifest["converter"] = converter
    manifest["built"] = datetime.datetime.now(datetime.timezone.utc).date().isoformat()
    # What kind it is, which the hash goes by, is read from the manifest.
    (directory / "manifest.json").write_text(json.dumps(manifest))
    manifest["package_sha256"] = package_hash(directory)
    (directory / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(manifest["package_sha256"])


def main(argv):
    if len(argv) < 2:
        raise SystemExit(__doc__)
    command, args = argv[1], argv[2:]
    if command == "plan" and len(args) == 1:
        plan(*args)
    elif command == "check" and len(args) == 2:
        sys.exit(check(*args))
    elif command == "manifest" and len(args) in (2, 3):
        write_manifest(*args)
    elif command == "hash" and len(args) == 1:
        print(package_hash(args[0]))
    elif command == "selftest" and not args:
        selftest()
        print("ok")
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    main(sys.argv)
