//! The search packages under `<data>/models/<name>/<version>/`, and loading their two halves.
use crate::analysis::models::entries;
use std::path::{Path, PathBuf};
use sw_vision::{Pictures, SearchManifest, VisionError, Words};

/// An installed search package, by its manifest.
#[derive(Clone, Debug, PartialEq)]
pub struct Package {
    pub dir: PathBuf,
    /// `name@version`.
    pub key: String,
    pub version: String,
    /// The hash of its files, which vectors are told apart by.
    pub sha256: String,
    /// The side of the square picture it takes.
    pub side: usize,
    pub cut_off: f32,
    pub similar_cut_off: f32,
}

impl Package {
    fn new(dir: PathBuf, manifest: SearchManifest) -> Package {
        Package {
            dir,
            key: manifest.key(),
            version: manifest.version,
            sha256: manifest.package_sha256,
            side: manifest.input as usize,
            cut_off: manifest.cut_off,
            similar_cut_off: manifest.similar_cut_off,
        }
    }
}

/// Where packages come from; the tests have made-up ones.
pub trait Models: Send + Sync {
    /// Every installed search package whose manifest can be read. Their files are not looked at.
    fn packages(&self) -> Vec<Package>;
    /// Checks a package's files against its manifest.
    fn check(&self, dir: &Path) -> Result<(), VisionError>;
    fn pictures(&self, dir: &Path) -> Result<Box<dyn Pictures>, VisionError>;
    fn words(&self, dir: &Path) -> Result<Box<dyn Words>, VisionError>;
    /// Deletes a package.
    fn remove(&self, dir: &Path) -> std::io::Result<()>;
}

/// The packages of the server with data directory `data`.
pub struct Installed {
    pub data: PathBuf,
    /// The picture half runs on the Neural Engine, or else on the graphics cores.
    pub neural_engine: bool,
}

impl Models for Installed {
    fn packages(&self) -> Vec<Package> {
        let versions = entries(&self.data.join("models"));
        versions
            .iter()
            .flat_map(|name| entries(name))
            .filter(|dir| sw_vision::package_kind(dir) == sw_vision::SEARCH)
            .filter_map(|dir| {
                let manifest = sw_vision::search_manifest(&dir).ok()?;
                Some(Package::new(dir, manifest))
            })
            .collect()
    }

    fn check(&self, dir: &Path) -> Result<(), VisionError> {
        sw_vision::load_search_package(dir).map(|_| ())
    }

    fn pictures(&self, dir: &Path) -> Result<Box<dyn Pictures>, VisionError> {
        sw_vision::load_pictures(dir, self.neural_engine)
    }

    fn words(&self, dir: &Path) -> Result<Box<dyn Words>, VisionError> {
        sw_vision::load_words(dir)
    }

    fn remove(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::remove_dir_all(dir)?;
        // The name's directory too, if that was its last version.
        if let Some(name) = dir.parent() {
            let _ = std::fs::remove_dir(name);
        }
        Ok(())
    }
}
