//! Open an existing archive through the public API and exercise index-only navigation.
use rusqlite::Connection;
use sw_media::{StreamKey, StreamKind};
use sw_store::{Archive, Config, initialize};

#[test]
fn opening_a_legacy_index_removes_the_duplicate_and_gaps_follow_traversal_order() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        root: dir.path().into(),
        index: dir.path().join("index.db"),
        volume: Some(initialize(dir.path()).unwrap()),
        segment_seconds: 60,
        quota_bytes: None,
        retention: Default::default(),
        removing: Default::default(),
    };
    let mut initial = Archive::open(cfg.clone()).unwrap();
    initial.shutdown().unwrap();
    drop(initial);
    let db = Connection::open(&cfg.index).unwrap();
    db.execute_batch("CREATE INDEX stream_end ON segments(stream,end_us)")
        .unwrap();
    let mut archive = Archive::open(cfg).unwrap();
    archive.shutdown().unwrap();
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name IN ('stream_end','stream_newest_end')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    assert!(
        db.prepare("SELECT end_us FROM segments INDEXED BY stream_newest_end")
            .is_ok()
    );
    db.execute_batch(
        "INSERT INTO segments(stream,path,wall,rtp,end_us) VALUES
        ('gate/main','gate/main/day/a.mp4',0,0,5000),
        ('gate/main','gate/main/day/b.mp4',10000,0,15000),
        ('gate/main','gate/main/day/c.mp4',30000,0,35000)",
    )
    .unwrap();
    let key = StreamKey::new("gate", StreamKind::Main).unwrap();
    let range = archive.reader().bind(&key, 0, 35000).unwrap();
    assert_eq!(
        range.gaps_between(0, 30000).unwrap(),
        [(5000, 10000), (15000, 30000)]
    );
    assert_eq!(
        range.gaps_between(30000, 0).unwrap(),
        [(15000, 30000), (5000, 10000)]
    );
}
