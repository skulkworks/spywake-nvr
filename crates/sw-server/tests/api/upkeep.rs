//! Analysis retention follows the footage, and a deleted camera's analysis data goes with it (once the
//! catalog no longer holds the camera, that is once its footage has expired), against the analysis test hook and
//! fakecam's streams. Analysis data is written into the server's store while the server is
//! stopped, at times chosen against the footage the server has recorded.
use super::Service;
use super::analysis::{CAMERA_A, CAMERA_B, SEC, add_camera, get, now_us, wait};
use super::setup::Fakecam;
use serde_json::json;
use std::path::Path;
use sw_analysis_store::{
    AnalysisStore, Image, IncidentRow, NewRun, NewSnapshot, RunId, RunKind, TrackRow, WriteOp,
};
use uuid::Uuid;

const CAMERA_C: &str = "00000000-0000-4000-8000-0000000000c3";
/// Never configured and never deleted: no retirement record, so its data is kept.
const CAMERA_D: &str = "00000000-0000-4000-8000-0000000000d4";
/// Deleted while the server was stopped: its retirement record removes its data at the next start, as soon as the
/// catalog drops it (it has no footage).
const CAMERA_E: &str = "00000000-0000-4000-8000-0000000000e5";

fn open_store(data: &Path) -> AnalysisStore {
    AnalysisStore::open(&data.join("analysis.sqlite"), &data.join("analysis")).unwrap()
}

/// A camera with no streams, enabled or not.
fn add_bare_camera(s: &Service, owner: &str, id: &str, enabled: bool) {
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&json!({"name":format!("Bare {id}"),"enabled":enabled,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

/// The camera's earliest footage over both streams, once the server has published its footage entry.
fn footage_floor(s: &Service, owner: &str, camera: &str) -> Option<i64> {
    let snapshot = get(s, owner, "/v0/snapshot?limit=200");
    let entry = snapshot["items"]
        .as_array()?
        .iter()
        .find(|i| i["resource"]["kind"] == "footage" && i["id"] == camera)?;
    let data = &entry["resource"]["data"];
    ["main", "sub"]
        .iter()
        .filter_map(|k| data[k]["earliest_us"].as_i64())
        .min()
}

/// A closed incident of `camera` from `start_us` to `end_us` with one track, a snapshot and a preview picture;
/// returns the incident's and the track's ids.
fn seed(
    store: &mut AnalysisStore,
    run: RunId,
    camera: &str,
    start_us: i64,
    end_us: i64,
) -> (Uuid, Uuid) {
    let (incident, track) = (Uuid::new_v4(), Uuid::new_v4());
    store
        .apply(vec![
            WriteOp::Track(TrackRow {
                uuid: track,
                run,
                camera: camera.to_owned(),
                class: 1,
                start_us,
                last_us: end_us,
                end_us: Some(end_us),
                end_reason: Some("left".to_owned()),
                confirmed_us: Some(start_us),
                moved_us: None,
                counted_us: None,
                stationary_since_us: None,
                max_confidence: 50_000,
                samples: 0,
            }),
            WriteOp::Incident(IncidentRow {
                uuid: incident,
                run,
                camera: camera.to_owned(),
                kind: "object".to_owned(),
                start_us,
                end_us: Some(end_us),
                activity_start_us: start_us,
                activity_end_us: end_us,
                snapshot: None,
                motion_peak: None,
                motion_grid: None,
                detector_ran: None,
                camera_kind: None,
                topic: None,
                end_reason: Some("quiet".to_owned()),
                tracks: vec![track],
                classes: vec![(1, 1)],
                zones: vec![],
                region: None,
                with_person: None,
            }),
        ])
        .unwrap();
    let picture = Image {
        width: 64,
        height: 36,
        bytes: b"picture".to_vec(),
    };
    store
        .append_snapshot(
            NewSnapshot {
                uuid: Uuid::new_v4(),
                incident,
                camera: camera.to_owned(),
                at_us: start_us,
                media_type: "image/webp".to_owned(),
                boxes_json: "[]".to_owned(),
                subject: None,
            },
            vec![picture.clone()],
        )
        .unwrap();
    store
        .append_preview(camera, start_us, picture, "image/webp")
        .unwrap();
    (incident, track)
}

/// Rows of `table` with this uuid, read on a connection of the test's own beside the running server.
fn rows(data: &Path, table: &str, uuid: Uuid) -> i64 {
    rusqlite::Connection::open(data.join("analysis.sqlite"))
        .unwrap()
        .query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE uuid = ?1"),
            [uuid.as_bytes().to_vec()],
            |r| r.get(0),
        )
        .unwrap()
}

/// The age floor the store holds, once a retention pass has stored one.
fn stored_age_floor(data: &Path) -> Option<i64> {
    rusqlite::Connection::open(data.join("analysis.sqlite"))
        .ok()?
        .query_row(
            "SELECT floor_us FROM running_age_floor WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .ok()
}

/// Rows of `table` for `camera`.
fn camera_rows(data: &Path, table: &str, camera: &str) -> i64 {
    rusqlite::Connection::open(data.join("analysis.sqlite"))
        .unwrap()
        .query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE camera = ?1"),
            [camera],
            |r| r.get(0),
        )
        .unwrap()
}

/// A replay run seeded into the store, beside the running server or while it is stopped.
fn seeded_run(store: &mut AnalysisStore, started_us: i64) -> RunId {
    store
        .start_replay(NewRun {
            kind: RunKind::Replay,
            model: "fake@1".to_owned(),
            model_sha256: "1".repeat(64),
            compute: "ane".to_owned(),
            label: Some("seeded".to_owned()),
            started_us,
        })
        .unwrap()
        .id
}

/// Whether every storage location `/v0/status` lists is mounted.
fn all_mounted(s: &Service, owner: &str) -> bool {
    let status = get(s, owner, "/v0/status");
    status["storage"]
        .as_array()
        .is_some_and(|l| !l.is_empty() && l.iter().all(|v| v["mounted"] == true))
}

/// A footage volume that is away while its index still opens is not complete evidence, so
/// retention removes nothing until it is back.
#[test]
fn retention_waits_while_a_footage_volume_is_away_and_its_index_still_reads() {
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_RETENTION_MS", "500"),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    let floor = wait(60, "camera A's footage", || {
        footage_floor(&s, &owner, CAMERA_A)
    });
    let data = s.dir.path().to_owned();
    // The volume goes away; the index beside the data directory still reads.
    let footage = data.join("footage");
    let away = data.join("footage-unplugged");
    std::fs::rename(&footage, &away).unwrap();
    wait(15, "the volume to be reported away", || {
        (!all_mounted(&s, &owner)).then_some(())
    });
    let pruned = {
        let mut store = open_store(&data);
        let run = seeded_run(&mut store, floor - 3_600 * SEC);
        seed(
            &mut store,
            run,
            CAMERA_A,
            floor - 60 * SEC,
            floor - 10 * SEC,
        )
        .0
    };
    // Many retention periods pass: the data before the floor is kept while the volume is away.
    std::thread::sleep(std::time::Duration::from_secs(4));
    assert_eq!(rows(&data, "incidents", pruned), 1, "{}", s.log());
    assert!(s.log().contains("analysis retention waits"), "{}", s.log());
    // The volume is back: a complete read of the footage lets retention remove it.
    std::fs::rename(&away, &footage).unwrap();
    wait(30, "retention once the volume is back", || {
        (rows(&data, "incidents", pruned) == 0).then_some(())
    });
}

/// C and E are removed, E while the server is stopped: their data goes through the
/// analysis sweep.
#[test]
fn retention_follows_the_footage_and_a_deleted_cameras_data_goes_with_it() {
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_RETENTION_MS", "500"),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    // B is disabled and keeps its data; C is deleted later and loses it.
    add_bare_camera(&s, &owner, CAMERA_B, false);
    add_bare_camera(&s, &owner, CAMERA_C, true);
    add_bare_camera(&s, &owner, CAMERA_E, true);
    let floor = wait(60, "camera A's footage", || {
        footage_floor(&s, &owner, CAMERA_A)
    });
    // A retention pass runs before the stop, so the store has an age floor before the data below is seeded. Whether
    // one had run decided the test before: it passed when the stop came first, and failed when a pass
    // had stored a floor from the store's recent contents, ahead of the hour-old incidents below.
    let data = s.dir.path().to_owned();
    wait(30, "a retention pass before the stop", || {
        stored_age_floor(&data)
    });

    s.stop();
    let now = now_us();
    let (pruned, pruned_track, kept, kept_track, b, c, d, e) = {
        let mut store = open_store(&data);
        let run = store
            .start_replay(NewRun {
                kind: RunKind::Replay,
                model: "fake@1".to_owned(),
                model_sha256: "1".repeat(64),
                compute: "ane".to_owned(),
                label: Some("seeded".to_owned()),
                started_us: floor - 3_600 * SEC,
            })
            .unwrap()
            .id;
        // Before A's earliest footage: what the pruned footage described. From inside it to now: kept.
        let (pruned, pruned_track) = seed(
            &mut store,
            run,
            CAMERA_A,
            floor - 60 * SEC,
            floor - 10 * SEC,
        );
        let (kept, kept_track) = seed(&mut store, run, CAMERA_A, floor, now.max(floor + SEC));
        // B, C and D have no footage, so their floor is 31 days back: retention keeps an hour-old incident.
        let (b, _) = seed(
            &mut store,
            run,
            CAMERA_B,
            now - 3_600 * SEC,
            now - 3_500 * SEC,
        );
        let (c, _) = seed(
            &mut store,
            run,
            CAMERA_C,
            now - 3_600 * SEC,
            now - 3_500 * SEC,
        );
        let (d, _) = seed(
            &mut store,
            run,
            CAMERA_D,
            now - 3_600 * SEC,
            now - 3_500 * SEC,
        );
        let (e, _) = seed(
            &mut store,
            run,
            CAMERA_E,
            now - 3_600 * SEC,
            now - 3_500 * SEC,
        );
        store.end_run(run, now).unwrap();
        (pruned, pruned_track, kept, kept_track, b, c, d, e)
    };
    assert!(data.join("analysis/preview").join(CAMERA_D).is_dir());
    // E is removed while the server is stopped: the configuration keeps its removal record.
    s.purge_camera(CAMERA_E);
    let passes = |s: &Service| s.log().matches("analysis retention removed").count();
    let before = passes(&s);
    s.restart(true);

    // Retention runs once the engine has read the footage: A's data before its footage goes, the rest stays. The
    // wait is for the pass to finish (it logs what it removed), not only for A's rows: a pass deletes in turns, and B
    // and C are looked at after A.
    wait(
        30,
        "a retention pass to remove A's data before its footage and finish",
        || {
            (rows(&data, "incidents", pruned) == 0
                && rows(&data, "tracks", pruned_track) == 0
                && passes(&s) > before)
                .then_some(())
        },
    );
    assert_eq!(rows(&data, "incidents", kept), 1);
    assert_eq!(rows(&data, "tracks", kept_track), 1);
    // E was removed while the server was stopped: its data went at the start, rows first and then its directories.
    wait(
        10,
        "the camera deleted while stopped to lose its data and its files",
        || {
            (rows(&data, "incidents", e) == 0
                && !data.join("analysis/preview").join(CAMERA_E).exists()
                && !data.join("analysis/snapshot").join(CAMERA_E).exists())
            .then_some(())
        },
    );
    assert!(!data.join("analysis/preview").join(CAMERA_E).exists());
    assert!(!data.join("analysis/snapshot").join(CAMERA_E).exists());
    // D was never configured and has no retirement record: its data is kept, and the start says so once.
    assert_eq!(rows(&data, "incidents", d), 1);
    assert!(data.join("analysis/preview").join(CAMERA_D).is_dir());
    assert!(data.join("analysis/snapshot").join(CAMERA_D).is_dir());
    let kept_line = format!("analysis data for unknown camera {CAMERA_D} kept");
    assert_eq!(s.log().matches(&kept_line).count(), 1, "{}", s.log());
    assert_eq!(rows(&data, "incidents", b), 1);
    assert_eq!(rows(&data, "incidents", c), 1);

    // C is removed while another writer (a replay, say) holds the store's write lock past the writer's 5 s busy
    // timeout: the purge fails, stays pending and succeeds on a retry once the lock is let go.
    let holder = rusqlite::Connection::open(data.join("analysis.sqlite")).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    super::analysis::remove_versioned(&s, &owner, CAMERA_C);
    // Its catalog entry goes with the removal, and the purge fails on the lock.
    wait(10, "C's catalog entry to go", || {
        retired_in_catalog(&s, &owner, CAMERA_C)
            .is_none()
            .then_some(())
    });
    // It fails as it closes C to the writers, or, once that record is in, as it removes C's data.
    let purge_failed = [
        format!("analysis: closing deleted camera {CAMERA_C} to writers:"),
        format!("analysis: removing deleted camera {CAMERA_C}'s data:"),
    ];
    wait(40, "the purge to fail on the held lock", || {
        let log = s.log();
        purge_failed
            .iter()
            .any(|line| log.contains(line))
            .then_some(())
    });
    assert_eq!(rows(&data, "incidents", c), 1);
    holder.execute_batch("ROLLBACK").unwrap();
    drop(holder);
    // B, disabled, keeps its data; C's rows go, then its pack directories.
    wait(30, "the deleted camera's data to go", || {
        (rows(&data, "incidents", c) == 0 && !data.join("analysis/preview").join(CAMERA_C).exists())
            .then_some(())
    });
    for table in [
        "incidents",
        "tracks",
        "packs",
        "previews",
        "camera_settings",
    ] {
        assert_eq!(camera_rows(&data, table, CAMERA_C), 0, "{table}");
    }
    assert!(!data.join("analysis/snapshot").join(CAMERA_C).exists());
    assert_eq!(rows(&data, "incidents", b), 1);
    assert!(camera_rows(&data, "tracks", CAMERA_B) > 0);
    assert!(data.join("analysis/snapshot").join(CAMERA_B).is_dir());
    assert_eq!(rows(&data, "incidents", kept), 1);
    // The configuration changed again: D is still kept, and not logged a second time.
    assert_eq!(rows(&data, "incidents", d), 1);
    assert_eq!(s.log().matches(&kept_line).count(), 1, "{}", s.log());

    // A crash after the rows were committed and before the files went leaves a pack no row names: the startup sweep
    // removes it.
    s.stop();
    let leftover = data
        .join("analysis/preview")
        .join(CAMERA_C)
        .join("2026-01-01/00.pack");
    std::fs::create_dir_all(leftover.parent().unwrap()).unwrap();
    std::fs::write(&leftover, b"left by a crash").unwrap();
    s.restart(true);
    wait(20, "the startup sweep", || {
        (!leftover.exists()).then_some(())
    });
    assert_eq!(rows(&data, "incidents", b), 1);
    assert_eq!(rows(&data, "incidents", kept), 1);
    assert_eq!(rows(&data, "incidents", d), 1);
}

/// One stream kind's recordings under the footage directory, oldest first by name.
fn segments(footage: &Path, kind: &str) -> Vec<std::path::PathBuf> {
    let mut found = vec![];
    for camera in std::fs::read_dir(footage).unwrap().flatten() {
        let main = camera.path().join(kind);
        let Ok(days) = std::fs::read_dir(&main) else {
            continue;
        };
        for day in days.flatten() {
            for file in std::fs::read_dir(day.path())
                .into_iter()
                .flatten()
                .flatten()
            {
                if file.path().extension().is_some_and(|x| x == "mp4") {
                    found.push(file.path());
                }
            }
        }
    }
    found.sort();
    found
}

/// An index rebuilt while the main stream's directory cannot be read (permission denied) is not
/// complete evidence. Its older footage, which the sub stream's newer footage does not cover, becomes readable later;
/// retention waits meanwhile and never removes the analysis of that older footage. (Main records only incidents here,
/// so its older footage is a copy of a sub recording under an older time.)
///
/// (The other half, a camera deleted with its footage kept and that footage unreadable, is gone: a
/// removed camera's data no longer waits for its footage, and a removal waits for a location being checked instead,
/// in `removal::a_location_away_keeps_a_removal_waiting_and_its_entry_follows_the_real_state_across_a_restart`.)
#[test]
fn retention_waits_for_footage_a_rebuilt_index_could_not_read_yet() {
    use std::os::unix::fs::PermissionsExt;
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_RETENTION_MS", "500"),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    let floor = wait(60, "camera A's footage", || {
        footage_floor(&s, &owner, CAMERA_A)
    });
    wait(30, "a sub recording", || {
        (!segments(&s.dir.path().join("footage"), "sub").is_empty()).then_some(())
    });
    std::thread::sleep(std::time::Duration::from_secs(3));
    s.stop();
    let data = s.dir.path().to_owned();
    // Older main footage of A, ten minutes before anything recorded.
    let first = segments_of(&data.join("footage").join(CAMERA_A), "sub").remove(0);
    let name = first.file_name().unwrap().to_str().unwrap().to_owned();
    let (wall, rest) = name.split_once('_').unwrap();
    let older_us = wall.parse::<i64>().unwrap() - 600 * SEC;
    let day = first.parent().unwrap();
    let main = day.parent().unwrap().parent().unwrap().join("main");
    let older_day = main.join(day.file_name().unwrap());
    std::fs::create_dir_all(&older_day).unwrap();
    std::fs::copy(&first, older_day.join(format!("{older_us}_{rest}"))).unwrap();
    // The index is rebuilt at the next start, while the main stream's directory cannot be read.
    for file in ["index.db", "index.db-wal", "index.db-shm"] {
        let _ = std::fs::remove_file(data.join(file));
    }
    std::fs::set_permissions(&main, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Analysis of the older footage: after it, before anything the sub stream recorded.
    let older = {
        let mut store = open_store(&data);
        let run = seeded_run(&mut store, older_us - 3_600 * SEC);
        seed(
            &mut store,
            run,
            CAMERA_A,
            older_us + 60 * SEC,
            floor.min(older_us + 600 * SEC) - 30 * SEC,
        )
        .0
    };
    s.restart(true);
    std::thread::sleep(std::time::Duration::from_secs(6));
    let readable = || std::fs::set_permissions(&main, std::fs::Permissions::from_mode(0o755));
    if rows(&data, "incidents", older) != 1 {
        readable().unwrap();
        panic!(
            "retention removed the analysis of unread footage: {}",
            s.log()
        );
    }
    assert!(s.log().contains("analysis retention waits"), "{}", s.log());
    // Readable again: the archive's next check (once a minute) indexes the older footage, and retention keeps its
    // analysis.
    readable().unwrap();
    // The archive checks once a minute and then reads the footage, which takes longer on a busy machine: the wait is a
    // ceiling for a check that never comes, so it holds the cadence several times over.
    wait(300, "the older footage in the index", || {
        footage_floor(&s, &owner, CAMERA_A)
            .is_some_and(|f| f <= older_us)
            .then_some(())
    });
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert_eq!(rows(&data, "incidents", older), 1, "{}", s.log());
}

/// Whether the catalog holds `camera` retired (`Some(true)`), in service (`Some(false)`), or not at all.
fn retired_in_catalog(s: &Service, owner: &str, camera: &str) -> Option<bool> {
    get(s, owner, "/v0/snapshot?limit=200")["items"]
        .as_array()?
        .iter()
        .find(|i| i["resource"]["kind"] == "catalog" && i["id"] == camera)
        .map(|i| i["resource"]["data"]["retired"] == true)
}

/// One camera's recordings of one stream kind, oldest first by name.
fn segments_of(camera: &Path, kind: &str) -> Vec<std::path::PathBuf> {
    let mut found = vec![];
    for day in std::fs::read_dir(camera.join(kind))
        .into_iter()
        .flatten()
        .flatten()
    {
        for file in std::fs::read_dir(day.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            if file.path().extension().is_some_and(|x| x == "mp4") {
                found.push(file.path());
            }
        }
    }
    found.sort();
    found
}

/// With live analysis off, the purge and the retention turns open the store themselves. One that
/// cannot be opened (here, marked as written by a newer version) keeps both pending, and they are tried again on their
/// wait once it opens: the removed camera's data goes, and so does A's from before its footage.
#[test]
fn a_store_that_cannot_be_opened_keeps_the_purge_and_retention_pending() {
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_RETENTION_MS", "500"),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    add_bare_camera(&s, &owner, CAMERA_C, true);
    // Analysis off for both cameras, from a start: the runtime never runs, so each task opens the store itself.
    for camera in [CAMERA_A, CAMERA_C] {
        super::analysis::put_versioned(
            &s,
            &owner,
            &format!("/v0/cameras/{camera}/analysis"),
            &json!({"enabled": false}),
        );
    }
    let started = |s: &Service| s.log().matches("analysis runs with model").count();
    let before = started(&s);
    s.restart(true);
    let floor = wait(60, "camera A's footage", || {
        footage_floor(&s, &owner, CAMERA_A)
    });
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(started(&s), before, "{}", s.log());
    let data = s.dir.path().to_owned();
    // A store opened before it is marked as too new keeps writing: the seeds go in through it.
    let mut store = open_store(&data);
    let version = |v: i64| {
        rusqlite::Connection::open(data.join("analysis.sqlite"))
            .unwrap()
            .execute("UPDATE meta SET schema_version = ?1", [v])
            .unwrap();
    };
    let current: i64 = rusqlite::Connection::open(data.join("analysis.sqlite"))
        .unwrap()
        .query_row("SELECT schema_version FROM meta", [], |r| r.get(0))
        .unwrap();
    version(current + 1);
    let run = seeded_run(&mut store, floor - 3_600 * SEC);
    let (pruned, _) = seed(
        &mut store,
        run,
        CAMERA_A,
        floor - 60 * SEC,
        floor - 10 * SEC,
    );
    let now = now_us();
    let (c, _) = seed(
        &mut store,
        run,
        CAMERA_C,
        now - 3_600 * SEC,
        now - 3_500 * SEC,
    );
    drop(store);
    super::analysis::remove_versioned(&s, &owner, CAMERA_C);
    // Its catalog entry goes with the removal. A sweep that started after that is a purge:
    // each failed sweep is tried again no sooner than 5 s later, so of the failures logged after the entry was seen
    // gone, the second comes from a sweep that read the configuration after the engine's wake.
    wait(10, "C's catalog entry to go", || {
        retired_in_catalog(&s, &owner, CAMERA_C)
            .is_none()
            .then_some(())
    });
    let failures = |s: &Service| {
        s.log()
            .matches("removing a deleted camera's data is tried again")
            .count()
    };
    let before = failures(&s);
    wait(
        60,
        "a purge and a retention turn to find the store closed",
        || {
            (failures(&s) >= before + 2
                && s.log()
                    .contains("analysis retention could not reach the store"))
            .then_some(())
        },
    );
    assert_eq!(rows(&data, "incidents", c), 1);
    assert_eq!(rows(&data, "incidents", pruned), 1);
    version(current);
    wait(60, "the purge and retention once the store opens", || {
        (rows(&data, "incidents", c) == 0 && rows(&data, "incidents", pruned) == 0).then_some(())
    });
    s.stop();
}

/// Preview packs left open at shutdown, and a restart with analysis off on every camera, so the
/// outputs' writer (which seals packs as their hours end) never starts. Upkeep seals what is past its seal grace
/// itself, so a cap lowered through the API removes it, and an event's snapshot still reads. The open pack is of
/// camera D, never configured, from two hours ago, so only the cap can remove it (D has no footage floor); it is made
/// large by growing its file sparsely to 1.5 GB with a picture row at the end, which the start-up pack check records
/// as its size.
#[test]
fn with_analysis_off_everywhere_upkeep_seals_expired_packs_and_keeps_a_lowered_cap() {
    const BIG: i64 = 1_500_000_000;
    let cam = Fakecam::start(&[]);
    let mut s = Service::with_env(&[
        ("SW_TEST_ANALYSIS", "1"),
        ("SW_TEST_ANALYSIS_RETENTION_MS", "500"),
    ]);
    let (_, owner) = s.owner();
    add_camera(&s, &owner, &cam, 1, CAMERA_A);
    let floor = wait(60, "camera A's footage", || {
        footage_floor(&s, &owner, CAMERA_A)
    });
    // Analysis off on the only camera: after the restart nothing analyses, and the writer does not start.
    super::analysis::put_versioned(
        &s,
        &owner,
        &format!("/v0/cameras/{CAMERA_A}/analysis"),
        &json!({"enabled": false}),
    );
    let data = s.dir.path().to_owned();
    s.stop();
    let now = now_us();
    let (incident, pack) = {
        let mut store = open_store(&data);
        let run = seeded_run(&mut store, floor);
        let (incident, _) = seed(&mut store, run, CAMERA_A, floor + SEC, floor + 2 * SEC);
        store.end_run(run, now).unwrap();
        // D's stills of two hours ago, in a pack nothing has sealed.
        for at in [now - 7_200 * SEC, now - 7_190 * SEC] {
            store
                .append_preview(
                    CAMERA_D,
                    at,
                    Image {
                        width: 64,
                        height: 36,
                        bytes: vec![7; 1_000],
                    },
                    "image/webp",
                )
                .unwrap();
        }
        (incident, now - 7_180 * SEC)
    };
    let db = rusqlite::Connection::open(data.join("analysis.sqlite")).unwrap();
    let (big, path): (i64, String) = db
        .query_row(
            "SELECT id, path FROM packs WHERE kind = 'preview' AND camera = ?1 AND sealed = 0",
            [CAMERA_D],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(data.join("analysis").join(&path))
        .unwrap()
        .set_len(u64::try_from(BIG).unwrap())
        .unwrap();
    db.execute(
        "INSERT INTO previews(camera, at_us, pack, offset, length, width, height, media_type)
         VALUES (?1, ?2, ?3, ?4, 1000, 64, 36, 'image/webp')",
        rusqlite::params![CAMERA_D, pack, big, BIG - 1000],
    )
    .unwrap();
    let snapshot: Vec<u8> = db
        .query_row(
            "SELECT s.uuid FROM snapshots s JOIN incidents i ON s.incident = i.id WHERE i.uuid = ?1",
            [incident.as_bytes().to_vec()],
            |r| r.get(0),
        )
        .unwrap();
    let snapshot = Uuid::from_slice(&snapshot).unwrap();
    drop(db);
    s.restart(true);

    let packs = || -> (i64, i64) {
        rusqlite::Connection::open(data.join("analysis.sqlite"))
            .unwrap()
            .query_row(
                "SELECT COALESCE(SUM(bytes), 0), COALESCE(SUM(sealed), 0) FROM packs
                 WHERE kind = 'preview' AND camera = ?1",
                [CAMERA_D],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    };
    // Under the default cap the pack is sealed and kept: 1.5 GB is under 20 GB.
    wait(30, "upkeep to seal D's expired pack", || {
        (packs() == (BIG, 1)).then_some(())
    });
    // The cap lowered to its least through the API, with the opt-in: the next pass removes the pack.
    let current = s.request("GET", "/v0/analysis", &[("Authorization", &owner)], None);
    assert_eq!(current.status, 200, "{}", current.json);
    let tag = current.header("ETag").unwrap().to_owned();
    let mut body = current.json["value"].clone();
    body.as_object_mut().unwrap().remove("models");
    body["preview_max_bytes"] = json!(1_000_000_000u64);
    let r = s.request(
        "PUT",
        "/v0/analysis?fields=preview",
        &[("Authorization", &owner), ("If-Match", &tag)],
        Some(&body),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    wait(
        30,
        "upkeep to keep the stills under the lowered cap",
        || (packs().0 <= 1_000_000_000).then_some(()),
    );
    let total: i64 = rusqlite::Connection::open(data.join("analysis.sqlite"))
        .unwrap()
        .query_row(
            "SELECT COALESCE(SUM(bytes), 0) FROM packs WHERE kind = 'preview'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(total <= 1_000_000_000, "{total}");
    assert!(
        !s.log().contains("sealing image packs failed"),
        "{}",
        s.log()
    );
    // The event's snapshot is in its own pack, which the stills cap never touches.
    let r = s.request(
        "GET",
        &format!("/v0/snapshots/{snapshot}"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
}
