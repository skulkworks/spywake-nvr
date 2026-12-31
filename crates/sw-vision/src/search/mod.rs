//! Search in words and Find similar: the search package, the pictures and lines its two halves
//! take, and the vectors they give.
//!
//! A search package holds `picture.mlmodelc` (a square picture to a vector), `words.mlmodelc` (a line's token numbers to a
//! vector) and `words.table` (the tokenizer's word list). A picture and a line that mean the same have vectors that point
//! the same way. Everything here but the Core ML calls (`apple/search.rs`) is portable; there is no Linux package yet, so
//! [`load_pictures`] and [`load_words`] refuse there.

mod picture;
mod tokens;

pub use picture::{Cut, OBJECT_CUTS, Rgb, object_cuts};
pub use tokens::{TOKENS, Tokens};

use crate::VisionError;
use crate::package::{HashSource, allowed_licence, hash_sources, parse_json, tree_paths};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The `kind` of a search package's manifest.
pub const SEARCH: &str = "search";
/// The half that takes pictures, a compiled Core ML model.
pub(crate) const PICTURE: &str = "picture.mlmodelc";
/// The half that takes words.
pub(crate) const WORDS: &str = "words.mlmodelc";
/// The tokenizer's word list.
pub(crate) const TABLE: &str = "words.table";
/// What a search package holds beside its manifest.
pub const SEARCH_PARTS: [&str; 3] = [PICTURE, WORDS, TABLE];
/// The most numbers a vector may have.
const MAX_VECTOR: u32 = 4096;
/// Where the typed words go in [`SearchManifest::wording`].
const BLANK: &str = "{}";

/// The `manifest.json` of a search package. Unknown fields are refused.
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchManifest {
    /// Always [`SEARCH`].
    pub kind: String,
    /// Model name (for example `"siglip2-b16-224"`).
    pub name: String,
    /// Package version (for example `"2026.12.1"`).
    pub version: String,
    /// Model family, which says how a line is split into tokens; `"siglip2"` is the only one there is.
    pub family: String,
    /// The side of the square picture the model takes, in pixels.
    pub input: u32,
    /// How many numbers a vector has.
    pub vector: u32,
    /// The lowest score (cosine) at which a picture counts as found by words.
    pub cut_off: f32,
    /// The same between two events' pictures, which score on a much higher scale.
    pub similar_cut_off: f32,
    /// What is put round the typed words, in place of `{}`.
    pub wording: String,
    /// Compute policies the picture half was checked on.
    pub compute: Vec<String>,
    /// SPDX licence identifier.
    pub licence: String,
    /// Source documentation URL for the model weights.
    pub source: String,
    /// Download URL of the pinned checkpoint.
    pub checkpoint_url: String,
    /// Expected SHA-256 hex digest of the checkpoint file.
    pub checkpoint_sha256: String,
    /// Converter tool versions recorded at package build time.
    pub converter: BTreeMap<String, String>,
    /// Date when the package was built.
    pub built: String,
    /// Lowercase hex SHA-256 of every file but the manifest. Two packages with the same one give the same vectors, whatever
    /// their versions and cut-offs.
    pub package_sha256: String,
}

impl SearchManifest {
    /// `name@version`.
    pub fn key(&self) -> String {
        format!("{}@{}", self.name, self.version)
    }

    /// The line the model is given for what someone typed.
    pub fn line(&self, typed: &str) -> String {
        self.wording.replacen(BLANK, typed, 1)
    }
}

/// Reads and checks the search package in `dir`: its manifest, licence and the hash of its files, as
/// [`crate::load_package`] does a detector's.
pub fn load_search_package(dir: &Path) -> Result<SearchManifest, VisionError> {
    let manifest = search_manifest(dir)?;
    if hash_sources(search_paths(dir)?)? != manifest.package_sha256 {
        return Err(VisionError::HashMismatch);
    }
    Ok(manifest)
}

/// The search package's manifest, checked by itself: its files are not read.
pub fn search_manifest(dir: &Path) -> Result<SearchManifest, VisionError> {
    let bytes = std::fs::read(dir.join("manifest.json"))
        .map_err(|err| VisionError::BadPackage(format!("reading manifest.json: {err}")))?;
    let manifest: SearchManifest = parse_json(&bytes)?;
    allowed_licence(&manifest.licence)?;
    let bad = |why: &str| Err(VisionError::BadPackage(why.to_owned()));
    let score = |v: f32| (-1.0..=1.0).contains(&v);
    if manifest.kind != SEARCH {
        return bad("it is not a search package");
    }
    if manifest.family != "siglip2" {
        return Err(VisionError::Unsupported(format!(
            "model family {:?}",
            manifest.family
        )));
    }
    if !(16..=1024).contains(&manifest.input) || !(1..=MAX_VECTOR).contains(&manifest.vector) {
        return bad("input or vector size");
    }
    if !score(manifest.cut_off) || !score(manifest.similar_cut_off) {
        return bad("a cut-off must be between -1 and 1");
    }
    if !manifest.wording.contains(BLANK) {
        return bad("the wording has no {}");
    }
    Ok(manifest)
}

/// Every file of the package's three parts, by their paths in it.
fn search_paths(dir: &Path) -> Result<Vec<(String, HashSource<'static>)>, VisionError> {
    let table = dir.join(TABLE);
    let meta = std::fs::symlink_metadata(&table)
        .map_err(|err| VisionError::BadPackage(format!("inspecting {TABLE}: {err}")))?;
    if !meta.file_type().is_file() {
        return Err(VisionError::BadPackage(format!(
            "{TABLE} must be a regular file"
        )));
    }
    let mut paths: Vec<(String, PathBuf)> = vec![(TABLE.to_owned(), table)];
    for part in [PICTURE, WORDS] {
        paths.extend(tree_paths(dir, part)?);
    }
    Ok(paths
        .into_iter()
        .map(|(rel, path)| (rel, HashSource::File(path)))
        .collect())
}

/// The half of a search model that takes pictures.
pub trait Pictures: Send {
    /// The vector of a picture that is already the model's square.
    fn vector(&mut self, picture: &Rgb) -> Result<Vec<f32>, VisionError>;
}

/// The half that takes words.
pub trait Words: Send {
    /// The vector of what someone typed, with the model's wording put round it.
    fn vector(&mut self, typed: &str) -> Result<Vec<f32>, VisionError>;
}

/// Loads the picture half of the package in `dir`, on the Neural Engine or else on the GPU, and runs it once.
#[cfg(target_os = "macos")]
pub fn load_pictures(dir: &Path, neural_engine: bool) -> Result<Box<dyn Pictures>, VisionError> {
    Ok(Box::new(crate::apple::PictureModel::load(
        dir,
        neural_engine,
    )?))
}

/// Loads the words half of the package in `dir` with its word list, on the processor.
#[cfg(target_os = "macos")]
pub fn load_words(dir: &Path) -> Result<Box<dyn Words>, VisionError> {
    Ok(Box::new(crate::apple::WordsModel::load(dir)?))
}

/// There is no package for this kind of machine.
#[cfg(not(target_os = "macos"))]
pub fn load_pictures(_dir: &Path, _neural_engine: bool) -> Result<Box<dyn Pictures>, VisionError> {
    Err(VisionError::Unsupported("search on this machine".into()))
}

/// There is no package for this kind of machine.
#[cfg(not(target_os = "macos"))]
pub fn load_words(_dir: &Path) -> Result<Box<dyn Words>, VisionError> {
    Err(VisionError::Unsupported("search on this machine".into()))
}

/// A vector as it is stored: each number scaled so that the largest is 127 either way. Its direction is what counts, and
/// that loses nothing that was seen in the measurements.
pub fn small(vector: &[f32]) -> Vec<i8> {
    let most = vector.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    if !most.is_finite() || most <= 0.0 {
        return vec![0; vector.len()];
    }
    vector
        .iter()
        // Within ±127 by the division, and `as` from a NaN is 0.
        .map(|v| (v / most * 127.0).round() as i8)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{identify_package, load_package, package_sha256};
    use std::fs;

    fn package(dir: &Path, change: impl Fn(&mut serde_json::Value)) {
        let files = [
            ("picture.mlmodelc/model.mil", "p"),
            ("picture.mlmodelc/weights/weight.bin", "pw"),
            ("words.mlmodelc/model.mil", "w"),
            ("words.table", "t"),
        ];
        for (path, text) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let hash = package_sha256(&files.map(|(p, t)| (p.to_owned(), t.as_bytes().to_vec())));
        let mut manifest = serde_json::json!({
            "kind": "search", "name": "m", "version": "1", "family": "siglip2", "input": 224, "vector": 768,
            "cut_off": 0.1, "similar_cut_off": 0.8, "wording": "a photo of {}.", "compute": ["ane"],
            "licence": "Apache-2.0", "source": "s", "checkpoint_url": "u", "checkpoint_sha256": "c",
            "converter": {}, "built": "2026-12-27", "package_sha256": hash,
        });
        change(&mut manifest);
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    }

    #[test]
    fn a_search_package_is_read_by_its_own_reader_and_no_other() {
        let dir = tempfile::tempdir().unwrap();
        package(dir.path(), |_| {});
        let manifest = load_search_package(dir.path()).unwrap();
        assert_eq!(manifest.line("red {} car"), "a photo of red {} car.");
        let id = identify_package(dir.path()).unwrap();
        assert_eq!((id.kind.as_str(), id.name.as_str()), (SEARCH, "m"));
        assert!(matches!(
            load_package(dir.path()),
            Err(VisionError::BadPackage(_))
        ));
        fs::write(dir.path().join("words.table"), "other").unwrap();
        assert_eq!(
            load_search_package(dir.path()),
            Err(VisionError::HashMismatch)
        );
        for (field, value) in [
            ("licence", serde_json::json!("CC-BY-NC-4.0")),
            ("wording", serde_json::json!("no blank")),
            ("cut_off", serde_json::json!(7)),
            ("family", serde_json::json!("clip")),
            ("colour", serde_json::json!("red")),
        ] {
            package(dir.path(), |m| m[field] = value.clone());
            assert!(load_search_package(dir.path()).is_err(), "{field}");
        }
    }

    #[test]
    fn a_stored_vector_keeps_its_direction() {
        assert_eq!(small(&[0.5, -0.25, 0.0]), [127, -64, 0]);
        assert_eq!(small(&[0.0, f32::NAN]), [0, 0]);
    }
}
