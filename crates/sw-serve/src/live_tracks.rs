//! How live media lanes reach each analysed camera's track bus. The server's analysis wiring implements
//! [`LiveTracks`] over the analysis runtime and installs it with [`crate::Server::set_live_tracks`]; until it does,
//! no camera is analysed and lanes that ask for tracks get none.
//!
//! A live lane with `tracks: true` subscribes to its camera's [`TrackBus`] when it opens and sends:
//! - at every reset key that is not a still: `Timing` (detector period 100,000 µs and the camera's p95 delay), the
//!   reset key, then the bus's seed (each active track's last two samples, oldest first across all tracks);
//! - then every batch of the seed's bus epoch with a `seq` after the seed's `through_seq`, as `Tracks` records in the
//!   lane's current epoch, in the order the bus published them.
//!
//! When the bus moves to a new epoch, the batch ending the old epoch's tracks goes out in the current lane epoch
//! (operation 3 for every open track); the lane then waits for the next key, makes it a reset key in a fresh lane
//! epoch, and seeds from the new bus epoch. A lane that lost batches by falling behind its bus (a lag past its seed), whose camera's
//! analysis appears, goes away or changes bus, or whose bus closes does the same: pictures keep flowing in the current
//! epoch and the next key becomes the reset. Pictures and track batches take turns on a socket while both are
//! ready, so a picture waits behind at most one small track record and tracks never starve; a lane keeps no queue of
//! its own (see `media::tracks`).

use sw_media::StreamKind;
use sw_track_bus::TrackBus;

/// The detector period live `Timing` carries while a lane's camera is analysed, µs.
pub const DETECTOR_PERIOD_US: u32 = 100_000;

/// One analysed camera, as its live lanes read it.
#[derive(Clone, Debug)]
pub struct AnalysedCamera {
    /// The camera's track bus (`Runtime::track_bus`). A camera whose analysed stream changes gets a new bus; a lane
    /// notices within a second and starts a fresh lane epoch on it.
    pub bus: TrackBus,
    /// The stream whose pictures analysis reads, and so the stream the boxes were measured on.
    pub analysed: StreamKind,
    /// The camera's `overlay_view` is `same`: both streams show the same view, so the boxes and sample times carry
    /// over unchanged to the other stream (zero offset in this phase). When false
    /// (`separate`), lanes on the other stream get no `Tracks` records, and the camera's health must carry
    /// `overlays_unaligned` for that stream (see [`AnalysedCamera::overlays_unaligned`]).
    pub same_view: bool,
    /// The camera's p95 picture-to-result delay over the last 60 s, queueing included (`CameraHealth::delay_p95_us`),
    /// sent in live `Timing` (clamped to `u32::MAX`; zero when `None`).
    pub delay_p95_us: Option<u64>,
}

impl AnalysedCamera {
    /// Whether lanes on `stream` carry this camera's boxes: the analysed stream always, the other stream only when
    /// both show the same view.
    pub fn carries(&self, stream: StreamKind) -> bool {
        stream == self.analysed || self.same_view
    }

    /// Whether the camera's health for `stream` must carry the warning `overlays_unaligned` (`docs/api.md`, tracks):
    /// true exactly when lanes on `stream` get no boxes because the streams show different views.
    pub fn overlays_unaligned(&self, stream: StreamKind) -> bool {
        !self.carries(stream)
    }

    /// The `Timing` values a live lane on this camera sends at a reset: `(detector_period_us, analysis_delay_us)`.
    pub fn timing(&self) -> (u32, u32) {
        let delay = self
            .delay_p95_us
            .map_or(0, |d| u32::try_from(d).unwrap_or(u32::MAX));
        (DETECTOR_PERIOD_US, delay)
    }
}

/// The server's live analysis, as media lanes look it up. Implemented by the server's analysis wiring over the
/// analysis runtime. Called from socket tasks at every key a tracks lane resets on and once a second per open tracks
/// lane, so it must answer in microseconds and never wait for a camera thread, a worker or the database.
pub trait LiveTracks: Send + Sync {
    /// The camera's live analysis now; `None` when the camera is not analysed (unknown, not configured for analysis,
    /// or removed) and also while its analysis is paused or failed (`AnalysisState::Paused` or `Failed`), in which
    /// case its lanes send no `Tracks` records and zero `Timing`, so no client holds its video for boxes that will not
    /// come. Lanes look again within a second and reset into a fresh epoch at their next key when the answer changes. `camera` is the camera's
    /// API id (`sw_api::Lane::camera_id`, a UUID), the id the analysis runtime and store key cameras by. It is not the
    /// archive name the recorder publishes the camera's streams under (`sw_media::StreamKey::camera`), which differs
    /// for a camera migrated from before the API.
    fn camera(&self, camera: &str) -> Option<AnalysedCamera>;
}

/// Test builds only: a stand-in for the server's analysis, so the API tests can see tracks on live lanes before the
/// runtime runs inside the server. With `SW_TEST_FAKE_TRACKS` set to `main` or `sub`, every camera counts as
/// analysed on that stream, with `overlay_view: same` and a p95 delay of 120 ms. Its bus gets one batch per picture of
/// that stream, at the picture's time: one person box, a new track every 20 pictures, the old one ended in the same
/// batch. It finds a camera's pictures by taking its API id as the archive name, which holds for cameras added
/// through the API (a camera added by the command line or migrated from before the API is not analysed by it).
#[cfg(feature = "test-fixtures")]
pub(crate) mod fixture {
    use super::{AnalysedCamera, LiveTracks};
    use crate::Recorder;
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
    };
    use sw_media::StreamKind;
    use sw_track::report::Op;
    use sw_track_bus::TrackBus;

    /// The fake analysis, if the environment asks for it.
    pub(crate) fn from_env(recorder: &Recorder) -> Option<Arc<dyn LiveTracks>> {
        let analysed = match std::env::var("SW_TEST_FAKE_TRACKS").ok()?.as_str() {
            "main" => StreamKind::Main,
            "sub" => StreamKind::Sub,
            _ => return None,
        };
        Some(Arc::new(Fake {
            recorder: recorder.clone(),
            analysed,
            buses: Mutex::default(),
        }))
    }

    struct Fake {
        recorder: Recorder,
        analysed: StreamKind,
        buses: Mutex<BTreeMap<String, TrackBus>>,
    }

    impl LiveTracks for Fake {
        fn camera(&self, camera: &str) -> Option<AnalysedCamera> {
            let found = |bus: &TrackBus| AnalysedCamera {
                bus: bus.clone(),
                analysed: self.analysed,
                same_view: true,
                delay_p95_us: Some(120_000),
            };
            let mut buses = self.buses.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(bus) = buses.get(camera) {
                return Some(found(bus));
            }
            let key = sw_media::StreamKey::new(camera, self.analysed).ok()?;
            let pictures = self.recorder.live(&key.to_string()).ok()??;
            let runtime = tokio::runtime::Handle::try_current().ok()?;
            let bus = TrackBus::default();
            let publish = bus.clone();
            runtime.spawn(async move {
                let mut sub = pictures.subscribe_bounded(0, 0);
                let mut n: u64 = 0;
                while let Some(item) = sub.next_item().await {
                    let sw_ingest::LiveItem::Frame(unit) = item else {
                        continue;
                    };
                    let track = uuid::Uuid::from_u128(u128::from(n / 20) + 1);
                    let x = 0.1 + 0.02 * (n % 20) as f32;
                    let Ok(rect) = sw_geom::Rect::new(x, 0.3, 0.1, 0.3) else {
                        continue;
                    };
                    let mut ops = vec![Op::Measured {
                        id: track,
                        class: sw_geom::PERSON,
                        rect,
                        confidence: 0.9,
                    }];
                    if n.is_multiple_of(20) && n > 0 {
                        ops.push(Op::End {
                            id: uuid::Uuid::from_u128(u128::from(n / 20)),
                        });
                    }
                    publish.publish(unit.wall_us, ops);
                    n = n.wrapping_add(1);
                }
            });
            buses.insert(camera.to_owned(), bus.clone());
            Some(found(&bus))
        }
    }
}
