//! What live media lanes see of the analysis ([`LiveTracks`]), keyed by the camera's API id.
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use sw_analysis::runtime::{AnalysisState, Runtime};
use sw_media::StreamKind;
use sw_serve::{AnalysedCamera, LiveTracks};

/// The running analysis runtime, shared by the server's analysis wiring (which starts, changes and stops it) and the
/// lanes (which only read it).
pub type SharedRuntime = Arc<RwLock<Option<Runtime>>>;

/// The analysis as lanes look it up: the runtime, and each analysed camera's analysed stream and `overlay_view`.
pub struct LiveView {
    runtime: SharedRuntime,
    cameras: RwLock<BTreeMap<String, (StreamKind, bool)>>,
}

impl LiveView {
    /// A view of `runtime` with no cameras yet.
    pub fn new(runtime: SharedRuntime) -> LiveView {
        LiveView {
            runtime,
            cameras: RwLock::default(),
        }
    }

    /// Replaces the analysed cameras: id to (analysed stream, `overlay_view` is `same`).
    pub fn set_cameras(&self, cameras: BTreeMap<String, (StreamKind, bool)>) {
        *self.cameras.write().unwrap_or_else(|e| e.into_inner()) = cameras;
    }
}

impl LiveTracks for LiveView {
    /// Never waits: a lock held by the server's wiring (starting or stopping the runtime) answers `None`, and the lane
    /// asks again within a second.
    fn camera(&self, camera: &str) -> Option<AnalysedCamera> {
        let (analysed, same_view) = *self.cameras.try_read().ok()?.get(camera)?;
        let runtime = self.runtime.try_read().ok()?;
        let runtime = runtime.as_ref()?;
        let health = runtime.health(camera)?;
        if matches!(health.state, AnalysisState::Paused | AnalysisState::Failed) {
            return None;
        }
        Some(AnalysedCamera {
            bus: runtime.track_bus(camera)?,
            analysed,
            same_view,
            delay_p95_us: health.delay_p95_us,
        })
    }
}
