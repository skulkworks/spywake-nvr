use super::*;
use bytes::Bytes;
use std::{
    io::{Read, Seek, SeekFrom},
    time::Instant,
};
use sw_media::{Codec, StreamKind};
/// A location that is not deleted, for the footage calls made directly.
static LIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn setup(dir: &Path) -> Config {
    let volume = Some(initialize(dir).unwrap());
    Config {
        root: dir.into(),
        volume,
        index: dir.join("index.db"),
        quota_bytes: None,
        segment_seconds: 2,
        retention: Default::default(),
        removing: Default::default(),
    }
}
pub(super) fn unit(seq: u64, key: bool, p: Arc<Parameters>) -> AccessUnit {
    AccessUnit {
        parameters: p,
        key,
        wall_us: 1_000_000 + seq as i64 * 50_000,
        arrival_us: 1_000_000 + seq as i64 * 50_000,
        camera_tick: seq as i64 * 4500,
        sequence: seq + 1,
        nominal_ticks: 4500,
        data: Bytes::copy_from_slice(&seq.to_be_bytes()),
    }
}
pub(super) fn params() -> Arc<Parameters> {
    let fixture = include_bytes!("../tests/synthetic-avc.init");
    let pos = fixture.windows(4).rposition(|b| b == b"avc1").unwrap() - 4;
    let length = u32::from_be_bytes(fixture[pos..pos + 4].try_into().unwrap()) as usize;
    Arc::new(Parameters {
        codec: Codec::H264,
        width: 640,
        height: 360,
        sample_entry: Bytes::from_static(&fixture[pos..pos + length]),
    })
}
pub(super) fn wait(mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(1));
    }
}
fn exported(path: &Path) -> Vec<u64> {
    let mut f = File::open(path).unwrap();
    let mut offsets = vec![];
    mp4::scan(&mut f, |off, _, _| offsets.push(off)).unwrap();
    offsets
        .into_iter()
        .map(|off| {
            let mut b = [0; 8];
            f.seek(SeekFrom::Start(off)).unwrap();
            f.read_exact(&mut b).unwrap();
            u64::from_be_bytes(b)
        })
        .collect()
}
#[test]
fn irregular_gop_export_spans_committed_uncommitted_and_buffered_frames() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Archive::open(setup(dir.path())).unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = a.writer(&key, false).unwrap();
    let p = params();
    for seq in 0..=600 {
        w.push(unit(seq, seq == 0, p.clone())).unwrap();
    }
    wait(|| {
        a.coverage(&key, 0, i64::MAX)
            .unwrap()
            .last()
            .is_some_and(|r| r.1 >= 31_050_000)
    });
    let root = a.cfg.root.clone();
    assert_eq!(
        a.keyframe_before(&key, 30_999_999).unwrap(),
        Some(1_000_000)
    );
    // Capture the slow GOP across a real WAL boundary without sleeping ten seconds.
    a.core.lock().unwrap().commit_for_test().unwrap();
    for seq in 601..=630 {
        w.push(unit(seq, seq == 605, p.clone())).unwrap();
    }
    wait(|| {
        a.coverage(&key, 0, i64::MAX)
            .unwrap()
            .last()
            .is_some_and(|r| r.1 >= 32_550_000)
    });
    let destination = root.join("range.mp4");
    a.export(&key, 30_999_999, 32_500_000, &destination)
        .unwrap();
    assert_eq!(exported(&destination), (0..630).collect::<Vec<_>>());
    assert!(
        a.export(&key, 32_201_000, 32_500_000, &destination)
            .is_err()
    );
    let tail = root.join("tail.mp4");
    a.export(&key, 32_201_000, 32_500_000, &tail).unwrap();
    assert_eq!(exported(&tail), (605..630).collect::<Vec<_>>());
    a.shutdown().unwrap();
}

#[test]
fn pressure_evicts_old_main_then_sub_then_incidents_and_protects_recent_hour() {
    use rusqlite::params;
    let dir = tempfile::tempdir().unwrap();
    let mut config = setup(dir.path());
    config.quota_bytes = Some(1);
    let db = index::open(&config.index).unwrap();
    // The host is decades ahead of these streams. Each stream still owns its latest hour.
    let now = 20 * 86_400_000_000i64;
    for (name, delta, incident) in [
        ("a/main", 3, false),
        ("b/sub", 7, false),
        ("c/main", 20, true),
        ("d/main", 0, false),
        ("a/main", 0, false),
        ("b/sub", 0, false),
        ("c/main", 0, true),
    ] {
        let wall = now - delta * 3_600_000_000;
        let file = format!("{name}/1970-01-01/{wall}_0.mp4");
        let path = dir.path().join(&file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, [0; 64]).unwrap();
        db.execute("INSERT INTO segments(stream,path,bytes,wall,rtp,end_us,clean,incident) VALUES(?,?,64,?,0,?,1,?)",params![name,file,wall,wall+1,incident]).unwrap();
    }
    db.execute_batch("CREATE TABLE removed(stream); CREATE TRIGGER removed_order AFTER DELETE ON segments BEGIN INSERT INTO removed VALUES(old.stream);END;").unwrap();
    drop(db);
    let core = Mutex::new(store::Store::open(Arc::new(config.clone())).unwrap());
    store::maintain(&core).unwrap();
    core.into_inner().unwrap().finish().unwrap();
    let db = index::reader(&config.index).unwrap();
    let values = db
        .prepare("SELECT stream FROM removed ORDER BY rowid")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(values, ["a/main", "b/sub", "c/main"]);
    assert_eq!(
        db.query_row("SELECT count(*) FROM segments", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        4
    );
}

// Test-only gates run on the actual append worker. The release binary has no fault switches.
pub(super) fn append_fault(
    path: &Path,
    seq: u32,
    file: &mut &File,
    header: &[u8],
    first: &[u8],
) -> std::io::Result<()> {
    use std::io::Write;
    let Some(root) = path.ancestors().nth(4) else {
        return Ok(());
    };
    if seq == 2 && root.join("panic-worker").is_file() {
        panic!("fixture worker panic");
    }
    if seq == 2 && root.join("fail-maintenance").is_file() {
        return Err(std::io::Error::other("fixture I/O error"));
    }
    if seq == 2 && path.starts_with(root.join("slow/main")) && root.join("stall").is_file() {
        fs::write(root.join("blocked"), [])?;
        thread::sleep(Duration::from_secs(2));
        wait(|| root.join("peer-finished").is_file());
        fs::write(root.join("released"), [])?;
    }
    if seq == 2 && root.join("crash-armed").is_file() {
        file.write_all(header)?;
        file.write_all(first)?;
        fs::write(root.join("partial-mdat"), [])?;
        loop {
            thread::park();
        }
    }
    Ok(())
}
#[test]
fn independent_append_while_peer_disk_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Archive::open(setup(dir.path())).unwrap();
    measure_peer(&mut a, dir.path());
    a.shutdown().unwrap();
}

fn measure_peer(a: &mut Archive, root: &Path) -> f64 {
    let p = params();
    let writer = |a: &mut Archive, id: &str| {
        a.writer(&StreamKey::new(id, StreamKind::Main).unwrap(), false)
            .unwrap()
    };
    let slow = writer(a, "slow");
    let fast = writer(a, "fast");
    for seq in 0..=20 {
        slow.push(unit(seq, seq == 0, p.clone())).unwrap();
        fast.push(unit(seq, seq == 0, p.clone())).unwrap();
    }
    let fast_path = root.join("fast/main/1970-01-01/1000000_0~s1.mp4");
    wait(|| {
        a.keyframe_before(
            &StreamKey::new("fast", StreamKind::Main).unwrap(),
            3_000_000,
        )
        .unwrap()
        .is_some()
            && fast_path.metadata().is_ok_and(|m| m.len() > 700)
    });
    fs::write(root.join("stall"), []).unwrap();
    slow.push(unit(21, false, p.clone())).unwrap();
    wait(|| root.join("blocked").is_file());
    let before = fast_path.metadata().unwrap().len();
    let start = Instant::now();
    fast.push(unit(21, false, p)).unwrap();
    while fast_path.metadata().unwrap().len() == before {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::yield_now();
    }
    let ms = start.elapsed().as_secs_f64() * 1000.;
    assert!(!root.join("released").exists());
    println!("peer_append_ms={ms:.3}");
    fs::write(root.join("peer-finished"), []).unwrap();
    ms
}
/// An index commit that fails while another stream's append is held inside the gate (as a drive
/// that does not answer holds it) waits for nothing under the coordinator. Status, a configuration change and the
/// bounded shutdown all return within their bounds; once the append answers, the archive shuts down.
#[test]
fn a_failed_index_commit_does_not_wait_for_an_append_held_on_the_drive() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let mut a = Archive::open(setup(&root)).unwrap();
    wait(|| !a.status().unwrap().remount_check);
    let p = params();
    let slow = a
        .writer(&StreamKey::new("slow", StreamKind::Main).unwrap(), false)
        .unwrap();
    let fast_key = StreamKey::new("fast", StreamKind::Main).unwrap();
    let fast = a.writer(&fast_key, false).unwrap();
    for seq in 0..=20 {
        slow.push(unit(seq, seq == 0, p.clone())).unwrap();
    }
    fs::write(root.join("stall"), []).unwrap();
    slow.push(unit(21, false, p.clone())).unwrap();
    wait(|| root.join("blocked").is_file());
    // Every index commit from now on fails, the first as the fast stream's writer closes.
    a.core
        .lock()
        .unwrap()
        .db_for_test()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_commit BEFORE INSERT ON runs BEGIN SELECT RAISE(FAIL,'fixture'); END",
        )
        .unwrap();
    recorded_segment(&fast, 86_400_000_000, &p);
    let _ = a.close_writer_within(&fast_key, Duration::from_secs(2));
    let started = Instant::now();
    let failed = loop {
        if a.core.try_lock().is_ok_and(|c| c.rolled_back_for_test()) {
            break true;
        }
        if started.elapsed() > Duration::from_secs(5) {
            break false;
        }
        thread::sleep(Duration::from_millis(50));
    };
    if !failed {
        fs::write(root.join("peer-finished"), []).unwrap();
        panic!("the failed commit held the coordinator while the append was held");
    }
    let (sent, answers) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let t = Instant::now();
        a.status().unwrap();
        let status = t.elapsed();
        let t = Instant::now();
        a.set_quota_bytes(Some(1 << 40)).unwrap();
        let configured = t.elapsed();
        let t = Instant::now();
        let stopped = a.shutdown_within(Duration::from_millis(500)).unwrap();
        sent.send((status, configured, stopped, t.elapsed(), a))
            .unwrap();
    });
    let answered = answers.recv_timeout(Duration::from_secs(15));
    fs::write(root.join("peer-finished"), []).unwrap();
    let (status, configured, stopped, stopping, mut a) =
        answered.expect("the archive waited on the held append");
    assert!(status < Duration::from_secs(1), "status took {status:?}");
    assert!(
        configured < Duration::from_secs(1),
        "the configuration took {configured:?}"
    );
    assert!(!stopped, "the held append had not ended");
    assert!(
        stopping < Duration::from_secs(2),
        "the bounded shutdown took {stopping:?}"
    );
    let started = Instant::now();
    while matches!(a.shutdown_within(Duration::from_millis(100)), Ok(false)) {
        assert!(started.elapsed() < Duration::from_secs(30));
    }
}

#[test]
fn kill_inside_mdat_and_recover() {
    const CHILD: &str = "SW_TEST_TORN_FRAGMENT";
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    if let Some(root) = std::env::var_os(CHILD) {
        let mut a = Archive::open(setup(Path::new(&root))).unwrap();
        let w = a.writer(&key, false).unwrap();
        let p = params();
        for seq in 0..=40 {
            w.push(unit(seq, seq == 0, p.clone())).unwrap();
        }
        loop {
            thread::park();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("crash-armed"), []).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::kill_inside_mdat_and_recover"])
        .env(CHILD, dir.path())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !dir.path().join("partial-mdat").exists() && start.elapsed() < Duration::from_secs(10) {
        thread::sleep(Duration::from_millis(1));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(dir.path().join("partial-mdat").is_file());
    let path = dir.path().join("gate/main/1970-01-01/1000000_0~s1.mp4");
    let torn = path.metadata().unwrap().len();
    let mut a = Archive::open(setup(dir.path())).unwrap();
    wait(|| {
        path.metadata().unwrap().len() < torn
            && a.keyframe_before(&key, i64::MAX).unwrap().is_some()
    });
    a.shutdown().unwrap();
    assert_eq!(exported(&path), [0]);
    let db = index::reader(&a.cfg.index).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM frames", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        1
    );
}

#[test]
fn age_and_byte_limits_only_prune_the_stream_that_exceeded_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = setup(dir.path());
    cfg.retention.insert(
        "small/main".into(),
        Retention {
            days: None,
            bytes: Some(80),
        },
    );
    cfg.retention.insert(
        "old/sub".into(),
        Retention {
            days: Some(2),
            bytes: None,
        },
    );
    let db = index::open(&cfg.index).unwrap();
    let now = time::OffsetDateTime::now_utc().unix_timestamp() * 1_000_000;
    for (name, days) in [
        ("small/main", 5),
        ("small/main", 3),
        ("old/sub", 3),
        ("old/sub", 1),
        ("other/main", 20),
    ] {
        let wall = now - days * 86_400_000_000;
        let rel = format!("{name}/1970-01-01/{wall}_0.mp4");
        let path = dir.path().join(&rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, [0; 64]).unwrap();
        db.execute(
            "INSERT INTO segments(stream,path,wall,rtp,bytes,clean,end_us) VALUES(?,?,?,0,64,1,?)",
            rusqlite::params![name, rel, wall, wall + 1],
        )
        .unwrap();
    }
    let core = Mutex::new(store::Store::open(Arc::new(cfg)).unwrap());
    store::maintain(&core).unwrap();
    core.into_inner().unwrap().finish().unwrap();
    let kept = db
        .prepare("SELECT stream,(?1-wall)/86400000000 FROM segments ORDER BY stream")
        .unwrap()
        .query_map([now], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        kept,
        vec![
            ("old/sub".into(), 1),
            ("other/main".into(), 20),
            ("small/main".into(), 3)
        ]
    );
}
/// A footage listing still to finish (a new or rebuilt index, here with its volume away so
/// the listing cannot run) is reported until it has finished, so a reader does not take the index as complete.
/// The stream counters are read by a reader of their own, on its own
/// connection to the index: they count the indexed footage by stream, and with the archive's lock held throughout, the
/// reader still publishes newer snapshots and reading the last one returns at once. It reads what the index has
/// committed.
#[test]
fn the_stream_counters_are_read_on_their_own_connection_without_the_archives_lock() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Archive::open(setup(dir.path())).unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = a.writer(&key, false).unwrap();
    let p = params();
    for seq in 0..=60 {
        w.push(unit(seq, seq % 30 == 0, p.clone())).unwrap();
    }
    // The reader sees what the index has committed: commit now rather than wait for the writer's next commit.
    wait(|| a.status().unwrap().used_bytes > 0);
    a.core.lock().unwrap().commit_for_test().unwrap();
    wait(|| {
        a.stream_bytes()
            .is_some_and(|s| s.bytes.get("gate/main").is_some_and(|&b| b > 0))
    });
    let counted = a.stream_bytes().unwrap();
    assert_eq!(counted.bytes.keys().collect::<Vec<_>>(), ["gate/main"]);
    {
        let _held = a.core.lock().unwrap();
        let started = Instant::now();
        assert!(a.stream_bytes().is_some());
        assert!(started.elapsed() < Duration::from_millis(100));
        // A newer snapshot arrives while the archive's lock is still held.
        wait(|| a.stream_bytes().is_some_and(|s| s.taken > counted.taken));
    }
    assert!(a.stream_bytes().unwrap().bytes["gate/main"] >= counted.bytes["gate/main"]);
    a.shutdown().unwrap();
}

/// Everything that reads the archive takes its lock: playback, exports and the copies of events. A camera hands over its
/// pictures on the same thread that sends them to whoever watches live, so that must never wait for the lock.
#[test]
fn a_camera_hands_over_its_pictures_while_a_reader_holds_the_archives_lock() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Archive::open(setup(dir.path())).unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = a.writer(&key, false).unwrap();
    let p = params();
    let held = a.core.lock().unwrap();
    let (done, handed) = mpsc::channel();
    let camera = std::thread::spawn(move || {
        for seq in 0..=60 {
            w.push(unit(seq, seq % 30 == 0, p.clone())).unwrap();
        }
        done.send(()).unwrap();
    });
    // Far longer than it takes: it only ends early when the camera does wait.
    let handed = handed.recv_timeout(Duration::from_secs(20));
    drop(held);
    camera.join().unwrap();
    assert!(handed.is_ok(), "the camera waited for the lock");
    a.shutdown().unwrap();
    assert!(!a.coverage(&key, 0, i64::MAX).unwrap().is_empty());
}

#[test]
fn a_new_index_reports_its_footage_listing_until_it_has_finished() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("mount");
    fs::create_dir(&root).unwrap();
    let mut cfg = setup(&root);
    cfg.index = dir.path().join("index.db");
    let away = dir.path().join("away");
    fs::rename(&root, &away).unwrap();
    let mut archive = Archive::open(cfg).unwrap();
    let status = archive.status().unwrap();
    assert!(!status.online && status.recovery_walk && status.recovery_pending == 0);
    fs::rename(&away, &root).unwrap();
    wait(|| !archive.status().unwrap().recovery_walk);
    archive.shutdown().unwrap();
}
/// A volume that comes back is owed its check from the moment a status read finds it
/// back, before the maintenance worker has looked, and the check watch counts the check before it starts; the status
/// stops reporting it only once the check has finished.
#[test]
fn a_returned_volume_is_reported_owed_its_check_until_the_check_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("mount");
    fs::create_dir(&root).unwrap();
    let mut cfg = setup(&root);
    cfg.index = dir.path().join("index.db");
    let mut archive = Archive::open(cfg).unwrap();
    let watch = archive.check_watch();
    wait(|| {
        let s = archive.status().unwrap();
        s.online && !s.remount_check && !s.recovery_walk && s.recovery_pending == 0
    });
    // The startup check counts as one.
    assert_eq!(watch.started(), 1);
    let away = dir.path().join("away");
    fs::rename(&root, &away).unwrap();
    // The maintenance worker looks once a second: let it see the volume gone.
    std::thread::sleep(Duration::from_millis(2500));
    assert!(!archive.status().unwrap().online);
    fs::rename(&away, &root).unwrap();
    let back = archive.status().unwrap();
    assert!(
        back.online && back.remount_check,
        "a returned volume was reported checked"
    );
    wait(|| watch.started() == 2);
    wait(|| !archive.status().unwrap().remount_check);
    assert_eq!(watch.started(), 2);
    archive.shutdown().unwrap();
}
/// An index that was listed once and is empty now (its footage on disk, its rows gone) is not
/// reported as all listed before the startup check has found what is on disk: the check is owed from the moment the
/// archive is opened until it finishes.
#[test]
fn the_startup_check_is_owed_before_the_archive_is_returned() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = setup(dir.path());
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    cfg.retention.insert(key.to_string(), Default::default());
    {
        let mut a = Archive::open(cfg.clone()).unwrap();
        wait(|| a.status().unwrap().recovery_completed == 1);
        let w = a.writer(&key, false).unwrap();
        recorded_segment(&w, 86_400_000_000, &params());
        a.shutdown().unwrap();
    }
    let db = index::open(&cfg.index).unwrap();
    db.execute_batch(
        "DELETE FROM segments; DELETE FROM pending_floors; UPDATE recovery SET walk=0",
    )
    .unwrap();
    drop(db);
    cfg.retention.clear();
    let hold = dir.path().join("fixture-hold-recovery");
    fs::write(&hold, b"").unwrap();
    let mut a = Archive::open(cfg.clone()).unwrap();
    let status = a.status().unwrap();
    assert!(
        status.remount_check || status.recovery_pending > 0 || status.recovery_walk,
        "the footage was reported listed before the startup check ran"
    );
    fs::remove_file(&hold).unwrap();
    wait(|| !a.status().unwrap().remount_check);
    let status = a.status().unwrap();
    assert!(status.recovery_pending == 0 && !status.recovery_walk);
    a.shutdown().unwrap();
    let db = index::open(&cfg.index).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM segments", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}
/// While a reader holds the check count, a check that is due waits for it, so a reader that
/// commits inside the hold commits before any check starts.
#[test]
fn a_check_waits_for_a_reader_holding_the_count() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Archive::open(setup(dir.path())).unwrap();
    wait(|| !a.status().unwrap().remount_check);
    let watch = a.check_watch();
    let checks = a.checks.clone();
    let before = watch.started();
    let started = watch.hold(|count| {
        assert_eq!(count, before);
        let asker = std::thread::spawn(move || checks.ask());
        std::thread::sleep(Duration::from_millis(200));
        let during = watch.started();
        (asker, during)
    });
    let (asker, during) = started;
    assert_eq!(during, before, "a check started while the count was held");
    asker.join().unwrap();
    assert_eq!(watch.started(), before + 1);
    a.shutdown().unwrap();
}
#[test]
fn another_marked_volume_at_the_same_mount_is_offline() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("mount");
    fs::create_dir(&root).unwrap();
    let mut cfg = setup(&root);
    cfg.index = dir.path().join("index.db");
    let mut original = Archive::open(cfg.clone()).unwrap();
    original.shutdown().unwrap();
    drop(original);
    fs::rename(&root, dir.path().join("original")).unwrap();
    fs::create_dir(&root).unwrap();
    let other = initialize(&root).unwrap();
    let mut offline = Archive::open(cfg.clone()).unwrap();
    assert!(!offline.status().unwrap().online);
    assert!(
        cfg.create_segment(Path::new("cam/main/1970-01-01/0_0.mp4"), b"", &LIVE)
            .is_err()
    );
    assert!(!root.join("cam").exists());
    offline.shutdown().unwrap();
    drop(offline);
    cfg.volume = Some(other);
    assert!(Archive::open(cfg).is_err());
}

#[test]
fn quarantine_preserves_previous_damage_and_checks_the_volume() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path());
    let rel = Path::new("cam/main/1970-01-01/0_0.mp4");
    drop(cfg.create_segment(rel, b"first", &LIVE).unwrap());
    cfg.quarantine_segment(rel, &LIVE).unwrap();
    drop(cfg.create_segment(rel, b"second", &LIVE).unwrap());
    cfg.quarantine_segment(rel, &LIVE).unwrap();
    let dest = dir.path().join("quarantine").join(rel);
    assert_eq!(fs::read(&dest).unwrap(), b"first");
    assert_eq!(fs::read(dest.with_extension("1.mp4")).unwrap(), b"second");
    for n in 2u8..=80 {
        drop(cfg.create_segment(rel, &[n], &LIVE).unwrap());
        cfg.quarantine_segment(rel, &LIVE).unwrap();
        assert_eq!(
            fs::read(dest.with_extension(format!("{n}.mp4"))).unwrap(),
            [n]
        );
    }
    drop(cfg.create_segment(rel, b"third", &LIVE).unwrap());
    fs::remove_file(cfg.volume.as_ref().unwrap().marker(dir.path())).unwrap();
    assert!(cfg.quarantine_segment(rel, &LIVE).is_err());
    assert!(cfg.open_segment(rel, true).is_err());
    assert!(cfg.remove_segment(rel, &LIVE).is_err());
    assert_eq!(fs::read(dir.path().join(rel)).unwrap(), b"third");
}

#[test]
fn verified_volume_rejects_substituted_root_marker_directories_and_media() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("archive");
    let real = dir.path().join("original");
    fs::create_dir(&root).unwrap();
    let cfg = setup(&root);
    let rel = Path::new("cam/main/1970-01-01/0_0.mp4");
    drop(cfg.create_segment(rel, b"original payload", &LIVE).unwrap());
    let extra = rel.with_extension("new.mp4");
    fs::rename(&root, &real).unwrap();
    symlink(&real, &root).unwrap();
    assert!(!cfg.online() && cfg.volume_space().is_err() && index::disk_streams(&cfg).is_err());
    assert!(!cfg.volume.as_ref().unwrap().is_present(&root.join("")));
    assert!(initialize(&root).is_err());
    assert!(cfg.open_segment(rel, false).is_err() && cfg.remove_segment(rel, &LIVE).is_err());
    assert!(cfg.create_segment(&extra, b"new", &LIVE).is_err());
    fs::remove_file(&root).unwrap();
    fs::rename(&real, &root).unwrap();
    let marker = cfg.volume.as_ref().unwrap().marker(&root);
    fs::rename(&marker, &real).unwrap();
    symlink(&real, &marker).unwrap();
    assert!(!cfg.online() && cfg.volume_space().is_err() && index::disk_streams(&cfg).is_err());
    assert!(initialize(&root).is_err() && cfg.quarantine_segment(rel, &LIVE).is_err());
    fs::remove_file(&marker).unwrap();
    fs::rename(&real, &marker).unwrap();
    for part in ["cam", "cam/main/1970-01-01"] {
        let path = root.join(part);
        fs::rename(&path, &real).unwrap();
        symlink(&real, &path).unwrap();
        assert!(cfg.open_segment(rel, true).is_err() && cfg.remove_segment(rel, &LIVE).is_err());
        assert!(
            cfg.create_segment(&extra, b"new", &LIVE).is_err()
                && cfg.quarantine_segment(rel, &LIVE).is_err()
        );
        fs::remove_file(&path).unwrap();
        fs::rename(&real, &path).unwrap();
    }
    let media = root.join(rel);
    fs::rename(&media, &real).unwrap();
    symlink(&real, &media).unwrap();
    assert!(cfg.open_segment(rel, false).is_err() && cfg.open_segment(rel, true).is_err());
    assert!(cfg.create_segment(rel, b"new", &LIVE).is_err());
    cfg.remove_segment(rel, &LIVE).unwrap();
    assert_eq!(fs::read(&real).unwrap(), b"original payload");
    assert!(!media.exists());
}

pub(super) fn recorded_segment(writer: &Writer, base: i64, p: &Arc<Parameters>) {
    for seq in 0..42 {
        let mut picture = unit(seq, seq == 0, p.clone());
        picture.wall_us = base + seq as i64 * 50_000;
        writer.push(picture).unwrap();
    }
    writer.discontinuity().unwrap();
}
#[test]
fn recovery_visits_prior_day_unclean_files_and_two_equal_length_tails() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = setup(dir.path());
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    cfg.retention.insert(key.to_string(), Default::default());
    let mut a = Archive::open(cfg.clone()).unwrap();
    // The fixture needs a completed initial full walk. An interrupted one resumes
    // in full even if the next startup also has a recent clean segment.
    wait(|| a.status().unwrap().recovery_completed == 1);
    let w = a.writer(&key, false).unwrap();
    let day = 86_400_000_000i64;
    let p = params();
    for start in [day, day * 2, day * 6 - 60_000_000, day * 6 + 120_000_000] {
        recorded_segment(&w, start, &p);
    }
    a.shutdown().unwrap();
    drop(a);
    let db = index::open(&cfg.index).unwrap();
    let files = db
        .prepare("SELECT path FROM segments ORDER BY wall")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(files.len(), 4);
    // The first file sits outside the saved floor but its dirty row must be revisited.
    db.execute("UPDATE segments SET clean=0 WHERE path=?", [&files[0]])
        .unwrap();
    fs::remove_file(dir.path().join(&files[0])).unwrap();
    for rel in &files[2..] {
        use std::io::Write;
        let path = dir.path().join(rel);
        let bytes = fs::read(&path).unwrap();
        let final_moof = bytes.windows(4).rposition(|b| b == b"moof").unwrap() - 4;
        let mut f = File::options().write(true).open(path).unwrap();
        f.seek(SeekFrom::Start(final_moof as u64)).unwrap();
        f.write_all(&vec![0; bytes.len() - final_moof]).unwrap();
    }
    let mut a = Archive::open(cfg).unwrap();
    wait(|| a.status().unwrap().recovery_completed == 1);
    assert_eq!(a.status().unwrap().recovery_days_listed["gate/main"], 2);
    a.shutdown().unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM segments", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        3
    );
    for rel in &files[2..] {
        let path = dir.path().join(rel);
        let samples = exported(&path);
        assert!(!samples.is_empty() && samples.len() < 42);
        assert_eq!(
            db.query_row("SELECT bytes FROM segments WHERE path=?", [rel], |r| r
                .get::<_, i64>(0))
                .unwrap() as u64,
            path.metadata().unwrap().len()
        );
    }
}
#[test]
fn lost_index_rebuilds_tied_times_offsets_and_incident_priority() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = setup(dir.path());
    let mut a = Archive::open(cfg.clone()).unwrap();
    let key = StreamKey::new("yard", StreamKind::Sub).unwrap();
    let w = a.writer(&key, true).unwrap();
    let p = params();
    for seq in 0..=80 {
        let mut u = unit(seq, seq % 40 == 0, p.clone());
        if seq == 5 {
            u.wall_us -= 50_000;
            u.camera_tick -= 4500;
        }
        w.push(u).unwrap();
    }
    a.shutdown().unwrap();
    drop(a);
    let rows = |path: &Path| {
        let db = index::reader(path).unwrap();
        let mut statement = db
            .prepare(
                "SELECT path,incident,tick,f.wall,off,size,duration,key
             FROM segments s JOIN frames f ON f.segment=s.id ORDER BY s.wall,f.wall,off",
            )
            .unwrap();
        statement
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let original = rows(&cfg.index);
    assert_eq!(original.len(), 81);
    assert!(original.iter().all(|r| r.1 == 1));
    cfg.index = dir.path().join("rebuilt.db");
    let mut a = Archive::open(cfg.clone()).unwrap();
    wait(|| a.status().unwrap().recovery_completed == 1);
    a.shutdown().unwrap();
    assert_eq!(rows(&cfg.index), original);
}

#[test]
fn prune_kill_after_unlink_repairs_old_missing_segment() {
    const ENV: &str = "SW_TEST_PRUNE_CRASH";
    if let Some(path) = std::env::var_os(ENV) {
        let mut cfg = setup(Path::new(&path));
        cfg.quota_bytes = Some(1);
        let core = Mutex::new(store::Store::open(Arc::new(cfg)).unwrap());
        store::maintain(&core).unwrap();
        panic!("fixture did not prune");
    }
    for intact in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let cfg = setup(dir.path());
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let mut archive = Archive::open(cfg.clone()).unwrap();
        let writer = archive.writer(&key, false).unwrap();
        for day in [1, 5, 7, 9] {
            recorded_segment(&writer, day * 86_400_000_000, &params());
        }
        archive.shutdown().unwrap();
        drop(archive);
        let (pause, observed) = if intact {
            ("hold-prune", "entered-prune")
        } else {
            ("pause-after-unlink", "unlinked")
        };
        fs::write(dir.path().join(pause), []).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::prune_kill_after_unlink_repairs_old_missing_segment",
            ])
            .env(ENV, dir.path())
            .spawn()
            .unwrap();
        let start = Instant::now();
        while !dir.path().join(observed).exists() && start.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(5));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(dir.path().join(observed).exists());
        let reader = index::reader(&cfg.index).unwrap();
        let dirty: i64 = reader
            .query_row("SELECT count(*) FROM segments WHERE clean=0", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(dirty, 1);
        fs::remove_file(dir.path().join(pause)).unwrap();
        let mut archive = Archive::open(cfg).unwrap();
        wait(|| archive.status().unwrap().recovery_completed == 1);
        archive.shutdown().unwrap();
        let paths = reader
            .prepare("SELECT path FROM segments")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(paths.len(), if intact { 4 } else { 3 });
        assert_eq!(
            reader
                .query_row("SELECT count(*) FROM segments WHERE clean=0", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert!(paths.iter().all(|p| dir.path().join(p).is_file()));
    }
}

#[test]
fn dead_lane_is_reported_before_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Archive::open(setup(dir.path())).unwrap();
    let key = StreamKey::new("yard", StreamKind::Main).unwrap();
    let w = a.writer(&key, false).unwrap();
    fs::write(dir.path().join("panic-worker"), []).unwrap();
    recorded_segment(&w, 1_000_000, &params());
    wait(|| a.failed_worker() == Some("write-yard/main"));
    assert!(a.shutdown().is_err());
}

#[test]
fn maintenance_error_releases_and_repairs_a_silent_segment() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path());
    let mut a = Archive::open(cfg.clone()).unwrap();
    let key = StreamKey::new("yard", StreamKind::Main).unwrap();
    let w = a.writer(&key, false).unwrap();
    fs::write(dir.path().join("fail-maintenance"), []).unwrap();
    let p = params();
    w.push(unit(0, true, p.clone())).unwrap();
    w.push(unit(1, false, p)).unwrap();
    wait(|| a.status().unwrap().storage_errors > 0);
    wait(|| {
        a.status()
            .unwrap()
            .recovery_days_listed
            .contains_key("yard/main")
    });
    a.shutdown().unwrap();
    let db = index::reader(&cfg.index).unwrap();
    assert_eq!(
        db.query_row("SELECT clean FROM segments", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM frames", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

// Used only inside this fixture's own directories. Keep the operation active
// until the peer measurement completes, independent of scheduling jitter.
pub(super) fn hold_operation(root: &Path, operation: &str) -> std::io::Result<()> {
    let marker = root.join(format!("hold-{operation}"));
    if marker.is_file() {
        fs::write(root.join(format!("entered-{operation}")), [])?;
        wait(|| !marker.is_file());
    }
    Ok(())
}

#[test]
#[ignore = "recorder.py isolation supplies a nearly full scratch disk image"]
fn append_under_pressure_and_recovery() {
    let mount = PathBuf::from(std::env::var_os("SW_ISOLATION_VOLUME").unwrap());
    assert!(mount.join("isolation-fixture").is_file());
    for operation in ["prune", "scan"] {
        let dir = tempfile::tempdir_in(&mount).unwrap();
        let mut cfg = setup(dir.path());
        let index = tempfile::tempdir().unwrap();
        cfg.index = index.path().join("index.db");
        let db = index::open(&cfg.index).unwrap();
        let name = "archive/main";
        for (wall, size) in [
            (86_400_000_000i64, 4 * 1024 * 1024),
            (864_000_000_000, 1024),
        ] {
            let day = time::OffsetDateTime::from_unix_timestamp(wall / 1_000_000)
                .unwrap()
                .date();
            let rel = format!("{name}/{day}/{wall}_0.mp4");
            drop(
                cfg.create_segment(Path::new(&rel), &vec![0x55; size], &LIVE)
                    .unwrap(),
            );
            db.execute("INSERT INTO segments(stream,path,bytes,wall,rtp,end_us,clean) VALUES(?,?,?,?,0,?,1)",rusqlite::params![name,rel,size as i64,wall,wall+1]).unwrap();
        }
        // During the pruning trial both dirty-tail scans must leave the old file alone.
        if operation == "prune" {
            for (n, wall) in [864_100_000_000i64, 864_200_000_000]
                .into_iter()
                .enumerate()
            {
                let rel = format!("{name}/1970-01-11/{wall}_{n}.mp4");
                drop(cfg.create_segment(Path::new(&rel), b"x", &LIVE).unwrap());
                db.execute("INSERT INTO segments(stream,path,bytes,wall,rtp,end_us,clean) VALUES(?,?,1,?,0,?,1)",rusqlite::params![name,rel,wall,wall+1]).unwrap();
            }
        }
        drop(db);
        let gate = dir.path().join(format!("hold-{operation}"));
        fs::write(&gate, []).unwrap();
        let mut a = Archive::open(cfg).unwrap();
        wait(|| dir.path().join(format!("entered-{operation}")).exists());
        let free = a.status().unwrap().free_bytes.unwrap();
        assert!(free < 32 * 1024 * 1024);
        let ms = measure_peer(&mut a, dir.path());
        fs::remove_file(gate).unwrap();
        a.shutdown().unwrap();
        println!("isolation_{operation}_ms={ms:.3} free_bytes={free}");
    }
}

#[test]
fn stop_interrupts_an_active_retention_sweep() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = setup(dir.path());
    let key = StreamKey::new("yard", StreamKind::Main).unwrap();
    cfg.retention.insert(key.to_string(), Default::default());
    let mut a = Archive::open(cfg.clone()).unwrap();
    wait(|| a.status().unwrap().recovery_completed == 1);
    let writer = a.writer(&key, false).unwrap();
    for day in 1..=32 {
        recorded_segment(&writer, day * 86_400_000_000, &params());
    }
    a.shutdown().unwrap();
    drop(a);
    cfg.quota_bytes = Some(1);
    fs::write(dir.path().join("hold-prune"), []).unwrap();
    let mut a = Archive::open(cfg.clone()).unwrap();
    wait(|| dir.path().join("entered-prune").exists());
    let stopping = a.core.lock().unwrap().recovery_stop.clone();
    let stop = thread::spawn(move || a.shutdown().unwrap());
    wait(|| stopping.load(Ordering::Acquire));
    fs::remove_file(dir.path().join("hold-prune")).unwrap();
    stop.join().unwrap();
    let db = index::reader(&cfg.index).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM segments", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        31
    );
}

/// A location deleted while its archive retires writes and unlinks nothing more, even a prune that
/// was already past its stop check when the deletion came. Without the mark that prune removes its segment once the
/// drive answers ([`stop_interrupts_an_active_retention_sweep`]); with it, every segment is still on disk.
#[test]
fn a_deleted_location_unlinks_nothing_after_its_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = setup(dir.path());
    let key = StreamKey::new("yard", StreamKind::Main).unwrap();
    cfg.retention.insert(key.to_string(), Default::default());
    let mut a = Archive::open(cfg.clone()).unwrap();
    wait(|| a.status().unwrap().recovery_completed == 1);
    let writer = a.writer(&key, false).unwrap();
    for day in 1..=32 {
        recorded_segment(&writer, day * 86_400_000_000, &params());
    }
    a.shutdown().unwrap();
    drop(a);
    let files = || {
        walkdir(&dir.path().join("yard"))
            .into_iter()
            .filter(|p| p.extension().is_some_and(|x| x == "mp4"))
            .count()
    };
    assert_eq!(files(), 32);
    cfg.quota_bytes = Some(1);
    fs::write(dir.path().join("hold-prune"), []).unwrap();
    let mut a = Archive::open(cfg.clone()).unwrap();
    wait(|| dir.path().join("entered-prune").exists());
    assert!(!a.shutdown_within(Duration::from_millis(100)).unwrap());
    a.mark_deleted();
    fs::remove_file(dir.path().join("hold-prune")).unwrap();
    let started = Instant::now();
    while !a.shutdown_within(Duration::from_millis(100)).unwrap() {
        assert!(started.elapsed() < Duration::from_secs(30));
    }
    assert_eq!(files(), 32, "a segment was unlinked after the deletion");
}

/// An append held after its first deletion check, as on a drive that does not answer, writes
/// nothing once the location's deletion has marked the archive: the mark is checked immediately before every write,
/// truncation and directory creation, not once per append.
#[test]
fn an_append_held_past_its_first_check_writes_nothing_after_the_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Archive::open(setup(dir.path())).unwrap();
    let slow = a
        .writer(&StreamKey::new("slow", StreamKind::Main).unwrap(), false)
        .unwrap();
    fs::write(dir.path().join("stall"), []).unwrap();
    let p = params();
    for seq in 0..=20 {
        slow.push(unit(seq, seq == 0, p.clone())).unwrap();
    }
    wait(|| dir.path().join("blocked").exists());
    let segments = || {
        walkdir(&dir.path().join("slow"))
            .into_iter()
            .filter(|p| p.extension().is_some_and(|x| x == "mp4"))
            .map(|p| {
                let len = fs::metadata(&p).unwrap().len();
                (p, len)
            })
            .collect::<Vec<_>>()
    };
    let held = segments();
    assert_eq!(held.len(), 1, "{held:?}");
    a.mark_deleted();
    fs::write(dir.path().join("peer-finished"), []).unwrap();
    wait(|| dir.path().join("released").exists());
    thread::sleep(Duration::from_millis(500));
    assert_eq!(
        segments(),
        held,
        "the held append wrote after the location's deletion"
    );
    let _ = a.shutdown_within(Duration::from_secs(5));
}

fn walkdir(dir: &Path) -> Vec<PathBuf> {
    let mut found = vec![];
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(walkdir(&path));
        } else {
            found.push(path);
        }
    }
    found
}

#[test]
fn coverage_coalesces_clock_slew_across_committed_and_pending_media() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path());
    let key = StreamKey::new("yard", StreamKind::Main).unwrap();
    let mut a = Archive::open(cfg.clone()).unwrap();
    let writer = a.writer(&key, false).unwrap();
    let p = params();
    for seq in 0..42 {
        writer.push(unit(seq, seq == 0, p.clone())).unwrap();
    }
    wait(|| a.coverage(&key, 1_000_000, 9_000_000).unwrap() == [(1_000_000, 3_100_000)]);
    a.core.lock().unwrap().commit_for_test().unwrap();
    for seq in 42..84 {
        let mut u = unit(seq, seq == 42, p.clone());
        u.wall_us += 45;
        writer.push(u).unwrap();
    }
    wait(|| a.coverage(&key, 1_050_000, 5_200_000).unwrap() == [(1_050_000, 5_200_000)]);
    let range = a.reader().bind(&key, 1_050_000, 5_200_000).unwrap();
    let (held, gap_edge) = range.seek(3_100_020).unwrap().unwrap();
    assert_eq!(held.wall_us, 3_050_000);
    assert!(!gap_edge);
    assert!(
        a.reader()
            .bind(&key, 3_100_020, 3_160_000)
            .unwrap()
            .export(ExportLimits {
                duration_us: u64::MAX,
                bytes: u64::MAX,
                gaps: usize::MAX,
            })
            .is_ok()
    );
    a.shutdown().unwrap();
    let db = index::reader(&cfg.index).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM gaps", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn recorded_reader_cost_step_scrub_ties_and_streaming_mp4() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path());
    let mut archive = Archive::open(cfg).unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = archive.writer(&key, false).unwrap();
    let reader = archive.reader();
    let p = params();
    for n in 0..=600 {
        let mut u = unit(n, n == 0 || n == 600, p.clone());
        if n == 11 {
            u.wall_us -= 50_000;
            u.camera_tick -= 4500;
        }
        w.push(u).unwrap();
    }
    wait(|| {
        reader
            .keyframe_before(&key, 32_000_000)
            .unwrap()
            .is_some_and(|p| p.sequence == 601)
    });
    let range = reader.bind(&key, 1_000_000, 31_050_000).unwrap();
    let first = range.at_time(1_500_000).unwrap().unwrap();
    assert_eq!(first.sequence, 11);
    let tied = range.step(first, true).unwrap().unwrap();
    assert_eq!((tied.wall_us, tied.sequence), (first.wall_us, 12));
    assert_eq!(range.step(tied, false).unwrap(), Some(first));
    let target = range.at_or_after(21_000_000).unwrap().unwrap();
    let cost = range.dependencies(target).unwrap();
    assert_eq!(
        (cost.pictures, cost.span_us, cost.bytes),
        (401, 20_000_000, 3208)
    );
    assert!(!cost.interactive());
    assert_eq!(range.nearest_key(16_000_000).unwrap().unwrap().sequence, 1);
    assert_eq!(
        range.nearest_key(30_000_000).unwrap().unwrap().sequence,
        601
    );
    assert!(matches!(
        range.export(ExportLimits {
            duration_us: 10_000_000,
            bytes: u64::MAX,
            gaps: usize::MAX,
        }),
        Err(Error::LimitExceeded)
    ));
    let range = reader.bind(&key, 1_500_001, 31_050_000).unwrap();
    let mut export = range
        .export(ExportLimits {
            duration_us: i64::MAX as u64,
            bytes: 100_000_000,
            gaps: usize::MAX,
        })
        .unwrap();
    assert_eq!(export.start_us, 1_000_000);
    let mut data = Vec::new();
    // An initially buffered picture must still resolve after it commits.
    archive.shutdown().unwrap();
    while let Some(chunk) = export.next_chunk().unwrap() {
        data.extend(chunk);
    }
    assert_eq!(data.len() as u64, export.content_length);
    let path = dir.path().join("export.mp4");
    fs::write(&path, data).unwrap();
    assert_eq!(exported(&path), (0..=600).collect::<Vec<_>>());
}

#[test]
fn recorded_cursor_emits_parameters_and_gaps_and_preserves_changed_width() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path());
    let mut archive = Archive::open(cfg).unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = archive.writer(&key, false).unwrap();
    let p = params();
    let mut alternate = (*p).clone();
    let mut entry = alternate.sample_entry.to_vec();
    entry[32..34].copy_from_slice(&320u16.to_be_bytes());
    alternate.width = 320;
    alternate.sample_entry = entry.into();
    let alternate = Arc::new(alternate);
    for i in 0..30 {
        w.push(unit(i, i == 0, p.clone())).unwrap();
    }
    for i in 30..61 {
        w.push(unit(i, i == 30, alternate.clone())).unwrap();
    }
    w.discontinuity().unwrap();
    for i in 120..131 {
        w.push(unit(i, i == 120, alternate.clone())).unwrap();
    }
    archive.shutdown().unwrap();
    let reader = archive.reader();
    let range = reader.bind(&key, 1_000_000, 7_550_000).unwrap();
    assert_eq!(
        range.coverage().unwrap(),
        [
            (1_000_000, 2_500_000),
            (2_500_000, 4_050_000),
            (7_000_000, 7_550_000)
        ]
    );
    let (edge, in_gap) = range.seek(5_900_000).unwrap().unwrap();
    assert!(in_gap);
    assert_eq!(edge, range.at_or_after(5_900_000).unwrap().unwrap());
    let clipped = reader.bind(&key, 1_025_000, 7_600_000).unwrap();
    let (first_in, edge) = clipped.seek(1_025_000).unwrap().unwrap();
    assert_eq!(first_in.wall_us, 1_050_000);
    assert!(!edge);
    assert!(matches!(
        clipped.step(
            Position {
                wall_us: 0,
                sequence: 1
            },
            true
        ),
        Err(Error::RangeEnd)
    ));
    assert!(clipped.nearest_key(0).unwrap().is_none());
    let mut replay = clipped.playback(first_in).unwrap();
    assert!(matches!(
        replay.next_item().unwrap(),
        Some(PlaybackItem::Parameters(_))
    ));
    let same = replay.into_binding();
    let next_key = same
        .directional_key(first_in, true, false)
        .unwrap()
        .unwrap();
    assert_eq!(same.parameters(next_key).unwrap().width, 320);
    assert!(same.read_key(next_key).unwrap().key);
    let first = range.at_time(1_000_000).unwrap().unwrap();
    let mut cursor = range.playback(first).unwrap();
    let mut widths = vec![];
    let mut gaps = vec![];
    let mut samples = vec![];
    while let Some(item) = cursor.next_item().unwrap() {
        match item {
            PlaybackItem::Parameters(p) => widths.push(p.width),
            PlaybackItem::Gap { start_us, end_us } => gaps.push((start_us, end_us)),
            PlaybackItem::Picture(u) => samples.push((u.sequence, u.wall_us, u.camera_tick)),
        }
    }
    assert_eq!(widths, [640, 320, 320]);
    assert_eq!(gaps, [(4_050_000, 7_000_000)]);
    assert_eq!(samples.len(), 72);
    assert_eq!(samples[61], (121, 7_000_000, 540000));
    let limits = ExportLimits {
        duration_us: u64::MAX,
        bytes: u64::MAX,
        gaps: usize::MAX,
    };
    assert!(matches!(
        reader
            .bind(&key, 1_000_000, 3_000_000)
            .unwrap()
            .export(limits),
        Err(Error::FormatChange { at_us: 2_500_000 })
    ));
    assert!(matches!(
        reader
            .bind(&key, 3_000_000, 7_100_000)
            .unwrap()
            .export(limits),
        Err(Error::RangeGap)
    ));
}

#[test]
fn pruning_aborts_preflighted_export_without_pinning_source() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = setup(dir.path());
    let mut archive = Archive::open(cfg.clone()).unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = archive.writer(&key, false).unwrap();
    recorded_segment(&w, 86_400_000_000, &params());
    recorded_segment(&w, 6 * 86_400_000_000, &params());
    let reader = archive.reader();
    archive.shutdown().unwrap();
    drop(archive);
    let mut export = reader
        .bind(&key, 86_400_000_000, 86_401_000_000)
        .unwrap()
        .export(ExportLimits {
            duration_us: u64::MAX,
            bytes: u64::MAX,
            gaps: usize::MAX,
        })
        .unwrap();
    assert!(export.next_chunk().unwrap().is_some());
    let range = reader.bind(&key, 86_400_000_000, 86_401_000_000).unwrap();
    let target = range.at_time(86_400_500_000).unwrap().unwrap();
    let mut cursor = range.playback(target).unwrap();
    assert!(matches!(
        cursor.next_item().unwrap(),
        Some(PlaybackItem::Parameters(_))
    ));
    cfg.quota_bytes = Some(1);
    let store = Mutex::new(store::Store::open(Arc::new(cfg)).unwrap());
    store::maintain(&store).unwrap();
    assert!(matches!(export.next_chunk(), Err(Error::Pruned)));
    assert!(matches!(cursor.next_item(), Err(Error::Pruned)));
}

#[test]
fn migrated_legacy_rows_and_rebuilt_media_agree_on_seek_identity_and_cost() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path());
    let mut archive = Archive::open(cfg.clone()).unwrap();
    let key = StreamKey::new("legacy", StreamKind::Main).unwrap();
    let writer = archive.writer(&key, false).unwrap();
    recorded_segment(&writer, 1_000_000, &params());
    archive.shutdown().unwrap();
    let reader = archive.reader();
    let db = rusqlite::Connection::open(&cfg.index).unwrap();
    let original: String = db
        .query_row("SELECT path FROM segments", [], |r| r.get(0))
        .unwrap();
    let legacy = Path::new(&original).with_file_name("1000000_0.mp4");
    fs::rename(cfg.root.join(original), cfg.root.join(&legacy)).unwrap();
    db.execute("UPDATE segments SET path=?", [legacy.to_str().unwrap()])
        .unwrap();
    db.execute_batch("ALTER TABLE frames DROP COLUMN seq; ALTER TABLE frames DROP COLUMN byte_end; PRAGMA user_version=4").unwrap();
    drop(db);
    drop(index::open(&cfg.index).unwrap());
    let select = |reader: &ArchiveReader| {
        let range = reader.bind(&key, 1_000_000, 3_100_000).unwrap();
        let pos = range.at_time(2_000_000).unwrap().unwrap();
        let cost = range.dependencies(pos).unwrap();
        (pos, cost.key, cost.pictures, cost.bytes)
    };
    let old = select(&reader);
    assert_eq!((old.0.sequence, old.2, old.3), (1_000_020, 21, 168));
    drop(reader);
    drop(archive);
    fs::remove_file(&cfg.index).unwrap();
    let mut rebuilt = Archive::open(cfg).unwrap();
    wait(|| rebuilt.status().unwrap().recovery_completed == 1);
    assert_eq!(select(&rebuilt.reader()), old);
    rebuilt.shutdown().unwrap();
}

#[test]
fn hundred_thousand_indexed_segments_page_without_media() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path());
    let mut archive = Archive::open(cfg.clone()).unwrap();
    archive.shutdown().unwrap();
    let db = index::open(&cfg.index).unwrap();
    db.execute_batch("INSERT INTO formats VALUES(1,x'01'); WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<99999) INSERT INTO segments(stream,path,wall,rtp,end_us,format_id,clean) SELECT 'gate/main',printf('gate/main/day/%d.mp4',i),i*10000,0,i*10000+5000,1,1 FROM n;").unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let reader = archive.reader();
    crate::volume::SEGMENT_OPENS.set(0);
    let first = reader
        .coverage_page(&key, 0, 1_000_000_000, 2, None)
        .unwrap();
    assert_eq!(first.intervals, [(0, 5000), (10000, 15000)]);
    assert_eq!(first.resume_us, Some(20000));
    let second = reader
        .coverage_page(&key, 0, 1_000_000_000, 2, first.resume_us)
        .unwrap();
    assert_eq!(second.intervals, [(20000, 25000), (30000, 35000)]);
    assert_eq!(
        reader.coverage(&key, 0, 1_000_000_000).unwrap().len(),
        100000
    );
    assert_eq!(crate::volume::SEGMENT_OPENS.get(), 0);
}

#[test]
fn indexed_navigation_distinguishes_resets_format_changes_gaps_and_pruning() {
    let d = tempfile::tempdir().unwrap();
    let mut cfg = setup(d.path());
    cfg.segment_seconds = 1;
    let mut a = Archive::open(cfg.clone()).unwrap();
    let k = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = a.writer(&k, false).unwrap();
    let p = params();
    let mut changed = (*p).clone();
    changed.width = 320;
    let mut entry = changed.sample_entry.to_vec();
    entry[32..34].copy_from_slice(&320u16.to_be_bytes());
    changed.sample_entry = entry.into();
    let changed = Arc::new(changed);
    for seq in (0..80).chain(120..140) {
        if seq == 40 || seq == 120 {
            w.discontinuity().unwrap();
        }
        w.push(unit(
            seq,
            seq % 20 == 0,
            if seq < 60 { p.clone() } else { changed.clone() },
        ))
        .unwrap();
    }
    a.shutdown().unwrap();
    let reader = a.reader();
    let bind = || reader.bind(&k, 1_000_000, 10_000_000).unwrap();
    let range = bind();
    // First two segments have unchanged format. The third begins at a zero-length reset.
    assert_eq!(range.nearest_key(1_900_000).unwrap().unwrap().sequence, 21);
    assert_eq!(range.nearest_key(2_950_000).unwrap().unwrap().sequence, 21);
    assert_eq!(range.nearest_key(3_950_000).unwrap().unwrap().sequence, 41);
    assert_eq!(range.nearest_key(5_100_000).unwrap().unwrap().sequence, 61);
    let from = range.at_time(4_950_000).unwrap().unwrap();
    let nav = range.step_with_gaps(from, true).unwrap().unwrap();
    assert_eq!(nav.gaps, [(5_000_000, 7_000_000)]);
    let back = range
        .directional_key_with_gaps(nav.position, false, false)
        .unwrap()
        .unwrap();
    assert_eq!((back.position.sequence, back.gaps), (61, nav.gaps.clone()));
    assert_eq!(range.gaps_between(1_000_000, 4_950_000).unwrap(), vec![]);
    let start = range.at_time(1_000_000).unwrap().unwrap();
    let mut cursor = range.playback(start).unwrap();
    let mut configs = vec![];
    let mut gaps = vec![];
    while let Some(item) = cursor.next_item().unwrap() {
        match item {
            PlaybackItem::Parameters(p) => configs.push(p.width),
            PlaybackItem::Gap { start_us, end_us } => gaps.push((start_us, end_us)),
            _ => {}
        }
    }
    assert_eq!(configs, [640, 640, 320, 320]);
    assert_eq!(gaps, nav.gaps);
    let exp = || reader.bind(&k, 1_000_000, 1_500_000).unwrap();
    let limits = ExportLimits {
        bytes: u64::MAX,
        gaps: usize::MAX,
        duration_us: u64::MAX,
    };
    let exact = exp().export(limits).unwrap().content_length;
    assert!(
        exp()
            .export(ExportLimits {
                bytes: exact,
                gaps: usize::MAX,
                ..limits
            })
            .is_ok()
    );
    assert!(matches!(
        exp().export(ExportLimits {
            bytes: exact - 1,
            gaps: usize::MAX,
            ..limits
        }),
        Err(Error::LimitExceeded)
    ));
    let db = index::open(&cfg.index).unwrap();
    db.execute("INSERT INTO segments(stream,path,wall,rtp,bytes) VALUES('gate/main','gate/main/day/empty.mp4',5020000,0,10)",[]).unwrap();
    assert!(matches!(
        reader
            .bind(&k, 4_950_000, 7_050_000)
            .unwrap()
            .export(limits),
        Err(Error::RangeGap)
    ));
    let still_bound = bind();
    let path: String = db
        .query_row("SELECT path FROM segments WHERE wall=2000000", [], |r| {
            r.get(0)
        })
        .unwrap();
    fs::remove_file(cfg.root.join(path)).unwrap();
    assert_eq!(
        still_bound
            .nearest_key(1_950_000)
            .unwrap()
            .unwrap()
            .sequence,
        1
    );
}

#[test]
fn legacy_format_fallback_reads_once_and_recovery_backfills_the_rest() {
    let d = tempfile::tempdir().unwrap();
    let cfg = setup(d.path());
    let mut archive = Archive::open(cfg.clone()).unwrap();
    let k = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = archive.writer(&k, false).unwrap();
    let p = params();
    for n in 0..84 {
        w.push(unit(n, n % 42 == 0, p.clone())).unwrap();
    }
    archive.shutdown().unwrap();
    let db = index::open(&cfg.index).unwrap();
    db.execute("UPDATE segments SET format_id=NULL", [])
        .unwrap();
    let range = archive.reader().bind(&k, 1_000_000, 5_200_000).unwrap();
    let pos = range.at_or_after(1_000_000).unwrap().unwrap();
    crate::volume::SEGMENT_OPENS.set(0);
    assert_eq!(range.coverage().unwrap().len(), 2);
    assert_eq!(crate::volume::SEGMENT_OPENS.get(), 0);
    assert_eq!(range.parameters(pos).unwrap().width, 640);
    assert_eq!(range.parameters(pos).unwrap().width, 640);
    assert_eq!(crate::volume::SEGMENT_OPENS.get(), 1);
    drop(range);
    drop(archive);
    let mut archive = Archive::open(cfg).unwrap();
    wait(|| {
        archive.core.lock().unwrap().commit_for_test().unwrap();
        db.query_row(
            "SELECT count(*) FROM segments WHERE format_id IS NULL",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
            == 0
    });
    assert_eq!(
        archive.reader().coverage(&k, 1_000_000, 5_200_000).unwrap(),
        [(1_000_000, 5_200_000)]
    );
    archive.shutdown().unwrap();
}

#[test]
fn arrival_time_is_never_written_and_recorded_pictures_read_back_on_the_timeline() {
    /// The archive directory, its segment files with their bytes, and its index rows.
    type Recorded = (tempfile::TempDir, Vec<(PathBuf, Vec<u8>)>, Vec<String>);
    fn record(arrival_shift: i64) -> Recorded {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = Archive::open(setup(dir.path())).unwrap();
        let key = StreamKey::new("gate", StreamKind::Main).unwrap();
        let w = archive.writer(&key, false).unwrap();
        let p = params();
        for seq in 0..90 {
            let mut u = unit(seq, seq % 30 == 0, p.clone());
            u.arrival_us = u.wall_us + arrival_shift;
            w.push(u).unwrap();
        }
        archive.shutdown().unwrap();
        let range = archive.reader().bind(&key, 0, i64::MAX).unwrap();
        let first = range.at_time(1_000_000).unwrap().unwrap();
        let key_unit = range.read_key(first).unwrap();
        assert_eq!(key_unit.arrival_us, key_unit.wall_us);
        let mut cursor = range.playback(first).unwrap();
        let mut pictures = 0;
        while let Some(item) = cursor.next_item().unwrap() {
            if let PlaybackItem::Picture(u) = item {
                assert_eq!(u.arrival_us, u.wall_us);
                pictures += 1;
            }
        }
        assert_eq!(pictures, 90);
        let mut media = vec![];
        let mut pending = vec![dir.path().to_path_buf()];
        while let Some(at) = pending.pop() {
            for entry in fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.extension().is_some_and(|x| x == "mp4") {
                    let bytes = fs::read(&path).unwrap();
                    media.push((path.strip_prefix(dir.path()).unwrap().into(), bytes));
                }
            }
        }
        media.sort();
        let db = rusqlite::Connection::open(dir.path().join("index.db")).unwrap();
        let mut rows = db.prepare("SELECT * FROM frames").unwrap();
        let columns = rows.column_count();
        let mut frames = rows
            .query_map([], |r| {
                (0..columns)
                    .map(|i| {
                        r.get::<_, rusqlite::types::Value>(i)
                            .map(|v| format!("{v:?}"))
                    })
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map(|v| v.join(","))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        drop(rows);
        frames.sort();
        (dir, media, frames)
    }
    let (_same, same_media, same_frames) = record(0);
    let (_late, late_media, late_frames) = record(3_600_000_000);
    assert!(!same_media.is_empty() && same_frames.len() == 90);
    assert_eq!(same_media, late_media);
    assert_eq!(same_frames, late_frames);
}

#[test]
fn directional_lookup_finds_the_nearest_picture_from_a_position_the_binding_does_not_hold() {
    let dir = tempfile::tempdir().unwrap();
    let mut archive = Archive::open(setup(dir.path())).unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = archive.writer(&key, false).unwrap();
    let p = params();
    // Pictures 0..10 (1.00 s to 1.45 s), a gap, then 30..40 (2.50 s to 2.95 s).
    for seq in (0..10).chain(30..40) {
        w.push(unit(seq, seq % 10 == 0, p.clone())).unwrap();
    }
    archive.shutdown().unwrap();
    let range = archive.reader().bind(&key, 0, i64::MAX).unwrap();
    let at = |seq: u64| Position {
        wall_us: 1_000_000 + seq as i64 * 50_000,
        sequence: seq + 1,
    };
    // From inside the gap, a position this binding never held: the far earlier picture, not the nearer later one.
    let gap = Position {
        wall_us: 2_400_000,
        sequence: 500,
    };
    assert!(range.step(gap, false).is_err());
    assert_eq!(range.directional(gap, false).unwrap(), Some(at(9)));
    assert_eq!(range.directional(gap, true).unwrap(), Some(at(30)));
    // On a timestamp tie the sequence decides: a higher sequence at the same time is after.
    let tied = Position {
        wall_us: at(30).wall_us,
        sequence: 0,
    };
    assert_eq!(range.directional(tied, true).unwrap(), Some(at(30)));
    assert_eq!(range.directional(at(30), true).unwrap(), Some(at(31)));
    assert_eq!(range.directional(at(0), false).unwrap(), None);
}

#[test]
fn an_extended_binding_continues_its_cursor_and_announces_a_gap_when_recording_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let mut archive = Archive::open(setup(dir.path())).unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = archive.writer(&key, false).unwrap();
    let reader = archive.reader();
    let p = params();
    let recorded_to = |end: i64| {
        let reader = reader.clone();
        let key = key.clone();
        move || {
            reader
                .bind(&key, 0, i64::MAX)
                .unwrap()
                .coverage()
                .unwrap()
                .last()
                .is_some_and(|c| c.1 >= end)
        }
    };
    let drain = |cursor: &mut Playback| {
        let mut out = vec![];
        while let Some(item) = cursor.next_item().unwrap() {
            out.push(match item {
                PlaybackItem::Parameters(_) => "parameters".to_string(),
                PlaybackItem::Gap { start_us, end_us } => format!("gap {start_us}..{end_us}"),
                PlaybackItem::Picture(u) => u.sequence.to_string(),
            });
        }
        out
    };
    for i in 0..10 {
        w.push(unit(i, i % 10 == 0, p.clone())).unwrap();
    }
    wait(recorded_to(1_500_000));
    let range = reader.bind(&key, 1_000_000, 100_000_000).unwrap();
    let copy = reader.bind(&key, 1_000_000, 100_000_000).unwrap();
    let first = range.at_time(1_000_000).unwrap().unwrap();
    let mut cursor = range.playback(first).unwrap();
    let played = drain(&mut cursor);
    assert_eq!(played.len(), 11, "{played:?}");
    assert!(cursor.at_end());
    assert!(!cursor.extend().unwrap().grew, "nothing new was recorded");
    // Across a segment boundary (two seconds) and the writer's commits.
    for i in 10..70 {
        w.push(unit(i, i % 10 == 0, p.clone())).unwrap();
    }
    wait(recorded_to(4_500_000));
    assert!(cursor.extend().unwrap().grew);
    let played = drain(&mut cursor);
    let expected = (11..=70).map(|n| n.to_string()).collect::<Vec<_>>();
    let pictures = played
        .iter()
        .filter(|s| s.parse::<u64>().is_ok())
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(pictures, expected);
    assert!(!played.iter().any(|s| s.starts_with("gap")), "{played:?}");
    // Recording stops and resumes three seconds later.
    w.discontinuity().unwrap();
    for i in 130..135 {
        w.push(unit(i, i == 130, p.clone())).unwrap();
    }
    wait(recorded_to(7_700_000));
    assert!(cursor.extend().unwrap().grew);
    let played = drain(&mut cursor);
    assert_eq!(
        played,
        [
            "gap 4500000..7500000",
            "parameters",
            "131",
            "132",
            "133",
            "134",
            "135"
        ]
    );
    // A binding that is not extended keeps the copy it took.
    assert_eq!(copy.coverage().unwrap(), [(1_000_000, 1_500_000)]);
    drop(w);
    archive.shutdown().unwrap();
}

/// One export across two gaps leaves them out and lists them, with decode times that run straight on,
/// an exact size and a duration limit on the media time; a range without gaps exports the same bytes either way; a
/// format change between runs is still refused.
#[test]
fn an_export_skipping_gaps_runs_straight_through_and_lists_what_it_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let mut archive = Archive::open(setup(dir.path())).unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let other = StreamKey::new("door", StreamKind::Main).unwrap();
    let p = params();
    let mut alternate = (*p).clone();
    let mut entry = alternate.sample_entry.to_vec();
    entry[32..34].copy_from_slice(&320u16.to_be_bytes());
    alternate.width = 320;
    alternate.sample_entry = entry.into();
    let alternate = Arc::new(alternate);
    // gate: 1.0 to 2.5 s, 4.0 to 5.5 s and 7.0 to 7.55 s. door: the same first two runs, the second at another size.
    let w = archive.writer(&key, false).unwrap();
    let d = archive.writer(&other, false).unwrap();
    for (from, to) in [(0, 30), (60, 90), (120, 131)] {
        for i in from..to {
            w.push(unit(i, i == from, p.clone())).unwrap();
            if to <= 90 {
                let format = if from == 0 { &p } else { &alternate };
                d.push(unit(i, i == from, format.clone())).unwrap();
            }
        }
        w.discontinuity().unwrap();
        d.discontinuity().unwrap();
    }
    drop((w, d));
    archive.shutdown().unwrap();
    let reader = archive.reader();
    let limits = ExportLimits {
        duration_us: 3_600_000,
        bytes: u64::MAX,
        gaps: usize::MAX,
    };
    let body = |mut stream: ExportStream| {
        let mut out = vec![];
        while let Some(chunk) = stream.next_chunk().unwrap() {
            out.extend_from_slice(&chunk);
        }
        out
    };
    let ticks = |bytes: &[u8]| {
        bytes
            .windows(4)
            .enumerate()
            .filter(|(_, w)| *w == b"tfdt")
            .map(|(at, _)| u64::from_be_bytes(bytes[at + 8..at + 16].try_into().unwrap()))
            .collect::<Vec<_>>()
    };
    // A plain export refuses the span before it looks, and refuses the gaps within a large enough limit.
    let range = reader.bind(&key, 1_000_000, 8_000_000).unwrap();
    assert!(matches!(range.export(limits), Err(Error::LimitExceeded)));
    let wide = ExportLimits {
        duration_us: u64::MAX,
        bytes: u64::MAX,
        gaps: usize::MAX,
    };
    let range = reader.bind(&key, 1_000_000, 8_000_000).unwrap();
    assert!(matches!(range.export(wide), Err(Error::RangeGap)));
    let stream = reader
        .bind(&key, 1_000_000, 8_000_000)
        .unwrap()
        .export_skipping_gaps(limits)
        .unwrap();
    assert_eq!((stream.start_us, stream.end_us), (1_000_000, 7_550_000));
    assert_eq!(
        stream.gaps,
        [
            (2_500_000, 4_000_000),
            (5_500_000, 7_000_000),
            (7_550_000, 8_000_000)
        ]
    );
    let length = stream.content_length;
    let file = body(stream);
    assert_eq!(file.len() as u64, length);
    // 71 pictures, each 4,500 ticks after the one before: no jump where the gaps were.
    assert_eq!(ticks(&file), (0..71).map(|n| n * 4500).collect::<Vec<_>>());
    // A range starting inside a gap starts at the next run's key, and the leading hole is listed too.
    let late = reader
        .bind(&key, 3_000_000, 5_000_000)
        .unwrap()
        .export_skipping_gaps(limits)
        .unwrap();
    assert_eq!(
        (late.start_us, late.gaps.clone()),
        (4_000_000, vec![(3_000_000, 4_000_000)])
    );
    // The duration limit counts the 3.55 s of pictures, not the 7 s span.
    let short = ExportLimits {
        duration_us: 3_500_000,
        bytes: u64::MAX,
        gaps: usize::MAX,
    };
    assert!(matches!(
        reader
            .bind(&key, 1_000_000, 8_000_000)
            .unwrap()
            .export_skipping_gaps(short),
        Err(Error::LimitExceeded)
    ));
    // Without a gap, the same bytes either way.
    let plain = body(
        reader
            .bind(&key, 1_200_000, 2_400_000)
            .unwrap()
            .export(limits)
            .unwrap(),
    );
    let skipped = reader
        .bind(&key, 1_200_000, 2_400_000)
        .unwrap()
        .export_skipping_gaps(limits)
        .unwrap();
    assert!(skipped.gaps.is_empty());
    assert_eq!(body(skipped), plain);
    // One file has one decoder configuration.
    assert!(matches!(
        reader
            .bind(&other, 1_000_000, 6_000_000)
            .unwrap()
            .export_skipping_gaps(limits),
        Err(Error::FormatChange { .. })
    ));
}

/// An extension reports only the end of the coverage that changed, and those changes, applied in turn to
/// the coverage the binding had when it opened, always give its full coverage: across segments, a format change, a
/// gap and the writer's commits.
#[test]
fn an_extended_bindings_coverage_changes_add_up_to_its_full_coverage() {
    let dir = tempfile::tempdir().unwrap();
    let mut archive = Archive::open(setup(dir.path())).unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = archive.writer(&key, false).unwrap();
    let reader = archive.reader();
    let (p, wide) = (
        params(),
        Arc::new(Parameters {
            width: 1280,
            ..(*params()).clone()
        }),
    );
    let seen = |at: i64| {
        let (reader, key) = (reader.clone(), key.clone());
        move || {
            reader
                .bind(&key, 0, i64::MAX)
                .unwrap()
                .at_or_after(at)
                .unwrap()
                .is_some_and(|p| p.wall_us == at)
        }
    };
    for i in 0..10 {
        w.push(unit(i, i == 0, p.clone())).unwrap();
    }
    wait(seen(1_000_000 + 9 * 50_000));
    let mut range = reader.bind(&key, 0, i64::MAX).unwrap();
    let mut kept = range.track_coverage().unwrap();
    assert_eq!(kept, range.coverage().unwrap());
    let mut changes = 0;
    for i in 10..120u64 {
        // Keys every second rotate the two-second segments; a format change at 60, a gap of three seconds at 90.
        if i == 90 {
            w.discontinuity().unwrap();
        }
        let mut u = unit(
            i,
            i % 20 == 0 || i == 60 || i == 90,
            if i >= 60 { wide.clone() } else { p.clone() },
        );
        if i >= 90 {
            u.wall_us += 3_000_000;
            u.arrival_us += 3_000_000;
        }
        let at = u.wall_us;
        w.push(u).unwrap();
        wait(seen(at));
        let extension = range.extend().unwrap();
        if let Some((from, tail)) = extension.coverage {
            // Only the end is folded again: the interval still open before the newest segments and those after it.
            assert!(
                tail.len() <= 3 && from + 3 >= kept.len(),
                "{from}, {tail:?} at {i}"
            );
            kept.truncate(from);
            kept.extend(tail);
            changes += 1;
        }
        assert_eq!(kept, range.coverage().unwrap(), "picture {i}");
    }
    assert!(changes >= 100);
    assert_eq!(kept.len(), 3, "{kept:?}");
    drop(w);
    archive.shutdown().unwrap();
}

/// An export skipping gaps leaves out at most `limits.gaps` of them and stops as soon as there would be
/// more, and its preflight opens each segment file at most once, taking init boxes from the index.
#[test]
fn an_export_skipping_gaps_is_refused_past_its_gap_limit_and_opens_each_segment_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut archive = Archive::open(setup(dir.path())).unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let p = params();
    // 130 runs of two pictures, each its own segment, 50 ms apart: 129 gaps between them.
    let w = archive.writer(&key, false).unwrap();
    for run in 0..130u64 {
        for i in [run * 3, run * 3 + 1] {
            w.push(unit(i, i == run * 3, p.clone())).unwrap();
        }
        w.discontinuity().unwrap();
    }
    drop(w);
    archive.shutdown().unwrap();
    let reader = archive.reader();
    let wall = |seq: u64| 1_000_000 + seq as i64 * 50_000;
    let limits = ExportLimits {
        duration_us: 3_600_000_000,
        bytes: u64::MAX,
        gaps: 128,
    };
    let all = reader.bind(&key, wall(0), wall(129 * 3 + 2)).unwrap();
    assert!(matches!(
        all.export_skipping_gaps(limits),
        Err(Error::LimitExceeded)
    ));
    crate::volume::SEGMENT_OPENS.set(0);
    let fewer = reader.bind(&key, wall(0), wall(128 * 3 + 2)).unwrap();
    let export = fewer.export_skipping_gaps(limits).unwrap();
    assert_eq!(export.gaps.len(), 128);
    assert_eq!(
        crate::volume::SEGMENT_OPENS.get(),
        129,
        "one open per segment"
    );
    // A range starting inside the first gap has a leading gap: a limit of 0 refuses it before any segment is opened.
    crate::volume::SEGMENT_OPENS.set(0);
    let leading = reader
        .bind(&key, wall(2) + 10_000, wall(129 * 3 + 2))
        .unwrap();
    assert!(matches!(
        leading.export_skipping_gaps(ExportLimits { gaps: 0, ..limits }),
        Err(Error::LimitExceeded)
    ));
    assert_eq!(crate::volume::SEGMENT_OPENS.get(), 0);
    let leading = reader.bind(&key, wall(2) + 10_000, wall(5)).unwrap();
    assert_eq!(
        leading
            .export_skipping_gaps(ExportLimits { gaps: 1, ..limits })
            .unwrap()
            .gaps,
        [(wall(2) + 10_000, wall(3))]
    );
}

/// A read-only reader opened while the archive records: it takes no writer lock, recording carries on, it reads what
/// the writer committed, and a segment removed while it reads is a gap, never an error.
#[test]
fn read_only_reader_reads_beside_a_recording_archive_and_skips_a_removed_segment() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path());
    let mut archive = Archive::open(cfg.clone()).unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let p = params();
    let w = archive.writer(&key, false).unwrap();
    // 8 s of pictures, a key every second; segments rotate at the first key after 2 s.
    for seq in 0..160 {
        w.push(unit(seq, seq % 20 == 0, p.clone())).unwrap();
    }
    let committed = |reader: &ArchiveReader| -> i64 {
        reader
            .coverage(&key, 0, i64::MAX)
            .unwrap()
            .last()
            .map_or(0, |c| c.1)
    };
    let ro = ArchiveReader::open_read_only(cfg.clone()).unwrap();
    // The writer commits its index transaction about every 10 s; the read-only reader sees only what is committed.
    let started = Instant::now();
    while committed(&ro) < 6_000_000 {
        assert!(started.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(50));
    }
    // The archive still holds its writer lock: the read-only reader neither took it nor broke it.
    let lock = File::options()
        .write(true)
        .open(cfg.index.with_added_extension("writer-lock"))
        .unwrap();
    assert!(fs2::FileExt::try_lock_exclusive(&lock).is_err());
    // A second segment's file goes, as retention would remove it.
    let paths: Vec<String> = {
        let db = rusqlite::Connection::open(&cfg.index).unwrap();
        let mut q = db
            .prepare("SELECT path FROM segments WHERE stream='gate/main' ORDER BY wall")
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    assert!(paths.len() >= 3, "{paths:?}");
    let range = ro.bind(&key, 0, 6_000_000).unwrap();
    let first = range
        .directional_key(
            Position {
                wall_us: 0,
                sequence: 0,
            },
            true,
            true,
        )
        .unwrap()
        .unwrap();
    let mut cursor = range.playback(first).unwrap();
    let mut pictures = vec![];
    let mut gaps = vec![];
    let mut removed = false;
    while let Some(item) = cursor.next_item().unwrap() {
        match item {
            PlaybackItem::Picture(u) => {
                pictures.push(u.wall_us);
                if !removed {
                    fs::remove_file(dir.path().join(&paths[1])).unwrap();
                    removed = true;
                }
            }
            PlaybackItem::Gap { start_us, end_us } => gaps.push((start_us, end_us)),
            PlaybackItem::Parameters(_) => {}
        }
    }
    assert_eq!(pictures.first(), Some(&1_000_000));
    assert_eq!(gaps.len(), 1, "{gaps:?}");
    let (gap_start, gap_end) = gaps[0];
    assert!(pictures.iter().all(|&t| t < gap_start || t >= gap_end));
    assert!(pictures.iter().any(|&t| t >= gap_end));
    // Recording carried on through the read.
    for seq in 160..200 {
        w.push(unit(seq, seq % 20 == 0, p.clone())).unwrap();
    }
    wait(|| committed(&archive.reader()) >= 10_000_000);
    // The read-only reader's counter of open segments never moves.
    assert_eq!(ro.footage_generation().unwrap(), 0);
    drop(w);
    archive.shutdown().unwrap();
}

/// A read-only reader of an index that does not exist fails, and creates nothing.
#[test]
fn read_only_reader_of_a_missing_index_fails_and_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path());
    assert!(ArchiveReader::open_read_only(cfg.clone()).is_err());
    assert!(!cfg.index.exists());
    assert!(!cfg.index.with_added_extension("writer-lock").exists());
}
/// A recording that cannot be read during a rebuilt index's listing (permission denied) keeps the
/// listing open, reported as unfinished, rather than being skipped; once readable, the next check indexes it.
#[test]
fn a_recording_that_cannot_be_read_yet_keeps_the_listing_open() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = setup(dir.path());
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    cfg.retention.insert(key.to_string(), Default::default());
    let mut a = Archive::open(cfg.clone()).unwrap();
    wait(|| a.status().unwrap().recovery_completed == 1);
    let w = a.writer(&key, false).unwrap();
    let day = 86_400_000_000i64;
    let p = params();
    for start in [day, day * 2] {
        recorded_segment(&w, start, &p);
    }
    a.shutdown().unwrap();
    drop(a);
    let older = {
        let db = index::open(&cfg.index).unwrap();
        db.query_row("SELECT path FROM segments ORDER BY wall LIMIT 1", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap()
    };
    let older = dir.path().join(older);
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{}{suffix}", cfg.index.display()));
    }
    fs::set_permissions(&older, fs::Permissions::from_mode(0o000)).unwrap();
    let mut a = Archive::open(cfg.clone()).unwrap();
    wait(|| a.status().unwrap().storage_errors > 0);
    let status = a.status().unwrap();
    fs::set_permissions(&older, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(status.recovery_walk, "the listing was reported finished");
    a.shutdown().unwrap();
    drop(a);
    let mut a = Archive::open(cfg.clone()).unwrap();
    wait(|| !a.status().unwrap().recovery_walk);
    a.shutdown().unwrap();
    let db = index::open(&cfg.index).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM segments", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        2
    );
}

/// Inserts indexed segments of `stream`, one per `hours_ago` entry (64 bytes each, 1 s long), with their files.
fn seed_segments(dir: &Path, db: &rusqlite::Connection, stream: &str, hours_ago: &[i64]) {
    let now = time::OffsetDateTime::now_utc().unix_timestamp() * 1_000_000;
    for (n, hours) in hours_ago.iter().enumerate() {
        let wall = now - hours * 3_600_000_000 - n as i64;
        let rel = format!("{stream}/1970-01-01/{wall}_0.mp4");
        let path = dir.join(&rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, [0; 64]).unwrap();
        db.execute(
            "INSERT INTO segments(stream,path,wall,rtp,bytes,clean,end_us,incident) VALUES(?,?,?,0,64,1,?,?)",
            rusqlite::params![stream, rel, wall, wall + 1_000_000, n % 2 == 1],
        )
        .unwrap();
    }
}

fn rows_of(db: &rusqlite::Connection, stream: &str) -> i64 {
    db.query_row(
        "SELECT count(*) FROM segments WHERE stream=?",
        [stream],
        |r| r.get(0),
    )
    .unwrap()
}

/// A removed camera's segments go before any other stream's, its
/// newest hour and incident footage included, 8 a pass and a pass each tick until none are left; another camera's
/// footage and its newest hour are untouched with no limit or pressure; quarantined files are left.
#[test]
fn a_removing_streams_segments_go_first_eight_a_pass_newest_hour_included() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = setup(dir.path());
    cfg.removing.insert("gone".into());
    let db = index::open(&cfg.index).unwrap();
    seed_segments(dir.path(), &db, "gone/main", &[0; 9]);
    seed_segments(dir.path(), &db, "gone/sub", &[30, 0, 0]);
    seed_segments(dir.path(), &db, "kept/main", &[480, 0]);
    let quarantined = dir.path().join("quarantine/gone/main/1970-01-01/0_0.mp4");
    fs::create_dir_all(quarantined.parent().unwrap()).unwrap();
    fs::write(&quarantined, [0; 8]).unwrap();
    db.execute_batch("CREATE TABLE removed(stream,end_us); CREATE TRIGGER removed_order AFTER DELETE ON segments BEGIN INSERT INTO removed VALUES(old.stream,old.end_us);END;").unwrap();
    let core = Mutex::new(store::Store::open(Arc::new(cfg)).unwrap());
    store::maintain(&core).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM removed", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        8,
        "8 a pass"
    );
    // Oldest first across the camera's two streams: the 30-hour-old sub segment went first.
    let first: String = db
        .query_row(
            "SELECT stream FROM removed ORDER BY rowid LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(first, "gone/sub");
    store::maintain(&core).unwrap();
    store::maintain(&core).unwrap();
    core.into_inner().unwrap().finish().unwrap();
    assert_eq!(rows_of(&db, "gone/main") + rows_of(&db, "gone/sub"), 0);
    assert_eq!(
        rows_of(&db, "kept/main"),
        2,
        "another camera's footage is untouched"
    );
    assert!(quarantined.is_file(), "quarantined files are left");
    assert!(
        !dir.path()
            .join("gone/main/1970-01-01")
            .read_dir()
            .unwrap()
            .any(|e| e.unwrap().path().extension().is_some_and(|x| x == "mp4"))
    );
}

/// Pruning: under space pressure the removed camera's footage goes before another camera's older footage.
#[test]
fn under_space_pressure_a_removing_stream_goes_before_older_footage() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = setup(dir.path());
    cfg.quota_bytes = Some(1);
    cfg.removing.insert("gone".into());
    let db = index::open(&cfg.index).unwrap();
    seed_segments(dir.path(), &db, "old/main", &[480, 470, 0]);
    seed_segments(dir.path(), &db, "gone/main", &[0, 0]);
    db.execute_batch("CREATE TABLE removed(stream); CREATE TRIGGER removed_order AFTER DELETE ON segments BEGIN INSERT INTO removed VALUES(old.stream);END;").unwrap();
    let core = Mutex::new(store::Store::open(Arc::new(cfg)).unwrap());
    store::maintain(&core).unwrap();
    core.into_inner().unwrap().finish().unwrap();
    let order: Vec<String> = db
        .prepare("SELECT stream FROM removed ORDER BY rowid")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(order, ["gone/main", "gone/main", "old/main", "old/main"]);
}

/// Pruning: the removing set given to an open archive (as the engine does on each apply) prunes it; the
/// current segment of a removing stream is not taken until it is sealed.
#[test]
fn set_removing_prunes_an_open_archive_but_never_its_current_segment() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Archive::open(setup(dir.path())).unwrap();
    let key = StreamKey::new("gone", StreamKind::Main).unwrap();
    let w = a.writer(&key, false).unwrap();
    let p = params();
    // 50 ms a picture and a key every 40: five segments of 2 s, the last still open.
    for seq in 0..=200 {
        w.push(unit(seq, seq % 40 == 0, p.clone())).unwrap();
    }
    let rows = |a: &Archive| {
        index::reader(&a.cfg.index)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM segments WHERE stream='gone/main'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    // The writer commits its rows in batches: generous waits, for a loaded machine.
    until("the segments were not indexed", || rows(&a) >= 4);
    a.set_removing(&["gone".to_owned()].into()).unwrap();
    until("the sealed segments were not pruned", || rows(&a) <= 1);
    std::thread::sleep(Duration::from_millis(2_500));
    assert_eq!(
        rows(&a),
        1,
        "the current segment is kept while it is written"
    );
    a.close_writer(&key).unwrap();
    until("the sealed last segment was not pruned", || rows(&a) == 0);
}

fn until(failure: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(60), "{failure}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Pruning: a failed unlink ends the pass and asks for a rescan, which settles the row left unclean;
/// the pass after it tries the segment again.
#[test]
fn a_failed_unlink_of_a_removing_segment_is_retried_on_the_next_pass() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = setup(dir.path());
    cfg.removing.insert("gone".into());
    {
        let db = index::open(&cfg.index).unwrap();
        seed_segments(dir.path(), &db, "gone/main", &[0, 0]);
    }
    let day = dir.path().join("gone/main/1970-01-01");
    fs::set_permissions(&day, fs::Permissions::from_mode(0o555)).unwrap();
    let mut a = Archive::open(cfg.clone()).unwrap();
    let start = Instant::now();
    while a.status().unwrap().storage_errors == 0 {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "the unlink did not fail"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let db = index::reader(&cfg.index).unwrap();
    let rows = || rows_of(&db, "gone/main");
    assert_eq!(rows(), 2, "a failed unlink keeps the row");
    fs::set_permissions(&day, fs::Permissions::from_mode(0o755)).unwrap();
    let start = Instant::now();
    while rows() > 0 {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "the segment was not tried again"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    a.shutdown().unwrap();
    assert!(
        !day.read_dir()
            .unwrap()
            .any(|e| e.unwrap().path().extension().is_some_and(|x| x == "mp4"))
    );
}

/// Pruning: an unindexed file of a removing stream is indexed at the location's next check, once the
/// stream has no rows left (a stream with none is listed in full), and then pruned.
#[test]
fn an_unindexed_file_of_a_removing_stream_is_indexed_at_the_next_check_and_pruned() {
    let dir = tempfile::tempdir().unwrap();
    let key = StreamKey::new("gone", StreamKind::Main).unwrap();
    let file = {
        let mut a = Archive::open(setup(dir.path())).unwrap();
        let w = a.writer(&key, false).unwrap();
        let p = params();
        for seq in 0..=60 {
            w.push(unit(seq, seq % 40 == 0, p.clone())).unwrap();
        }
        a.close_writer(&key).unwrap();
        a.shutdown().unwrap();
        let db = index::open(&a.cfg.index).unwrap();
        let file: String = db
            .query_row(
                "SELECT path FROM segments WHERE stream='gone/main' ORDER BY wall LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        db.execute("DELETE FROM segments WHERE stream='gone/main'", [])
            .unwrap();
        dir.path().join(file)
    };
    assert!(file.is_file());
    let mut cfg = setup(dir.path());
    cfg.removing.insert("gone".into());
    let a = Archive::open(cfg).unwrap();
    let start = Instant::now();
    while file.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "the unindexed file was not indexed and pruned"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(a);
}
/// Opening an archive never touches its drive, and a shutdown is bounded while the drive does not answer. The
/// archive's lock is held until the workers end, and the shutdown finishes once the drive answers again.
#[test]
fn an_archive_opens_and_stops_within_bounds_on_a_drive_that_does_not_answer() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path());
    let stuck = crate::volume::stalled(dir.path());
    let started = Instant::now();
    let mut a = Archive::open(cfg.clone()).unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = a.writer(&key, false).unwrap();
    w.push(unit(0, true, params())).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "opening waited on the drive: {:?}",
        started.elapsed()
    );
    // Status reads wait at most their bound, then show the drive as not online, and as not answering once its look
    // has gone unanswered long enough.
    let watching = Instant::now();
    loop {
        let started = Instant::now();
        let status = a.status().unwrap();
        assert!(started.elapsed() < STATUS_WAIT + Duration::from_millis(250));
        assert!(!status.online && status.free_bytes.is_none() && status.drive.is_none());
        if status.not_answering {
            break;
        }
        assert!(watching.elapsed() < drive::NOT_ANSWERING_AFTER * 2);
        std::thread::sleep(Duration::from_millis(100));
    }
    let started = Instant::now();
    assert!(!a.shutdown_within(Duration::from_millis(300)).unwrap());
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(
        Archive::open(cfg.clone()).is_err(),
        "a second archive opened on an index still in use"
    );
    drop(stuck);
    // The look that stuck answers once the drive does; the reads after it are fresh again.
    wait(|| {
        let status = a.status().unwrap();
        status.online && !status.not_answering && status.total_bytes.is_some()
    });
    // The drive's identity comes with its space, from the same look.
    assert_eq!(a.status().unwrap().drive, drive::identity_of(&cfg.root));
    assert!(a.shutdown_within(Duration::from_secs(10)).unwrap());
    assert!(a.shutdown_within(Duration::ZERO).unwrap());
    drop(a);
    Archive::open(cfg).unwrap().shutdown().unwrap();
}
/// An open that fails, whether before the index's recent scan or as the prober would start, leaves
/// no prober or worker running: nothing calls on the footage directory afterwards, and the index opens again at once.
#[test]
fn a_failed_open_leaves_nothing_running() {
    for step in ["scan", "probe"] {
        let dir = tempfile::tempdir().unwrap();
        let cfg = setup(dir.path());
        let fail = cfg.index.with_added_extension(format!("fail-{step}"));
        std::fs::write(&fail, b"").unwrap();
        crate::volume::forget_touches(&cfg.root);
        assert!(Archive::open(cfg.clone()).is_err(), "{step}");
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            !crate::volume::touched(&cfg.root),
            "{step}: something left running by the failed open called on the drive"
        );
        std::fs::remove_file(&fail).unwrap();
        Archive::open(cfg).unwrap().shutdown().unwrap();
    }
}

/// A writer closes within its bound while its drive does not answer. Until its worker has
/// ended the stream stays reserved, so asking for its writer again (as three configuration changes would) starts no
/// second worker; once the drive answers the one late worker drains and joins, and the stream records again.
#[test]
fn a_writer_closes_within_its_bound_on_a_drive_that_does_not_answer() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path());
    let mut a = Archive::open(cfg.clone()).unwrap();
    wait(|| !a.status().unwrap().remount_check);
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = a.writer(&key, false).unwrap();
    let p = params();
    w.push(unit(0, true, p.clone())).unwrap();
    let stuck = crate::volume::stalled(dir.path());
    for seq in 1..42 {
        w.push(unit(seq, seq % 20 == 0, p.clone())).unwrap();
    }
    let started = Instant::now();
    assert!(
        !a.close_writer_within(&key, Duration::from_millis(300))
            .unwrap()
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(w.push(unit(42, true, p.clone())).is_err());
    for _ in 0..3 {
        assert!(
            a.writer(&key, false).is_err(),
            "a second writer started for a stream still closing"
        );
        assert!(a.stream_closing(&key));
        assert_eq!(a.closing_writers(), 1);
    }
    assert!(a.failed_worker().is_none());
    drop(stuck);
    wait(|| a.closing_writers() == 0);
    assert!(!a.stream_closing(&key));
    let again = a.writer(&key, false).unwrap();
    recorded_segment(&again, 86_400_000_000, &p);
    assert!(
        a.close_writer_within(&key, Duration::from_secs(10))
            .unwrap()
    );
    a.shutdown().unwrap();
    let db = index::reader(&cfg.index).unwrap();
    let streams: i64 = db
        .query_row(
            "SELECT count(*) FROM segments WHERE stream = 'gate/main' AND clean = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(streams >= 1);
}

/// A writer's footage class changes in place. The open segment keeps its class up to the next key, which
/// starts a segment of the new class, with no gap: no writer closed or opened, no seal, and one interval of coverage.
#[test]
fn a_writers_class_changes_at_the_next_key_with_no_gap() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path());
    let mut archive = Archive::open(cfg.clone()).unwrap();
    let key = StreamKey::new("class", StreamKind::Main).unwrap();
    let mut writer = archive.writer(&key, false).unwrap();
    assert!(!writer.incident());
    let p = params();
    // A key every 5 pictures.
    for seq in 0..12 {
        writer.push(unit(seq, seq % 5 == 0, p.clone())).unwrap();
    }
    // Changed mid-group: the pictures up to the next key stay in the continuous segment.
    writer.set_incident(true);
    assert!(writer.incident());
    for seq in 12..20 {
        writer.push(unit(seq, seq % 5 == 0, p.clone())).unwrap();
    }
    archive.shutdown().unwrap();
    drop(archive);
    let db = index::reader(&cfg.index).unwrap();
    let rows = db
        .prepare(
            "SELECT s.incident, s.path, MIN(f.seq), MAX(f.seq) FROM segments s JOIN frames f ON f.segment=s.id
             GROUP BY s.id ORDER BY s.wall",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get::<_, bool>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let classes: Vec<_> = rows.iter().map(|(i, _, a, b)| (*i, *a, *b)).collect();
    assert_eq!(classes, [(false, 1, 15), (true, 16, 20)]);
    assert!(rows[1].1.ends_with("~i.mp4"), "{rows:?}");
    assert!(!rows[1].1.contains("~r"), "no gap marked: {rows:?}");
    let archive = Archive::open(cfg).unwrap();
    let coverage = archive.coverage(&key, 0, i64::MAX / 2).unwrap();
    assert_eq!(coverage.len(), 1, "{coverage:?}");
}

/// An archive retiring on a drive that does not answer keeps its streams reserved. Its writers,
/// the one still active when it was told to stop and the one already closing, keep their streams' keys until they
/// join: `stream_alive` says so throughout, and only once the drive answers and they have ended does it clear.
#[test]
fn a_retiring_archives_writers_keep_their_streams_reserved_until_they_join() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path());
    let mut a = Archive::open(cfg).unwrap();
    let active = StreamKey::new("held", StreamKind::Main).unwrap();
    let closing = StreamKey::new("held", StreamKind::Sub).unwrap();
    let stuck = crate::volume::stalled(dir.path());
    for key in [&active, &closing] {
        let w = a.writer(key, false).unwrap();
        w.push(unit(0, true, params())).unwrap();
        drop(w);
    }
    // One writer starts closing and cannot finish; the archive is then told to stop and cannot either.
    a.begin_close_writer(&closing).unwrap();
    assert!(!a.shutdown_within(Duration::from_millis(200)).unwrap());
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        a.stream_alive(&active),
        "the active writer's stream is reserved"
    );
    assert!(
        a.stream_alive(&closing),
        "the closing writer's stream is reserved"
    );
    drop(stuck);
    assert!(a.shutdown_within(Duration::from_secs(10)).unwrap());
    assert!(!a.stream_alive(&active));
    assert!(!a.stream_alive(&closing));
}

/// A look that finished with an error says which kind, so a location whose looks keep failing
/// isn't taken as one whose first look is still to come.
#[test]
fn a_failed_look_says_what_kind_of_error_it_was() {
    use std::io::{Error as IoError, ErrorKind};
    assert_eq!(
        LookFailure::of(&IoError::from(ErrorKind::PermissionDenied)),
        LookFailure::NoPermission
    );
    assert_eq!(
        LookFailure::of(&IoError::from(ErrorKind::ReadOnlyFilesystem)),
        LookFailure::NoPermission
    );
    assert_eq!(
        LookFailure::of(&IoError::from(ErrorKind::Other)),
        LookFailure::Other
    );
    let parts = |look| {
        let (answered, failed, space) = look_parts(look);
        (answered, failed, space.is_some())
    };
    assert_eq!(parts(drive::Look::Pending), (false, None, false));
    assert_eq!(parts(drive::Look::NotAnswering), (false, None, false));
    assert_eq!(
        parts(drive::Look::Answered(Space::Away)),
        (true, None, false)
    );
    assert_eq!(
        parts(drive::Look::Answered(Space::Unanswered(
            None,
            LookFailure::NoPermission
        ))),
        (false, Some(LookFailure::NoPermission), false)
    );
    assert_eq!(
        parts(drive::Look::Answered(Space::Unanswered(
            None,
            LookFailure::Other
        ))),
        (false, Some(LookFailure::Other), false)
    );
}

/// A 3-minute HEVC pre-roll burst (2 MB keyframe + 3,600 × 12 KB deltas ≈ 45.2 MB) pushed at once when an
/// incident opens must not overflow the storage lane queue.
#[test]
fn three_minute_hevc_preroll_burst_does_not_overflow_lane_queue() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = setup(dir.path());
    cfg.segment_seconds = 60;
    let mut archive = Archive::open(cfg.clone()).unwrap();
    let key = StreamKey::new("longgap", StreamKind::Main).unwrap();
    let writer = archive.writer(&key, true).unwrap();
    let p = params();
    let key_data = Bytes::from(vec![0u8; 2_000_000]);
    let delta_data = Bytes::from(vec![0u8; 12_000]);
    for seq in 0..=3600u64 {
        let mut u = unit(seq, seq == 0, p.clone());
        u.data = if seq == 0 {
            key_data.clone()
        } else {
            delta_data.clone()
        };
        writer.push(u).unwrap();
    }
    let overflows = archive.status().unwrap().queue_overflows;
    archive.shutdown().unwrap();
    assert_eq!(overflows, 0, "pre-roll burst overflowed the lane queue");
    let db = index::reader(&cfg.index).unwrap();
    let (segments, frames, min_seq, max_seq): (i64, i64, i64, i64) = db
        .query_row(
            "SELECT COUNT(DISTINCT segment), COUNT(*), MIN(seq), MAX(seq) FROM frames",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!((segments, frames, min_seq, max_seq), (1, 3601, 1, 3601));
}

/// With the storage worker held back, a complete pre-roll of 1 × 2 MB key + 20,000 × 1 KiB deltas
/// (inside the 56 MiB ring bound) must all fit in the write queue without overflowing on picture count, and the store
/// must keep the key and every picture once the worker resumes.
#[test]
fn twenty_thousand_small_pictures_fit_paused_lane_queue() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = setup(dir.path());
    cfg.segment_seconds = 60;
    let mut archive = Archive::open(cfg.clone()).unwrap();
    let key = StreamKey::new("many-small", StreamKind::Main).unwrap();
    let writer = archive.writer(&key, true).unwrap();
    let p = params();
    let key_data = Bytes::from(vec![0u8; 2_000_000]);
    let delta_data = Bytes::from(vec![0u8; 1024]);
    let stuck = crate::volume::stalled(dir.path());
    for seq in 0..=20_000u64 {
        let mut u = unit(seq, seq == 0, p.clone());
        u.data = if seq == 0 {
            key_data.clone()
        } else {
            delta_data.clone()
        };
        writer.push(u).unwrap();
    }
    let overflows_while_paused = archive.status().unwrap().queue_overflows;
    drop(stuck);
    archive.shutdown().unwrap();
    assert_eq!(
        overflows_while_paused, 0,
        "20,001 small pictures inside 56 MiB must not overflow the paused queue"
    );
    let db = index::reader(&cfg.index).unwrap();
    let (segments, frames, min_seq, max_seq, first_key): (i64, i64, i64, i64, i64) = db
        .query_row(
            "SELECT COUNT(DISTINCT segment), COUNT(*), MIN(seq), MAX(seq), SUM(CASE WHEN key=1 THEN 1 ELSE 0 END) FROM frames",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(
        (segments, frames, min_seq, max_seq, first_key),
        (1, 20_001, 1, 20_001, 1)
    );
}

#[test]
fn an_export_read_by_pictures_is_the_same_file_and_says_how_long_it_plays() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Archive::open(setup(dir.path())).unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let w = a.writer(&key, false).unwrap();
    for seq in 0..40 {
        w.push(unit(seq, seq % 20 == 0, params())).unwrap();
    }
    drop(w);
    a.close_writer(&key).unwrap();
    let export = || {
        let limits = ExportLimits {
            duration_us: 10_000_000,
            bytes: 1 << 20,
            gaps: 4,
        };
        let range = a.reader().bind(&key, 1_000_000, 3_000_000).unwrap();
        range.export_skipping_gaps(limits).unwrap()
    };
    let mut whole = vec![];
    let mut by_chunks = export();
    while let Some(chunk) = by_chunks.next_chunk().unwrap() {
        whole.extend_from_slice(&chunk);
    }
    let mut by_pictures = export();
    let (init, parameters) = by_pictures.begin().unwrap().unwrap();
    assert_eq!((parameters.codec, parameters.width), (Codec::H264, 640));
    let (mut file, mut pictures) = (init.to_vec(), vec![]);
    while let Some((fragment, part)) = by_pictures.next_part(&parameters).unwrap() {
        let ExportPart::Picture { unit: picture, .. } = part else {
            panic!("there is no sound")
        };
        assert!(fragment.ends_with(&picture.data));
        file.extend_from_slice(&fragment);
        pictures.push((picture.key, picture.sequence, picture.wall_us));
    }
    assert!(file == whole, "the same bytes");
    assert_eq!(pictures.len(), 40);
    assert_eq!(pictures[20], (true, 21, unit(20, true, params()).wall_us));
    assert_eq!(by_pictures.played_us(), 2_000_000);
    a.shutdown().unwrap();
}

#[test]
fn files_beside_the_footage_are_private_and_leave_nothing_behind() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path());
    let a = Archive::open(cfg.clone()).unwrap();
    let reader = a.reader();
    assert!(reader.names_beside().unwrap().is_empty());
    std::io::Write::write_all(&mut reader.create_beside("one.play").unwrap(), b"locked").unwrap();
    let folder = cfg.root.join(".sw-sending");
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        (mode(&folder), mode(&folder.join("one.play"))),
        (0o700, 0o600)
    );
    assert_eq!(reader.names_beside().unwrap(), ["one.play"]);
    let mut text = String::new();
    std::io::Read::read_to_string(&mut reader.open_beside("one.play").unwrap(), &mut text).unwrap();
    assert_eq!(text, "locked");
    let above = format!("..{}one", std::path::MAIN_SEPARATOR);
    for bad in [above.as_str(), "", ".sw-volume", "a/b"] {
        assert!(reader.create_beside(bad).is_err(), "{bad}");
    }
    assert!(reader.free_bytes().unwrap() > 0);
    reader.remove_beside("one.play").unwrap();
    reader.remove_beside("one.play").unwrap();
    assert!(!folder.exists());
    // Another drive in its place, or none: nothing is written there.
    let marker = format!(".sw-volume-{}", cfg.volume.as_ref().unwrap().as_str());
    fs::remove_file(cfg.root.join(marker)).unwrap();
    assert!(reader.create_beside("one.play").is_err());
    assert!(reader.names_beside().is_err());
    assert!(!folder.exists());
}
