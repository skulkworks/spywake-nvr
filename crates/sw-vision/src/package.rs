//! Model package manifest, licence check, deterministic package hash, and package loader.

use crate::{ClassMap, ModelInfo, VisionError};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};

const HASH_BUFFER_SIZE: usize = 64 * 1024;

/// The compiled model of a Mac's package, a directory.
pub(crate) const CORE_ML: &str = "model.mlmodelc";
/// The Float16 model of a Linux package, for graphics cards.
pub const ONNX_FP16: &str = "model-fp16.onnx";
/// The Float32 model of a Linux package, for the processor and for cards that can't use the other.
pub const ONNX_FP32: &str = "model-fp32.onnx";

/// What kind of machine a package's model files are for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageForm {
    /// `model.mlmodelc/`, for a Mac.
    CoreMl,
    /// [`ONNX_FP16`] and [`ONNX_FP32`], for Linux.
    Onnx,
}

impl PackageForm {
    /// The form of the package in `dir`, by the names of its files: a Mac's unless it has an ONNX file and no
    /// `model.mlmodelc`.
    pub fn of(dir: &Path) -> PackageForm {
        let there = |name: &str| fs::symlink_metadata(dir.join(name)).is_ok();
        if !there(CORE_ML) && (there(ONNX_FP16) || there(ONNX_FP32)) {
            PackageForm::Onnx
        } else {
            PackageForm::CoreMl
        }
    }

    /// Whether this build's detector can run it.
    pub fn runs_here(self) -> bool {
        match self {
            PackageForm::CoreMl => cfg!(target_os = "macos"),
            PackageForm::Onnx => cfg!(target_os = "linux"),
        }
    }
}

/// The `kind` of a detector's manifest, and of one that doesn't say: packages from before there were others.
pub const DETECTOR: &str = "detector";

fn detector() -> String {
    DETECTOR.to_owned()
}

/// The `manifest.json` of a detector's package. Unknown fields are refused.
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// What the package is for: [`DETECTOR`], also when it is left out.
    #[serde(default = "detector")]
    pub kind: String,
    /// Model name (for example `"rf-detr-small"`).
    pub name: String,
    /// Package version (for example `"2026.12.1"`).
    pub version: String,
    /// Model family selecting the output decoder.
    pub family: String,
    /// Square model input side in pixels.
    pub input: u32,
    /// Letterbox padding mode (for example `"black"`).
    pub letterbox: String,
    /// Compute policies the package is built for.
    pub compute: Vec<String>,
    /// SPDX licence identifier.
    pub licence: String,
    /// Source documentation URL for the model weights.
    pub source: String,
    /// Download URL of the pinned checkpoint.
    pub checkpoint_url: String,
    /// Expected SHA-256 hex digest of the checkpoint file.
    pub checkpoint_sha256: String,
    /// Name of the class map definition (for example `"coco"`).
    pub classes: String,
    /// Converter tool versions recorded at package build time.
    pub converter: BTreeMap<String, String>,
    /// Date or timestamp when the package was built.
    pub built: String,
    /// Lowercase hex SHA-256 of `classes.toml` and the model's files ([`PackageForm`]).
    pub package_sha256: String,
}

/// The licence list; anything else is refused at load.
pub const ALLOWED_LICENCES: [&str; 5] =
    ["Apache-2.0", "MIT", "BSD-2-Clause", "BSD-3-Clause", "ISC"];

fn finish_hex(hasher: Sha256) -> String {
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn feed_entry_header(hasher: &mut Sha256, rel_path: &str, len: u64) {
    hasher.update(rel_path.as_bytes());
    hasher.update([0u8]);
    hasher.update(len.to_le_bytes());
}

/// A package's hash: files (path relative to the package, contents) sorted by path, each fed as
/// path bytes, NUL, length as `u64` LE, contents; lowercase hex. For a model package, the hashed
/// set is `classes.toml` and every file under `model.mlmodelc/`, or on Linux the two ONNX files (`manifest.json` is
/// excluded).
///
/// Paths are sorted as strings by their UTF-8 bytes, not as paths component by component, so `a.b`
/// comes before `a/b`.
pub fn package_sha256(files: &[(String, Vec<u8>)]) -> String {
    let mut sorted: Vec<&(String, Vec<u8>)> = files.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    for (path, contents) in sorted {
        let len = u64::try_from(contents.len()).unwrap_or(u64::MAX);
        feed_entry_header(&mut hasher, path, len);
        hasher.update(contents);
    }

    finish_hex(hasher)
}

fn collect_model_paths(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), VisionError> {
    let entries = fs::read_dir(dir)
        .map_err(|err| VisionError::BadPackage(format!("reading {prefix}: {err}")))?;
    for entry in entries {
        let entry =
            entry.map_err(|err| VisionError::BadPackage(format!("reading {prefix}: {err}")))?;
        let raw_name = entry.file_name();
        let name = raw_name
            .to_str()
            .ok_or_else(|| VisionError::BadPackage(format!("non-UTF-8 path under {prefix}")))?;
        let rel = format!("{prefix}/{name}");
        let file_type = entry
            .file_type()
            .map_err(|err| VisionError::BadPackage(format!("inspecting {rel}: {err}")))?;
        if file_type.is_dir() {
            collect_model_paths(&entry.path(), &rel, out)?;
        } else if file_type.is_file() {
            out.push((rel, entry.path()));
        } else {
            return Err(VisionError::BadPackage(format!(
                "unsupported non-file entry at {rel}"
            )));
        }
    }
    Ok(())
}

pub(crate) enum HashSource<'a> {
    Bytes(&'a [u8]),
    File(PathBuf),
}

/// The files of the compiled model `name` in `dir`, by their paths in the package.
pub(crate) fn tree_paths(dir: &Path, name: &str) -> Result<Vec<(String, PathBuf)>, VisionError> {
    let model_dir = dir.join(name);
    let model_meta = fs::symlink_metadata(&model_dir)
        .map_err(|err| VisionError::BadPackage(format!("inspecting {name}: {err}")))?;
    if !model_meta.file_type().is_dir() {
        return Err(VisionError::BadPackage(format!(
            "{name} must be a real directory"
        )));
    }

    let mut model_paths = Vec::new();
    collect_model_paths(&model_dir, name, &mut model_paths)?;
    if model_paths.is_empty() {
        return Err(VisionError::BadPackage(format!("{name} contains no files")));
    }
    Ok(model_paths)
}

/// The two files of a Linux model, each a regular file.
fn onnx_paths(dir: &Path) -> Result<Vec<(String, PathBuf)>, VisionError> {
    [ONNX_FP16, ONNX_FP32]
        .into_iter()
        .map(|name| {
            let path = dir.join(name);
            let meta = fs::symlink_metadata(&path)
                .map_err(|err| VisionError::BadPackage(format!("inspecting {name}: {err}")))?;
            if !meta.file_type().is_file() {
                return Err(VisionError::BadPackage(format!(
                    "{name} must be a regular file"
                )));
            }
            Ok((name.to_string(), path))
        })
        .collect()
}

/// The files of the model of the package in `dir`, for its hash.
pub(crate) fn model_sources(
    dir: &Path,
    form: PackageForm,
) -> Result<Vec<(String, HashSource<'static>)>, VisionError> {
    let paths = match form {
        PackageForm::CoreMl => tree_paths(dir, CORE_ML)?,
        PackageForm::Onnx => onnx_paths(dir)?,
    };
    Ok(paths
        .into_iter()
        .map(|(rel, path)| (rel, HashSource::File(path)))
        .collect())
}

fn hash_package_streaming(dir: &Path, classes_bytes: &[u8]) -> Result<String, VisionError> {
    let mut entries: Vec<(String, HashSource<'_>)> = model_sources(dir, PackageForm::of(dir))?;
    entries.push(("classes.toml".to_string(), HashSource::Bytes(classes_bytes)));
    hash_sources(entries)
}

/// [`package_sha256`] of files that are read as they are hashed.
pub(crate) fn hash_sources(
    mut entries: Vec<(String, HashSource<'_>)>,
) -> Result<String, VisionError> {
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUFFER_SIZE];

    for (rel, source) in entries {
        match source {
            HashSource::Bytes(bytes) => {
                let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                feed_entry_header(&mut hasher, &rel, len);
                hasher.update(bytes);
            }
            HashSource::File(path) => {
                let mut file = File::open(&path)
                    .map_err(|err| VisionError::BadPackage(format!("opening {rel}: {err}")))?;
                let meta = file
                    .metadata()
                    .map_err(|err| VisionError::BadPackage(format!("inspecting {rel}: {err}")))?;
                if !meta.file_type().is_file() {
                    return Err(VisionError::BadPackage(format!(
                        "unsupported non-file entry at {rel}"
                    )));
                }
                let expected_len = meta.len();
                feed_entry_header(&mut hasher, &rel, expected_len);

                let mut total_read: u64 = 0;
                loop {
                    let n = file
                        .read(&mut buf)
                        .map_err(|err| VisionError::BadPackage(format!("reading {rel}: {err}")))?;
                    if n == 0 {
                        break;
                    }
                    if let Some(chunk) = buf.get(..n) {
                        hasher.update(chunk);
                    }
                    let n_u64 = u64::try_from(n).map_err(|_| {
                        VisionError::BadPackage(format!("length overflow while reading {rel}"))
                    })?;
                    total_read = total_read.checked_add(n_u64).ok_or_else(|| {
                        VisionError::BadPackage(format!("length overflow while reading {rel}"))
                    })?;
                }
                if total_read != expected_len {
                    return Err(VisionError::BadPackage(format!(
                        "size changed while reading {rel}"
                    )));
                }
            }
        }
    }

    Ok(finish_hex(hasher))
}

/// Reads `dir/manifest.json`, refuses a licence outside [`ALLOWED_LICENCES`] (`Licence`),
/// reads `dir/classes.toml` once, recomputes the hash over `classes.toml` and `dir/model.mlmodelc/`
/// (`HashMismatch`), and parses those `classes.toml` bytes. Missing or unparsable files are
/// `BadPackage`.
///
/// Files under `dir/model.mlmodelc/` are streamed through a fixed 64 KiB buffer so memory usage
/// does not grow with model weight size. `dir/model.mlmodelc` must be a real directory containing
/// at least one regular file; symlinks and other special entries under `model.mlmodelc/` are
/// refused with [`VisionError::BadPackage`]. Hash comparison is exact against lowercase
/// hexadecimal.
///
/// A Linux package holds [`ONNX_FP16`] and [`ONNX_FP32`], regular files both, in place of `model.mlmodelc/`; they are
/// checked in the same way. Whether this machine can run the package is [`PackageForm::runs_here`]'s to say.
pub fn load_package(dir: &Path) -> Result<(Manifest, ClassMap), VisionError> {
    let manifest_bytes = fs::read(dir.join("manifest.json"))
        .map_err(|err| VisionError::BadPackage(format!("reading manifest.json: {err}")))?;
    let manifest = parse_manifest(&manifest_bytes)?;
    let classes_bytes = fs::read(dir.join("classes.toml"))
        .map_err(|err| VisionError::BadPackage(format!("reading classes.toml: {err}")))?;
    check_files(dir, manifest, &classes_bytes)
}

/// [`load_package`] for a caller that has read `manifest.json` and `classes.toml` itself (an installer holding the
/// bytes it will copy): parses and checks the manifest from `manifest_bytes`, and hashes `classes_bytes` with
/// the model's files in `dir`, so what is checked is exactly what the caller holds.
pub fn check_package(
    dir: &Path,
    manifest_bytes: &[u8],
    classes_bytes: &[u8],
) -> Result<(Manifest, ClassMap), VisionError> {
    check_files(dir, parse_manifest(manifest_bytes)?, classes_bytes)
}

/// What any package says it is, whatever its kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageId {
    /// [`DETECTOR`], [`crate::SEARCH`] or [`crate::enhance::ENHANCE`].
    pub kind: String,
    /// Model name.
    pub name: String,
    /// Package version.
    pub version: String,
    /// SPDX licence identifier.
    pub licence: String,
    /// The hash of its files, checked.
    pub package_sha256: String,
}

/// The kind the package in `dir` says it is, by its manifest alone; [`DETECTOR`] when that says nothing or can't be read,
/// for [`load_package`] to say what is wrong with it.
pub fn package_kind(dir: &Path) -> String {
    #[derive(serde::Deserialize)]
    struct Kind {
        #[serde(default = "detector")]
        kind: String,
    }
    fs::read(dir.join("manifest.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Kind>(&bytes).ok())
        .map_or_else(detector, |k| k.kind)
}

/// Checks the package in `dir` with the reader of its kind ([`load_package`], [`crate::load_search_package`],
/// [`crate::enhance::load_enhance_package`]) and gives what it is.
pub fn identify_package(dir: &Path) -> Result<PackageId, VisionError> {
    let kind = package_kind(dir);
    if kind == crate::enhance::ENHANCE {
        let m = crate::enhance::load_enhance_package(dir)?;
        return Ok(PackageId {
            kind: m.kind,
            name: m.name,
            version: m.version,
            licence: m.licence,
            package_sha256: m.package_sha256,
        });
    }
    if kind == crate::SEARCH {
        let m = crate::load_search_package(dir)?;
        return Ok(PackageId {
            kind: m.kind,
            name: m.name,
            version: m.version,
            licence: m.licence,
            package_sha256: m.package_sha256,
        });
    }
    let (m, _) = load_package(dir)?;
    Ok(PackageId {
        kind: m.kind,
        name: m.name,
        version: m.version,
        licence: m.licence,
        package_sha256: m.package_sha256,
    })
}

/// Parses a detector's manifest and refuses a licence outside [`ALLOWED_LICENCES`], and any other kind.
fn parse_manifest(manifest_bytes: &[u8]) -> Result<Manifest, VisionError> {
    let manifest: Manifest = parse_json(manifest_bytes)?;
    allowed_licence(&manifest.licence)?;
    if manifest.kind != DETECTOR {
        return Err(VisionError::BadPackage("it is not a detector".into()));
    }
    Ok(manifest)
}

/// Refuses a licence outside [`ALLOWED_LICENCES`].
pub(crate) fn allowed_licence(licence: &str) -> Result<(), VisionError> {
    if ALLOWED_LICENCES.contains(&licence) {
        Ok(())
    } else {
        Err(VisionError::Licence(licence.to_owned()))
    }
}

/// Parses a `manifest.json`; an error says where and never what.
pub(crate) fn parse_json<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, VisionError> {
    serde_json::from_slice(bytes).map_err(|err| {
        let kind = match err.classify() {
            serde_json::error::Category::Syntax => "syntax error",
            serde_json::error::Category::Data => "invalid or unknown field",
            serde_json::error::Category::Eof => "unexpected end of file",
            serde_json::error::Category::Io => "read error",
        };
        VisionError::BadPackage(format!(
            "invalid manifest.json at line {}, column {}: {kind}",
            err.line(),
            err.column()
        ))
    })
}

/// Checks `classes_bytes` and the model's files in `dir` against `manifest`'s hash, and parses the classes.
fn check_files(
    dir: &Path,
    manifest: Manifest,
    classes_bytes: &[u8],
) -> Result<(Manifest, ClassMap), VisionError> {
    let computed = hash_package_streaming(dir, classes_bytes)?;
    if computed != manifest.package_sha256 {
        return Err(VisionError::HashMismatch);
    }

    let classes_text = std::str::from_utf8(classes_bytes)
        .map_err(|err| VisionError::BadPackage(format!("invalid classes.toml UTF-8: {err}")))?;
    let class_map = ClassMap::from_toml(classes_text)?;

    Ok((manifest, class_map))
}

impl Manifest {
    /// Builds [`ModelInfo`] for the compute policy the server chose (`"gpu"`, `"ane"`, or `"all"`).
    pub fn info(&self, compute: &str) -> ModelInfo {
        ModelInfo {
            name: self.name.clone(),
            version: self.version.clone(),
            family: self.family.clone(),
            input: self.input,
            compute: compute.to_string(),
            licence: self.licence.clone(),
            package_sha256: self.package_sha256.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_manifest(licence: &str, package_sha256: &str) -> String {
        format!(
            r#"{{
  "name": "rf-detr-small",
  "version": "2026.12.1",
  "family": "rf-detr",
  "input": 512,
  "letterbox": "black",
  "compute": ["gpu", "ane"],
  "licence": "{licence}",
  "source": "https://example.invalid/source",
  "checkpoint_url": "https://example.invalid/checkpoint.pth",
  "checkpoint_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "classes": "coco",
  "converter": {{ "coremltools": "8.0" }},
  "built": "2026-12-13",
  "package_sha256": "{package_sha256}"
}}"#
        )
    }

    /// A Linux package: its two files are hashed under their names, both must be there, and neither may be a link.
    #[test]
    fn a_linux_package_is_its_two_onnx_files() {
        let dir = TempDir::new().unwrap();
        let classes = "[labels]\n1 = 1\n";
        let hash = package_sha256(&[
            ("classes.toml".to_string(), classes.into()),
            (ONNX_FP16.to_string(), b"half".to_vec()),
            (ONNX_FP32.to_string(), b"whole".to_vec()),
        ]);
        fs::write(dir.path().join("classes.toml"), classes).unwrap();
        fs::write(
            dir.path().join("manifest.json"),
            make_manifest("MIT", &hash),
        )
        .unwrap();
        fs::write(dir.path().join(ONNX_FP16), b"half").unwrap();
        assert!(matches!(
            load_package(dir.path()),
            Err(VisionError::BadPackage(why)) if why.contains(ONNX_FP32)
        ));
        fs::write(dir.path().join(ONNX_FP32), b"whole").unwrap();
        assert_eq!(load_package(dir.path()).unwrap().0.package_sha256, hash);
        let form = PackageForm::of(dir.path());
        assert_eq!(form, PackageForm::Onnx);
        assert_eq!(form.runs_here(), cfg!(target_os = "linux"));

        fs::write(dir.path().join(ONNX_FP32), b"other").unwrap();
        assert!(matches!(
            load_package(dir.path()),
            Err(VisionError::HashMismatch)
        ));
        fs::remove_file(dir.path().join(ONNX_FP32)).unwrap();
        std::os::unix::fs::symlink(dir.path().join(ONNX_FP16), dir.path().join(ONNX_FP32)).unwrap();
        assert!(matches!(
            load_package(dir.path()),
            Err(VisionError::BadPackage(_))
        ));
    }

    #[test]
    fn load_package_handles_nested_files_and_all_allowed_licences() {
        for licence in ALLOWED_LICENCES {
            let dir = TempDir::new().unwrap();
            let sub = dir.path().join("model.mlmodelc/weights");
            fs::create_dir_all(&sub).unwrap();
            fs::write(dir.path().join("model.mlmodelc/model.mil"), b"mil").unwrap();
            fs::write(sub.join("weight.bin"), b"weights").unwrap();
            fs::write(dir.path().join("classes.toml"), "[labels]\n1 = 1\n").unwrap();

            let hash = package_sha256(&[
                ("classes.toml".to_string(), b"[labels]\n1 = 1\n".to_vec()),
                ("model.mlmodelc/model.mil".to_string(), b"mil".to_vec()),
                (
                    "model.mlmodelc/weights/weight.bin".to_string(),
                    b"weights".to_vec(),
                ),
            ]);
            fs::write(
                dir.path().join("manifest.json"),
                make_manifest(licence, &hash),
            )
            .unwrap();

            let (manifest, class_map) = load_package(dir.path()).unwrap();
            let info = manifest.info("ane");
            assert_eq!(info.licence, licence);
            assert_eq!(info.compute, "ane");
            assert_eq!(info.family, "rf-detr");
            assert_eq!(info.input, 512);
            assert_eq!(class_map.map(1), Some(1));
        }
    }

    #[test]
    fn load_package_rejects_missing_and_empty_components() {
        // Missing manifest.json
        let dir = TempDir::new().unwrap();
        assert!(matches!(
            load_package(dir.path()).unwrap_err(),
            VisionError::BadPackage(_)
        ));

        // Empty model.mlmodelc directory
        fs::create_dir_all(dir.path().join("model.mlmodelc")).unwrap();
        fs::write(dir.path().join("classes.toml"), "[labels]\n1 = 1\n").unwrap();
        let empty_hash = package_sha256(&[]);
        fs::write(
            dir.path().join("manifest.json"),
            make_manifest("MIT", &empty_hash),
        )
        .unwrap();
        assert!(matches!(
            load_package(dir.path()).unwrap_err(),
            VisionError::BadPackage(_)
        ));

        // Missing classes.toml
        fs::write(dir.path().join("model.mlmodelc/a"), b"x").unwrap();
        let hash = package_sha256(&[
            ("classes.toml".to_string(), b"[labels]\n1 = 1\n".to_vec()),
            ("model.mlmodelc/a".to_string(), b"x".to_vec()),
        ]);
        fs::write(
            dir.path().join("manifest.json"),
            make_manifest("MIT", &hash),
        )
        .unwrap();
        fs::remove_file(dir.path().join("classes.toml")).unwrap();
        assert!(matches!(
            load_package(dir.path()).unwrap_err(),
            VisionError::BadPackage(_)
        ));

        // Uppercase hash refused as HashMismatch
        fs::write(dir.path().join("classes.toml"), "[labels]\n1 = 1\n").unwrap();
        fs::write(
            dir.path().join("manifest.json"),
            make_manifest("MIT", &hash.to_ascii_uppercase()),
        )
        .unwrap();
        assert_eq!(
            load_package(dir.path()).unwrap_err(),
            VisionError::HashMismatch
        );
    }

    #[test]
    fn manifest_parse_error_is_one_line() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("manifest.json"),
            "{\n  \"name\": \"ok\",\n  private words here\n}\n",
        )
        .unwrap();
        let VisionError::BadPackage(msg) = load_package(dir.path()).unwrap_err() else {
            panic!("expected BadPackage");
        };
        assert!(!msg.contains('\n') && !msg.contains('\r'));
        assert!(!msg.contains("private"));
        assert!(msg.contains("line 3"));
        assert!(msg.chars().count() <= 200);

        let with_unknown = make_manifest("Apache-2.0", &"0".repeat(64)).replace(
            "\"package_sha256\":",
            "\"private_token\": \"secret\",\n  \"package_sha256\":",
        );
        fs::write(dir.path().join("manifest.json"), with_unknown).unwrap();
        let VisionError::BadPackage(msg) = load_package(dir.path()).unwrap_err() else {
            panic!("expected BadPackage");
        };
        assert!(!msg.contains('\n') && !msg.contains('\r'));
        assert!(!msg.contains("private"));
        assert!(!msg.contains("secret"));
        assert!(msg.contains("line "));
        assert!(msg.chars().count() <= 200);
    }

    #[test]
    fn streamed_hash_matches_in_memory_hash() {
        let dir = TempDir::new().unwrap();
        let model_dir = dir.path().join("model.mlmodelc");
        fs::create_dir_all(model_dir.join("a")).unwrap();

        let large: Vec<u8> = (0..(HASH_BUFFER_SIZE * 2 + 37))
            .map(|i| (i % 251) as u8)
            .collect();
        let classes = b"[labels]\n1 = 1\n".to_vec();

        fs::write(model_dir.join("a/b"), b"1").unwrap();
        fs::write(model_dir.join("a.b"), b"2").unwrap();
        fs::write(model_dir.join("empty"), b"").unwrap();
        fs::write(model_dir.join("large.bin"), &large).unwrap();
        fs::write(dir.path().join("classes.toml"), &classes).unwrap();

        let streamed = hash_package_streaming(dir.path(), &classes).unwrap();
        let in_memory = package_sha256(&[
            ("model.mlmodelc/a/b".to_string(), b"1".to_vec()),
            ("model.mlmodelc/a.b".to_string(), b"2".to_vec()),
            ("model.mlmodelc/empty".to_string(), Vec::new()),
            ("model.mlmodelc/large.bin".to_string(), large),
            ("classes.toml".to_string(), classes),
        ]);
        assert_eq!(streamed, in_memory);

        fs::write(
            dir.path().join("manifest.json"),
            make_manifest("Apache-2.0", &streamed),
        )
        .unwrap();
        let (manifest, class_map) = load_package(dir.path()).unwrap();
        assert_eq!(manifest.package_sha256, in_memory);
        assert_eq!(class_map.map(1), Some(1));
    }

    #[cfg(unix)]
    #[test]
    fn load_package_rejects_symlinks_under_model_dir() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().unwrap();
        let model_dir = dir.path().join("model.mlmodelc");
        fs::create_dir_all(&model_dir).unwrap();
        let outside = dir.path().join("outside.bin");
        fs::write(&outside, b"abc").unwrap();
        symlink(&outside, model_dir.join("link.bin")).unwrap();
        fs::write(dir.path().join("classes.toml"), "[labels]\n1 = 1\n").unwrap();
        let hash = package_sha256(&[
            ("classes.toml".to_string(), b"[labels]\n1 = 1\n".to_vec()),
            ("model.mlmodelc/link.bin".to_string(), b"abc".to_vec()),
        ]);
        fs::write(
            dir.path().join("manifest.json"),
            make_manifest("MIT", &hash),
        )
        .unwrap();

        assert!(matches!(
            load_package(dir.path()).unwrap_err(),
            VisionError::BadPackage(_)
        ));
    }
}
