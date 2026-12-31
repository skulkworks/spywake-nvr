//! What a video check borrows from the running analysis: which model runs, detectors and decoders of its own, where the
//! camera's own clock is drawn, and leave to use what the detector runs on.

use super::models::{self, Installed};
use super::{Feed, SharedRuntime, hook, platform_detector};
use crate::background::Room;
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::sync::Arc;
use sw_analysis::runtime::{Answer, DetectorFactory};
use sw_analysis_store::NewRun;
use sw_api::{Compute, OsdRect};
use sw_cadence::QueueStats;
use sw_geom::Us;
use sw_media::StreamKind;
use sw_vision::{Decoder, VisionError};

/// See the module.
#[derive(Clone)]
pub(crate) struct Equipment {
    pub(super) data: PathBuf,
    pub(super) neural_engine: bool,
    pub(super) runtime: SharedRuntime,
    pub(super) room: Arc<Room>,
    pub(super) feed: Arc<Feed>,
    /// The catalogue's model for this kind of machine, when the settings name none.
    pub(super) default_model: Option<String>,
    pub(super) search: Option<Arc<crate::search::Shared>>,
}

impl Equipment {
    /// When work that can wait may use what the detector runs on.
    pub(crate) fn room(&self) -> Arc<Room> {
        self.room.clone()
    }

    /// `name@version` of the package the cameras run on now, when one is loaded.
    pub(crate) fn running(&self) -> Option<String> {
        let runtime = self.runtime.read().unwrap_or_else(|e| e.into_inner());
        let runtime = runtime.as_ref()?;
        runtime
            .cameras()
            .iter()
            .find_map(|id| runtime.health(id)?.model)
    }

    /// The live detector's answers since `since_us` (the last minute at most) and what its queue has counted so far, for
    /// measuring. `None` while no analysis runs.
    pub(crate) fn live(&self, since_us: Us) -> Option<(Vec<Answer>, QueueStats)> {
        let runtime = self.runtime.read().unwrap_or_else(|e| e.into_inner());
        let runtime = runtime.as_ref()?;
        Some((runtime.answers(since_us), runtime.queue_stats()))
    }

    /// The model the cameras would run on without a choice: the catalogue's, or else the first installed.
    pub(crate) fn default_model(&self, compute: Compute) -> Option<String> {
        self.default_model.clone().or_else(|| {
            let installed = models::scan(&self.data);
            let found = models::packages(None, compute, self.neural_engine, &installed);
            let (package, _) = found.first()?;
            Some(format!("{}@{}", package.model.name, package.model.version))
        })
    }

    /// What the camera draws over a stream's picture itself, its clock say, as last read from it.
    pub(crate) fn overlays(&self, camera: &str, kind: StreamKind) -> Vec<OsdRect> {
        let key = (camera.to_owned(), kind == StreamKind::Main);
        self.feed.overlays().get(&key).cloned().unwrap_or_default()
    }

    /// Makes detectors of the model `key` names, on what the cameras' would run on.
    pub(crate) fn detector(&self, key: &str, compute: Compute) -> Result<DetectorFactory> {
        let installed = models::scan(&self.data);
        let (package, policy) = models::exactly(key, compute, self.neural_engine, &installed)
            .with_context(|| format!("model {key} is not installed for where it is to run"))?;
        self.factory(package, policy)
            .context("there is no detector for this kind of machine")
    }

    /// What the store writes down of a run with the model `key` names.
    pub(crate) fn run(&self, key: &str, compute: Compute) -> Result<NewRun> {
        let installed = models::scan(&self.data);
        let (package, policy) = models::exactly(key, compute, self.neural_engine, &installed)
            .with_context(|| format!("model {key} is not installed for where it is to run"))?;
        Ok(super::new_run(&super::ModelKey::of(package, policy)))
    }

    /// Has the search take in events that were added to days that are over.
    pub(crate) fn events_added(&self) {
        if let Some(search) = &self.search {
            search.events_added();
        }
    }

    fn factory(&self, package: &Installed, policy: &str) -> Option<DetectorFactory> {
        hook::detector(&self.data, package)
            .or_else(|| platform_detector(package.dir.clone()?, policy.to_owned()))
    }

    /// A decoder for the camera's kept video.
    pub(crate) fn decoder(
        &self,
        camera: &str,
        aspect: Option<f32>,
    ) -> Result<Box<dyn Decoder>, VisionError> {
        match hook::decoder(&self.data, camera, aspect) {
            Some(fake) => Ok(fake),
            // By a name of its own: it isn't the camera's live one.
            None => crate::decoding::decoder(&format!("{camera} (video check)"), aspect),
        }
    }
}
