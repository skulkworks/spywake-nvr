//! The settings each camera is analysed with, kept with their time (`camera_settings`): which settings gave an event, and
//! whether a zone or a confidence was the same all day, can only be told from what was written then.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use sw_analysis_store::{AnalysisStore, StoreError, WriteOp};
use sw_api::{Id, MaskAppliesTo, Point};

use crate::analysis_config::CameraAnalysis;

/// A zone as it was.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct WrittenZone {
    pub(crate) id: Id,
    pub(crate) polygon: Vec<Point>,
    pub(crate) classes: Vec<u16>,
    #[serde(default)]
    pub(crate) left_objects: bool,
}

/// A mask as it was.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct WrittenMask {
    pub(crate) id: Id,
    pub(crate) polygon: Vec<Point>,
    pub(crate) applies_to: MaskAppliesTo,
}

/// A camera's settings as they are written: what decides what it finds.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct Settings {
    /// Whether detection was on.
    pub(crate) detection: bool,
    #[serde(default)]
    pub(crate) model: String,
    pub(crate) source: String,
    pub(crate) detail_tiles: u8,
    pub(crate) schedule: String,
    pub(crate) min_confidence: f64,
    pub(crate) strong_confidence: f64,
    pub(crate) duplicate_iou: f64,
    pub(crate) duplicate_contained: f64,
    pub(crate) pre_roll_us: i64,
    pub(crate) post_roll_us: i64,
    pub(crate) zones: Vec<WrittenZone>,
    pub(crate) masks: Vec<WrittenMask>,
}

impl Settings {
    /// The camera's settings, without the model.
    pub(crate) fn of(camera: &CameraAnalysis) -> Settings {
        let v = &camera.values;
        Settings {
            detection: v.enabled,
            model: String::new(),
            source: match camera.kind {
                sw_media::StreamKind::Main => "main",
                sw_media::StreamKind::Sub => "sub",
            }
            .to_owned(),
            detail_tiles: camera.tiles,
            schedule: v.schedule.clone(),
            min_confidence: v.min_confidence,
            strong_confidence: v.strong_confidence,
            duplicate_iou: v.duplicate_iou,
            duplicate_contained: v.duplicate_contained,
            pre_roll_us: camera.pre_us,
            post_roll_us: camera.post_us,
            zones: camera
                .zones
                .iter()
                .map(|z| WrittenZone {
                    id: z.id.clone(),
                    polygon: z.value.polygon.clone(),
                    classes: z.value.classes.clone(),
                    left_objects: z.value.left_objects,
                })
                .collect(),
            masks: camera
                .masks
                .iter()
                .map(|m| WrittenMask {
                    id: m.id.clone(),
                    polygon: m.value.polygon.clone(),
                    applies_to: m.value.applies_to,
                })
                .collect(),
        }
    }

    /// The same with the model that runs, or [`BY_CAMERA`](sw_api::BY_CAMERA) for a camera that detects by itself.
    pub(super) fn with_model(&self, model: &str) -> Settings {
        Settings {
            model: model.to_owned(),
            ..self.clone()
        }
    }
}

/// What has been written since the analysis began.
#[derive(Default)]
pub(super) struct Written {
    last: BTreeMap<String, Settings>,
    failed: Arc<AtomicBool>,
}

impl Written {
    /// The settings in `now` that are not the last written, taken as written from here on. A camera gone from `now`
    /// (turned off) is written once more, with detection off.
    pub(super) fn changed(&mut self, now: BTreeMap<String, Settings>) -> Vec<(String, Settings)> {
        if self.failed.swap(false, Ordering::AcqRel) {
            self.last.clear();
        }
        let mut out: Vec<(String, Settings)> = self
            .last
            .iter()
            .filter(|(id, s)| s.detection && !now.contains_key(*id))
            .map(|(id, s)| {
                let off = Settings {
                    detection: false,
                    ..s.clone()
                };
                (id.clone(), off)
            })
            .collect();
        out.extend(
            now.into_iter()
                .filter(|(id, s)| self.last.get(id) != Some(s)),
        );
        self.last.extend(out.iter().cloned());
        out
    }

    /// Set by a write that failed: everything is written again at the next pass.
    pub(super) fn failed(&self) -> Arc<AtomicBool> {
        self.failed.clone()
    }
}

/// Writes them as in force from `from_us`, under the live run.
pub(super) fn write(
    store: &mut AnalysisStore,
    changed: Vec<(String, Settings)>,
    from_us: i64,
) -> Result<(), StoreError> {
    let Some(run) = store.current_live_run()? else {
        return Ok(());
    };
    let ops = changed
        .into_iter()
        .filter_map(|(camera, s)| {
            Some(WriteOp::CameraSettings {
                camera,
                run: run.id,
                from_us,
                settings: serde_json::to_string(&s).ok()?,
            })
        })
        .collect();
    store.apply(ops)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(strong: f64) -> Settings {
        Settings {
            detection: true,
            model: "m@1".into(),
            source: "sub".into(),
            detail_tiles: 0,
            schedule: "motion".into(),
            min_confidence: 0.15,
            strong_confidence: strong,
            duplicate_iou: 0.5,
            duplicate_contained: 0.5,
            pre_roll_us: 0,
            post_roll_us: 0,
            zones: vec![],
            masks: vec![],
        }
    }

    /// Written at the start and at a change, not at every pass; a camera turned off once more, as off; and again after
    /// a write that failed.
    #[test]
    fn settings_are_written_at_the_start_and_when_they_change() {
        let now = |strong| BTreeMap::from([("front".to_owned(), settings(strong))]);
        let mut written = Written::default();
        assert_eq!(written.changed(now(0.35)).len(), 1);
        assert!(written.changed(now(0.35)).is_empty());
        let changed = written.changed(now(0.5));
        assert_eq!(changed[0].1.strong_confidence, 0.5);
        written.failed().store(true, Ordering::Release);
        assert_eq!(written.changed(now(0.5)).len(), 1);
        let off = written.changed(BTreeMap::new());
        assert!(!off[0].1.detection);
        assert!(written.changed(BTreeMap::new()).is_empty());
    }
}
