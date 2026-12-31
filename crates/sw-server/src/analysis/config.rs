//! Which changes of a camera's step settings need the step rebuilt. The settings themselves come from
//! [`crate::analysis_config`], shared with the replay, so a live run and a replay build them the same way.
use sw_analysis::CameraConfig;

/// Whether two step settings differ in anything that needs the step rebuilt (an analysis settings change), leaving
/// out zones, masks, incident settings and the stills cadence (`preview`), which the runtime changes without a
/// rebuild.
pub fn same_step(a: &CameraConfig, b: &CameraConfig) -> bool {
    a.schedule == b.schedule
        && a.tiles == b.tiles
        && a.aspect == b.aspect
        && a.motion == b.motion
        && a.left_params == b.left_params
        && a.tracker == b.tracker
        && a.report == b.report
        && a.snapshot == b.snapshot
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis_config::{CameraAnalysis, Overrides, camera_config};
    use sw_incident::PreviewPolicy;
    use sw_media::StreamKind;

    fn camera(values: sw_api::CameraAnalysisValues) -> CameraAnalysis {
        CameraAnalysis {
            id: "00000000-0000-4000-8000-000000000001"
                .to_owned()
                .try_into()
                .unwrap(),
            aspect: None,
            zones: vec![],
            masks: vec![],
            kind: StreamKind::Sub,
            tiles: 0,
            has: crate::analysis_config::Streams {
                main: true,
                sub: true,
            },
            pre_us: 0,
            post_us: 0,
            index: 0,
            cameras: 1,
            osd: vec![],
            values,
        }
    }

    /// With `mask_overlays` on (the default), the analysed stream's overlay rectangles are left
    /// out of the motion mask, each grown by 0.01; off, they are not.
    #[test]
    fn mask_overlays_masks_the_overlay_rectangles_from_motion() {
        let clock = sw_api::OsdRect {
            kind: "clock".into(),
            x: 0.65,
            y: 0.02,
            width: 0.33,
            height: 0.08,
        };
        let cells = |c: &sw_analysis::CameraConfig| {
            let m = &c.motion_mask;
            (0..m.rows())
                .flat_map(|r| (0..m.cols()).map(move |c| (c, r)))
                .filter(|&(c, r)| m.get(c, r))
                .count()
        };
        let mut on = camera(Default::default());
        assert!(on.values.mask_overlays);
        on.osd = vec![clock.clone()];
        let masked = camera_config(&on, &Overrides::default()).unwrap();
        // The cell at the clock's centre (x 0.815, y 0.06) is masked; one far from it is not.
        assert!(masked.motion_mask.get(65, 2));
        assert!(!masked.motion_mask.get(10, 30));
        assert!(cells(&masked) > 0);
        let mut off = camera(sw_api::CameraAnalysisValues {
            mask_overlays: false,
            ..Default::default()
        });
        off.osd = vec![clock];
        let unmasked = camera_config(&off, &Overrides::default()).unwrap();
        assert_eq!(cells(&unmasked), 0);
        // Masks change without a rebuild.
        assert!(same_step(&masked, &unmasked));
    }

    #[test]
    fn rolls_and_the_stills_cadence_need_no_rebuild_while_the_schedule_does() {
        let base = camera_config(&camera(Default::default()), &Overrides::default()).unwrap();
        // The trial's cadence, with nothing set: every 10 s while quiet, every 2 s while something happens.
        assert_eq!(
            base.preview,
            Some(PreviewPolicy {
                quiet_us: 10_000_000,
                busy_us: 2_000_000,
            })
        );
        let mut rolls = base.clone();
        rolls.incidents.pre_roll_us = 5_000_000;
        assert!(same_step(&base, &rolls));
        let other = camera_config(
            &camera(sw_api::CameraAnalysisValues {
                schedule: "always-10".into(),
                ..Default::default()
            }),
            &Overrides::default(),
        )
        .unwrap();
        assert!(!same_step(&base, &other));
        let quiet = camera_config(
            &camera(sw_api::CameraAnalysisValues {
                preview: false,
                ..Default::default()
            }),
            &Overrides::default(),
        )
        .unwrap();
        assert_eq!(quiet.preview, None);
        assert!(same_step(&base, &quiet));
        for every in sw_api::PREVIEW_EVERY_US {
            let other = camera_config(
                &camera(sw_api::CameraAnalysisValues {
                    preview_every_us: every.try_into().unwrap(),
                    ..Default::default()
                }),
                &Overrides::default(),
            )
            .unwrap();
            let policy = other.preview.unwrap();
            assert_eq!((policy.quiet_us as u64, policy.busy_us), (every, 2_000_000));
            assert!(same_step(&base, &other));
        }
    }

    /// Plain motion records only when the camera's `motion_records` says so (off by default), and turning it on
    /// changes the incident settings without a rebuild.
    #[test]
    fn motion_records_follows_the_camera_setting() {
        let base = camera_config(&camera(Default::default()), &Overrides::default()).unwrap();
        assert!(!base.incidents.motion_records, "off by default");
        let on = camera_config(
            &camera(sw_api::CameraAnalysisValues {
                motion_records: true,
                ..Default::default()
            }),
            &Overrides::default(),
        )
        .unwrap();
        assert!(on.incidents.motion_records);
        assert!(same_step(&base, &on));
    }

    /// What starts a recording follows the camera's `record_classes` (null records anything), and changing it
    /// changes the incident settings without a rebuild.
    #[test]
    fn record_classes_follows_the_camera_setting() {
        use sw_incident::RecordClasses;
        let base = camera_config(&camera(Default::default()), &Overrides::default()).unwrap();
        assert_eq!(base.incidents.record_classes, RecordClasses::ANY);
        for list in [vec![], vec![1, 2], vec![302]] {
            let only = camera_config(
                &camera(sw_api::CameraAnalysisValues {
                    record_classes: Some(list.clone()),
                    ..Default::default()
                }),
                &Overrides::default(),
            )
            .unwrap();
            assert_eq!(only.incidents.record_classes.codes(), Some(&list[..]));
            assert_ne!(only.incidents, base.incidents);
            assert!(same_step(&base, &only));
        }
    }

    #[test]
    fn left_objects_zones_change_without_rebuild_and_params_rebuild() {
        let mut watched = camera(Default::default());
        watched.zones = vec![sw_api::Item {
            id: "00000000-0000-4000-8000-000000000010"
                .to_owned()
                .try_into()
                .unwrap(),
            version: 1.try_into().unwrap(),
            value: sw_api::Zone {
                camera_id: watched.id.clone(),
                name: "Porch".into(),
                polygon: vec![
                    sw_api::Point { x: 0.1, y: 0.1 },
                    sw_api::Point { x: 0.9, y: 0.1 },
                    sw_api::Point { x: 0.9, y: 0.9 },
                    sw_api::Point { x: 0.1, y: 0.9 },
                ],
                classes: vec![],
                left_objects: true,
            },
        }];
        let base = camera_config(&camera(Default::default()), &Overrides::default()).unwrap();
        let with_watched = camera_config(&watched, &Overrides::default()).unwrap();
        assert_eq!(with_watched.left_zones.len(), 1);
        assert!(same_step(&base, &with_watched));

        let with_override = camera_config(
            &watched,
            &Overrides {
                left: Some(sw_motion::LeftObjectParams {
                    hold_us: 45_000_000,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(with_override.left_params.hold_us, 45_000_000);
        assert!(!same_step(&with_watched, &with_override));
    }

    /// A camera's `min_confidence` and `strong_confidence` reach the tracker settings the step is built with, the
    /// API's defaults equal the tracker's own, a replay override wins over the camera's value, and a change needs the
    /// step rebuilt (which is how a live change takes effect without a restart).
    #[test]
    fn the_confidence_settings_reach_the_tracker_and_a_change_rebuilds_the_step() {
        let tracker = sw_track::TrackerSettings::default();
        let base = camera_config(&camera(Default::default()), &Overrides::default()).unwrap();
        assert_eq!(
            base.tracker, tracker,
            "the API defaults equal the tracker's own"
        );

        let stricter = camera_config(
            &camera(sw_api::CameraAnalysisValues {
                min_confidence: 0.3,
                strong_confidence: 0.5,
                ..Default::default()
            }),
            &Overrides::default(),
        )
        .unwrap();
        assert_eq!(stricter.tracker.min_confidence, 0.3);
        assert_eq!(stricter.tracker.strong, 0.5);
        assert!(!same_step(&base, &stricter));

        let replayed = camera_config(
            &camera(sw_api::CameraAnalysisValues {
                min_confidence: 0.3,
                ..Default::default()
            }),
            &Overrides {
                min_confidence: Some(0.2),
                strong_confidence: Some(0.4),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(replayed.tracker.min_confidence, 0.2);
        assert_eq!(replayed.tracker.strong, 0.4);

        // An override that puts the strong confidence below the minimum is refused with both values named.
        let refused = camera_config(
            &camera(Default::default()),
            &Overrides {
                min_confidence: Some(0.5),
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            refused.contains("0.35") && refused.contains("0.5"),
            "{refused}"
        );
    }
}
