//! What a day is worked out again from: `counted_us`, restarts as breaks, and the settings in force.

use sw_analysis_store::{
    AnalysisStore, IncidentRow, NewRun, RunId, RunKind, SampleRow, TrackRow, WriteOp,
};
use uuid::Uuid;

const SEC: i64 = 1_000_000;

fn track(run: RunId, start_us: i64, last_us: i64, counted_us: Option<i64>) -> TrackRow {
    TrackRow {
        uuid: Uuid::new_v4(),
        run,
        camera: "front".into(),
        class: 1,
        start_us,
        last_us,
        end_us: None,
        end_reason: None,
        confirmed_us: Some(start_us),
        moved_us: Some(start_us),
        counted_us,
        stationary_since_us: None,
        max_confidence: 40_000,
        samples: 0,
    }
}

fn event(run: RunId, track: &TrackRow) -> IncidentRow {
    IncidentRow {
        uuid: Uuid::new_v4(),
        run,
        camera: "front".into(),
        kind: "object".into(),
        start_us: track.start_us - 5 * SEC,
        end_us: None,
        activity_start_us: track.start_us,
        activity_end_us: track.last_us,
        snapshot: None,
        motion_peak: None,
        motion_grid: None,
        detector_ran: Some(true),
        camera_kind: None,
        topic: None,
        end_reason: None,
        tracks: vec![track.uuid],
        classes: vec![(1, 1)],
        zones: vec![],
        region: None,
        with_person: None,
    }
}

/// A server that stopped in the middle of an event: the day has the moment its track began to count, the break after
/// which nothing goes on, when the server was away, and the settings of the day but not the ones before them.
#[test]
fn a_day_has_when_tracks_began_to_count_its_breaks_and_its_settings() {
    let dir = tempfile::tempdir().unwrap();
    let (db, images) = (dir.path().join("a.sqlite"), dir.path().join("images"));
    let mut store = AnalysisStore::open(&db, &images).unwrap();
    let run = store
        .live_run(NewRun {
            kind: RunKind::Live,
            model: "m@1".into(),
            model_sha256: "0".repeat(64),
            compute: "ane".into(),
            label: None,
            started_us: 0,
        })
        .unwrap()
        .id;
    let settings = |from_us, settings: &str| WriteOp::CameraSettings {
        camera: "front".into(),
        run,
        from_us,
        settings: settings.into(),
    };
    let seen = track(run, 100 * SEC, 103 * SEC, Some(101 * SEC));
    let samples = (100..=103)
        .map(|s| {
            let rect = sw_geom::Rect::new(0.1, 0.1, 0.1, 0.1).unwrap();
            SampleRow::from_box(s * SEC, rect, 0.6, true, false)
        })
        .collect();
    store
        .apply(vec![
            settings(SEC, "old"),
            settings(2 * SEC, "in force"),
            settings(102 * SEC, "changed"),
            WriteOp::Track(seen.clone()),
            WriteOp::Samples {
                track: seen.uuid,
                samples,
            },
            WriteOp::Incident(event(run, &seen)),
        ])
        .unwrap();
    drop(store);

    let mut store = AnalysisStore::open(&db, &images).unwrap();
    store.recover(&|_| 10 * SEC).unwrap();
    store.note_start(110 * SEC).unwrap();

    let day = store
        .reader()
        .unwrap()
        .day("front", 50 * SEC, 200 * SEC)
        .unwrap();
    assert_eq!(day.tracks.len(), 1);
    assert_eq!(day.tracks[0].0.row.counted_us, Some(101 * SEC));
    assert_eq!(day.tracks[0].1.len(), 4);
    assert_eq!(day.incidents.len(), 1);
    assert_eq!(day.breaks, [103 * SEC + 1, 110 * SEC]);
    assert_eq!(day.restarts[0].last_us, Some(103 * SEC));
    let rows: Vec<&str> = day.settings.iter().map(|s| s.settings.as_str()).collect();
    assert_eq!(rows, ["in force", "changed"]);

    // A day it was off from before to after, and the one it stopped in: the start that ended it is known in both.
    store.note_start(900 * SEC).unwrap();
    store.note_start(950 * SEC).unwrap();
    let reader = store.reader().unwrap();
    for from in [300 * SEC, 50 * SEC] {
        let day = reader.day("front", from, from + 200 * SEC).unwrap();
        let off = day.restarts.last().unwrap();
        assert_eq!((off.last_us, off.started_us), (Some(103 * SEC), 900 * SEC));
        assert!(!day.breaks.contains(&(900 * SEC)));
    }
}
