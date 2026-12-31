//! The installed detector packages under `<data>/models/<name>/<version>/` and the choice of the model analysis uses.
//!
//! [`scan`] is the one scan of the packages: the server runs it at every start, before analysis starts, and
//! `Admin::ModelsRescan` (after `spywake models install`, whose copy is [`install`]) runs the same function and
//! records the same list.
use std::path::{Path, PathBuf};
use sw_api::InstalledModel;
use sw_vision::enhance::ENHANCE;

/// One installed model package.
#[derive(Clone, Debug)]
pub struct Installed {
    /// What the `analysis` resource lists for it.
    pub model: InstalledModel,
    /// Its directory, `<data>/models/<name>/<version>/`; `None` for the test hook's fake models.
    pub dir: Option<PathBuf>,
    /// The policies its graph was built for (`gpu`, `ane`, `all`), from its manifest.
    pub compute: Vec<String>,
    /// The checkpoint it was made from.
    pub checkpoint_sha256: String,
}

impl Installed {
    /// `name@version`, as `detector.model` names it.
    pub fn key(&self) -> String {
        format!("{}@{}", self.model.name, self.model.version)
    }
}

/// The compute policy names packages and detectors use.
pub const GPU: &str = "gpu";
pub const ANE: &str = "ane";
/// What a Neural Engine package's name has after its model's (tools/models/models.toml).
pub const NEURAL_SUFFIX: &str = "-ane";

/// The model a package is of, for a client's list: its own name, less the suffix of a Neural Engine package.
fn model_of(name: &str, compute: &[String]) -> String {
    let neural = compute.iter().any(|c| c == ANE) && !compute.iter().any(|c| c == GPU);
    match name.strip_suffix(NEURAL_SUFFIX) {
        Some(model) if neural && !model.is_empty() => model.to_owned(),
        _ => name.to_owned(),
    }
}

/// The installed packages of the model that `chosen` names (`name@version`; `None`: of the first installed one), each
/// with the policy it runs on, the one to run first. With the Neural Engine asked for and there, that is the newest package
/// built for it, then the plain ones on the GPU, newest first. Where the GPU was asked for or there is no Neural Engine it
/// is the plain ones alone, newest first: one built only for the Neural Engine is not run anywhere else.
///
/// The packages of a model share its name, whatever their version, and the one `chosen` names need not be installed. A
/// package that doesn't say its model is one of its own.
pub fn packages<'a>(
    chosen: Option<&str>,
    compute: sw_api::Compute,
    neural_engine: bool,
    installed: &'a [Installed],
) -> Vec<(&'a Installed, &'static str)> {
    let neural = neural_engine && compute == sw_api::Compute::Ane;
    let suits = |m: &Installed| neural && built_for(m, ANE);
    let runs = |m: &&Installed| suits(m) || !only_neural(m);
    let named = match chosen {
        Some(_) => choose(chosen, installed),
        None => installed.iter().find(runs),
    };
    let model = match (named, chosen) {
        (Some(named), _) => named.model.model.as_deref(),
        (None, Some(key)) => {
            let name = key.split_once('@').map_or(key, |(name, _)| name);
            Some(name.strip_suffix(NEURAL_SUFFIX).unwrap_or(name))
        }
        (None, None) => None,
    };
    let Some(model) = model else {
        return named.into_iter().map(|m| (m, GPU)).collect();
    };
    let mut found: Vec<_> = installed
        .iter()
        .filter(|m| m.model.model.as_deref() == Some(model))
        .filter(runs)
        .collect();
    found.sort_by(|a, b| {
        (suits(b).cmp(&suits(a))).then_with(|| versions(&b.model.version, &a.model.version))
    });
    found
        .into_iter()
        .map(|m| (m, if suits(m) { ANE } else { GPU }))
        .collect()
}

/// The package that runs for `key` and its policy: of the version `key` names if there is one for where it runs, as the
/// server keeps the selection at the version it runs.
pub fn exactly<'a>(
    key: &str,
    compute: sw_api::Compute,
    neural_engine: bool,
    installed: &'a [Installed],
) -> Option<(&'a Installed, &'static str)> {
    let found = packages(Some(key), compute, neural_engine, installed);
    let version = version_of(key);
    found
        .iter()
        .take_while(|(_, policy)| *policy == found[0].1)
        .find(|(m, _)| m.model.version == version)
        .or(found.first())
        .copied()
}

fn built_for(m: &Installed, policy: &str) -> bool {
    m.compute.iter().any(|c| c == policy)
}

/// Whether a package was built for the Neural Engine and not for the GPU.
pub fn only_neural(m: &Installed) -> bool {
    built_for(m, ANE) && !built_for(m, GPU)
}

/// The plain package `name@version` of the same model and version, if `key` names one built only for the Neural Engine.
/// One that isn't installed goes by its name.
pub fn plain_twin(key: &str, installed: &[Installed]) -> Option<String> {
    let (name, version) = key.split_once('@')?;
    let model = name.strip_suffix(NEURAL_SUFFIX)?;
    choose(Some(key), installed)
        .is_none_or(only_neural)
        .then(|| format!("{model}@{version}"))
}

/// Orders two package versions by their numbers; ones that are not numbers sort as text, before any that are.
pub fn versions(a: &str, b: &str) -> std::cmp::Ordering {
    use crate::model_pull::catalogue::OsVersion;
    OsVersion::parse(a)
        .cmp(&OsVersion::parse(b))
        .then_with(|| a.cmp(b))
}

/// The version `name@version` names.
pub fn version_of(key: &str) -> &str {
    key.split_once('@').map_or("", |(_, version)| version)
}

/// Scans `<data>/models/` with `load_package` (which checks the package hash and the licence). A package that fails
/// its checks is logged with its reason and left out; entries whose name starts with a dot (`.staging`) are skipped.
/// So are packages of another kind, which are not detectors.
/// Sorted by name, then version, as `set_installed_models` stores them. With the test hook on, its fake models are
/// added.
pub fn scan(data: &Path) -> Vec<Installed> {
    let mut found = vec![];
    for name in entries(&data.join("models")) {
        for version in entries(&name) {
            // Not a detector: `crate::search` and `crate::enhance` look after those.
            if [sw_vision::SEARCH, ENHANCE].contains(&sw_vision::package_kind(&version).as_str()) {
                continue;
            }
            let checked = sw_vision::load_package(&version).and_then(|(manifest, _)| {
                // The fake packages of the tests are a Mac's wherever they run.
                if !sw_vision::PackageForm::of(&version).runs_here() && !sw_serve::TEST_HOOKS {
                    return Err(sw_vision::VisionError::BadPackage(
                        "it is made for another kind of machine".into(),
                    ));
                }
                // A u32 is always within the exact integer range; the error is unreachable.
                let input = sw_api::Uint::try_from(u64::from(manifest.input))
                    .map_err(|_| sw_vision::VisionError::BadPackage("input size".into()))?;
                Ok(Installed {
                    model: InstalledModel {
                        model: Some(model_of(&manifest.name, &manifest.compute)),
                        name: manifest.name,
                        version: manifest.version,
                        family: manifest.family,
                        input,
                        licence: manifest.licence,
                        package_sha256: manifest.package_sha256,
                    },
                    dir: Some(version.clone()),
                    compute: manifest.compute,
                    checkpoint_sha256: manifest.checkpoint_sha256,
                })
            });
            match checked {
                Ok(model) => found.push(model),
                Err(error) => eprintln!("model package {} is not used: {error}", version.display()),
            }
        }
    }
    found.extend(super::hook::fake_models());
    found.sort_by(|a, b| {
        a.model
            .name
            .cmp(&b.model.name)
            .then_with(|| a.model.version.cmp(&b.model.version))
    });
    found
}

/// Held across every scan and the publication of its list in this process.
static RESCAN: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Scans the installed models and hands the list to `publish`, both under one lock: the
/// server's start, the analysis thread's rescan and `Admin::ModelsRescan` all come through here, so a scan that ran
/// before a package was installed can never publish its list after the scan that saw the package.
pub fn rescan<T>(data: &Path, publish: impl FnOnce(&[Installed]) -> T) -> (Vec<Installed>, T) {
    let _serialized = RESCAN.lock().unwrap_or_else(|e| e.into_inner());
    let found = scan(data);
    let published = publish(&found);
    (found, published)
}

/// What `spywake models install` did.
pub enum Install {
    /// The package was copied in as `name@version`.
    Installed(String),
    /// The same package (same hash) was already installed as `name@version`.
    AlreadyInstalled(String),
}

/// `spywake models install <dir>`, the copy: copies the package into a temporary directory under `<data>/models/`
/// (named with a leading dot, so [`scan`] skips it), checks that copy (`load_package`: the manifest parses, its licence
/// is allowed, and the classes with the model's files hash to its `package_sha256`), names the target from the copy's
/// manifest, and renames the copy to `<data>/models/<name>/<version>/`. A package already installed under that name and
/// version is left alone when it is the same package and refused when it differs. Name and version must each be 1 to
/// 64 of `A-Z a-z 0-9 . _ -`, not starting with a dot. The caller then asks the server to scan again
/// (`Admin::ModelsRescan`).
///
/// It reads only the package's own files, and each of them once:
/// each source file is opened without following a symbolic link, checked to be a regular file through the
/// handle opened, and copied from that handle into the staging directory, and `model.mlmodelc` must be a real directory
/// holding only files and directories. Nothing hashes or parses the source in place: every check runs on the staged
/// copy, and only that copy is installed, so a source that changes while it is copied fails the check instead of
/// passing it. It stays inside `<data>/models`: a symbolic link at the models directory, the name directory or the
/// version directory is refused, and checked again just before the rename.
///
/// The source directory must not be writable by anyone else during an install: its tree is
/// walked by path, so a directory swapped in it mid-copy could have a file from elsewhere copied, and the package hash
/// is the manifest's own (integrity, not authenticity).
pub fn install(data: &Path, dir: &Path) -> anyhow::Result<Install> {
    // The fake packages of the tests are a Mac's wherever they run.
    if !sw_serve::TEST_HOOKS {
        for_this_machine(dir)?;
    }
    install_checked(data, dir, |_| {})
}

/// Where [`install_checked`] and [`install_staged`] call their test seam; only tests read the paths.
#[derive(Debug)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum Seam<'a> {
    /// A source file of the model is about to be opened and copied into staging.
    Copying(&'a Path),
    /// The package is in staging (this directory) and not yet checked.
    Staged(&'a Path),
    /// The staged copy is checked and the target was found free; the rename is next.
    Renaming,
}

/// Refuses a package for the other kind of machine: installed, it would never run, and would keep the right one of its name
/// and version out.
fn for_this_machine(dir: &Path) -> anyhow::Result<()> {
    let form = sw_vision::PackageForm::of(dir);
    if !form.runs_here() {
        anyhow::bail!(
            "{} is a model package for {}, and can't run here",
            dir.display(),
            match form {
                sw_vision::PackageForm::CoreMl => "a Mac",
                sw_vision::PackageForm::Onnx => "Linux",
            }
        );
    }
    Ok(())
}

/// [`install`], with `seam` called at each [`Seam`] (a test's seam).
fn install_checked(data: &Path, dir: &Path, mut seam: impl FnMut(Seam)) -> anyhow::Result<Install> {
    let unusable = |e: &dyn std::fmt::Display| {
        because(
            format!("{} is not a usable model package", dir.display()),
            e,
        )
    };
    // A package's parts: compiled models, which are directories, and single files.
    let kind = sw_vision::package_kind(dir);
    let (trees, files): (Vec<&str>, Vec<&str>) = if kind == ENHANCE {
        let notice = sw_vision::enhance::NOTICE;
        let there = std::fs::symlink_metadata(dir.join(notice)).is_ok();
        (
            vec!["model.mlmodelc"],
            if there { vec![notice] } else { vec![] },
        )
    } else if kind == sw_vision::SEARCH {
        let ends = |p: &&str| p.ends_with(".mlmodelc");
        sw_vision::SEARCH_PARTS.into_iter().partition(ends)
    } else if sw_vision::PackageForm::of(dir) == sw_vision::PackageForm::Onnx {
        let files = vec!["classes.toml", sw_vision::ONNX_FP16, sw_vision::ONNX_FP32];
        (vec![], files)
    } else {
        (vec!["model.mlmodelc"], vec!["classes.toml"])
    };
    for tree in &trees {
        let mlmodelc = dir.join(tree);
        let meta = std::fs::symlink_metadata(&mlmodelc).map_err(|e| unusable(&e))?;
        if meta.file_type().is_symlink() {
            anyhow::bail!(
                "{} is a symbolic link; a package's files must be its own",
                mlmodelc.display()
            );
        }
        if !meta.is_dir() {
            anyhow::bail!("{} is not a directory", mlmodelc.display());
        }
    }
    // Each read once, through a handle that did not follow a link: these bytes are what is staged, checked and
    // installed.
    let original = read_own(&dir.join("manifest.json")).map_err(|e| unusable(&e))?;
    let classes = files
        .contains(&"classes.toml")
        .then(|| read_own(&dir.join("classes.toml")))
        .transpose()
        .map_err(|e| unusable(&e))?;
    let models = data.join("models");
    let copying = |e| because("copying the package into the models directory", e);
    real_dir_made(&models)?;
    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(&models)
        .map_err(copying)?;
    let copy = staging.path().join("package");
    std::fs::create_dir(&copy).map_err(copying)?;
    std::fs::write(copy.join("manifest.json"), &original).map_err(copying)?;
    if let Some(classes) = &classes {
        std::fs::write(copy.join("classes.toml"), classes).map_err(copying)?;
    }
    for file in files.into_iter().filter(|f| *f != "classes.toml") {
        let from = dir.join(file);
        seam(Seam::Copying(&from));
        let mut source = open_own(&from).map_err(|e| unusable(&e))?;
        let mut target = std::fs::File::create(copy.join(file)).map_err(copying)?;
        std::io::copy(&mut source, &mut target).map_err(copying)?;
    }
    for tree in trees {
        copy_tree(&dir.join(tree), &copy.join(tree), &mut seam).map_err(copying)?;
    }
    seam(Seam::Staged(&copy));
    install_staged(data, &copy, &original, None, unusable, &mut seam, &|| false)
}

/// What a package being installed must be, by its manifest: a pull's catalogue entry.
pub struct Expected<'a> {
    /// What the package is for.
    pub kind: &'a str,
    /// The model's name.
    pub name: &'a str,
    /// The package version.
    pub version: &'a str,
    /// The package's hash.
    pub package_sha256: &'a str,
    /// The package's licence.
    pub licence: &'a str,
}

/// The install's end, shared by `models install` and a pull: checks the package staged in `copy` (a directory
/// under `<data>/models/`, on the volume of its target) with `identify_package`, which checks its hash and its licence,
/// then that its manifest's name, version, hash and licence are `expected` (a pull's catalogue entry) when given, names the
/// target from the staged manifest, and renames the copy to `<data>/models/<name>/<version>/`, as [`install`] says.
/// `original` is the staged `manifest.json`'s bytes, the ones the same-package test compares. `unusable` words a
/// failed check.
pub fn install_staged(
    data: &Path,
    copy: &Path,
    original: &[u8],
    expected: Option<&Expected>,
    unusable: impl Fn(&dyn std::fmt::Display) -> anyhow::Error,
    seam: &mut impl FnMut(Seam),
    stopped: &dyn Fn() -> bool,
) -> anyhow::Result<Install> {
    let models = data.join("models");
    // Every check runs on the staged copy.
    let manifest = sw_vision::identify_package(copy).map_err(|e| unusable(&e))?;
    if let Some(expected) = expected {
        for (what, found, wanted) in [
            ("kind", &manifest.kind, expected.kind),
            ("name", &manifest.name, expected.name),
            ("version", &manifest.version, expected.version),
            (
                "package_sha256",
                &manifest.package_sha256,
                expected.package_sha256,
            ),
            ("licence", &manifest.licence, expected.licence),
        ] {
            if found != wanted {
                anyhow::bail!(
                    "the package's manifest gives {what} {found:?} where the catalogue gives {wanted:?}"
                );
            }
        }
    }
    for (what, value) in [("name", &manifest.name), ("version", &manifest.version)] {
        if !path_segment(value) {
            anyhow::bail!(
                "the package's {what} {value:?} cannot name a directory: use 1 to 64 letters, digits, '.', '_' and '-', not starting with '.'"
            );
        }
    }
    let key = format!("{}@{}", manifest.name, manifest.version);
    let name_dir = models.join(&manifest.name);
    let target = name_dir.join(&manifest.version);
    real_dir(&name_dir)?;
    if real_dir(&target)? {
        if same_package(&target, original, &manifest.package_sha256) {
            return Ok(Install::AlreadyInstalled(key));
        }
        anyhow::bail!(
            "a different package is already installed as {key} in {}; remove that directory first",
            target.display()
        );
    }
    seam(Seam::Renaming);
    // The commit point: a pull told to stop ends here, leaving nothing installed.
    if stopped() {
        anyhow::bail!("stopped before the rename");
    }
    let moving = |e| because(format!("moving the package to {}", target.display()), e);
    real_dir_made(&name_dir)?;
    // Checked again just before the rename: nothing may have put a link in the way meanwhile. The rename resolves the
    // paths again, so a directory swapped for a link between this check and the rename would be followed. That is
    // accepted: the destination is inside the data directory the service user owns, and anyone
    // who can swap directories there already owns the data the install would protect.
    real_dir(&models)?;
    real_dir(&name_dir)?;
    if let Err(error) = std::fs::rename(copy, &target) {
        // Another install of the same name and version may have won the race to the rename: the same package is
        // already installed, which is what was asked; anything else in its place is refused.
        if real_dir(&target)? {
            if same_package(&target, original, &manifest.package_sha256) {
                return Ok(Install::AlreadyInstalled(key));
            }
            anyhow::bail!(
                "a different package was installed as {key} in {} meanwhile; remove that directory first",
                target.display()
            );
        }
        return Err(moving(error));
    }
    Ok(Install::Installed(key))
}

/// Whether the package installed in `target` is the one being installed: its manifest the same bytes (
/// two manifests can name the same files and differ, in their licence or classes' source, for one), and
/// its files hashing to the manifest's `package_sha256`.
fn same_package(target: &Path, manifest: &[u8], package_sha256: &str) -> bool {
    read_own(&target.join("manifest.json")).is_ok_and(|installed| installed == manifest)
        && sw_vision::identify_package(target)
            .is_ok_and(|installed| installed.package_sha256 == package_sha256)
}

/// Makes the directory `path` unless it is there; one another install made meanwhile is used
/// once it is checked to be a real directory, as one found before is.
pub(crate) fn real_dir_made(path: &Path) -> anyhow::Result<()> {
    match std::fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if real_dir(path)? {
                Ok(())
            } else {
                Err(because(format!("making {}", path.display()), e))
            }
        }
        Err(e) => Err(because(format!("making {}", path.display()), e)),
    }
}

/// Opens `path` without following a symbolic link at it, checks through the handle that it is a regular file, and
/// returns the file read from that handle.
fn open_own(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| {
            if e.raw_os_error() == Some(libc::ELOOP) {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "{} is a symbolic link; a package's files must be its own",
                        path.display()
                    ),
                )
            } else {
                e
            }
        })?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not a regular file", path.display()),
        ));
    }
    Ok(file)
}

/// The whole of `path`, read through [`open_own`].
pub(crate) fn read_own(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut bytes = vec![];
    std::io::Read::read_to_end(&mut open_own(path)?, &mut bytes)?;
    Ok(bytes)
}

/// Whether `path` is a real directory: `false` when it does not exist, refused when it is a symbolic link or anything
/// else.
pub(crate) fn real_dir(path: &Path) -> anyhow::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => anyhow::bail!(
            "{} is a symbolic link; models are installed only into real directories",
            path.display()
        ),
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => anyhow::bail!("{} is not a directory", path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(because(format!("reading {}", path.display()), e)),
    }
}

/// An error naming its cause in its own message: the command line prints only an error's outermost message.
fn because(what: impl std::fmt::Display, cause: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!("{what}: {cause}")
}

/// A package name or version that can be one directory name.
fn path_segment(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && !value.starts_with('.')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Copies the directory `from` to `to` (which must not exist), regular files and directories only, calling `seam`
/// before each file.
fn copy_tree(from: &Path, to: &Path, seam: &mut impl FnMut(Seam)) -> std::io::Result<()> {
    std::fs::create_dir(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target, seam)?;
        } else if kind.is_file() {
            seam(Seam::Copying(&entry.path()));
            // Copied from a handle that did not follow a link: a file swapped for one since the listing is refused.
            let mut from = open_own(&entry.path())?;
            let mut to = std::fs::File::create_new(target)?;
            std::io::copy(&mut from, &mut to)?;
        } else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "{} is neither a file nor a directory",
                    entry.path().display()
                ),
            ));
        }
    }
    Ok(())
}

/// The directories in `dir` whose names do not start with a dot, sorted; nothing when it cannot be read.
pub(crate) fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// The model analysis runs: `chosen` (the effective model, `detector.model` or the catalogue's default for this
/// platform) when it is installed; when there is neither, the first installed package in name and version order;
/// `None` when the chosen model is not installed or nothing is.
pub fn choose<'a>(chosen: Option<&str>, installed: &'a [Installed]) -> Option<&'a Installed> {
    match chosen {
        Some(key) => installed.iter().find(|m| m.key() == key),
        None => installed.first(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(name: &str, version: &str) -> Installed {
        Installed {
            model: InstalledModel {
                name: name.into(),
                version: version.into(),
                family: "rf-detr".into(),
                input: sw_api::Uint::try_from(512).unwrap(),
                licence: "Apache-2.0".into(),
                package_sha256: "0".repeat(64),
                model: None,
            },
            dir: None,
            compute: vec!["gpu".into()],
            checkpoint_sha256: "0".repeat(64),
        }
    }

    /// A Neural Engine package.
    fn neural(name: &str, version: &str) -> Installed {
        Installed {
            compute: vec!["ane".into(), "all".into()],
            ..model(name, version)
        }
    }

    #[test]
    fn a_model_s_newest_package_for_where_it_runs_comes_first() {
        use sw_api::Compute::{Ane, Gpu};
        let of = |model: &str, package: Installed| Installed {
            model: InstalledModel {
                model: Some(model.into()),
                ..package.model
            },
            ..package
        };
        let installed = [
            of("d", model("d", "1")),
            of("m", model("m", "2026.12.1")),
            of("m", model("m", "2026.12.2")),
            of("m", neural("m-ane", "2026.12.2")),
            of("m", neural("m-ane", "2026.12.10")),
            // Doesn't say its model.
            model("old", "1"),
            model("old", "2"),
        ];
        let found = |key: Option<&str>, compute, neural_engine| -> Vec<String> {
            packages(key, compute, neural_engine, &installed)
                .into_iter()
                .map(|(m, policy)| format!("{} {policy}", m.key()))
                .collect()
        };
        let neural_first = [
            "m-ane@2026.12.10 ane",
            "m-ane@2026.12.2 ane",
            "m@2026.12.2 gpu",
            "m@2026.12.1 gpu",
        ];
        let plain = ["m@2026.12.2 gpu", "m@2026.12.1 gpu"];
        // Whichever of them is chosen, installed or not; versions are numbers, not text.
        for key in [
            "m@2026.12.1",
            "m@2026.12.2",
            "m-ane@2026.12.2",
            "m@2027.1.1",
            "m-ane@1",
        ] {
            assert_eq!(found(Some(key), Ane, true), neural_first, "{key}");
            assert_eq!(found(Some(key), Ane, false), plain, "{key}");
            assert_eq!(found(Some(key), Gpu, true), plain, "{key}");
        }
        // No package for the Neural Engine: the GPU. Nothing chosen: the first installed model.
        assert_eq!(found(Some("d@1"), Ane, true), ["d@1 gpu"]);
        assert_eq!(found(None, Ane, true), ["d@1 gpu"]);
        // By itself, and only when it is there.
        assert_eq!(found(Some("old@1"), Ane, true), ["old@1 gpu"]);
        assert!(found(Some("old@3"), Ane, true).is_empty());
        assert!(found(Some("x@1"), Ane, true).is_empty());
        assert!(packages(None, Ane, true, &[]).is_empty());
        // Only a package for the Neural Engine: nothing runs without that, and nothing chosen is then another model.
        let few = [of("a", neural("a-ane", "1")), of("b", model("b", "1"))];
        assert!(packages(Some("a-ane@1"), Gpu, true, &few).is_empty());
        assert_eq!(packages(None, Gpu, true, &few)[0].0.key(), "b@1");
        assert_eq!(packages(None, Ane, true, &few)[0].0.key(), "a-ane@1");
    }

    #[test]
    fn a_neural_engine_package_s_plain_twin_has_its_version() {
        let installed = [neural("m-ane", "2"), model("odd-ane", "1")];
        let twin = |key| plain_twin(key, &installed);
        assert_eq!(twin("m-ane@2").as_deref(), Some("m@2"));
        assert_eq!(twin("gone-ane@3").as_deref(), Some("gone@3"));
        assert_eq!(twin("m@2"), None);
        // Named like one and built for the GPU.
        assert_eq!(twin("odd-ane@1"), None);
    }

    #[test]
    fn a_neural_engine_package_goes_by_its_model_s_name() {
        let of = |name: &str, compute: &[&str]| {
            model_of(
                name,
                &compute.iter().map(|c| c.to_string()).collect::<Vec<_>>(),
            )
        };
        assert_eq!(of("rf-detr-small-ane", &["ane", "all"]), "rf-detr-small");
        assert_eq!(of("rf-detr-small", &["gpu"]), "rf-detr-small");
        // Only a package built for nothing else, and never to an empty name.
        assert_eq!(of("x-ane", &["gpu"]), "x-ane");
        assert_eq!(of("x-ane", &["gpu", "ane"]), "x-ane");
        assert_eq!(of("-ane", &["ane"]), "-ane");
        assert_eq!(of("other", &["ane"]), "other");
    }

    #[test]
    fn the_chosen_model_must_be_installed_and_null_takes_the_first() {
        let installed = [model("a", "1"), model("b", "2")];
        assert_eq!(choose(Some("b@2"), &installed).unwrap().key(), "b@2");
        assert!(choose(Some("b@3"), &installed).is_none());
        assert_eq!(choose(None, &installed).unwrap().key(), "a@1");
        assert!(choose(None, &[]).is_none());
    }

    #[test]
    fn a_package_name_or_version_must_be_one_plain_directory_name() {
        for good in ["rf-detr-small", "2026.12.1", "a_b", &"x".repeat(64)] {
            assert!(path_segment(good), "{good}");
        }
        for bad in [
            "",
            ".",
            "..",
            ".hidden",
            "a/b",
            "../x",
            "a b",
            "é",
            &"x".repeat(65),
        ] {
            assert!(!path_segment(bad), "{bad}");
        }
    }

    /// A package in a temporary directory whose hash checks out.
    fn package(name: &str, version: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        std::fs::create_dir_all(p.join("model.mlmodelc/weights")).unwrap();
        std::fs::write(p.join("model.mlmodelc/model.mil"), b"not a model").unwrap();
        std::fs::write(p.join("model.mlmodelc/weights/weight.bin"), b"weights").unwrap();
        let classes = "[labels]\n1 = 1\n";
        std::fs::write(p.join("classes.toml"), classes).unwrap();
        write_manifest(p, name, version);
        dir
    }

    fn write_manifest(p: &Path, name: &str, version: &str) {
        let hash = sw_vision::package_sha256(&[
            ("classes.toml".to_owned(), b"[labels]\n1 = 1\n".to_vec()),
            (
                "model.mlmodelc/model.mil".to_owned(),
                b"not a model".to_vec(),
            ),
            (
                "model.mlmodelc/weights/weight.bin".to_owned(),
                b"weights".to_vec(),
            ),
        ]);
        let manifest = serde_json::json!({
            "name": name, "version": version, "family": "rf-detr", "input": 512, "letterbox": "black",
            "compute": ["ane"], "licence": "MIT", "source": "https://example.invalid/source",
            "checkpoint_url": "https://example.invalid/checkpoint", "checkpoint_sha256": "a".repeat(64),
            "classes": "coco", "converter": {}, "built": "2026-12-15", "package_sha256": hash,
        });
        std::fs::write(p.join("manifest.json"), manifest.to_string()).unwrap();
    }

    /// Nothing but `expected` in `<data>/models` (no staging left).
    fn only(data: &Path, expected: &[&str]) {
        let mut found: Vec<String> = std::fs::read_dir(data.join("models"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        found.sort();
        assert_eq!(found, expected);
    }

    fn refused(result: anyhow::Result<Install>, says: &str) {
        match result {
            Ok(_) => panic!("installed; expected a refusal saying {says:?}"),
            Err(error) => assert!(error.to_string().contains(says), "{error}"),
        }
    }

    /// A symlink at the models directory, the name directory or the version directory is refused
    /// before anything is copied, so nothing is written outside `<data>/models`.
    #[test]
    fn install_refuses_a_linked_destination_directory() {
        let elsewhere = tempfile::tempdir().unwrap();
        let pkg = package("linked", "1");
        // The name directory links elsewhere.
        let data = tempfile::tempdir().unwrap();
        std::fs::create_dir(data.path().join("models")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), data.path().join("models/linked")).unwrap();
        refused(install(data.path(), pkg.path()), "symbolic link");
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        only(data.path(), &["linked"]);
        // The models directory links elsewhere.
        let data = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), data.path().join("models")).unwrap();
        refused(install(data.path(), pkg.path()), "symbolic link");
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        // The version directory links to an identical package elsewhere: refused, not "already installed".
        let data = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(data.path().join("models/linked")).unwrap();
        std::os::unix::fs::symlink(pkg.path(), data.path().join("models/linked/1")).unwrap();
        refused(install(data.path(), pkg.path()), "symbolic link");
    }

    /// A symlinked `manifest.json`, `classes.toml` or `model.mlmodelc` in the source package is refused.
    #[test]
    fn install_refuses_a_linked_source_file() {
        for file in ["manifest.json", "classes.toml", "model.mlmodelc"] {
            let pkg = package("linked", "1");
            let real = tempfile::tempdir().unwrap();
            let moved = real.path().join(file);
            std::fs::rename(pkg.path().join(file), &moved).unwrap();
            std::os::unix::fs::symlink(&moved, pkg.path().join(file)).unwrap();
            let data = tempfile::tempdir().unwrap();
            refused(install(data.path(), pkg.path()), "symbolic link");
            assert!(!data.path().join("models/linked").exists(), "{file}");
        }
    }

    /// A Linux package is copied file by file, and a link in place of one is refused.
    #[test]
    fn a_linux_package_is_installed_from_its_two_files() {
        let pkg = package("onnx", "1");
        std::fs::remove_dir_all(pkg.path().join("model.mlmodelc")).unwrap();
        let mut files = vec![(
            "classes.toml".to_owned(),
            std::fs::read(pkg.path().join("classes.toml")).unwrap(),
        )];
        for name in [sw_vision::ONNX_FP16, sw_vision::ONNX_FP32] {
            files.push((name.to_owned(), name.into()));
            std::fs::write(pkg.path().join(name), name).unwrap();
        }
        let path = pkg.path().join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        manifest["package_sha256"] = sw_vision::package_sha256(&files).into();
        std::fs::write(&path, manifest.to_string()).unwrap();
        let data = tempfile::tempdir().unwrap();
        // Only Linux takes it, and only a Mac the other form.
        let macs = package("coreml", "1");
        assert_eq!(
            for_this_machine(pkg.path()).is_ok(),
            cfg!(target_os = "linux")
        );
        assert_eq!(
            for_this_machine(macs.path()).is_ok(),
            cfg!(target_os = "macos")
        );
        assert!(matches!(
            install(data.path(), pkg.path()),
            Ok(Install::Installed(key)) if key == "onnx@1"
        ));
        let half = pkg.path().join(sw_vision::ONNX_FP16);
        std::fs::remove_file(&half).unwrap();
        std::os::unix::fs::symlink(pkg.path().join(sw_vision::ONNX_FP32), &half).unwrap();
        let other = tempfile::tempdir().unwrap();
        refused(install(other.path(), pkg.path()), "symbolic link");
    }

    /// The manifest is read once, and the install is named from and written with those bytes. One
    /// changed after the read (here to name another version with the same files, which the package hash does not
    /// cover) does not reach the install: the version read is installed, with the manifest that was checked.
    #[test]
    fn a_manifest_changed_after_it_was_read_does_not_reach_the_install() {
        let pkg = package("changing", "1");
        let data = tempfile::tempdir().unwrap();
        let checked = std::fs::read(pkg.path().join("manifest.json")).unwrap();
        let result = install_checked(data.path(), pkg.path(), |seam| {
            if let Seam::Staged(_) = seam {
                write_manifest(pkg.path(), "changing", "2")
            }
        });
        assert!(
            matches!(result, Ok(Install::Installed(ref key)) if key == "changing@1"),
            "{:?}",
            result.map(|_| ())
        );
        let installed = data.path().join("models/changing/1/manifest.json");
        assert_eq!(std::fs::read(installed).unwrap(), checked);
        assert!(!data.path().join("models/changing/2").exists());
    }

    /// `classes.toml` is read once, through a handle that did not follow a link. Swapped after the
    /// copy for a link to a file the installer cannot read (with the same bytes), the install still installs what it
    /// read and never reads through the link.
    #[test]
    fn a_source_file_swapped_for_a_link_after_the_copy_is_not_read_through_it() {
        use std::os::unix::fs::PermissionsExt;
        let pkg = package("swapped", "1");
        let data = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let hidden = elsewhere.path().join("classes.toml");
        let result = install_checked(data.path(), pkg.path(), |seam| {
            if let Seam::Staged(_) = seam {
                std::fs::copy(pkg.path().join("classes.toml"), &hidden).unwrap();
                std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o000)).unwrap();
                std::fs::remove_file(pkg.path().join("classes.toml")).unwrap();
                std::os::unix::fs::symlink(&hidden, pkg.path().join("classes.toml")).unwrap();
            }
        });
        std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(
            matches!(result, Ok(Install::Installed(_))),
            "{:?}",
            result.map(|_| ())
        );
        assert_eq!(
            std::fs::read(data.path().join("models/swapped/1/classes.toml")).unwrap(),
            b"[labels]\n1 = 1\n"
        );
    }

    /// A file inside `model.mlmodelc` swapped for a link between the listing
    /// and its copy (here to a file with the same bytes, so the hash would still match) is refused by the no-follow
    /// open, not followed; nothing read it before.
    #[test]
    fn a_model_file_swapped_for_a_link_during_the_copy_is_refused() {
        let pkg = package("swapped", "1");
        let data = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let file = pkg.path().join("model.mlmodelc/model.mil");
        let result = install_checked(data.path(), pkg.path(), |seam| {
            if matches!(seam, Seam::Copying(path) if path == file) {
                let moved = elsewhere.path().join("model.mil");
                std::fs::rename(&file, &moved).unwrap();
                std::os::unix::fs::symlink(&moved, &file).unwrap();
            }
        });
        refused(result, "symbolic link");
        assert!(!data.path().join("models/swapped").exists());
        only(data.path(), &[]);
    }

    /// A source file that changes while the package is copied (here the weights, rewritten just
    /// before they are copied) fails the check, which runs on the staged copy, and nothing is installed.
    #[test]
    fn a_source_that_changes_while_it_is_copied_fails_the_check() {
        let pkg = package("changing", "1");
        let data = tempfile::tempdir().unwrap();
        let file = pkg.path().join("model.mlmodelc/weights/weight.bin");
        let result = install_checked(data.path(), pkg.path(), |seam| {
            if matches!(seam, Seam::Copying(path) if path == file) {
                std::fs::write(&file, b"other weights").unwrap();
            }
        });
        refused(result, "not a usable model package");
        only(data.path(), &[]);
    }

    /// The check runs on the staged copy, and that copy is what is installed: a staged file that
    /// differs from what the manifest names is refused.
    #[test]
    fn the_staged_copy_is_what_is_checked() {
        let pkg = package("staged", "1");
        let data = tempfile::tempdir().unwrap();
        let result = install_checked(data.path(), pkg.path(), |seam| {
            if let Seam::Staged(copy) = seam {
                std::fs::write(copy.join("model.mlmodelc/model.mil"), b"not the model").unwrap();
            }
        });
        refused(result, "not a usable model package");
        only(data.path(), &[]);
        assert!(matches!(
            install(data.path(), pkg.path()),
            Ok(Install::Installed(_))
        ));
        assert_eq!(
            std::fs::read(data.path().join("models/staged/1/model.mlmodelc/model.mil")).unwrap(),
            b"not a model"
        );
    }

    /// An install of the same name and version that loses the race to the rename checks what won.
    /// The same package is reported as already installed; anything else is refused. No staging is left either way.
    #[test]
    fn an_install_that_loses_the_rename_race_checks_the_winner() {
        let pkg = package("racing", "1");
        let data = tempfile::tempdir().unwrap();
        let result = install_checked(data.path(), pkg.path(), |seam| {
            if let Seam::Renaming = seam {
                assert!(matches!(
                    install(data.path(), pkg.path()),
                    Ok(Install::Installed(_))
                ));
            }
        });
        assert!(
            matches!(result, Ok(Install::AlreadyInstalled(ref key)) if key == "racing@1"),
            "{:?}",
            result.map(|_| ())
        );
        only(data.path(), &["racing"]);
        let data = tempfile::tempdir().unwrap();
        let result = install_checked(data.path(), pkg.path(), |seam| {
            if let Seam::Renaming = seam {
                std::fs::create_dir_all(data.path().join("models/racing/1/other")).unwrap();
            }
        });
        refused(result, "a different package was installed as racing@1");
        only(data.path(), &["racing"]);
    }

    /// A package of the same name, version and files whose manifest differs is not the one
    /// installed, whether it was there before or won the race to the rename.
    #[test]
    fn a_package_whose_manifest_differs_is_not_already_installed() {
        let pkg = package("racing", "1");
        let other = package("racing", "1");
        let path = other.path().join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        manifest["built"] = "2026-12-16".into();
        std::fs::write(&path, manifest.to_string()).unwrap();
        let data = tempfile::tempdir().unwrap();
        assert!(matches!(
            install(data.path(), other.path()),
            Ok(Install::Installed(_))
        ));
        refused(
            install(data.path(), pkg.path()),
            "a different package is already installed as racing@1",
        );
        let data = tempfile::tempdir().unwrap();
        let result = install_checked(data.path(), pkg.path(), |seam| {
            if let Seam::Renaming = seam {
                assert!(matches!(
                    install(data.path(), other.path()),
                    Ok(Install::Installed(_))
                ));
            }
        });
        refused(result, "a different package was installed as racing@1");
        only(data.path(), &["racing"]);
    }

    /// A parent directory another install made between the check and the make is used once
    /// it is checked; anything else in its place is refused.
    #[test]
    fn a_parent_directory_made_meanwhile_is_checked_and_used() {
        let data = tempfile::tempdir().unwrap();
        let made = data.path().join("models");
        real_dir_made(&made).unwrap();
        real_dir_made(&made).unwrap();
        assert!(made.is_dir());
        std::os::unix::fs::symlink(data.path(), data.path().join("link")).unwrap();
        let error = real_dir_made(&data.path().join("link")).unwrap_err();
        assert!(error.to_string().contains("symbolic link"), "{error}");
        std::fs::write(data.path().join("file"), b"").unwrap();
        let error = real_dir_made(&data.path().join("file")).unwrap_err();
        assert!(error.to_string().contains("not a directory"), "{error}");
    }

    /// A rescan that scanned before a package was installed cannot publish after the rescan that
    /// saw it. The first rescan is held inside its publication while the package is installed and a second rescan
    /// starts; the second does not publish until the first has, so the list published last is the complete one.
    #[test]
    fn rescans_publish_in_the_order_they_scanned() {
        use std::sync::mpsc;
        let data = tempfile::tempdir().unwrap();
        let (a, b) = (package("a", "1"), package("b", "1"));
        install(data.path(), a.path()).unwrap();
        let published = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<String>>::new()));
        let keys = |list: &[Installed]| list.iter().map(Installed::key).collect::<Vec<_>>();
        let (entered, held) = (mpsc::channel(), mpsc::channel::<()>());
        let first = {
            let (data, published, entered, release) =
                (data.path().to_owned(), published.clone(), entered.0, held.1);
            std::thread::spawn(move || {
                rescan(&data, |list| {
                    entered.send(()).unwrap();
                    release.recv().unwrap();
                    published.lock().unwrap().push(keys(list));
                })
            })
        };
        entered.1.recv().unwrap();
        install(data.path(), b.path()).unwrap();
        let second = {
            let (data, published) = (data.path().to_owned(), published.clone());
            std::thread::spawn(move || {
                rescan(&data, |list| published.lock().unwrap().push(keys(list)))
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            published.lock().unwrap().is_empty(),
            "the second rescan published while the first was still publishing"
        );
        held.0.send(()).unwrap();
        first.join().unwrap();
        second.join().unwrap();
        assert_eq!(
            *published.lock().unwrap(),
            [
                vec!["a@1".to_owned()],
                vec!["a@1".to_owned(), "b@1".to_owned()]
            ]
        );
    }

    #[test]
    fn a_scan_skips_hidden_entries_and_bad_packages() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("models/.staging/x")).unwrap();
        std::fs::create_dir_all(dir.path().join("models/broken/1")).unwrap();
        // No fake models: the hook is off in unit tests (no `SW_TEST_ANALYSIS`).
        assert!(scan(dir.path()).is_empty());
        assert!(scan(&dir.path().join("missing")).is_empty());
    }
}
