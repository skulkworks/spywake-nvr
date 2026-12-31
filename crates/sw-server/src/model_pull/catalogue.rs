//! The built-in catalogue of model packages the server may download: one entry per
//! model, version and platform, each pinning the archive's size and SHA-256 and the package's own hash and licence.
//! `catalogue.toml` beside this file is compiled in; nothing outside it is ever downloaded.
use crate::analysis::models::NEURAL_SUFFIX;
use serde::Deserialize;
use std::cmp::Ordering;

/// The download host's base address. Every archive is at its entry's `path` under it. A working name: this is the one
/// place it changes.
pub const MODELS_BASE: &str = "https://models.spywake.com/";

/// Compiled Core ML packages for Apple Silicon Macs.
pub const MACOS_ARM64_COREML: &str = "macos-arm64-coreml";
/// ONNX packages for Linux, whatever the processor.
pub const LINUX_ONNX: &str = "linux-onnx";

/// Every platform a catalogue entry may name.
pub const PLATFORMS: [&str; 2] = [MACOS_ARM64_COREML, LINUX_ONNX];

/// Every kind of package a catalogue entry may be.
pub const KINDS: [&str; 3] = [
    sw_vision::DETECTOR,
    sw_vision::SEARCH,
    sw_vision::enhance::ENHANCE,
];

fn detector() -> String {
    sw_vision::DETECTOR.to_owned()
}

/// The built-in catalogue's text.
const BUILT_IN: &str = include_str!("catalogue.toml");

/// The platform of the packages this build can run; `None` where no package form exists yet.
pub fn this_platform() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some(MACOS_ARM64_COREML)
    } else if cfg!(target_os = "linux") {
        Some(LINUX_ONNX)
    } else {
        None
    }
}

/// One package the server may download.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// What the package is for, one of [`KINDS`]: a detector when it is left out.
    #[serde(default = "detector")]
    pub kind: String,
    /// The model's name, as its manifest gives it.
    pub name: String,
    /// The package version, as its manifest gives it: dot-separated decimal numbers, such as `2026.12.1`.
    pub version: String,
    /// The platform the package runs on ([`PLATFORMS`]).
    pub platform: String,
    /// The archive's path under the base: `<platform>/<name>/<version>.tar`.
    pub path: String,
    /// The archive's length in bytes.
    pub size: u64,
    /// The archive's SHA-256, lowercase hex.
    pub sha256: String,
    /// The package's own hash (`manifest.json`'s `package_sha256`).
    pub package_sha256: String,
    /// The package's licence, one of `sw_vision::ALLOWED_LICENCES`.
    pub licence: String,
    /// The oldest macOS a compiled model was built for, such as `12.0`. A Mac's package must give it, and no other may.
    #[serde(default)]
    pub min_os: Option<String>,
    /// The checkpoint the package was made from (`manifest.json`'s `checkpoint_sha256`), by which a server finds the Neural
    /// Engine package of a plain one it has. A Neural Engine package must give it.
    #[serde(default)]
    pub checkpoint_sha256: Option<String>,
    /// The model a server uses when `detector.model` is null; at most one per platform.
    #[serde(default)]
    pub default: bool,
}

impl Entry {
    /// `name@version`, as `detector.model` names it.
    pub fn key(&self) -> String {
        format!("{}@{}", self.name, self.version)
    }
}

/// A checked catalogue.
#[derive(Clone, Debug, Default)]
pub struct Catalogue {
    entries: Vec<Entry>,
}

/// Why a catalogue was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum CatalogueError {
    /// The text is not a catalogue.
    Parse(String),
    /// An entry breaks one of the rules.
    Entry {
        /// `name@version` on its platform.
        entry: String,
        /// The rule it breaks.
        why: String,
    },
}

impl std::fmt::Display for CatalogueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CatalogueError::Parse(why) => write!(f, "the model catalogue does not parse: {why}"),
            CatalogueError::Entry { entry, why } => {
                write!(f, "model catalogue entry {entry}: {why}")
            }
        }
    }
}

impl std::error::Error for CatalogueError {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    model: Vec<Entry>,
}

impl Catalogue {
    /// The catalogue compiled into this binary.
    pub fn built_in() -> Result<Catalogue, CatalogueError> {
        Catalogue::parse(BUILT_IN)
    }

    /// Parses `text` and checks every entry: name and version each one plain directory name, the version 1 to 4
    /// dot-separated decimal numbers, a known platform, the path `<platform>/<name>/<version>.tar`, a size above zero,
    /// 64 lowercase hex digits for each digest, the checkpoint's for a Neural Engine package, an allowed licence, a `min_os` of dot-separated numbers for a Mac's package and none for another, no two entries
    /// with one path or with one name and one numeric version on one platform (`1` and `1.0`), no two names that differ
    /// only in ASCII case (on any platform), and at most one default per platform.
    pub fn parse(text: &str) -> Result<Catalogue, CatalogueError> {
        let file: File = toml::from_str(text).map_err(|e| CatalogueError::Parse(e.to_string()))?;
        let mut paths = std::collections::BTreeSet::new();
        let mut defaults = std::collections::BTreeSet::new();
        let mut versions: Vec<(&str, &str, OsVersion)> = vec![];
        for entry in &file.model {
            let refuse = |why: &str| CatalogueError::Entry {
                entry: format!("{} on {}", entry.key(), entry.platform),
                why: why.to_owned(),
            };
            if !segment(&entry.name) || !segment(&entry.version) {
                return Err(refuse(
                    "name and version must each be 1 to 64 letters, digits, '.', '_' and '-', not starting with '.'",
                ));
            }
            let Some(version) = OsVersion::parse(&entry.version) else {
                return Err(refuse(
                    "version must be 1 to 4 dot-separated decimal numbers, such as 2026.12.1",
                ));
            };
            if !PLATFORMS.contains(&entry.platform.as_str()) {
                return Err(refuse("unknown platform"));
            }
            if !KINDS.contains(&entry.kind.as_str()) {
                return Err(refuse("unknown kind"));
            }
            // The default is the detector a fresh server uses; for search it uses the newest there is.
            if entry.default && entry.kind != sw_vision::DETECTOR {
                return Err(refuse("only a detector can be the default"));
            }
            if entry.path != format!("{}/{}/{}.tar", entry.platform, entry.name, entry.version) {
                return Err(refuse("path must be <platform>/<name>/<version>.tar"));
            }
            if entry.size == 0 {
                return Err(refuse("size must be above zero"));
            }
            let checkpoint = entry.checkpoint_sha256.as_deref();
            if !digest(&entry.sha256)
                || !digest(&entry.package_sha256)
                || !checkpoint.is_none_or(digest)
            {
                return Err(refuse("each digest must be 64 lowercase hex digits"));
            }
            if entry.name.ends_with(NEURAL_SUFFIX) && checkpoint.is_none() {
                return Err(refuse(
                    "a Neural Engine package must give its checkpoint_sha256",
                ));
            }
            if !sw_vision::ALLOWED_LICENCES.contains(&entry.licence.as_str()) {
                return Err(refuse("licence not allowed"));
            }
            let min_os = entry.min_os.as_deref();
            if entry.platform != MACOS_ARM64_COREML {
                if min_os.is_some() {
                    return Err(refuse("only a Mac's package has a min_os"));
                }
            } else if min_os.and_then(OsVersion::parse).is_none() {
                return Err(refuse("min_os must be a version such as 12.0"));
            }
            // One package's files on a volume that ignores case: names must differ by more than case.
            if file
                .model
                .iter()
                .any(|o| o.name != entry.name && o.name.eq_ignore_ascii_case(&entry.name))
            {
                return Err(refuse(
                    "another entry's name differs from this one only in case",
                ));
            }
            if !paths.insert(entry.path.clone()) {
                return Err(refuse("another entry has the same path"));
            }
            if versions
                .iter()
                .any(|(p, n, v)| *p == entry.platform && *n == entry.name && *v == version)
            {
                return Err(refuse("another entry has the same name and version"));
            }
            versions.push((&entry.platform, &entry.name, version));
            if entry.default && !defaults.insert(entry.platform.clone()) {
                return Err(refuse("another entry is the default for this platform"));
            }
        }
        Ok(Catalogue {
            entries: file.model,
        })
    }

    /// The entry for `name` on `platform`: `version` when given, otherwise the newest version the catalogue holds
    /// there.
    pub fn find(&self, platform: &str, name: &str, version: Option<&str>) -> Option<&Entry> {
        let mut matching = self
            .entries
            .iter()
            .filter(|e| e.platform == platform && e.name == name);
        match version {
            Some(version) => matching.find(|e| e.version == version),
            None => matching.max_by(|a, b| compare_versions(&a.version, &b.version)),
        }
    }

    /// The entry for `name@version` on `platform`.
    pub fn find_key(&self, platform: &str, key: &str) -> Option<&Entry> {
        let (name, version) = key.split_once('@')?;
        self.find(platform, name, Some(version))
    }

    /// The newest Neural Engine package on `platform` of the model `name`, made from the same checkpoint as the installed
    /// plain package of it.
    pub fn neural_of(&self, platform: &str, name: &str, checkpoint: &str) -> Option<&Entry> {
        let neural = format!("{name}{NEURAL_SUFFIX}");
        self.entries
            .iter()
            .filter(|e| {
                e.platform == platform
                    && e.name == neural
                    && e.checkpoint_sha256.as_deref() == Some(checkpoint)
            })
            .max_by(|a, b| compare_versions(&a.version, &b.version))
    }

    /// The newest search package for `platform`, if there is one.
    pub fn search_for(&self, platform: &str) -> Option<&Entry> {
        self.newest(platform, sw_vision::SEARCH)
    }

    /// The newest package of Enhance's model for `platform`, if there is one.
    pub fn enhance_for(&self, platform: &str) -> Option<&Entry> {
        self.newest(platform, sw_vision::enhance::ENHANCE)
    }

    fn newest(&self, platform: &str, kind: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .filter(|e| e.platform == platform && e.kind == kind)
            .max_by(|a, b| compare_versions(&a.version, &b.version))
    }

    /// The default entry for `platform`, if the catalogue marks one.
    pub fn default_for(&self, platform: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|e| e.platform == platform && e.default)
    }
}

/// Orders two package versions by their numbers, part by part (`2026.12.10` after `2026.12.9`). Only versions
/// `Catalogue::parse` accepted reach here; one that does not parse would sort first.
fn compare_versions(a: &str, b: &str) -> Ordering {
    OsVersion::parse(a).cmp(&OsVersion::parse(b))
}

/// A version of dot-separated decimal numbers, such as a package's `2026.12.1`, macOS's `27.2` or a catalogue's
/// `min_os`; missing parts count as 0, so `12` equals `12.0`.
#[derive(Clone, Debug)]
pub struct OsVersion(Vec<u64>);

impl OsVersion {
    /// Parses `1` to 4 dot-separated numbers; `None` for anything else.
    pub fn parse(text: &str) -> Option<OsVersion> {
        let parts: Option<Vec<u64>> = text
            .split('.')
            .map(|p| {
                (!p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| p.parse().ok())
                    .flatten()
            })
            .collect();
        parts.filter(|p| (1..=4).contains(&p.len())).map(OsVersion)
    }

    fn part(&self, i: usize) -> u64 {
        self.0.get(i).copied().unwrap_or(0)
    }
}

impl PartialEq for OsVersion {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for OsVersion {}
impl PartialOrd for OsVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for OsVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        let n = self.0.len().max(other.0.len());
        (0..n)
            .map(|i| self.part(i).cmp(&other.part(i)))
            .find(|o| o.is_ne())
            .unwrap_or(Ordering::Equal)
    }
}

impl std::fmt::Display for OsVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts: Vec<String> = self.0.iter().map(u64::to_string).collect();
        f.write_str(&parts.join("."))
    }
}

/// 64 lowercase hex digits.
fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A name or version that can be one directory name (the rule `models install` applies).
pub(crate) fn segment(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && !value.starts_with('.')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An entry's TOML, with `extra` lines appended.
    pub(crate) fn entry(name: &str, version: &str, extra: &str) -> String {
        format!(
            "[[model]]\nname = \"{name}\"\nversion = \"{version}\"\nplatform = \"macos-arm64-coreml\"\npath = \"macos-arm64-coreml/{name}/{version}.tar\"\nsize = 10240\nsha256 = \"{}\"\npackage_sha256 = \"{}\"\nlicence = \"MIT\"\nmin_os = \"12.0\"\n{extra}\n",
            "a".repeat(64),
            "b".repeat(64)
        )
    }

    /// The built-in catalogue parses and keeps every rule, whatever entries it holds; `MODELS_BASE` is an https
    /// address ending in `/`. Every rule is checked again here over the entries, apart from `parse`, so a weakened
    /// check in `parse` does not pass a bad catalogue unseen.
    #[test]
    fn the_built_in_catalogue_keeps_every_rule() {
        let base = url::Url::parse(MODELS_BASE).unwrap();
        assert_eq!(base.scheme(), "https");
        assert!(MODELS_BASE.ends_with('/'));
        assert!(base.query().is_none() && base.fragment().is_none());
        assert!(base.username().is_empty() && base.password().is_none());
        let catalogue = Catalogue::built_in().unwrap();
        let mut paths = std::collections::BTreeSet::new();
        let mut defaults = std::collections::BTreeMap::<&str, usize>::new();
        for e in catalogue.entries.iter() {
            assert!(digest(&e.sha256) && digest(&e.package_sha256), "{e:?}");
            assert!(PLATFORMS.contains(&e.platform.as_str()), "{e:?}");
            assert!(paths.insert(e.path.as_str()), "duplicate path {}", e.path);
            assert_eq!(
                e.path,
                format!("{}/{}/{}.tar", e.platform, e.name, e.version)
            );
            assert!(
                base.join(&e.path)
                    .unwrap()
                    .as_str()
                    .starts_with(MODELS_BASE)
            );
            assert!(sw_vision::ALLOWED_LICENCES.contains(&e.licence.as_str()));
            assert_eq!(
                e.min_os.as_deref().and_then(OsVersion::parse).is_some(),
                e.platform == MACOS_ARM64_COREML,
                "{e:?}"
            );
            assert!(e.checkpoint_sha256.as_deref().is_none_or(digest), "{e:?}");
            if e.default {
                *defaults.entry(e.platform.as_str()).or_default() += 1;
            }
        }
        assert!(defaults.values().all(|&n| n == 1), "{defaults:?}");
        for platform in PLATFORMS {
            assert_eq!(
                catalogue.default_for(platform).is_some(),
                defaults.contains_key(platform)
            );
        }
    }

    /// The Neural Engine packages it offers are the ones whose accuracy was checked, made from the checkpoint models.toml
    /// pins, and RF-DETR Small, the default, is among them: a new Mac moves to its Neural Engine by itself.
    #[test]
    fn the_built_in_neural_engine_packages_passed_their_accuracy_check() {
        let tools = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/models");
        let catalogue = Catalogue::built_in().unwrap();
        let pins: toml::Table =
            toml::from_str(&std::fs::read_to_string(tools.join("models.toml")).unwrap()).unwrap();
        let mut checked = 0;
        for e in &catalogue.entries {
            if !e.name.ends_with(NEURAL_SUFFIX) {
                continue;
            }
            let record = tools.join(format!("accuracy/{}-{}.json", e.name, e.version));
            let record: serde_json::Value =
                serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
            assert_eq!(record["passed"], true, "{}", e.name);
            assert_eq!(
                record["package"]["package_sha256"],
                e.package_sha256.as_str()
            );
            let pin = pins["model"].as_array().unwrap().iter();
            let pin = pin
                .clone()
                .find(|m| m["name"].as_str() == Some(&e.name))
                .unwrap();
            assert_eq!(
                pin["checkpoint_sha256"].as_str(),
                e.checkpoint_sha256.as_deref()
            );
            checked += 1;
        }
        assert!(checked >= 1);
        let default = catalogue.default_for(MACOS_ARM64_COREML).unwrap();
        let pin = pins["model"].as_array().unwrap().iter();
        let pin = pin
            .clone()
            .find(|m| m["name"].as_str() == Some(&default.name))
            .unwrap();
        let checkpoint = pin["checkpoint_sha256"].as_str().unwrap();
        assert!(
            catalogue
                .neural_of(MACOS_ARM64_COREML, &default.name, checkpoint)
                .is_some()
        );
    }

    /// The search package it offers passed its check, is made from the checkpoint models.toml pins, and is found by its kind.
    #[test]
    fn the_built_in_search_package_passed_its_check() {
        let tools = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/models");
        let catalogue = Catalogue::built_in().unwrap();
        let e = catalogue.search_for(MACOS_ARM64_COREML).unwrap();
        assert!(catalogue.search_for(LINUX_ONNX).is_none());
        let record = tools.join(format!("accuracy/{}-{}.json", e.name, e.version));
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
        assert_eq!(record["passed"], true);
        assert_eq!(
            record["package"]["package_sha256"],
            e.package_sha256.as_str()
        );
        let pins: toml::Table =
            toml::from_str(&std::fs::read_to_string(tools.join("models.toml")).unwrap()).unwrap();
        let mut pins = pins["model"].as_array().unwrap().iter();
        let pin = pins.find(|m| m["name"].as_str() == Some(&e.name)).unwrap();
        assert_eq!(pin["kind"].as_str(), Some(e.kind.as_str()));
        assert_eq!(pin["version"].as_str(), Some(e.version.as_str()));
        assert_eq!(
            pin["checkpoint_sha256"].as_str(),
            e.checkpoint_sha256.as_deref()
        );
    }

    /// The Linux packages it offers are the ones whose accuracy was checked, of the version and checkpoint models.toml gives
    /// the Mac's plain package, with the Mac's default as their default: settings mean the same model on both.
    #[test]
    fn the_built_in_linux_packages_are_the_mac_s_models() {
        let tools = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/models");
        let catalogue = Catalogue::built_in().unwrap();
        let pins: toml::Table =
            toml::from_str(&std::fs::read_to_string(tools.join("models.toml")).unwrap()).unwrap();
        let on_linux = catalogue
            .entries
            .iter()
            .filter(|e| e.platform == LINUX_ONNX);
        let mut names = vec![];
        for e in on_linux {
            let record = tools.join(format!("accuracy/{}-{}-linux.json", e.name, e.version));
            let record: serde_json::Value =
                serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
            assert_eq!(record["passed"], true, "{}", e.name);
            assert_eq!(
                record["package"]["package_sha256"],
                e.package_sha256.as_str()
            );
            let mut pins = pins["model"].as_array().unwrap().iter();
            let pin = pins.find(|m| m["name"].as_str() == Some(&e.name)).unwrap();
            assert_eq!(pin["version"].as_str(), Some(e.version.as_str()));
            assert_eq!(
                pin["checkpoint_sha256"].as_str(),
                e.checkpoint_sha256.as_deref()
            );
            names.push(e.name.as_str());
        }
        assert_eq!(names, ["rf-detr-small", "rf-detr-medium"]);
        let default = |platform| catalogue.default_for(platform).unwrap().name.as_str();
        assert_eq!(default(LINUX_ONNX), default(MACOS_ARM64_COREML));
    }

    /// A Mac's package must say which macOS it needs, and a Linux one has none to say.
    #[test]
    fn only_a_mac_s_package_has_a_min_os() {
        let mac = entry("m", "1", "");
        let linux = mac.replace(MACOS_ARM64_COREML, LINUX_ONNX);
        let without = |text: &str| text.replace("min_os = \"12.0\"\n", "");
        assert!(Catalogue::parse(&mac).is_ok());
        assert!(Catalogue::parse(&without(&mac)).is_err());
        assert!(Catalogue::parse(&linux).is_err());
        let both = Catalogue::parse(&(mac + &without(&linux))).unwrap();
        assert!(both.find_key(LINUX_ONNX, "m@1").is_some());
    }

    #[test]
    fn a_neural_engine_package_is_found_by_its_model_and_checkpoint() {
        let made_from = |c: &str| format!("checkpoint_sha256 = \"{}\"", c.repeat(64));
        let text = [
            entry("m", "3", ""),
            entry("m-ane", "9", &made_from("c")),
            entry("m-ane", "10", &made_from("c")),
            entry("m-ane", "11", &made_from("d")),
            entry("m-ft", "1", ""),
        ]
        .concat();
        let c = Catalogue::parse(&text).unwrap();
        let found = |platform: &str, name: &str, checkpoint: &str| {
            c.neural_of(platform, name, &checkpoint.repeat(64))
                .map(|e| e.version.clone())
        };
        assert_eq!(found(MACOS_ARM64_COREML, "m", "c").as_deref(), Some("10"));
        assert_eq!(found(MACOS_ARM64_COREML, "m", "d").as_deref(), Some("11"));
        for (platform, name, checkpoint) in [
            (MACOS_ARM64_COREML, "m", "e"),
            (MACOS_ARM64_COREML, "m-ft", "c"),
            (MACOS_ARM64_COREML, "m-ane", "c"),
            ("linux", "m", "c"),
        ] {
            assert_eq!(found(platform, name, checkpoint), None);
        }
    }

    #[test]
    fn an_empty_catalogue_has_no_default_and_finds_nothing() {
        let empty = Catalogue::parse("# nothing yet\n").unwrap();
        assert!(empty.entries.is_empty());
        assert!(empty.default_for(MACOS_ARM64_COREML).is_none());
        assert!(empty.find(MACOS_ARM64_COREML, "x", None).is_none());
    }

    #[test]
    fn the_newest_version_is_found_when_none_is_named() {
        let text = [
            entry("m", "2026.12.9", ""),
            entry("m", "2026.12.10", "default = true"),
            entry("m", "2026.2.1", ""),
            entry("other", "9", ""),
            entry("other", "10", ""),
        ]
        .concat();
        let c = Catalogue::parse(&text).unwrap();
        assert_eq!(
            c.find(MACOS_ARM64_COREML, "m", None).unwrap().version,
            "2026.12.10"
        );
        assert_eq!(
            c.find(MACOS_ARM64_COREML, "m", Some("2026.2.1"))
                .unwrap()
                .version,
            "2026.2.1"
        );
        assert!(c.find(MACOS_ARM64_COREML, "m", Some("1")).is_none());
        assert!(c.find("linux", "m", None).is_none());
        assert_eq!(
            c.find_key(MACOS_ARM64_COREML, "other@9").unwrap().name,
            "other"
        );
        assert_eq!(
            c.find(MACOS_ARM64_COREML, "other", None).unwrap().version,
            "10"
        );
        assert_eq!(
            c.default_for(MACOS_ARM64_COREML).unwrap().key(),
            "m@2026.12.10"
        );
    }

    #[test]
    fn every_rule_refuses_an_entry_that_breaks_it() {
        let cases = [
            (entry("m", "1", "").replace("\"a", "\"A"), "digest"),
            (entry("m", "1", "").replace(&"b".repeat(64), "b"), "digest"),
            (
                entry("m", "1", "")
                    .replace("platform = \"macos-arm64-coreml\"", "platform = \"x\""),
                "unknown platform",
            ),
            (
                entry("m", "1", "").replace(
                    "path = \"macos-arm64-coreml/m/1.tar\"",
                    "path = \"../m.tar\"",
                ),
                "path",
            ),
            (
                entry("m", "1", "").replace("size = 10240", "size = 0"),
                "size",
            ),
            (
                entry("m", "1", "").replace("MIT", "CC-BY-NC-4.0"),
                "licence",
            ),
            (entry("m", "1", "").replace("12.0", "twelve"), "min_os"),
            (entry("../m", "1", ""), "name and version"),
            (entry("m", "1", "colour = 1"), "parse"),
            (entry("m", "1", "kind = \"face\""), "unknown kind"),
            (
                entry("m", "1", "kind = \"search\"\ndefault = true"),
                "only a detector",
            ),
            (entry("m-ane", "1", ""), "checkpoint_sha256"),
            (entry("m", "1", "checkpoint_sha256 = \"c\""), "digest"),
            (
                [
                    entry("m", "1", "default = true"),
                    entry("n", "1", "default = true"),
                ]
                .concat(),
                "default",
            ),
            (
                [entry("m", "1", ""), entry("m", "1", "")].concat(),
                "same path",
            ),
            // Versions are numbers only, and two that are the same number are one version.
            (entry("m", "1.0a", ""), "version must be"),
            (entry("m", "2026-12-01", ""), "version must be"),
            (entry("m", "v1", ""), "version must be"),
            (entry("m", "1.2.3.4.5", ""), "version must be"),
            (
                [entry("m", "1", ""), entry("m", "1.0", "")].concat(),
                "same name and version",
            ),
            // Names that differ only in case would share files on a volume that ignores case.
            (
                [entry("m", "1", ""), entry("M", "2", "")].concat(),
                "only in case",
            ),
        ];
        for (text, says) in cases {
            let error = Catalogue::parse(&text).unwrap_err().to_string();
            assert!(error.contains(says), "{says}: {error}");
        }
    }

    #[test]
    fn os_versions_compare_by_their_numbers() {
        let v = |s| OsVersion::parse(s).unwrap();
        assert!(v("27.2") > v("12.0"));
        assert!(v("12.10") > v("12.9"));
        assert_eq!(v("12"), v("12.0.0"));
        for bad in ["", "12.", ".1", "a", "1.2.3.4.5", "-1", "1 2"] {
            assert!(OsVersion::parse(bad).is_none(), "{bad}");
        }
    }
}
