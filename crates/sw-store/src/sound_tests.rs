//! Sound beside the segments: where it is recorded, what becomes of it when something goes wrong, and reading it back.
use super::*;
use crate::tests::{params, setup, unit, wait};
use bytes::Bytes;
use sw_media::{SoundCodec, SoundFormat, SoundUnit, StreamKind};

/// When the pictures of `unit` begin.
const START: i64 = 1_000_000;
const BLOCK: i64 = 64_000;

fn key() -> StreamKey {
    StreamKey::new("gate", StreamKind::Main).unwrap()
}
fn aac() -> Arc<SoundFormat> {
    Arc::new(SoundFormat {
        codec: SoundCodec::Aac,
        rate: 16_000,
        channels: 1,
        config: Bytes::from_static(&[0x14, 0x08]),
    })
}
fn ulaw() -> Arc<SoundFormat> {
    Arc::new(SoundFormat {
        codec: SoundCodec::Ulaw,
        rate: 8_000,
        channels: 1,
        config: Bytes::new(),
    })
}
/// The block that starts at `wall`, with bytes of its own.
fn block(format: &Arc<SoundFormat>, wall: i64) -> SoundUnit {
    let mut data = wall.to_be_bytes().to_vec();
    data.resize(100 + (wall / BLOCK).rem_euclid(50) as usize, 7);
    SoundUnit {
        data: data.into(),
        format: format.clone(),
        wall_us: wall,
        duration_us: BLOCK as u32,
        sequence: 0,
    }
}
fn blocks(from: i64, to: i64) -> impl Iterator<Item = i64> {
    (from..to).step_by(BLOCK as usize)
}
/// Gives `w` the pictures of `seqs`, 20 a second, a key every 40 of them.
fn show(w: &Writer, seqs: std::ops::Range<u64>) {
    for seq in seqs {
        w.push(unit(seq, seq % 40 == 0, params())).unwrap();
    }
}
/// When picture `seq` is.
fn at(seq: u64) -> i64 {
    START + seq as i64 * 50_000
}
/// Reads everything there is in a range back: the times of its blocks, each checked to have its own bytes.
fn heard(a: &Archive, from: i64, to: i64) -> Vec<i64> {
    let Ok(range) = a.reader().bind(&key(), 0, i64::MAX) else {
        return vec![];
    };
    let mut sounds = range.sounds(from, to).unwrap();
    let mut times = vec![];
    while let Some(piece) = sounds.next_piece().unwrap() {
        let bytes = sounds.read(&piece).unwrap().expect("a block's bytes");
        assert_eq!(bytes, block(&piece.format, piece.wall_us).data);
        assert_eq!(i64::from(piece.duration_us), BLOCK);
        times.push(piece.wall_us);
    }
    times
}
fn files(a: &Archive, kind: &str) -> Vec<PathBuf> {
    let dir = a.cfg.root.join("gate/main/1970-01-01");
    let mut found: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .map(|f| f.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == kind))
        .collect();
    found.sort();
    found
}
/// Every path of sound the index has, with its bytes and whether it is whole.
fn rows(a: &Archive) -> Vec<(String, i64, bool)> {
    index::reader(&a.cfg.index)
        .unwrap()
        .prepare("SELECT path,bytes,clean FROM sounds ORDER BY path")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}
/// An archive whose startup check is done, in segments of two seconds.
fn open(dir: &Path) -> Archive {
    let a = Archive::open(setup(dir)).unwrap();
    checked(&a);
    a
}
fn checked(a: &Archive) {
    wait(|| {
        let s = a.status().unwrap();
        !s.recovery_walk && !s.remount_check
    });
}
/// `seconds` of pictures with their sound, sealed.
fn recorded(dir: &Path, seconds: u64) -> Archive {
    let mut a = open(dir);
    let w = a.writer(&key(), false).unwrap();
    for wall in blocks(START, at(seconds * 20)) {
        w.sound(block(&aac(), wall));
    }
    show(&w, 0..seconds * 20);
    a.close_writer(&key()).unwrap();
    let whole: Vec<_> = blocks(START, at(seconds * 20)).collect();
    wait(|| heard(&a, 0, i64::MAX) == whole);
    a
}

#[test]
fn sound_is_kept_exactly_where_pictures_are_whenever_it_comes() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = open(dir.path());
    let w = a.writer(&key(), false).unwrap();
    // Two seconds from before the pictures, and the first half with them still to come.
    for wall in blocks(START - 2_000_000 + 16_000, at(60)) {
        w.sound(block(&aac(), wall));
    }
    show(&w, 0..100);
    // The rest comes after the pictures of its moment, and some of it after the next segment began.
    for wall in blocks(START - 2_000_000 + 16_000, at(140)).filter(|w| *w >= at(60)) {
        w.sound(block(&aac(), wall));
    }
    let expected = |to: i64| -> Vec<i64> {
        blocks(START - 2_000_000 + 16_000, to)
            .filter(|w| *w >= START)
            .collect()
    };
    // While the newest segment is open it is there up to its last whole fragment.
    wait(|| heard(&a, 0, i64::MAX).len() * 2 > expected(at(100)).len());
    let early = heard(&a, 0, i64::MAX);
    assert_eq!(early, expected(at(100))[..early.len()]);
    // The pictures stop. What was heard after them isn't kept.
    w.discontinuity().unwrap();
    wait(|| heard(&a, 0, i64::MAX) == expected(at(100)));
    a.close_writer(&key()).unwrap();
    wait(|| {
        a.core.lock().unwrap().commit_for_test().unwrap();
        rows(&a).iter().all(|(_, _, clean)| *clean)
    });
    let sound = files(&a, "m4a");
    let video = files(&a, "mp4");
    assert_eq!(sound.len(), 3);
    for (s, v) in sound.iter().zip(&video) {
        assert_eq!(s.file_stem(), v.file_stem());
    }
    for (path, bytes, _) in rows(&a) {
        let length = a.cfg.root.join(path).metadata().unwrap().len();
        assert_eq!(length, bytes as u64);
    }
    // A part of it, and where it is.
    let part = heard(&a, at(30), at(50));
    let inside = |w: &i64| (at(30)..at(50)).contains(w);
    assert_eq!(
        part,
        expected(at(100))
            .into_iter()
            .filter(inside)
            .collect::<Vec<_>>()
    );
    let coverage = |from, to| a.reader().sound_coverage(&key(), from, to, 2_000_000);
    let first = expected(at(100))[0];
    let last = expected(at(100)).last().unwrap() + BLOCK;
    assert_eq!(coverage(0, i64::MAX).unwrap(), [(first, last)]);
    assert_eq!(coverage(at(30), at(50)).unwrap(), [(at(30), at(50))]);
    assert!(coverage(0, START).unwrap().is_empty());
    a.shutdown().unwrap();
}

#[test]
fn an_event_has_the_sound_from_before_it_and_what_no_picture_needs_is_let_go() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = open(dir.path());
    let w = a.writer(&key(), true).unwrap();
    let grid = |from, to| {
        blocks(START, i64::MAX)
            .take_while(move |w| *w < to)
            .filter(move |w| *w >= from)
    };
    for wall in grid(0, at(200)) {
        w.sound(block(&aac(), wall));
    }
    // The pictures go back to picture 40 at most.
    w.forget_sound(at(40));
    show(&w, 40..80);
    wait(|| !heard(&a, 0, i64::MAX).is_empty());
    // The event ends, and another reaches back to where this one stopped: nothing is missing in between.
    thread::sleep(Duration::from_millis(600));
    w.forget_sound(at(60));
    show(&w, 80..120);
    w.discontinuity().unwrap();
    // The next one starts later.
    w.forget_sound(at(160));
    show(&w, 160..200);
    a.close_writer(&key()).unwrap();
    let expected: Vec<_> = grid(at(40), at(120))
        .chain(grid(at(160), at(200)))
        .collect();
    wait(|| heard(&a, 0, i64::MAX) == expected);
    let coverage = a
        .reader()
        .sound_coverage(&key(), 0, i64::MAX, 500_000)
        .unwrap();
    assert_eq!(coverage.len(), 2, "{coverage:?}");
    a.shutdown().unwrap();
}

#[test]
fn a_new_format_starts_another_file_and_a_clock_put_back_repeats_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = open(dir.path());
    let w = a.writer(&key(), false).unwrap();
    let change = START + 10 * BLOCK;
    for wall in blocks(START, change) {
        w.sound(block(&aac(), wall));
    }
    // Put back by five blocks, and then in another format.
    for wall in blocks(change - 5 * BLOCK, change + 5 * BLOCK) {
        w.sound(block(&aac(), wall));
    }
    for wall in blocks(change + 5 * BLOCK, at(36)) {
        w.sound(block(&ulaw(), wall));
    }
    show(&w, 0..36);
    a.close_writer(&key()).unwrap();
    wait(|| heard(&a, 0, i64::MAX) == blocks(START, at(36)).collect::<Vec<_>>());
    let names: Vec<_> = files(&a, "m4a")
        .iter()
        .map(|p| p.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["1000000_0~s1.2.m4a", "1000000_0~s1.m4a"]);
    // Blocks that follow each other share their format.
    let range = a.reader().bind(&key(), 0, i64::MAX).unwrap();
    let mut sounds = range.sounds(0, i64::MAX).unwrap();
    let mut formats: Vec<Arc<SoundFormat>> = vec![];
    while let Some(piece) = sounds.next_piece().unwrap() {
        if formats
            .last()
            .is_none_or(|f| !Arc::ptr_eq(f, &piece.format))
        {
            formats.push(piece.format);
        }
    }
    assert_eq!(formats, [aac(), ulaw()]);
    a.shutdown().unwrap();
}

#[test]
fn a_binding_gives_the_same_sound_however_much_is_recorded_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = open(dir.path());
    let w = a.writer(&key(), false).unwrap();
    let record = |from: u64, to: u64| {
        for wall in blocks(at(from), at(to)) {
            w.sound(block(&aac(), wall));
        }
        // One segment: no key but the first.
        for seq in from..to {
            w.push(unit(seq, seq == 0, params())).unwrap();
        }
    };
    let count = |mut s: sound::Sounds| {
        std::iter::from_fn(|| s.next_piece().unwrap())
            .fold((0, 0), |(n, b), p| (n + 1, b + p.bytes))
    };
    record(0, 40);
    wait(|| !heard(&a, 0, i64::MAX).is_empty());
    let mut range = a.reader().bind(&key(), 0, i64::MAX).unwrap();
    let before = count(range.sounds(0, i64::MAX).unwrap());
    record(40, 120);
    wait(|| count(range.sounds_now(0, i64::MAX).unwrap()).0 > before.0);
    a.core.lock().unwrap().commit_for_test().unwrap();
    assert_eq!(count(range.sounds(0, i64::MAX).unwrap()), before);
    range.extend().unwrap();
    assert!(count(range.sounds(0, i64::MAX).unwrap()).0 > before.0);
    a.shutdown().unwrap();
}

#[test]
fn sound_goes_with_its_segment_and_counts_toward_its_limits() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = recorded(dir.path(), 6);
    a.core.lock().unwrap().commit_for_test().unwrap();
    let on_disk = |a: &Archive| -> u64 {
        let all = files(a, "mp4").into_iter().chain(files(a, "m4a"));
        all.map(|p| p.metadata().unwrap().len()).sum()
    };
    assert_eq!(a.status().unwrap().used_bytes, on_disk(&a));
    assert_eq!(
        a.reader().stream_figures("gate").unwrap().bytes,
        on_disk(&a)
    );
    wait(|| {
        a.stream_bytes()
            .is_some_and(|s| s.bytes.get("gate/main") == Some(&on_disk(&a)))
    });
    // A removed camera's segments go whatever their age.
    a.set_removing(&["gate".to_owned()].into()).unwrap();
    wait(|| {
        store::maintain(&a.core).unwrap();
        files(&a, "mp4").is_empty()
    });
    assert!(files(&a, "m4a").is_empty());
    assert!(rows(&a).is_empty());
    assert_eq!(a.status().unwrap().used_bytes, 0);
    a.shutdown().unwrap();
}

/// What a crash, a lost index, an older server and damage leave behind, all found at the next start.
#[test]
fn what_went_wrong_with_sound_is_put_right_at_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = recorded(dir.path(), 8);
    a.shutdown().unwrap();
    let (video, sound) = (files(&a, "mp4"), files(&a, "m4a"));
    assert_eq!((video.len(), sound.len()), (4, 4));
    let before = heard(&a, 0, i64::MAX);
    drop(a);

    // The index is gone, and the last file was cut in the middle of a fragment.
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(dir.path().join(format!("index.db{suffix}")));
    }
    let bytes = fs::read(&sound[3]).unwrap();
    fs::write(&sound[3], &bytes[..bytes.len() - 50]).unwrap();
    let last = bytes.windows(8).rposition(|w| w == b"freeswwc").unwrap() - 4;
    let mut a = open(dir.path());
    assert_eq!(sound[3].metadata().unwrap().len(), last as u64);
    let after = heard(&a, 0, i64::MAX);
    assert!(after.len() > 100 && after.len() < before.len());
    assert_eq!(after, before[..after.len()]);
    a.shutdown().unwrap();
    drop(a);

    // An older server deleted the first video and left its sound. The second video is damaged, the third's sound is, and
    // the fourth has a file of sound in which nothing was written yet.
    fs::remove_file(&video[0]).unwrap();
    let db = index::open(&dir.path().join("index.db")).unwrap();
    db.execute("DELETE FROM segments WHERE path LIKE '%/1000000_%'", [])
        .unwrap();
    // As from long ago: nothing looks at that day again.
    db.execute("UPDATE sounds SET clean=1", []).unwrap();
    drop(db);
    fs::write(&video[1], vec![1; 9000]).unwrap();
    fs::write(&sound[2], vec![1; 9000]).unwrap();
    let empty = sound[3].with_extension("2.m4a");
    fs::write(&empty, &bytes[..40]).unwrap();
    let mut a = open(dir.path());
    assert_eq!(files(&a, "m4a"), [sound[3].clone()]);
    assert_eq!(files(&a, "mp4").len(), 2);
    let aside = |path: &Path| {
        let rel = path.strip_prefix(dir.path()).unwrap();
        dir.path().join("quarantine").join(rel).is_file()
    };
    assert!(aside(&video[1]) && aside(&sound[1]) && aside(&sound[2]));
    assert!(!aside(&sound[0]));
    // Only the video counts as a damaged file.
    assert_eq!(a.reader().quarantined("gate").unwrap(), 1);
    // The segment whose sound is gone plays as ever.
    let pictures = a.reader().coverage(&key(), 0, i64::MAX).unwrap();
    assert_eq!(pictures, [(at(80), at(160))]);
    assert!(heard(&a, 0, i64::MAX).iter().all(|w| *w >= at(120)));

    // Deleting the sound takes what was set aside too.
    a.delete_sound(&[("gate".to_owned(), at(160))].into())
        .unwrap();
    wait(|| files(&a, "m4a").is_empty() && !aside(&sound[1]) && !aside(&sound[2]));
    assert!(aside(&video[1]));
    a.shutdown().unwrap();
}

#[test]
fn a_drive_slow_to_take_sound_costs_no_picture() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = open(dir.path());
    let w = a.writer(&key(), false).unwrap();
    let writes = dir.path().join("sound-writes");
    let stuck = volume::stalled(&writes);
    // Ten minutes of sound in large blocks, more than may wait.
    for wall in blocks(START, at(12_000)) {
        let mut unit = block(&aac(), wall);
        unit.data = vec![1; 1000].into();
        w.sound(unit);
    }
    let started = Instant::now();
    show(&w, 0..200);
    wait(|| {
        let recorded = a.coverage(&key(), 0, i64::MAX).unwrap();
        recorded == [(START, at(200))]
    });
    a.core.lock().unwrap().commit_for_test().unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    wait(|| a.status().unwrap().sound_dropped > 0);
    assert_eq!(a.status().unwrap().queue_overflows, 0);
    drop(stuck);
    a.shutdown().unwrap();
    assert_eq!(a.coverage(&key(), 0, i64::MAX).unwrap(), [(START, at(200))]);
}

#[test]
fn deleted_sound_stays_deleted_and_what_comes_after_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = open(dir.path());
    let w = a.writer(&key(), false).unwrap();
    for wall in blocks(START, at(400)) {
        w.sound(block(&aac(), wall));
    }
    show(&w, 0..100);
    wait(|| heard(&a, 0, i64::MAX).len() > 50);
    // In the middle of the open segment.
    let gone: BTreeMap<String, i64> = [("gate".to_owned(), at(100))].into();
    a.delete_sound(&gone).unwrap();
    wait(|| {
        let left = a.reader().sound_coverage(&key(), 0, i64::MAX, 1).unwrap();
        left.iter().all(|(from, _)| *from >= at(100))
    });
    show(&w, 100..200);
    a.close_writer(&key()).unwrap();
    let expected: Vec<_> = blocks(START, at(200)).filter(|w| *w >= at(100)).collect();
    wait(|| heard(&a, 0, i64::MAX) == expected);
    assert_eq!(a.coverage(&key(), 0, i64::MAX).unwrap(), [(START, at(200))]);
    a.shutdown().unwrap();
    drop(a);
    // A file that turns up again, as from a drive that was away, goes too.
    let old = dir.path().join("gate/main/1970-01-01/1000000_0~s1.m4a");
    assert!(!old.exists());
    let other = files(&open(dir.path()), "m4a");
    fs::copy(&other[0], &old).unwrap();
    let mut a = open(dir.path());
    a.delete_sound(&[("gate".to_owned(), at(250))].into())
        .unwrap();
    wait(|| files(&a, "m4a").is_empty() && rows(&a).is_empty());
    assert_eq!(files(&a, "mp4").len(), 5);
    a.shutdown().unwrap();
}

#[test]
fn an_index_from_before_recorded_sound_reads_as_having_none() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = recorded(dir.path(), 2);
    a.shutdown().unwrap();
    drop(a);
    let db = rusqlite::Connection::open(dir.path().join("index.db")).unwrap();
    db.execute_batch("DROP TABLE sound_blocks; DROP TABLE sounds;")
        .unwrap();
    let version: i64 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(
        version, 10,
        "an older server opens an index of this version"
    );
    let reader = ArchiveReader::open_read_only(setup(dir.path())).unwrap();
    let range = reader.bind(&key(), 0, i64::MAX).unwrap();
    let mut sounds = range.sounds(0, i64::MAX).unwrap();
    assert!(sounds.next_piece().unwrap().is_none());
    assert!(
        reader
            .sound_coverage(&key(), 0, i64::MAX, 1)
            .unwrap()
            .is_empty()
    );
    assert!(reader.stream_figures("gate").unwrap().bytes > 0);
    let limits = Default::default();
    let proposal = Proposal {
        stream: key(),
        current: limits,
        proposed: limits,
    };
    assert_eq!(reader.retention_estimate(&[proposal], 0).unwrap().len(), 1);
}

/// A drive that holds the pictures up between events: letting go of sound every second adds nothing to what waits for it,
/// and the sound of the pictures that wait is kept.
#[test]
fn letting_go_of_sound_never_waits_among_the_pictures() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = open(dir.path());
    let w = a.writer(&key(), true).unwrap();
    show(&w, 0..1);
    wait(|| w.lane.queued() == 0);
    {
        let core = a.core.clone();
        let _held = core.lock().unwrap();
        for wall in blocks(START, at(200)) {
            w.sound(block(&aac(), wall));
        }
        show(&w, 1..100);
        let waiting = w.lane.queued();
        for _ in 0..1000 {
            w.forget_sound(i64::MAX);
        }
        assert!(w.lane.queued() <= waiting && waiting < 100);
    }
    show(&w, 100..200);
    a.close_writer(&key()).unwrap();
    let expected: Vec<_> = blocks(START, at(100)).collect();
    wait(|| heard(&a, 0, i64::MAX) == expected);
    assert_eq!(a.status().unwrap().queue_overflows, 0);
    a.shutdown().unwrap();
}

/// The clock was put back by four seconds: what was recorded before that is later than now.
#[test]
fn sound_from_before_the_clock_was_put_back_is_deleted_and_what_comes_after_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = recorded(dir.path(), 8);
    const BACK: i64 = 4_000_000;
    let w = a.writer(&key(), false).unwrap();
    let show = |seqs: std::ops::Range<u64>| {
        for seq in seqs {
            let mut u = unit(seq, seq % 40 == 0, params());
            u.wall_us -= BACK;
            w.push(u).unwrap();
            w.sound(SoundUnit {
                duration_us: 50_000,
                ..block(&aac(), at(seq) - BACK)
            });
        }
    };
    show(160..200);
    wait(|| heard_from(&a, at(160)) > 10);
    let to = a.reader().recorded_to(&key()).unwrap().unwrap();
    assert!(to >= at(159), "later than the clock says");
    a.delete_sound(&[("gate".to_owned(), to)].into()).unwrap();
    wait(|| {
        let left = a.reader().sound_coverage(&key(), 0, i64::MAX, 1).unwrap();
        left.iter().all(|(from, _)| *from >= to)
    });
    show(200..320);
    a.close_writer(&key()).unwrap();
    wait(|| heard_from(&a, to) > 100);
    assert_eq!(heard_from(&a, 0), heard_from(&a, to));
    a.shutdown().unwrap();
}
/// How many blocks start at `from` or later, whatever is in them.
fn heard_from(a: &Archive, from: i64) -> usize {
    let range = a.reader().bind(&key(), 0, i64::MAX).unwrap();
    let mut sounds = range.sounds(from, i64::MAX).unwrap();
    std::iter::from_fn(|| sounds.next_piece().unwrap()).count()
}

/// Damaged sound that is found only after it was deleted, and some on a drive that was away then.
#[test]
fn deleted_sound_is_gone_from_the_quarantine_whenever_it_gets_there() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = recorded(dir.path(), 6);
    a.shutdown().unwrap();
    let sound = files(&a, "m4a");
    drop(a);
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(dir.path().join(format!("index.db{suffix}")));
    }
    let aside = |path: &Path| {
        let rel = path.strip_prefix(dir.path()).unwrap();
        dir.path().join("quarantine").join(rel)
    };
    fs::write(&sound[0], vec![1; 9000]).unwrap();
    let mut a = Archive::open(setup(dir.path())).unwrap();
    // Before the check of the files has come to it.
    let gone = |until| [("gate".to_owned(), until)].into();
    a.delete_sound(&gone(at(20))).unwrap();
    checked(&a);
    wait(|| !sound[0].exists() && !aside(&sound[0]).exists());
    assert_eq!(files(&a, "m4a"), sound[1..]);

    fs::write(aside(&sound[1]), vec![1; 9000]).unwrap();
    let is_marker = |n: &std::ffi::OsStr| n.to_string_lossy().starts_with(".sw-volume-");
    let marker = (fs::read_dir(dir.path()).unwrap())
        .map(|f| f.unwrap().path())
        .find(|p| is_marker(p.file_name().unwrap()))
        .unwrap();
    let hidden = dir.path().join("hidden");
    fs::rename(&marker, &hidden).unwrap();
    a.delete_sound(&gone(at(120))).unwrap();
    thread::sleep(Duration::from_millis(600));
    assert!(aside(&sound[1]).exists());
    fs::rename(&hidden, &marker).unwrap();
    wait(|| files(&a, "m4a").is_empty() && !aside(&sound[1]).exists());
    a.shutdown().unwrap();
}

/// A removed camera leaves no sound: none set aside as damaged, and no segment goes before its sound has.
#[test]
fn a_removed_camera_leaves_no_sound_behind() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = recorded(dir.path(), 4);
    let sound = files(&a, "m4a");
    let aside = dir.path().join("quarantine/gate/main/1970-01-01");
    fs::create_dir_all(&aside).unwrap();
    fs::write(aside.join("900000_0~s1.m4a"), b"damaged").unwrap();
    fs::write(aside.join("900000_0~s1.mp4"), b"damaged").unwrap();
    // The first one can't be deleted at first.
    let away = dir.path().join("away.m4a");
    fs::rename(&sound[0], &away).unwrap();
    fs::create_dir(&sound[0]).unwrap();
    a.set_removing(&["gate".to_owned()].into()).unwrap();
    wait(|| !aside.join("900000_0~s1.m4a").exists());
    assert!(aside.join("900000_0~s1.mp4").exists());
    wait(|| store::maintain(&a.core).is_err());
    assert!(sound[0].with_extension("mp4").exists());
    fs::remove_dir(&sound[0]).unwrap();
    fs::rename(&away, &sound[0]).unwrap();
    wait(|| {
        let _ = store::maintain(&a.core);
        files(&a, "mp4").is_empty()
    });
    assert!(files(&a, "m4a").is_empty() && rows(&a).is_empty());
    a.shutdown().unwrap();
}
