use jiff::civil::date;
use jiff::tz::TimeZone;
use std::collections::BTreeMap;
use sw_analysis_store::{
    ActivityQuery, AnalysisStore, Bucket, Cursor, IncidentQuery, IncidentRow, MAX_ACTIVITY_BUCKETS,
    NewRun, RunId, RunKind, SampleRow, StoreError, TrackRow, WriteOp,
};
use sw_geom::Us;
use tempfile::TempDir;
use uuid::Uuid;

const SEC: Us = 1_000_000;

fn temp_store() -> (TempDir, AnalysisStore) {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("analysis.sqlite");
    let image_root = dir.path().join("analysis");
    let store = AnalysisStore::open(&db_path, &image_root).unwrap();
    (dir, store)
}

fn live_run(store: &mut AnalysisStore) -> RunId {
    store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "rf-detr@1".to_owned(),
            model_sha256: "live-hash".to_owned(),
            compute: "ane".to_owned(),
            label: None,
            started_us: 0,
        })
        .unwrap()
        .id
}

fn replay_run(store: &mut AnalysisStore) -> RunId {
    store
        .start_replay(NewRun {
            kind: RunKind::Replay,
            model: "rf-detr@2".to_owned(),
            model_sha256: "replay-hash".to_owned(),
            compute: "gpu".to_owned(),
            label: Some("reprocess".to_owned()),
            started_us: 0,
        })
        .unwrap()
        .id
}

fn make_sample(at_us: Us, tag: u16) -> SampleRow {
    SampleRow {
        at_us,
        x: 1_000 + tag,
        y: 2_000 + tag,
        w: 500,
        h: 600,
        confidence: 45_000,
        measured: true,
        still: false,
    }
}

fn make_track(
    uuid: Uuid,
    run: RunId,
    camera: &str,
    start_us: Us,
    last_us: Us,
    end_us: Option<Us>,
    confirmed_us: Option<Us>,
) -> TrackRow {
    TrackRow {
        uuid,
        run,
        camera: camera.to_owned(),
        class: 1,
        start_us,
        last_us,
        end_us,
        end_reason: end_us.map(|_| "lost".to_owned()),
        confirmed_us,
        moved_us: confirmed_us,
        counted_us: None,
        stationary_since_us: None,
        max_confidence: 50_000,
        samples: 0,
    }
}

#[allow(clippy::too_many_arguments)]
fn make_incident(
    uuid: Uuid,
    run: RunId,
    camera: &str,
    kind: &str,
    start_us: Us,
    end_us: Option<Us>,
    activity_start_us: Us,
    activity_end_us: Us,
    classes: Vec<(u16, u16)>,
    zones: Vec<String>,
) -> IncidentRow {
    IncidentRow {
        uuid,
        run,
        camera: camera.to_owned(),
        kind: kind.to_owned(),
        start_us,
        end_us,
        activity_start_us,
        activity_end_us,
        snapshot: None,
        motion_peak: (kind == "motion").then_some(0.75),
        motion_grid: None,
        detector_ran: None,
        camera_kind: None,
        topic: None,
        end_reason: end_us.map(|_| "timeout".to_owned()),
        tracks: Vec::new(),
        classes,
        zones,
        region: None,
        with_person: None,
    }
}

#[test]
fn incidents_page_and_cursor() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);

    let mut ops = Vec::new();
    for s in 1..=7 {
        ops.push(WriteOp::Incident(make_incident(
            Uuid::new_v4(),
            run,
            "front",
            "object",
            s * SEC,
            Some((s + 1) * SEC),
            s * SEC,
            (s + 1) * SEC,
            vec![(1, 1)],
            vec![],
        )));
    }
    store.apply(ops).unwrap();

    let reader = store.reader().unwrap();

    let (page1, cursor1) = reader
        .incidents(&IncidentQuery {
            cameras: vec!["front".to_owned()],
            limit: 3,
            ..Default::default()
        })
        .unwrap();
    let starts1: Vec<Us> = page1.iter().map(|r| r.row.start_us).collect();
    assert_eq!(starts1, vec![7 * SEC, 6 * SEC, 5 * SEC]);
    assert!(cursor1.is_some());

    let (page2, cursor2) = reader
        .incidents(&IncidentQuery {
            cameras: vec!["front".to_owned()],
            limit: 3,
            cursor: cursor1,
            ..Default::default()
        })
        .unwrap();
    let starts2: Vec<Us> = page2.iter().map(|r| r.row.start_us).collect();
    assert_eq!(starts2, vec![4 * SEC, 3 * SEC, 2 * SEC]);
    assert!(cursor2.is_some());

    let (page3, cursor3) = reader
        .incidents(&IncidentQuery {
            cameras: vec!["front".to_owned()],
            limit: 3,
            cursor: cursor2,
            ..Default::default()
        })
        .unwrap();
    let starts3: Vec<Us> = page3.iter().map(|r| r.row.start_us).collect();
    assert_eq!(starts3, vec![SEC]);
    assert_eq!(cursor3, None);
}

#[test]
fn incidents_ascending() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);

    let mut ops = Vec::new();
    for s in 1..=7 {
        ops.push(WriteOp::Incident(make_incident(
            Uuid::new_v4(),
            run,
            "front",
            "object",
            s * SEC,
            Some((s + 1) * SEC),
            s * SEC,
            (s + 1) * SEC,
            vec![(1, 1)],
            vec![],
        )));
    }
    store.apply(ops).unwrap();

    let reader = store.reader().unwrap();

    let (page1, cursor1) = reader
        .incidents(&IncidentQuery {
            cameras: vec!["front".to_owned()],
            ascending: true,
            limit: 5,
            ..Default::default()
        })
        .unwrap();
    let starts1: Vec<Us> = page1.iter().map(|r| r.row.start_us).collect();
    assert_eq!(starts1, vec![SEC, 2 * SEC, 3 * SEC, 4 * SEC, 5 * SEC]);
    assert!(cursor1.is_some());

    let (page2, cursor2) = reader
        .incidents(&IncidentQuery {
            cameras: vec!["front".to_owned()],
            ascending: true,
            limit: 5,
            cursor: cursor1,
            ..Default::default()
        })
        .unwrap();
    let starts2: Vec<Us> = page2.iter().map(|r| r.row.start_us).collect();
    assert_eq!(starts2, vec![6 * SEC, 7 * SEC]);
    assert_eq!(cursor2, None);
}

/// The Vehicles filter and count hold every kind of vehicle and riders, and each incident once; People holds riders too.
#[test]
fn vehicles_hold_every_kind_and_riders_once_per_incident() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);
    let day = date(2026, 12, 20);
    let tz = TimeZone::UTC;
    let base = "2026-12-20T00:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_microsecond();
    let incidents: [&[(u16, u16)]; 8] = [
        &[(201, 2)],
        &[(201, 2), (205, 2)],
        &[(101, 1)],
        &[(101, 1), (202, 2)],
        &[(102, 1), (203, 2), (201, 2)],
        &[(1, 1)],
        &[(1, 1), (204, 2)],
        &[(302, 3)],
    ];
    let ids: Vec<Uuid> = incidents.iter().map(|_| Uuid::new_v4()).collect();
    store
        .apply(
            incidents
                .iter()
                .zip(&ids)
                .zip(0_i64..)
                .map(|((classes, &id), i)| {
                    let at = base + i * 10 * SEC;
                    WriteOp::Incident(make_incident(
                        id,
                        run,
                        "front",
                        "object",
                        at,
                        Some(at + SEC),
                        at,
                        at + SEC,
                        classes.to_vec(),
                        vec![],
                    ))
                })
                .collect(),
        )
        .unwrap();
    let reader = store.reader().unwrap();

    let found = |classes: &[u16]| -> Vec<usize> {
        let (page, _) = reader
            .incidents(&IncidentQuery {
                classes: classes.to_vec(),
                ascending: true,
                ..Default::default()
            })
            .unwrap();
        page.iter()
            .map(|r| ids.iter().position(|&id| id == r.row.uuid).unwrap())
            .collect()
    };
    assert_eq!(found(&[2]), [0, 1, 2, 3, 4, 6]);
    assert_eq!(found(&[1]), [2, 3, 4, 5, 6]);
    assert_eq!(found(&[3]), [7]);
    assert_eq!(found(&[202]), [3], "a bicycle does not name its rider");
    assert_eq!(found(&[101]), [2, 3]);
    assert_eq!(found(&[2, 3]), [0, 1, 2, 3, 4, 6, 7]);

    let by_class = BTreeMap::from([(1, 5), (2, 6), (3, 1)]);
    let by_type = BTreeMap::from([
        (1, 2),
        (101, 2),
        (102, 1),
        (201, 3),
        (202, 1),
        (203, 1),
        (204, 1),
        (205, 1),
        (302, 1),
    ]);
    let days = |classes: &[u16]| {
        reader
            .activity_days(&[], classes, &[], &[], day, day, &tz, None)
            .unwrap()
            .remove(0)
    };
    let all = days(&[]);
    assert_eq!(all.count, 8);
    assert_eq!(all.by_class, by_class);
    assert_eq!(all.by_type, by_type);
    let vehicles = days(&[2]);
    assert_eq!(vehicles.count, 6);
    assert_eq!(vehicles.by_class.get(&2), Some(&6));
    assert_eq!(
        vehicles.by_camera,
        BTreeMap::from([("front".to_owned(), 6)])
    );

    let activity = reader
        .activity(&ActivityQuery {
            cameras: vec![],
            classes: vec![],
            zones: vec![],
            kinds: vec![],
            start_us: base,
            end_us: base + 120 * SEC,
            resolution_us: 120 * SEC,
            now_us: base + 120 * SEC,
            area: None,
        })
        .unwrap();
    assert_eq!(activity[0].1[0].by_class, by_class);
    assert_eq!(activity[0].1[0].by_type, by_type);
}

#[test]
fn parent_class_matches_species() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);

    let id_species = Uuid::new_v4();
    let id_person = Uuid::new_v4();
    let id_animal = Uuid::new_v4();

    store
        .apply(vec![
            WriteOp::Incident(make_incident(
                id_species,
                run,
                "front",
                "object",
                SEC,
                Some(2 * SEC),
                SEC,
                2 * SEC,
                vec![(302, 3)],
                vec![],
            )),
            WriteOp::Incident(make_incident(
                id_person,
                run,
                "front",
                "object",
                3 * SEC,
                Some(4 * SEC),
                3 * SEC,
                4 * SEC,
                vec![(1, 1)],
                vec![],
            )),
            WriteOp::Incident(make_incident(
                id_animal,
                run,
                "front",
                "object",
                5 * SEC,
                Some(6 * SEC),
                5 * SEC,
                6 * SEC,
                vec![(3, 3)],
                vec![],
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();

    let (by_parent, _) = reader
        .incidents(&IncidentQuery {
            classes: vec![3],
            ascending: true,
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    let parent_ids: Vec<Uuid> = by_parent.iter().map(|r| r.row.uuid).collect();
    assert_eq!(parent_ids, vec![id_species, id_animal]);

    let (by_species, _) = reader
        .incidents(&IncidentQuery {
            classes: vec![302],
            ascending: true,
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    let species_ids: Vec<Uuid> = by_species.iter().map(|r| r.row.uuid).collect();
    assert_eq!(species_ids, vec![id_species]);
}

#[test]
fn zone_and_kind_filters() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);

    let obj_z = Uuid::new_v4();
    let mot_z = Uuid::new_v4();
    let obj_none = Uuid::new_v4();

    store
        .apply(vec![
            WriteOp::Incident(make_incident(
                obj_z,
                run,
                "front",
                "object",
                SEC,
                Some(2 * SEC),
                SEC,
                2 * SEC,
                vec![(1, 1)],
                vec!["Z".to_owned()],
            )),
            WriteOp::Incident(make_incident(
                mot_z,
                run,
                "front",
                "motion",
                3 * SEC,
                Some(4 * SEC),
                3 * SEC,
                4 * SEC,
                vec![],
                vec!["Z".to_owned()],
            )),
            WriteOp::Incident(make_incident(
                obj_none,
                run,
                "front",
                "object",
                5 * SEC,
                Some(6 * SEC),
                5 * SEC,
                6 * SEC,
                vec![(1, 1)],
                vec![],
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();

    let (in_z, _) = reader
        .incidents(&IncidentQuery {
            zones: vec!["Z".to_owned()],
            ascending: true,
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    let z_ids: Vec<Uuid> = in_z.iter().map(|r| r.row.uuid).collect();
    assert_eq!(z_ids, vec![obj_z, mot_z]);

    let (in_z_object, _) = reader
        .incidents(&IncidentQuery {
            zones: vec!["Z".to_owned()],
            kinds: vec!["object".to_owned()],
            ascending: true,
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    let z_obj_ids: Vec<Uuid> = in_z_object.iter().map(|r| r.row.uuid).collect();
    assert_eq!(z_obj_ids, vec![obj_z]);
}

#[test]
fn overlap_range() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);

    let first = Uuid::new_v4();
    let open = Uuid::new_v4();

    store
        .apply(vec![
            WriteOp::Incident(make_incident(
                first,
                run,
                "front",
                "object",
                0,
                Some(10 * SEC),
                0,
                10 * SEC,
                vec![(1, 1)],
                vec![],
            )),
            WriteOp::Incident(make_incident(
                open,
                run,
                "front",
                "object",
                20 * SEC,
                None,
                20 * SEC,
                25 * SEC,
                vec![(1, 1)],
                vec![],
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();

    let (both, _) = reader
        .incidents(&IncidentQuery {
            start_us: Some(5 * SEC),
            end_us: Some(25 * SEC),
            ascending: true,
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    let both_ids: Vec<Uuid> = both.iter().map(|r| r.row.uuid).collect();
    assert_eq!(both_ids, vec![first, open]);

    let (none, _) = reader
        .incidents(&IncidentQuery {
            start_us: Some(11 * SEC),
            end_us: Some(19 * SEC),
            ascending: true,
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert!(none.is_empty());
}

#[test]
fn replay_runs_excluded() {
    let (_dir, mut store) = temp_store();
    let live = live_run(&mut store);
    let replay = replay_run(&mut store);

    let live_id = Uuid::new_v4();
    let replay_id = Uuid::new_v4();

    store
        .apply(vec![
            WriteOp::Incident(make_incident(
                live_id,
                live,
                "front",
                "object",
                10 * SEC,
                Some(20 * SEC),
                10 * SEC,
                20 * SEC,
                vec![(1, 1)],
                vec![],
            )),
            WriteOp::Incident(make_incident(
                replay_id,
                replay,
                "front",
                "object",
                10 * SEC,
                Some(20 * SEC),
                10 * SEC,
                20 * SEC,
                vec![(1, 1)],
                vec![],
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();

    let (default_res, _) = reader.incidents(&IncidentQuery::default()).unwrap();
    assert_eq!(default_res.len(), 1);
    assert_eq!(default_res[0].row.uuid, live_id);

    let (replay_res, _) = reader
        .incidents(&IncidentQuery {
            run: Some(replay),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(replay_res.len(), 1);
    assert_eq!(replay_res[0].row.uuid, replay_id);
}

#[test]
fn camera_tracks_include_unconfirmed() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);

    let confirmed_id = Uuid::new_v4();
    let unconfirmed_id = Uuid::new_v4();
    let outside_id = Uuid::new_v4();

    store
        .apply(vec![
            WriteOp::Track(make_track(
                confirmed_id,
                run,
                "front",
                5 * SEC,
                25 * SEC,
                None,
                Some(7 * SEC),
            )),
            WriteOp::Samples {
                track: confirmed_id,
                samples: vec![
                    make_sample(5 * SEC, 1),
                    make_sample(12 * SEC, 2),
                    make_sample(18 * SEC, 3),
                    make_sample(25 * SEC, 4),
                ],
            },
            WriteOp::Track(make_track(
                confirmed_id,
                run,
                "front",
                5 * SEC,
                25 * SEC,
                Some(25 * SEC),
                Some(7 * SEC),
            )),
            WriteOp::Track(make_track(
                unconfirmed_id,
                run,
                "front",
                10 * SEC,
                22 * SEC,
                None,
                None,
            )),
            WriteOp::Samples {
                track: unconfirmed_id,
                samples: vec![
                    make_sample(10 * SEC, 10),
                    make_sample(15 * SEC, 11),
                    make_sample(22 * SEC, 12),
                ],
            },
            WriteOp::Track(make_track(
                unconfirmed_id,
                run,
                "front",
                10 * SEC,
                22 * SEC,
                Some(22 * SEC),
                None,
            )),
            WriteOp::Track(make_track(
                outside_id,
                run,
                "front",
                40 * SEC,
                50 * SEC,
                None,
                Some(42 * SEC),
            )),
            WriteOp::Samples {
                track: outside_id,
                samples: vec![make_sample(40 * SEC, 20), make_sample(50 * SEC, 21)],
            },
            WriteOp::Track(make_track(
                outside_id,
                run,
                "front",
                40 * SEC,
                50 * SEC,
                Some(50 * SEC),
                Some(42 * SEC),
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();
    let tracks = reader
        .camera_tracks("front", 10 * SEC, 20 * SEC, true)
        .unwrap();

    assert_eq!(tracks.len(), 2);

    let by_uuid: BTreeMap<Uuid, _> = tracks
        .into_iter()
        .map(|(rec, samples)| (rec.row.uuid, (rec, samples)))
        .collect();

    let (conf_rec, conf_samples) = by_uuid.get(&confirmed_id).unwrap();
    assert_eq!(conf_rec.row.confirmed_us, Some(7 * SEC));
    assert_eq!(conf_rec.row.samples, 4);
    assert_eq!(
        conf_samples.iter().map(|s| s.at_us).collect::<Vec<_>>(),
        vec![12 * SEC, 18 * SEC]
    );

    let (unconf_rec, unconf_samples) = by_uuid.get(&unconfirmed_id).unwrap();
    assert_eq!(unconf_rec.row.confirmed_us, None);
    assert_eq!(unconf_rec.row.samples, 3);
    assert_eq!(
        unconf_samples.iter().map(|s| s.at_us).collect::<Vec<_>>(),
        vec![10 * SEC, 15 * SEC]
    );
}

#[test]
fn active_tracks_before_finds_the_parked_car() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);

    let track_a = Uuid::new_v4();
    let track_b = Uuid::new_v4();
    let track_c = Uuid::new_v4();

    let sample_a_196 = make_sample(196 * SEC, 1);
    let sample_c_199 = make_sample(199 * SEC, 2);

    store
        .apply(vec![
            WriteOp::Track(make_track(
                track_a,
                run,
                "driveway",
                0,
                400 * SEC,
                None,
                Some(SEC),
            )),
            WriteOp::Samples {
                track: track_a,
                samples: vec![
                    make_sample(0, 0),
                    sample_a_196,
                    make_sample(201 * SEC, 3),
                    make_sample(400 * SEC, 4),
                ],
            },
            WriteOp::Track(make_track(
                track_a,
                run,
                "driveway",
                0,
                400 * SEC,
                Some(400 * SEC),
                Some(SEC),
            )),
            WriteOp::Track(make_track(
                track_b,
                run,
                "driveway",
                0,
                50 * SEC,
                None,
                Some(SEC),
            )),
            WriteOp::Samples {
                track: track_b,
                samples: vec![make_sample(0, 5), make_sample(50 * SEC, 6)],
            },
            WriteOp::Track(make_track(
                track_b,
                run,
                "driveway",
                0,
                50 * SEC,
                Some(50 * SEC),
                Some(SEC),
            )),
            WriteOp::Track(make_track(
                track_c,
                run,
                "driveway",
                150 * SEC,
                199 * SEC,
                None,
                Some(152 * SEC),
            )),
            WriteOp::Samples {
                track: track_c,
                samples: vec![make_sample(150 * SEC, 7), sample_c_199],
            },
        ])
        .unwrap();

    let reader = store.reader().unwrap();
    let active = reader.active_tracks_before("driveway", 200 * SEC).unwrap();

    assert_eq!(active.len(), 2);
    let by_uuid: BTreeMap<Uuid, SampleRow> = active
        .into_iter()
        .map(|(rec, sample)| (rec.row.uuid, sample))
        .collect();
    assert_eq!(by_uuid.get(&track_a), Some(&sample_a_196));
    assert_eq!(by_uuid.get(&track_c), Some(&sample_c_199));
    assert!(!by_uuid.contains_key(&track_b));
}

#[test]
fn activity_union_and_open() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);

    store
        .apply(vec![
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                run,
                "front",
                "object",
                0,
                Some(40 * SEC),
                0,
                40 * SEC,
                vec![(1, 1)],
                vec![],
            )),
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                run,
                "front",
                "object",
                20 * SEC,
                Some(50 * SEC),
                20 * SEC,
                50 * SEC,
                vec![(1, 1)],
                vec![],
            )),
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                run,
                "front",
                "object",
                100 * SEC,
                None,
                100 * SEC,
                130 * SEC,
                vec![(1, 1)],
                vec![],
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();
    let res = reader
        .activity(&ActivityQuery {
            cameras: vec!["front".to_owned()],
            classes: vec![],
            zones: vec![],
            kinds: vec![],
            start_us: 0,
            end_us: 240 * SEC,
            resolution_us: 60 * SEC,
            now_us: 150 * SEC,
            area: None,
        })
        .unwrap();

    assert_eq!(res.len(), 1);
    assert_eq!(res[0].0, "front");
    let buckets = &res[0].1;
    assert_eq!(buckets.len(), 4);

    assert_eq!(buckets[0].count, 2);
    assert_eq!(buckets[0].active_us, 50 * SEC as u64);

    assert_eq!(buckets[1].count, 1);
    assert_eq!(buckets[1].active_us, 20 * SEC as u64);

    assert_eq!(buckets[2].count, 1);
    assert_eq!(buckets[2].active_us, 10 * SEC as u64);

    assert_eq!(buckets[3], Bucket::default());
}

#[test]
fn activity_buckets() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);

    store
        .apply(vec![
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                run,
                "front",
                "object",
                5 * SEC,
                Some(80 * SEC),
                10 * SEC,
                70 * SEC,
                vec![(1, 1)],
                vec![],
            )),
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                run,
                "front",
                "motion",
                95 * SEC,
                Some(120 * SEC),
                100 * SEC,
                110 * SEC,
                vec![],
                vec![],
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();
    let res = reader
        .activity(&ActivityQuery {
            cameras: vec!["front".to_owned()],
            classes: vec![],
            zones: vec![],
            kinds: vec![],
            start_us: 0,
            end_us: 180 * SEC,
            resolution_us: 60 * SEC,
            now_us: 180 * SEC,
            area: None,
        })
        .unwrap();

    assert_eq!(res.len(), 1);
    let buckets = &res[0].1;
    assert_eq!(buckets.len(), 3);

    assert_eq!(buckets[0].count, 1);
    assert_eq!(buckets[0].by_class, BTreeMap::from([(1, 1)]));
    assert_eq!(buckets[0].active_us, 50 * SEC as u64);
    assert_eq!(buckets[0].motion_us, 0);

    assert_eq!(buckets[1].count, 2);
    assert_eq!(buckets[1].by_class, BTreeMap::from([(1, 1)]));
    assert_eq!(buckets[1].active_us, 10 * SEC as u64);
    assert_eq!(buckets[1].motion_us, 10 * SEC as u64);

    assert_eq!(buckets[2], Bucket::default());
}

#[test]
fn activity_days_across_dst() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);

    let tz = TimeZone::get("America/Boise").unwrap();
    let inc1_us = tz
        .to_ambiguous_zoned_datetime(date(2026, 11, 1).at(0, 30, 0, 0))
        .compatible()
        .unwrap()
        .timestamp()
        .as_microsecond();
    let inc2_us = tz
        .to_ambiguous_zoned_datetime(date(2026, 11, 1).at(23, 30, 0, 0))
        .compatible()
        .unwrap()
        .timestamp()
        .as_microsecond();

    store
        .apply(vec![
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                run,
                "front",
                "object",
                inc1_us,
                Some(inc1_us + 10 * SEC),
                inc1_us,
                inc1_us + 10 * SEC,
                vec![(1, 1)],
                vec![],
            )),
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                run,
                "front",
                "object",
                inc2_us,
                Some(inc2_us + 10 * SEC),
                inc2_us,
                inc2_us + 10 * SEC,
                vec![(1, 1)],
                vec![],
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();
    let days = reader
        .activity_days(
            &[],
            &[],
            &[],
            &[],
            date(2026, 11, 1),
            date(2026, 11, 2),
            &tz,
            None,
        )
        .unwrap();

    assert_eq!(days.len(), 2);
    assert_eq!(days[0].date, date(2026, 11, 1));
    assert_eq!(days[0].end_us - days[0].start_us, 90_000 * SEC);
    assert_eq!(days[0].count, 2);
    assert_eq!(days[0].by_class, BTreeMap::from([(1, 2)]));
    assert_eq!(days[0].by_camera, BTreeMap::from([("front".to_owned(), 2)]));

    assert_eq!(days[1].date, date(2026, 11, 2));
    assert_eq!(days[1].end_us - days[1].start_us, 86_400 * SEC);
    assert_eq!(days[1].count, 0);
}

#[test]
fn cursor_round_trip() {
    let cursor = Cursor {
        start_us: -5,
        id: 9,
    };
    let encoded = cursor.encode();
    assert_eq!(Cursor::decode(&encoded), Some(cursor));
    assert_eq!(Cursor::decode("x"), None);
}

#[test]
fn track_and_track_samples_across_chunks() {
    let (_dir, mut store) = temp_store();
    let run_row = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "rf-detr@1".to_owned(),
            model_sha256: "live-hash".to_owned(),
            compute: "ane".to_owned(),
            label: None,
            started_us: 0,
        })
        .unwrap();
    let replay = replay_run(&mut store);

    let track_id = Uuid::new_v4();
    let replay_track_id = Uuid::new_v4();

    // Samples span 400 s so the writer splits them across two chunks (300 s chunk cap).
    let samples: Vec<SampleRow> = (0..=8)
        .map(|i| make_sample(i * 50 * SEC, i as u16))
        .collect();

    store
        .apply(vec![
            WriteOp::Track(make_track(
                track_id,
                run_row.id,
                "front",
                0,
                400 * SEC,
                None,
                Some(50 * SEC),
            )),
            WriteOp::TrackZone {
                track: track_id,
                zone: "porch".to_owned(),
                entered_us: 100 * SEC,
            },
            WriteOp::TrackZone {
                track: track_id,
                zone: "driveway".to_owned(),
                entered_us: 50 * SEC,
            },
            WriteOp::Samples {
                track: track_id,
                samples: samples.clone(),
            },
            WriteOp::Track(make_track(
                track_id,
                run_row.id,
                "front",
                0,
                400 * SEC,
                Some(400 * SEC),
                Some(50 * SEC),
            )),
            WriteOp::Track(make_track(
                replay_track_id,
                replay,
                "front",
                0,
                10 * SEC,
                None,
                Some(SEC),
            )),
            WriteOp::Samples {
                track: replay_track_id,
                samples: vec![make_sample(0, 1), make_sample(10 * SEC, 2)],
            },
            WriteOp::Track(make_track(
                replay_track_id,
                replay,
                "front",
                0,
                10 * SEC,
                Some(10 * SEC),
                Some(SEC),
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();

    let rec = reader.track(track_id).unwrap().unwrap();
    assert_eq!(rec.row.uuid, track_id);
    assert_eq!(rec.row.samples, 9);
    assert_eq!(rec.run_uuid, run_row.uuid);
    assert_eq!(rec.model, "rf-detr@1");
    assert_eq!(
        rec.zones,
        vec![
            ("driveway".to_owned(), 50 * SEC),
            ("porch".to_owned(), 100 * SEC),
        ]
    );

    assert_eq!(reader.track(Uuid::new_v4()).unwrap(), None);

    // Lookup by UUID also works for replay tracks.
    let replay_rec = reader.track(replay_track_id).unwrap().unwrap();
    assert_eq!(replay_rec.model, "rf-detr@2");
    assert_eq!(
        reader.track_samples(replay_track_id, None).unwrap().len(),
        2
    );

    // Full samples, clipped range across chunk boundary, inverted range, unknown track.
    assert_eq!(reader.track_samples(track_id, None).unwrap(), samples);
    let clipped = reader
        .track_samples(track_id, Some((250 * SEC, 350 * SEC)))
        .unwrap();
    assert_eq!(
        clipped.iter().map(|s| s.at_us).collect::<Vec<_>>(),
        vec![250 * SEC, 300 * SEC, 350 * SEC]
    );
    assert!(
        reader
            .track_samples(track_id, Some((300 * SEC, 100 * SEC)))
            .unwrap()
            .is_empty()
    );
    assert!(
        reader
            .track_samples(Uuid::new_v4(), None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn camera_tracks_edge_cases() {
    let (_dir, mut store) = temp_store();
    let live = live_run(&mut store);
    let replay = replay_run(&mut store);

    let gap_track = Uuid::new_v4();
    let live_track = Uuid::new_v4();
    let replay_track = Uuid::new_v4();
    let late_track = Uuid::new_v4();

    store
        .apply(vec![
            // Track whose single chunk straddles [50s, 100s] with no sample inside it.
            WriteOp::Track(make_track(
                gap_track,
                live,
                "front",
                0,
                200 * SEC,
                None,
                Some(SEC),
            )),
            WriteOp::Samples {
                track: gap_track,
                samples: vec![make_sample(0, 1), make_sample(200 * SEC, 2)],
            },
            WriteOp::Track(make_track(
                gap_track,
                live,
                "front",
                0,
                200 * SEC,
                Some(200 * SEC),
                Some(SEC),
            )),
            // Live track with a sample inside [50s, 100s].
            WriteOp::Track(make_track(
                live_track,
                live,
                "front",
                40 * SEC,
                120 * SEC,
                None,
                Some(45 * SEC),
            )),
            WriteOp::Samples {
                track: live_track,
                samples: vec![
                    make_sample(40 * SEC, 3),
                    make_sample(75 * SEC, 4),
                    make_sample(120 * SEC, 5),
                ],
            },
            WriteOp::Track(make_track(
                live_track,
                live,
                "front",
                40 * SEC,
                120 * SEC,
                Some(120 * SEC),
                Some(45 * SEC),
            )),
            // Replay track inside [50s, 100s]: must be excluded.
            WriteOp::Track(make_track(
                replay_track,
                replay,
                "front",
                60 * SEC,
                80 * SEC,
                None,
                Some(65 * SEC),
            )),
            WriteOp::Samples {
                track: replay_track,
                samples: vec![make_sample(60 * SEC, 6), make_sample(80 * SEC, 7)],
            },
            WriteOp::Track(make_track(
                replay_track,
                replay,
                "front",
                60 * SEC,
                80 * SEC,
                Some(80 * SEC),
                Some(65 * SEC),
            )),
            // Live track beyond 1 hour from 0: excluded when [0, 2h] is clamped to 1h.
            WriteOp::Track(make_track(
                late_track,
                live,
                "front",
                4_000 * SEC,
                4_010 * SEC,
                None,
                Some(4_001 * SEC),
            )),
            WriteOp::Samples {
                track: late_track,
                samples: vec![make_sample(4_000 * SEC, 8), make_sample(4_010 * SEC, 9)],
            },
            WriteOp::Track(make_track(
                late_track,
                live,
                "front",
                4_000 * SEC,
                4_010 * SEC,
                Some(4_010 * SEC),
                Some(4_001 * SEC),
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();

    // Gap track and replay track are excluded for both samples=true and samples=false.
    let with_samples = reader
        .camera_tracks("front", 50 * SEC, 100 * SEC, true)
        .unwrap();
    assert_eq!(with_samples.len(), 1);
    assert_eq!(with_samples[0].0.row.uuid, live_track);
    assert_eq!(with_samples[0].1.len(), 1);
    assert_eq!(with_samples[0].1[0].at_us, 75 * SEC);

    let without_samples = reader
        .camera_tracks("front", 50 * SEC, 100 * SEC, false)
        .unwrap();
    assert_eq!(without_samples.len(), 1);
    assert_eq!(without_samples[0].0.row.uuid, live_track);
    assert!(without_samples[0].1.is_empty());

    // Span > 1 hour is clamped to 1 hour.
    let clamped = reader
        .camera_tracks("front", 0, 7_200 * SEC, false)
        .unwrap();
    let clamped_ids: Vec<Uuid> = clamped.iter().map(|(r, _)| r.row.uuid).collect();
    assert_eq!(clamped_ids, vec![gap_track, live_track]);

    // Inverted range returns empty.
    assert!(
        reader
            .camera_tracks("front", 100 * SEC, 50 * SEC, true)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn active_tracks_before_boundary_conditions() {
    let (_dir, mut store) = temp_store();
    let live = live_run(&mut store);
    let replay = replay_run(&mut store);

    let ends_at = Uuid::new_v4();
    let starts_at = Uuid::new_v4();
    let no_samples = Uuid::new_v4();
    let replay_track = Uuid::new_v4();

    let sample_190 = make_sample(190 * SEC, 1);

    store
        .apply(vec![
            // Ends exactly at at_us (200s), with samples at 190s and 200s -> included with 190s sample.
            WriteOp::Track(make_track(
                ends_at,
                live,
                "cam",
                100 * SEC,
                200 * SEC,
                None,
                Some(105 * SEC),
            )),
            WriteOp::Samples {
                track: ends_at,
                samples: vec![sample_190, make_sample(200 * SEC, 2)],
            },
            WriteOp::Track(make_track(
                ends_at,
                live,
                "cam",
                100 * SEC,
                200 * SEC,
                Some(200 * SEC),
                Some(105 * SEC),
            )),
            // Starts at at_us (200s) -> excluded because start_us < at_us is strict.
            WriteOp::Track(make_track(
                starts_at,
                live,
                "cam",
                200 * SEC,
                250 * SEC,
                None,
                None,
            )),
            WriteOp::Samples {
                track: starts_at,
                samples: vec![make_sample(200 * SEC, 3)],
            },
            // Open track with no stored samples -> omitted.
            WriteOp::Track(make_track(
                no_samples,
                live,
                "cam",
                100 * SEC,
                150 * SEC,
                None,
                None,
            )),
            // Replay track alive at 200s -> excluded.
            WriteOp::Track(make_track(
                replay_track,
                replay,
                "cam",
                100 * SEC,
                250 * SEC,
                None,
                Some(105 * SEC),
            )),
            WriteOp::Samples {
                track: replay_track,
                samples: vec![make_sample(180 * SEC, 4)],
            },
        ])
        .unwrap();

    let reader = store.reader().unwrap();
    let active = reader.active_tracks_before("cam", 200 * SEC).unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].0.row.uuid, ends_at);
    assert_eq!(active[0].1, sample_190);
}

#[test]
fn incident_loads_snapshot_metadata() {
    // Uses direct SQL inserts into packs/snapshots/snapshot_images because the writer used here does not
    // write snapshot rows.
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("analysis.sqlite");
    let image_root = dir.path().join("analysis");
    let mut store = AnalysisStore::open(&db_path, &image_root).unwrap();
    let run = live_run(&mut store);

    let track_id = Uuid::new_v4();
    let inc_id = Uuid::new_v4();
    let snap_id = Uuid::new_v4();

    let mut inc = make_incident(
        inc_id,
        run,
        "front",
        "object",
        10 * SEC,
        Some(30 * SEC),
        12 * SEC,
        25 * SEC,
        vec![(302, 3), (1, 1)],
        vec!["yard".to_owned(), "driveway".to_owned()],
    );
    inc.tracks = vec![track_id];
    inc.snapshot = Some(snap_id);

    store
        .apply(vec![
            WriteOp::Track(make_track(
                track_id,
                run,
                "front",
                12 * SEC,
                25 * SEC,
                Some(25 * SEC),
                Some(13 * SEC),
            )),
            WriteOp::Incident(inc),
        ])
        .unwrap();

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let inc_rowid: i64 = conn
        .query_row(
            "SELECT id FROM incidents WHERE uuid = ?1",
            [inc_id.as_bytes().as_slice()],
            |r| r.get(0),
        )
        .unwrap();
    conn.execute(
        "INSERT INTO packs(id, kind, camera, path, first_us, last_us, bytes, sealed)
         VALUES (1, 'snapshot', 'front', 'front/2026-01-01.pack', ?1, ?2, 1000, 0)",
        rusqlite::params![0i64, 30 * SEC],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO snapshots(id, uuid, incident, camera, at_us, media_type, boxes)
         VALUES (1, ?1, ?2, 'front', ?3, 'image/webp', '[]')",
        rusqlite::params![snap_id.as_bytes().as_slice(), inc_rowid, 18 * SEC],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO snapshot_images(snapshot, width, height, pack, offset, length)
         VALUES (1, 640, 360, 1, 0, 500), (1, 320, 180, 1, 500, 200)",
        [],
    )
    .unwrap();

    let reader = store.reader().unwrap();
    let rec = reader.incident(inc_id).unwrap().unwrap();
    assert_eq!(rec.row.uuid, inc_id);
    assert_eq!(rec.row.tracks, vec![track_id]);
    assert_eq!(rec.row.classes, vec![(1, 1), (302, 3)]);
    assert_eq!(
        rec.row.zones,
        vec!["driveway".to_owned(), "yard".to_owned()]
    );
    assert_eq!(rec.row.snapshot, Some(snap_id));
    assert_eq!(rec.snapshot_at_us, Some(18 * SEC));
    assert_eq!(rec.snapshot_widths, vec![320, 640]);
    assert_eq!(reader.incident(Uuid::new_v4()).unwrap(), None);
}

#[test]
fn incidents_tie_breaking_kinds_and_bounds() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);

    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let c = Uuid::new_v4();
    let doorbell = Uuid::new_v4();

    store
        .apply(vec![
            WriteOp::Incident(make_incident(
                a,
                run,
                "front",
                "object",
                10 * SEC,
                Some(20 * SEC),
                10 * SEC,
                20 * SEC,
                vec![(1, 1)],
                vec![],
            )),
            WriteOp::Incident(make_incident(
                b,
                run,
                "front",
                "object",
                10 * SEC,
                Some(20 * SEC),
                10 * SEC,
                20 * SEC,
                vec![(1, 1)],
                vec![],
            )),
            WriteOp::Incident(make_incident(
                c,
                run,
                "front",
                "object",
                10 * SEC,
                Some(20 * SEC),
                10 * SEC,
                20 * SEC,
                vec![(1, 1)],
                vec![],
            )),
            WriteOp::Incident(make_incident(
                doorbell,
                run,
                "front",
                "doorbell",
                10 * SEC,
                Some(20 * SEC),
                10 * SEC,
                20 * SEC,
                vec![],
                vec![],
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();

    // Default kinds excludes "doorbell", and equal start_us tie-breaks cleanly by id.
    let (p1, c1) = reader
        .incidents(&IncidentQuery {
            ascending: true,
            limit: 2,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        p1.iter().map(|r| r.row.uuid).collect::<Vec<_>>(),
        vec![a, b]
    );
    assert!(c1.is_some());

    let (p2, c2) = reader
        .incidents(&IncidentQuery {
            ascending: true,
            limit: 2,
            cursor: c1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(p2.iter().map(|r| r.row.uuid).collect::<Vec<_>>(), vec![c]);
    assert_eq!(c2, None);

    // Explicit kind selects "doorbell".
    let (db_page, _) = reader
        .incidents(&IncidentQuery {
            kinds: vec!["doorbell".to_owned()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        db_page.iter().map(|r| r.row.uuid).collect::<Vec<_>>(),
        vec![doorbell]
    );

    // Inverted range returns empty.
    let (empty, empty_cursor) = reader
        .incidents(&IncidentQuery {
            start_us: Some(20 * SEC),
            end_us: Some(10 * SEC),
            ..Default::default()
        })
        .unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty_cursor, None);
}

#[test]
fn activity_multi_camera_parent_dedup_and_partial_last_bucket() {
    let (_dir, mut store) = temp_store();
    let live = live_run(&mut store);
    let replay = replay_run(&mut store);

    store
        .apply(vec![
            // Two species of animal (301, 302) plus person (1) -> by_class counts parent 3 once.
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                live,
                "cam_a",
                "object",
                50 * SEC,
                Some(120 * SEC),
                50 * SEC,
                120 * SEC,
                vec![(301, 3), (302, 3), (1, 1)],
                vec![],
            )),
            // Replay incident on cam_b: must be excluded.
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                replay,
                "cam_b",
                "object",
                0,
                Some(50 * SEC),
                0,
                50 * SEC,
                vec![(1, 1)],
                vec![],
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();

    // Non-multiple range [0, 100s) with 60s buckets -> 2 buckets: [0, 60s) and [60s, 100s).
    let res = reader
        .activity(&ActivityQuery {
            cameras: vec!["cam_b".to_owned(), "cam_a".to_owned()],
            classes: vec![],
            zones: vec![],
            kinds: vec![],
            start_us: 0,
            end_us: 100 * SEC,
            resolution_us: 60 * SEC,
            now_us: 100 * SEC,
            area: None,
        })
        .unwrap();

    assert_eq!(res.len(), 2);
    assert_eq!(res[0].0, "cam_b");
    assert_eq!(res[0].1, vec![Bucket::default(), Bucket::default()]);

    assert_eq!(res[1].0, "cam_a");
    assert_eq!(res[1].1.len(), 2);
    assert_eq!(res[1].1[0].count, 1);
    assert_eq!(res[1].1[0].by_class, BTreeMap::from([(1, 1), (3, 1)]));
    assert_eq!(res[1].1[0].active_us, 10 * SEC as u64);
    assert_eq!(res[1].1[1].count, 1);
    assert_eq!(res[1].1[1].by_class, BTreeMap::from([(1, 1), (3, 1)]));
    assert_eq!(res[1].1[1].active_us, 40 * SEC as u64);

    // Empty cameras returns only cameras with matching live incidents in sorted order.
    let all_res = reader
        .activity(&ActivityQuery {
            cameras: vec![],
            classes: vec![],
            zones: vec![],
            kinds: vec![],
            start_us: 0,
            end_us: 100 * SEC,
            resolution_us: 60 * SEC,
            now_us: 100 * SEC,
            area: None,
        })
        .unwrap();
    assert_eq!(all_res.len(), 1);
    assert_eq!(all_res[0].0, "cam_a");

    // Non-positive resolution or empty range returns empty bucket vectors.
    let zero_res = reader
        .activity(&ActivityQuery {
            cameras: vec!["cam_a".to_owned()],
            classes: vec![],
            zones: vec![],
            kinds: vec![],
            start_us: 100 * SEC,
            end_us: 100 * SEC,
            resolution_us: 60 * SEC,
            now_us: 100 * SEC,
            area: None,
        })
        .unwrap();
    assert_eq!(zero_res, vec![("cam_a".to_owned(), Vec::new())]);
}

#[test]
fn activity_days_spring_forward_midnight_and_filters() {
    let (_dir, mut store) = temp_store();
    let live = live_run(&mut store);
    let replay = replay_run(&mut store);

    let tz = TimeZone::get("America/Boise").unwrap();
    let day_start = tz
        .to_ambiguous_zoned_datetime(date(2026, 3, 8).at(0, 0, 0, 0))
        .compatible()
        .unwrap()
        .timestamp()
        .as_microsecond();
    let next_day_start = tz
        .to_ambiguous_zoned_datetime(date(2026, 3, 9).at(0, 0, 0, 0))
        .compatible()
        .unwrap()
        .timestamp()
        .as_microsecond();

    store
        .apply(vec![
            // Starts at exact midnight on 2026-03-08, ends on 2026-03-09 -> counted only on 03-08.
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                live,
                "front",
                "object",
                day_start,
                Some(next_day_start + 60 * SEC),
                day_start,
                day_start + 30 * SEC,
                vec![(301, 3), (302, 3)],
                vec!["yard".to_owned()],
            )),
            // Starts 1 us before 2026-03-08 midnight -> excluded from 03-08..=03-09.
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                live,
                "front",
                "object",
                day_start - 1,
                Some(day_start + 10 * SEC),
                day_start - 1,
                day_start + 10 * SEC,
                vec![(1, 1)],
                vec![],
            )),
            // Replay incident on 2026-03-08 -> excluded.
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                replay,
                "front",
                "object",
                day_start + 60 * SEC,
                Some(day_start + 120 * SEC),
                day_start + 60 * SEC,
                day_start + 120 * SEC,
                vec![(1, 1)],
                vec![],
            )),
            // Live incident on 2026-03-09 on a second camera.
            WriteOp::Incident(make_incident(
                Uuid::new_v4(),
                live,
                "back",
                "motion",
                next_day_start,
                Some(next_day_start + 10 * SEC),
                next_day_start,
                next_day_start + 10 * SEC,
                vec![],
                vec![],
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();
    let days = reader
        .activity_days(
            &[],
            &[],
            &[],
            &[],
            date(2026, 3, 8),
            date(2026, 3, 9),
            &tz,
            None,
        )
        .unwrap();

    assert_eq!(days.len(), 2);
    // Spring-forward day is 23 hours (82,800 s).
    assert_eq!(days[0].date, date(2026, 3, 8));
    assert_eq!(days[0].end_us - days[0].start_us, 82_800 * SEC);
    assert_eq!(days[0].count, 1);
    assert_eq!(days[0].by_class, BTreeMap::from([(3, 1)]));
    assert_eq!(days[0].by_camera, BTreeMap::from([("front".to_owned(), 1)]));

    assert_eq!(days[1].date, date(2026, 3, 9));
    assert_eq!(days[1].end_us - days[1].start_us, 86_400 * SEC);
    assert_eq!(days[1].count, 1);
    assert!(days[1].by_class.is_empty());
    assert_eq!(days[1].by_camera, BTreeMap::from([("back".to_owned(), 1)]));

    // Inverted date range returns empty.
    assert!(
        reader
            .activity_days(
                &[],
                &[],
                &[],
                &[],
                date(2026, 3, 9),
                date(2026, 3, 8),
                &tz,
                None
            )
            .unwrap()
            .is_empty()
    );
}

#[test]
fn activity_refuses_too_many_buckets() {
    let (_dir, store) = temp_store();
    let reader = store.reader().unwrap();

    // Extreme i64 range at 1 us resolution must return InvalidInput, not panic.
    let extreme = reader.activity(&ActivityQuery {
        cameras: vec!["a".to_owned()],
        classes: vec![],
        zones: vec![],
        kinds: vec![],
        start_us: i64::MIN,
        end_us: i64::MAX,
        resolution_us: 1,
        now_us: 0,
        area: None,
    });
    assert!(matches!(extreme, Err(StoreError::InvalidInput(_))));

    // Exactly MAX_ACTIVITY_BUCKETS (2,000) is answered.
    let cap = MAX_ACTIVITY_BUCKETS as i64;
    let at_cap = reader
        .activity(&ActivityQuery {
            cameras: vec!["a".to_owned()],
            classes: vec![],
            zones: vec![],
            kinds: vec![],
            start_us: 0,
            end_us: cap * 60 * SEC,
            resolution_us: 60 * SEC,
            now_us: cap * 60 * SEC,
            area: None,
        })
        .unwrap();
    assert_eq!(at_cap.len(), 1);
    assert_eq!(at_cap[0].1.len(), MAX_ACTIVITY_BUCKETS);

    // MAX_ACTIVITY_BUCKETS + 1 (2,001) is refused.
    let over_cap = reader.activity(&ActivityQuery {
        cameras: vec!["a".to_owned()],
        classes: vec![],
        zones: vec![],
        kinds: vec![],
        start_us: 0,
        end_us: (cap + 1) * 60 * SEC,
        resolution_us: 60 * SEC,
        now_us: (cap + 1) * 60 * SEC,
        area: None,
    });
    assert!(matches!(over_cap, Err(StoreError::InvalidInput(_))));
}

#[test]
fn active_tracks_before_reads_the_newest_chunk() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("analysis.sqlite");
    let image_root = dir.path().join("analysis");
    let mut store = AnalysisStore::open(&db_path, &image_root).unwrap();
    let run = live_run(&mut store);

    let track_id = Uuid::new_v4();
    let samples: Vec<SampleRow> = (0..=140)
        .map(|i| make_sample(i * 5 * SEC, i as u16))
        .collect();
    let expected_645 = samples[129]; // 129 * 5 = 645 s
    assert_eq!(expected_645.at_us, 645 * SEC);

    store
        .apply(vec![
            WriteOp::Track(make_track(
                track_id,
                run,
                "driveway",
                0,
                700 * SEC,
                None,
                Some(5 * SEC),
            )),
            WriteOp::Samples {
                track: track_id,
                samples,
            },
            WriteOp::Track(make_track(
                track_id,
                run,
                "driveway",
                0,
                700 * SEC,
                Some(700 * SEC),
                Some(5 * SEC),
            )),
        ])
        .unwrap();

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let chunks_before_650: i64 = conn
        .query_row(
            "SELECT COUNT(*)
             FROM sample_chunks sc
             JOIN tracks t ON t.id = sc.track
             WHERE t.uuid = ?1 AND sc.start_us < ?2",
            rusqlite::params![track_id.as_bytes().as_slice(), 650 * SEC],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        chunks_before_650 >= 2,
        "expected at least 2 chunks starting before 650 s, got {chunks_before_650}"
    );

    let reader = store.reader().unwrap();
    let active = reader.active_tracks_before("driveway", 650 * SEC).unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].0.row.uuid, track_id);
    assert_eq!(active[0].1, expected_645);
}

#[test]
fn incidents_limits_ties_full_last_page_and_touching_bounds() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);

    // 501 incidents on cam_bulk to verify limit 0 -> 500 and limit 1000 -> 500.
    let mut ops = Vec::with_capacity(501);
    for i in 0..501 {
        let start = i * SEC;
        ops.push(WriteOp::Incident(make_incident(
            Uuid::new_v4(),
            run,
            "cam_bulk",
            "object",
            start,
            Some(start + SEC),
            start,
            start + SEC,
            vec![(1, 1)],
            vec![],
        )));
    }
    store.apply(ops).unwrap();

    let reader = store.reader().unwrap();

    let (page_zero, cursor_zero) = reader
        .incidents(&IncidentQuery {
            cameras: vec!["cam_bulk".to_owned()],
            limit: 0,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page_zero.len(), 500);
    assert!(cursor_zero.is_some());

    let (page_over, cursor_over) = reader
        .incidents(&IncidentQuery {
            cameras: vec!["cam_bulk".to_owned()],
            limit: 1_000,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page_over.len(), 500);
    assert!(cursor_over.is_some());

    let (tail, tail_cursor) = reader
        .incidents(&IncidentQuery {
            cameras: vec!["cam_bulk".to_owned()],
            limit: 500,
            cursor: cursor_over,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(tail.len(), 1);
    assert_eq!(tail_cursor, None);

    // Descending paging across 4 tied incidents with limit 2: exactly full last page has no cursor.
    let t0 = Uuid::new_v4();
    let t1 = Uuid::new_v4();
    let t2 = Uuid::new_v4();
    let t3 = Uuid::new_v4();
    store
        .apply(
            [t0, t1, t2, t3]
                .into_iter()
                .map(|id| {
                    WriteOp::Incident(make_incident(
                        id,
                        run,
                        "cam_ties",
                        "object",
                        10 * SEC,
                        Some(20 * SEC),
                        10 * SEC,
                        20 * SEC,
                        vec![(1, 1)],
                        vec![],
                    ))
                })
                .collect(),
        )
        .unwrap();

    let (desc1, desc_c1) = reader
        .incidents(&IncidentQuery {
            cameras: vec!["cam_ties".to_owned()],
            ascending: false,
            limit: 2,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        desc1.iter().map(|r| r.row.uuid).collect::<Vec<_>>(),
        vec![t3, t2]
    );
    assert!(desc_c1.is_some());

    let (desc2, desc_c2) = reader
        .incidents(&IncidentQuery {
            cameras: vec!["cam_ties".to_owned()],
            ascending: false,
            limit: 2,
            cursor: desc_c1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        desc2.iter().map(|r| r.row.uuid).collect::<Vec<_>>(),
        vec![t1, t0]
    );
    assert_eq!(desc_c2, None);

    // Incidents touching [10s, 20s) only at the endpoints are excluded.
    let ends_at_start = Uuid::new_v4();
    let starts_at_end = Uuid::new_v4();
    store
        .apply(vec![
            WriteOp::Incident(make_incident(
                ends_at_start,
                run,
                "cam_bounds",
                "object",
                0,
                Some(10 * SEC),
                0,
                10 * SEC,
                vec![(1, 1)],
                vec![],
            )),
            WriteOp::Incident(make_incident(
                starts_at_end,
                run,
                "cam_bounds",
                "object",
                20 * SEC,
                Some(30 * SEC),
                20 * SEC,
                30 * SEC,
                vec![(1, 1)],
                vec![],
            )),
        ])
        .unwrap();

    let (touching, _) = reader
        .incidents(&IncidentQuery {
            cameras: vec!["cam_bounds".to_owned()],
            start_us: Some(10 * SEC),
            end_us: Some(20 * SEC),
            ..Default::default()
        })
        .unwrap();
    assert!(touching.is_empty());
}

#[test]
fn camera_tracks_includes_sample_at_end_us_only() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);

    let track_id = Uuid::new_v4();
    let at_start = make_sample(10 * SEC, 1);
    let at_end = make_sample(20 * SEC, 2);
    let past_end = make_sample(20 * SEC + 1, 3);

    store
        .apply(vec![
            WriteOp::Track(make_track(
                track_id,
                run,
                "front",
                10 * SEC,
                20 * SEC + 1,
                None,
                Some(10 * SEC),
            )),
            WriteOp::Samples {
                track: track_id,
                samples: vec![at_start, at_end, past_end],
            },
            WriteOp::Track(make_track(
                track_id,
                run,
                "front",
                10 * SEC,
                20 * SEC + 1,
                Some(20 * SEC + 1),
                Some(10 * SEC),
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();
    let tracks = reader
        .camera_tracks("front", 10 * SEC, 20 * SEC, true)
        .unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].1, vec![at_start, at_end]);
}

#[test]
fn activity_non_positive_resolution_returns_no_buckets() {
    let (_dir, store) = temp_store();
    let reader = store.reader().unwrap();

    for resolution_us in [0, -1] {
        let res = reader
            .activity(&ActivityQuery {
                cameras: vec!["cam_b".to_owned(), "cam_a".to_owned()],
                classes: vec![],
                zones: vec![],
                kinds: vec![],
                start_us: 0,
                end_us: 120 * SEC,
                resolution_us,
                now_us: 120 * SEC,
                area: None,
            })
            .unwrap();
        assert_eq!(
            res,
            vec![
                ("cam_b".to_owned(), Vec::new()),
                ("cam_a".to_owned(), Vec::new()),
            ]
        );
    }
}

#[test]
fn track_with_samples_bounds_chunks_and_handles_edge_cases() {
    let (_dir, mut store) = temp_store();
    let run = live_run(&mut store);

    let track_id = Uuid::new_v4();
    // 1,000 samples spans 4 chunks (256 + 256 + 256 + 232).
    let total = 1_000_usize;
    let step = 100_000_i64;
    let last_us = (total as i64 - 1) * step;
    let samples: Vec<SampleRow> = (0..total)
        .map(|i| make_sample(i as i64 * step, (i % 500) as u16))
        .collect();
    store
        .apply(vec![
            WriteOp::Track(make_track(
                track_id,
                run,
                "front",
                0,
                last_us,
                None,
                Some(0),
            )),
            WriteOp::Samples {
                track: track_id,
                samples: samples.clone(),
            },
            WriteOp::Track(make_track(
                track_id,
                run,
                "front",
                0,
                last_us,
                Some(last_us),
                Some(0),
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();

    // More than limit samples over many chunks: returns the earliest `limit` samples.
    let (rec, got) = reader
        .track_with_samples(track_id, 0, 300)
        .unwrap()
        .expect("track exists");
    assert_eq!(rec.row.uuid, track_id);
    assert_eq!(got.len(), 300);
    assert_eq!(got, samples[..300]);

    // `start_us` inside a chunk (index 100 of chunk 0, spanning into chunk 1).
    let mid_start = 100 * step;
    let (_, got_mid) = reader
        .track_with_samples(track_id, mid_start, 200)
        .unwrap()
        .expect("track exists");
    assert_eq!(got_mid.len(), 200);
    assert_eq!(got_mid, samples[100..300]);

    // `start_us` past `last_us`: returns the track record with no samples.
    let (rec_past, got_past) = reader
        .track_with_samples(track_id, last_us + 1, 100)
        .unwrap()
        .expect("track exists");
    assert_eq!(rec_past.row.uuid, track_id);
    assert!(got_past.is_empty());

    // `limit == 0`: returns the track record with no samples.
    let (_, got_zero) = reader
        .track_with_samples(track_id, 0, 0)
        .unwrap()
        .expect("track exists");
    assert!(got_zero.is_empty());

    // Unknown id: returns None.
    assert!(
        reader
            .track_with_samples(Uuid::new_v4(), 0, 100)
            .unwrap()
            .is_none()
    );

    // Proof that chunks past `limit` are never decoded: corrupt the final chunk (samples 768..1000)
    // in place and verify reading the first 300 samples still succeeds.
    drop(reader);
    drop(store);
    let conn = rusqlite::Connection::open(_dir.path().join("analysis.sqlite")).unwrap();
    let last_chunk_start = 768 * step;
    // Set non-monotonic dt_us on the final chunk so decode_chunk would fail with BadChunk.
    let mut bad_blob = vec![0u8; 232 * 15];
    bad_blob[0..4].copy_from_slice(&100u32.to_le_bytes());
    bad_blob[15..19].copy_from_slice(&50u32.to_le_bytes());
    let updated = conn
        .execute(
            "UPDATE sample_chunks SET data = ?1 WHERE start_us = ?2",
            rusqlite::params![bad_blob, last_chunk_start],
        )
        .unwrap();
    assert_eq!(updated, 1);
    drop(conn);

    let reopened = AnalysisStore::open(
        &_dir.path().join("analysis.sqlite"),
        &_dir.path().join("analysis"),
    )
    .unwrap();
    let reader = reopened.reader().unwrap();
    let (_, bounded) = reader
        .track_with_samples(track_id, 0, 300)
        .unwrap()
        .expect("track exists");
    assert_eq!(bounded, samples[..300]);
    // Reading past into the corrupted chunk fails with BadChunk, proving the corruption is real.
    assert!(matches!(
        reader.track_with_samples(track_id, 0, 1_000),
        Err(StoreError::BadChunk)
    ));
}

/// `camera_samples`: the live runs' samples in a half-open range, oldest first across tracks, never a replay's;
/// every overlapping track with its end; a limit that cuts at a whole time and says where the next read starts.
#[test]
fn camera_samples_reads_live_samples_in_time_order_within_a_limit() {
    let (_dir, mut store) = temp_store();
    let live = live_run(&mut store);
    let replay = replay_run(&mut store);
    let (a, b, parked, ghost) = (
        Uuid::from_u128(1),
        Uuid::from_u128(2),
        Uuid::from_u128(3),
        Uuid::from_u128(4),
    );
    let mut ops = vec![];
    // a: 10.0 s to 12.0 s every 500 ms, ended at 12 s. b: 11.0 s and 11.5 s, still open.
    let a_times: Vec<Us> = (0..5).map(|n| 10 * SEC + n * SEC / 2).collect();
    ops.push(WriteOp::Track(make_track(
        a,
        live,
        "gate",
        10 * SEC,
        12 * SEC,
        None,
        None,
    )));
    ops.push(WriteOp::Samples {
        track: a,
        samples: a_times.iter().map(|&t| make_sample(t, 1)).collect(),
    });
    ops.push(WriteOp::Track(make_track(
        a,
        live,
        "gate",
        10 * SEC,
        12 * SEC,
        Some(12 * SEC),
        None,
    )));
    ops.push(WriteOp::Track(make_track(
        b,
        live,
        "gate",
        11 * SEC,
        11 * SEC + SEC / 2,
        None,
        None,
    )));
    ops.push(WriteOp::Samples {
        track: b,
        samples: vec![make_sample(11 * SEC, 2), make_sample(11 * SEC + SEC / 2, 2)],
    });
    // A parked car stored at 2 s and last sent at 30 s: it overlaps the range with no sample in it.
    ops.push(WriteOp::Track(make_track(
        parked,
        live,
        "gate",
        2 * SEC,
        30 * SEC,
        None,
        None,
    )));
    ops.push(WriteOp::Samples {
        track: parked,
        samples: vec![make_sample(2 * SEC, 3)],
    });
    // A replay's track at the same times is never read.
    ops.push(WriteOp::Track(make_track(
        ghost,
        replay,
        "gate",
        10 * SEC,
        12 * SEC,
        None,
        None,
    )));
    ops.push(WriteOp::Samples {
        track: ghost,
        samples: a_times.iter().map(|&t| make_sample(t, 4)).collect(),
    });
    store.apply(ops).unwrap();
    let reader = store.reader().unwrap();
    let times = |got: &sw_analysis_store::CameraSamples| -> Vec<(Us, u128)> {
        got.samples
            .iter()
            .map(|s| (s.sample.at_us, s.track.as_u128()))
            .collect()
    };

    let all = reader
        .camera_samples("gate", 10 * SEC, 12 * SEC, 100)
        .unwrap();
    assert_eq!(all.through_us, 12 * SEC);
    // Half-open: the sample at 12 s is outside.
    assert_eq!(
        times(&all),
        vec![
            (10 * SEC, 1),
            (10 * SEC + SEC / 2, 1),
            (11 * SEC, 1),
            (11 * SEC, 2),
            (11 * SEC + SEC / 2, 1),
            (11 * SEC + SEC / 2, 2),
        ]
    );
    let mut tracks: Vec<(u128, Option<Us>)> = all
        .tracks
        .iter()
        .map(|t| (t.track.as_u128(), t.end_us))
        .collect();
    tracks.sort();
    assert_eq!(tracks, vec![(1, Some(12 * SEC)), (2, None), (3, None)]);
    assert!(all.samples.iter().all(|s| s.class == 1));

    // A limit of three cuts at 11 s: both samples there are left out together, and the next read starts there.
    let cut = reader
        .camera_samples("gate", 10 * SEC, 12 * SEC, 3)
        .unwrap();
    assert_eq!(cut.through_us, 11 * SEC);
    assert_eq!(times(&cut), vec![(10 * SEC, 1), (10 * SEC + SEC / 2, 1)]);
    let next = reader
        .camera_samples("gate", cut.through_us, 12 * SEC, 3)
        .unwrap();
    assert_eq!(next.through_us, 11 * SEC + SEC / 2);
    assert_eq!(times(&next), vec![(11 * SEC, 1), (11 * SEC, 2)]);

    // More samples at the first time than the limit: the lowest track ids there, and the read moves on.
    let one = reader
        .camera_samples("gate", 11 * SEC, 12 * SEC, 1)
        .unwrap();
    assert_eq!(times(&one), vec![(11 * SEC, 1)]);
    assert_eq!(one.through_us, 11 * SEC + 1);

    // Empty and degenerate ranges.
    let none = reader
        .camera_samples("gate", 12 * SEC, 12 * SEC, 10)
        .unwrap();
    assert!(none.samples.is_empty() && none.tracks.is_empty());
    assert_eq!(none.through_us, 12 * SEC);
    assert!(
        reader
            .camera_samples("gate", 10 * SEC, 12 * SEC, 0)
            .unwrap()
            .samples
            .is_empty()
    );
    assert!(
        reader
            .camera_samples("other", 0, 60 * SEC, 10)
            .unwrap()
            .tracks
            .is_empty()
    );
}

/// A read stops at its span and its cut: a track stored every 10 ms for 12 s (chunks of 256 samples, 2.56 s each).
/// With its chunk past 10 s unreadable, a range of an hour is read only for its first `CAMERA_SAMPLES_SPAN_US`, and
/// says so in `through_us`; with its second chunk unreadable too, a limit of ten cuts at 0.1 s and reads no later chunk.
#[test]
fn camera_samples_reads_no_chunk_past_its_span_or_its_cut() {
    let (dir, mut store) = temp_store();
    let live = live_run(&mut store);
    let id = Uuid::from_u128(7);
    let times: Vec<Us> = (0..1200).map(|n| n * 10_000).collect();
    store
        .apply(vec![
            WriteOp::Track(make_track(id, live, "gate", 0, 11_990_000, None, None)),
            WriteOp::Samples {
                track: id,
                samples: times.iter().map(|&t| make_sample(t, 1)).collect(),
            },
        ])
        .unwrap();
    let db = rusqlite::Connection::open(dir.path().join("analysis.sqlite")).unwrap();
    let starts: Vec<Us> = db
        .prepare("SELECT start_us FROM sample_chunks ORDER BY start_us")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(starts, vec![0, 2_560_000, 5_120_000, 7_680_000, 10_240_000]);
    let spoil = |start: Us| {
        db.execute(
            // Every byte 2: an unknown flag, so the chunk does not decode.
            "UPDATE sample_chunks SET data = unhex(replace(hex(zeroblob(count * 15)), '00', '02'))
             WHERE start_us = ?1",
            [start],
        )
        .unwrap();
    };
    let reader = store.reader().unwrap();
    spoil(10_240_000);
    let span = reader
        .camera_samples("gate", 0, 3600 * SEC, 10_000)
        .unwrap();
    assert_eq!(span.through_us, sw_analysis_store::CAMERA_SAMPLES_SPAN_US);
    assert_eq!(span.samples.len(), 1000);
    assert_eq!(span.samples.last().unwrap().sample.at_us, 9_990_000);
    spoil(2_560_000);
    let cut = reader.camera_samples("gate", 0, 10 * SEC, 10).unwrap();
    assert_eq!(cut.through_us, 100_000);
    assert_eq!(cut.samples.len(), 10);
}

/// A chunk that straddles both ends of the range gives only its samples inside it; and a track read later (candidates
/// come in `last_us` order) whose samples are earlier evicts what an earlier track left in the heap.
#[test]
fn camera_samples_takes_straddling_chunks_and_evicts_later_samples() {
    let (_dir, mut store) = temp_store();
    let live = live_run(&mut store);
    let (straddle, late, early) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
    let every =
        |from: Us, n: i64, step: Us| -> Vec<Us> { (0..n).map(|i| from + i * step).collect() };
    // One chunk of 250 samples every 100 ms from 0 to 24.9 s, on its own camera.
    let ops = |id: Uuid, camera: &str, times: &[Us], last: Us| {
        vec![
            WriteOp::Track(make_track(id, live, camera, times[0], last, None, None)),
            WriteOp::Samples {
                track: id,
                samples: times.iter().map(|&t| make_sample(t, 1)).collect(),
            },
        ]
    };
    let mut all = ops(straddle, "wide", &every(0, 250, 100_000), 24_900_000);
    // On "gate": `late` (5.0 to 5.9 s, last seen at 5.9 s, read first) and `early` (1.0 to 1.9 s, still seen at 30 s).
    all.extend(ops(late, "gate", &every(5 * SEC, 10, 100_000), 5_900_000));
    all.extend(ops(early, "gate", &every(SEC, 10, 100_000), 30 * SEC));
    store.apply(all).unwrap();
    let reader = store.reader().unwrap();
    let wide = reader
        .camera_samples("wide", 10 * SEC, 20 * SEC, 1000)
        .unwrap();
    let times: Vec<Us> = wide.samples.iter().map(|s| s.sample.at_us).collect();
    assert_eq!(times, every(10 * SEC, 100, 100_000));
    assert_eq!(wide.through_us, 20 * SEC);
    let gate = reader.camera_samples("gate", 0, 10 * SEC, 5).unwrap();
    let got: Vec<(Us, u128)> = gate
        .samples
        .iter()
        .map(|s| (s.sample.at_us, s.track.as_u128()))
        .collect();
    assert_eq!(
        got,
        every(SEC, 5, 100_000)
            .into_iter()
            .map(|t| (t, 3))
            .collect::<Vec<_>>()
    );
    assert_eq!(gate.through_us, 1_500_000);
}

#[test]
fn replay_options_stored_on_run_and_read_back_with_track_counts() {
    let (_dir, mut store) = temp_store();
    let opts = r#"{"source":"main","tiles":2}"#;
    let run = store
        .start_replay_with_options(
            NewRun {
                kind: RunKind::Replay,
                model: "rf-detr@1".to_owned(),
                model_sha256: "hash".to_owned(),
                compute: "gpu".to_owned(),
                label: Some("main-t2".to_owned()),
                started_us: 100 * SEC,
            },
            Some(opts),
        )
        .unwrap();
    let confirmed = Uuid::new_v4();
    let unconfirmed = Uuid::new_v4();
    store
        .apply(vec![
            WriteOp::CameraSettings {
                camera: "front".to_owned(),
                run: run.id,
                from_us: 0,
                settings: "{}".to_owned(),
            },
            WriteOp::Track(make_track(
                confirmed,
                run.id,
                "front",
                SEC,
                5 * SEC,
                None,
                Some(2 * SEC),
            )),
            WriteOp::Samples {
                track: confirmed,
                samples: vec![make_sample(SEC, 1), make_sample(5 * SEC, 2)],
            },
            WriteOp::Track(make_track(
                confirmed,
                run.id,
                "front",
                SEC,
                5 * SEC,
                Some(5 * SEC),
                Some(2 * SEC),
            )),
            WriteOp::Track(make_track(
                unconfirmed,
                run.id,
                "front",
                10 * SEC,
                12 * SEC,
                None,
                None,
            )),
            WriteOp::Samples {
                track: unconfirmed,
                samples: vec![make_sample(10 * SEC, 1)],
            },
            WriteOp::Track(make_track(
                unconfirmed,
                run.id,
                "front",
                10 * SEC,
                12 * SEC,
                Some(12 * SEC),
                None,
            )),
        ])
        .unwrap();

    let reader = store.reader().unwrap();
    let by_id = reader.run(run.id).unwrap().expect("run by id");
    assert_eq!(by_id.row.uuid, run.uuid);
    assert_eq!(by_id.options.as_deref(), Some(opts));
    let by_uuid = reader.run_by_uuid(run.uuid).unwrap().expect("run by uuid");
    assert_eq!(by_uuid, by_id);
    assert_eq!(
        reader
            .run_track_counts(run.id, "front", 0, 60 * SEC)
            .unwrap(),
        (2, 1)
    );
    assert_eq!(
        reader.run_cameras(run.id).unwrap(),
        vec!["front".to_owned()]
    );

    let updated = r#"{"source":"main","tiles":2,"done":true}"#;
    store.set_run_options(run.id, updated).unwrap();
    assert_eq!(
        reader.run(run.id).unwrap().unwrap().options.as_deref(),
        Some(updated)
    );
}
