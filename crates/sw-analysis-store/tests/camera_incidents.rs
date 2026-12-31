//! Tests for schema 7 (`camera_kind`, `topic`), `related` overlap linking, and `kinds` filtering.
use sw_analysis_store::{AnalysisStore, IncidentQuery, IncidentRow, NewRun, RunKind, WriteOp};
use tempfile::TempDir;
use uuid::Uuid;

const SEC: i64 = 1_000_000;

fn new_store() -> (TempDir, AnalysisStore) {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("analysis.sqlite");
    let packs = dir.path().join("packs");
    let store = AnalysisStore::open(&db, &packs).unwrap();
    (dir, store)
}

#[test]
fn stores_camera_incident_links_related_overlapping_incidents_and_filters_kinds() {
    let (_dir, mut store) = new_store();
    let run = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "test@1".into(),
            model_sha256: "00".into(),
            compute: "gpu".into(),
            label: None,
            started_us: 0,
        })
        .unwrap();
    assert_eq!(store.current_live_run().unwrap().unwrap().id, run.id);

    let cam_a = "00000000-0000-4000-8000-00000000000a";
    let cam_b = "00000000-0000-4000-8000-00000000000b";

    let cam_inc = Uuid::new_v4();
    let obj_overlap = Uuid::new_v4();
    let motion_overlap = Uuid::new_v4();
    let obj_disjoint = Uuid::new_v4();
    let obj_other_cam = Uuid::new_v4();

    store
        .apply(vec![
            WriteOp::Incident(IncidentRow {
                uuid: cam_inc,
                run: run.id,
                camera: cam_a.into(),
                kind: "camera".into(),
                start_us: 10 * SEC,
                end_us: Some(25 * SEC),
                activity_start_us: 10 * SEC,
                activity_end_us: 25 * SEC,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: Some("person".into()),
                topic: Some("tns1:RuleEngine/MyRuleDetector/PeopleDetect".into()),
                end_reason: Some("ended".into()),
                tracks: vec![],
                classes: vec![],
                zones: vec![],
                region: None,
                with_person: None,
            }),
            WriteOp::Incident(IncidentRow {
                uuid: obj_overlap,
                run: run.id,
                camera: cam_a.into(),
                kind: "object".into(),
                start_us: 12 * SEC,
                end_us: Some(20 * SEC),
                activity_start_us: 12 * SEC,
                activity_end_us: 18 * SEC,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: Some(true),
                camera_kind: None,
                topic: None,
                end_reason: Some("ended".into()),
                tracks: vec![],
                classes: vec![(1, 1)],
                zones: vec![],
                region: None,
                with_person: None,
            }),
            WriteOp::Incident(IncidentRow {
                uuid: motion_overlap,
                run: run.id,
                camera: cam_a.into(),
                kind: "motion".into(),
                start_us: 22 * SEC,
                end_us: Some(30 * SEC),
                activity_start_us: 22 * SEC,
                activity_end_us: 28 * SEC,
                snapshot: None,
                motion_peak: Some(0.5),
                motion_grid: None,
                detector_ran: Some(true),
                camera_kind: None,
                topic: None,
                end_reason: Some("ended".into()),
                tracks: vec![],
                classes: vec![],
                zones: vec![],
                region: None,
                with_person: None,
            }),
            WriteOp::Incident(IncidentRow {
                uuid: obj_disjoint,
                run: run.id,
                camera: cam_a.into(),
                kind: "object".into(),
                start_us: 100 * SEC,
                end_us: Some(110 * SEC),
                activity_start_us: 100 * SEC,
                activity_end_us: 105 * SEC,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: Some(true),
                camera_kind: None,
                topic: None,
                end_reason: Some("ended".into()),
                tracks: vec![],
                classes: vec![(1, 1)],
                zones: vec![],
                region: None,
                with_person: None,
            }),
            WriteOp::Incident(IncidentRow {
                uuid: obj_other_cam,
                run: run.id,
                camera: cam_b.into(),
                kind: "object".into(),
                start_us: 12 * SEC,
                end_us: Some(20 * SEC),
                activity_start_us: 12 * SEC,
                activity_end_us: 18 * SEC,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: Some(true),
                camera_kind: None,
                topic: None,
                end_reason: Some("ended".into()),
                tracks: vec![],
                classes: vec![(1, 1)],
                zones: vec![],
                region: None,
                with_person: None,
            }),
        ])
        .unwrap();

    let reader = store.reader().unwrap();

    // Default kinds (empty) excludes `camera`.
    let (default_list, _) = reader.incidents(&IncidentQuery::default()).unwrap();
    assert!(!default_list.iter().any(|r| r.row.uuid == cam_inc));
    assert!(default_list.iter().any(|r| r.row.uuid == obj_overlap));

    // Explicit `kinds = ["camera"]` returns the camera incident with its metadata and related ids.
    let (cam_list, _) = reader
        .incidents(&IncidentQuery {
            kinds: vec!["camera".into()],
            ..IncidentQuery::default()
        })
        .unwrap();
    assert_eq!(cam_list.len(), 1);
    let rec = &cam_list[0];
    assert_eq!(rec.row.uuid, cam_inc);
    assert_eq!(rec.row.camera_kind.as_deref(), Some("person"));
    assert_eq!(
        rec.row.topic.as_deref(),
        Some("tns1:RuleEngine/MyRuleDetector/PeopleDetect")
    );
    assert_eq!(rec.related, vec![obj_overlap, motion_overlap]);

    // Reverse link: overlapping object incident links back to cam_inc; disjoint & other-camera do not.
    let obj_rec = reader.incident(obj_overlap).unwrap().unwrap();
    assert_eq!(obj_rec.related, vec![cam_inc]);
    let disjoint_rec = reader.incident(obj_disjoint).unwrap().unwrap();
    assert!(disjoint_rec.related.is_empty());
    let other_rec = reader.incident(obj_other_cam).unwrap().unwrap();
    assert!(other_rec.related.is_empty());
}

#[test]
fn schema_6_migrates_to_7_and_open_camera_incident_recovers() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("analysis.sqlite");
    let packs = dir.path().join("packs");
    let mut store = AnalysisStore::open(&db_path, &packs).unwrap();
    let run = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "test@1".into(),
            model_sha256: "00".into(),
            compute: "gpu".into(),
            label: None,
            started_us: 0,
        })
        .unwrap();
    let existing = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(IncidentRow {
            uuid: existing,
            run: run.id,
            camera: "front".into(),
            kind: "object".into(),
            start_us: SEC,
            end_us: Some(5 * SEC),
            activity_start_us: SEC,
            activity_end_us: 5 * SEC,
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: Some(true),
            camera_kind: None,
            topic: None,
            end_reason: Some("ended".into()),
            tracks: vec![],
            classes: vec![(1, 1)],
            zones: vec![],
            region: None,
            with_person: None,
        })])
        .unwrap();
    drop(store);

    // Downgrade to schema 6 and reopen to test migration 6 -> 7.
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "ALTER TABLE incidents DROP COLUMN camera_kind;
         ALTER TABLE incidents DROP COLUMN topic;
         UPDATE meta SET schema_version = 6 WHERE singleton = 1;",
    )
    .unwrap();
    drop(conn);

    let mut store = AnalysisStore::open(&db_path, &packs).unwrap();
    let reader = store.reader().unwrap();
    let row = reader.incident(existing).unwrap().unwrap().row;
    assert_eq!(row.camera_kind, None);
    assert_eq!(row.topic, None);

    // Open camera incident recovers with server_restart and keeps camera_kind/topic without post-roll.
    let open_cam = Uuid::new_v4();
    store
        .apply(vec![WriteOp::Incident(IncidentRow {
            uuid: open_cam,
            run: run.id,
            camera: "front".into(),
            kind: "camera".into(),
            start_us: 20 * SEC,
            end_us: None,
            activity_start_us: 20 * SEC,
            activity_end_us: 25 * SEC,
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: None,
            camera_kind: Some("line_crossing".into()),
            topic: Some("tns1:RuleEngine/LineDetector/Crossed".into()),
            end_reason: None,
            tracks: vec![],
            classes: vec![],
            zones: vec![],
            region: None,
            with_person: None,
        })])
        .unwrap();
    let recovered = store.recover_camera_incidents().unwrap();
    assert_eq!(recovered.len(), 1);
    let rec = &recovered[0];
    assert_eq!(rec.uuid, open_cam);
    assert_eq!(
        rec.end_us,
        Some(25 * SEC),
        "camera incidents have no post-roll"
    );
    assert_eq!(rec.end_reason.as_deref(), Some("server_restart"));
    assert_eq!(rec.camera_kind.as_deref(), Some("line_crossing"));
    assert_eq!(
        rec.topic.as_deref(),
        Some("tns1:RuleEngine/LineDetector/Crossed")
    );
}

#[test]
fn analysis_recover_leaves_open_camera_incidents_alone() {
    let (_dir, mut store) = new_store();
    let run = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "test@1".into(),
            model_sha256: "00".into(),
            compute: "gpu".into(),
            label: None,
            started_us: 0,
        })
        .unwrap();
    let obj_id = Uuid::new_v4();
    let cam_id = Uuid::new_v4();
    store
        .apply(vec![
            WriteOp::Incident(IncidentRow {
                uuid: obj_id,
                run: run.id,
                camera: "front".into(),
                kind: "object".into(),
                start_us: 10 * SEC,
                end_us: None,
                activity_start_us: 10 * SEC,
                activity_end_us: 15 * SEC,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: Some(true),
                camera_kind: None,
                topic: None,
                end_reason: None,
                tracks: vec![],
                classes: vec![(1, 1)],
                zones: vec![],
                region: None,
                with_person: None,
            }),
            WriteOp::Incident(IncidentRow {
                uuid: cam_id,
                run: run.id,
                camera: "front".into(),
                kind: "camera".into(),
                start_us: 20 * SEC,
                end_us: None,
                activity_start_us: 20 * SEC,
                activity_end_us: 25 * SEC,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: Some("person".into()),
                topic: Some("tns1:RuleEngine/MyRuleDetector/PeopleDetect".into()),
                end_reason: None,
                tracks: vec![],
                classes: vec![],
                zones: vec![],
                region: None,
                with_person: None,
            }),
        ])
        .unwrap();

    // open_incidents (for analysis recovery) must NOT include camera incidents.
    let open = store.open_incidents().unwrap();
    assert_eq!(open, vec![(obj_id, "front".into())]);

    // Analysis recover must close ONLY the object incident and leave the camera incident open!
    let recovered = store.recover(&|_| 5 * SEC).unwrap();
    assert_eq!(recovered.incidents.len(), 1);
    assert_eq!(recovered.incidents[0].uuid, obj_id);

    let reader = store.reader().unwrap();
    let cam_row = reader.incident(cam_id).unwrap().unwrap().row;
    assert_eq!(cam_row.end_us, None, "camera incident must still be open");

    // Camera events startup recovery closes ONLY open camera incidents with server_restart.
    let cam_recovered = store.recover_camera_incidents().unwrap();
    assert_eq!(cam_recovered.len(), 1);
    assert_eq!(cam_recovered[0].uuid, cam_id);
    assert_eq!(cam_recovered[0].end_us, Some(25 * SEC));
    assert_eq!(
        cam_recovered[0].end_reason.as_deref(),
        Some("server_restart")
    );
    assert!(store.recover_camera_incidents().unwrap().is_empty());
}

#[test]
fn retired_camera_closes_existing_open_row_and_refuses_new_row_with_error() {
    let (_dir, mut store) = new_store();
    let run = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "test@1".into(),
            model_sha256: "00".into(),
            compute: "gpu".into(),
            label: None,
            started_us: 0,
        })
        .unwrap();
    let open_id = Uuid::new_v4();
    let open_row = IncidentRow {
        uuid: open_id,
        run: run.id,
        camera: "front".into(),
        kind: "camera".into(),
        start_us: 10 * SEC,
        end_us: None,
        activity_start_us: 10 * SEC,
        activity_end_us: 15 * SEC,
        snapshot: None,
        motion_peak: None,
        motion_grid: None,
        detector_ran: None,
        camera_kind: Some("person".into()),
        topic: Some("tns1:RuleEngine/MyRuleDetector/PeopleDetect".into()),
        end_reason: None,
        tracks: vec![],
        classes: vec![],
        zones: vec![],
        region: None,
        with_person: None,
    };
    store
        .apply(vec![WriteOp::Incident(open_row.clone())])
        .unwrap();

    // Retirement lands before the worker's close!
    assert!(store.retire_camera("front").unwrap());

    // Closing the existing open row MUST succeed and update SQLite.
    let mut closed_row = open_row.clone();
    closed_row.end_us = Some(25 * SEC);
    closed_row.activity_end_us = 25 * SEC;
    closed_row.end_reason = Some("camera_events_stopped".into());
    store.write_camera_incident(&closed_row).unwrap();
    let reader = store.reader().unwrap();
    let saved = reader.incident(open_id).unwrap().unwrap().row;
    assert_eq!(
        saved.end_us,
        Some(25 * SEC),
        "retired camera's existing open row must be closed"
    );
    assert_eq!(saved.end_reason.as_deref(), Some("camera_events_stopped"));

    // Writing a brand-new incident for the retired camera MUST return an error, not success!
    let mut new_row = open_row;
    new_row.uuid = Uuid::new_v4();
    let err = store
        .write_camera_incident(&new_row)
        .expect_err("new incident for a retired camera must return an error");
    assert!(
        matches!(err, sw_analysis_store::StoreError::InvalidInput(_)),
        "unexpected error: {err:?}"
    );
    assert!(
        store
            .reader()
            .unwrap()
            .incident(new_row.uuid)
            .unwrap()
            .is_none(),
        "refused new incident must not be stored"
    );
}

/// A search for the incidents that overlap a time starts no earlier than the longest one could have started: one that
/// started long before, closed or still open, is found, and one that ended before is not.
#[test]
fn an_incident_that_started_long_before_is_found_while_it_overlaps() {
    let (_dir, mut store) = new_store();
    let run = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "test@1".into(),
            model_sha256: "00".into(),
            compute: "gpu".into(),
            label: None,
            started_us: 0,
        })
        .unwrap();
    let mut add = |camera: &str, kind: &str, start_us: i64, end_us: Option<i64>| {
        let uuid = Uuid::new_v4();
        let row = IncidentRow {
            uuid,
            run: run.id,
            camera: camera.into(),
            kind: kind.into(),
            start_us,
            end_us,
            activity_start_us: start_us,
            activity_end_us: end_us.unwrap_or(start_us),
            snapshot: None,
            motion_peak: None,
            motion_grid: None,
            detector_ran: None,
            camera_kind: None,
            topic: None,
            end_reason: None,
            tracks: vec![],
            classes: vec![],
            zones: vec![],
            region: None,
            with_person: None,
        };
        store.apply(vec![WriteOp::Incident(row)]).unwrap();
        uuid
    };
    let long = add("a", "camera", 0, Some(1_000 * SEC));
    add("a", "camera", 10 * SEC, Some(20 * SEC));
    let open = add("a", "camera", 30 * SEC, None);
    add("b", "camera", 0, None);
    let inside = add("a", "motion", 900 * SEC, Some(910 * SEC));
    let after = add("a", "motion", 1_000 * SEC, Some(1_010 * SEC));

    let reader = store.reader().unwrap();
    let related = |id| reader.incident(id).unwrap().unwrap().related;
    assert_eq!(related(inside), [long, open]);
    assert_eq!(related(after), [open]);
    assert_eq!(related(open), [inside, after]);
    let from = |cameras: &[&str], start_us| -> Vec<Uuid> {
        let query = IncidentQuery {
            cameras: cameras.iter().map(|c| c.to_string()).collect(),
            kinds: vec!["camera".into(), "motion".into()],
            start_us: Some(start_us),
            ascending: true,
            ..Default::default()
        };
        let (page, _) = reader.incidents(&query).unwrap();
        page.into_iter().map(|r| r.row.uuid).collect()
    };
    assert_eq!(from(&["a"], 905 * SEC), [long, open, inside, after]);
    assert_eq!(from(&["a", "c"], 950 * SEC), [long, open, after]);
}
