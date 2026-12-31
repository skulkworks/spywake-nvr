use super::*;
use crate::{folder::DETAILS, names, queue::Event};
use jiff::tz::TimeZone;
use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

const PLACE: &str = "place";
const NOW: i64 = 1_798_391_073_000_000;
const HOUR: i64 = 3_600_000_000;
const DAY: i64 = 24 * HOUR;

/// What a pretended disk says of its space.
#[derive(Clone)]
pub(super) struct Space(Arc<AtomicU64>, u64);
impl Space {
    pub(super) fn now(&self) -> (u64, u64) {
        (self.0.load(Ordering::Relaxed), self.1)
    }
}

#[derive(Default)]
struct Fake {
    gone: Vec<String>,
    unreadable: Vec<String>,
    /// In the middle of a copy: by the disk, or by the server's stop.
    cut_short: Option<bool>,
    bytes: u64,
    copied: Vec<String>,
}
impl Source for Fake {
    fn prepare(&mut self, copy: &Copy) -> Result<Ready<'_>, Fault> {
        let event = copy.event.clone();
        if self.gone.contains(&event.id) {
            return Ok(Ready::Gone);
        }
        let (day, name) = names::event(event.start_us, &TimeZone::UTC, &event.camera, &["person"]);
        Ok(Ready::Copy(Prepared {
            bytes: self.bytes,
            day,
            name,
            write: Box::new(move |draft| {
                draft.start("video.mp4")?;
                draft.write(b"half of ")?;
                match self.cut_short {
                    // Pulled out, or the power went.
                    Some(true) => return Err(Fault::Disk(io::Error::other("gone"))),
                    Some(false) => return Err(Fault::Stopped),
                    None => {}
                }
                if self.unreadable.contains(&event.id) {
                    return Err(Fault::Home("the drive is away".into()));
                }
                draft.write(event.id.as_bytes())?;
                draft.end()?;
                draft.file(DETAILS, event.id.as_bytes())?;
                self.copied.push(event.id);
                Ok(())
            }),
        }))
    }
    fn stopped(&mut self) -> bool {
        false
    }
}

struct Home {
    _dir: tempfile::TempDir,
    root: PathBuf,
}
impl Home {
    fn new() -> Home {
        let dir = tempfile::tempdir().unwrap();
        // The Mac's own temporary folder is behind a link.
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("disk")).unwrap();
        Home { _dir: dir, root }
    }
    fn disk(&self) -> PathBuf {
        self.root.join("disk")
    }
    fn place(&self, server: &str) -> Place {
        let queue = Queue::open(&self.root.join(format!("{server}.sqlite"))).unwrap();
        Place::new(PLACE, server, queue)
    }
    fn rules(&self) -> Rules {
        Rules {
            directory: self.disk().to_str().unwrap().into(),
            keep_days: 90,
            copying: true,
            others: vec![],
        }
    }
    /// Turns until there is nothing to do.
    fn run(&self, place: &mut Place, source: &mut Fake) -> Result<(), Fault> {
        self.run_at(place, source, NOW)
    }
    fn run_at(&self, place: &mut Place, source: &mut Fake, now: i64) -> Result<(), Fault> {
        while place.turn(&self.rules(), source, now, Duration::ZERO, &|_| true)? == Turn::Worked {}
        Ok(())
    }
}

fn event(id: &str, start_us: i64) -> Event {
    Event {
        id: id.into(),
        camera: "Gate".into(),
        start_us,
        end_us: start_us + 20_000_000,
    }
}

/// Every file and link under `root` with its contents, the server's own mark and note left out.
fn tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, at: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            let name = path
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            let kind = fs::symlink_metadata(&path).unwrap();
            if name.ends_with(".spywake-backup.json") || name.ends_with("Read me.txt") {
            } else if kind.is_symlink() {
                out.insert(name, "link".into());
            } else if kind.is_dir() {
                out.insert(format!("{name}/"), String::new());
                walk(root, &path, out);
            } else {
                out.insert(name, fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn files(home: &Home) -> Vec<String> {
    tree(&home.disk())
        .into_keys()
        .filter(|name| !name.ends_with('/'))
        .collect()
}

#[test]
fn the_newest_goes_first_and_two_in_the_same_second_both_get_a_folder() {
    let home = Home::new();
    let mut place = home.place("a");
    let mut source = Fake::default();
    let events = [
        event("old", NOW - DAY),
        event("one", NOW),
        event("two", NOW),
    ];
    assert_eq!(place.queue().add(PLACE, &events, NOW).unwrap(), 3);
    assert_eq!(place.queue().add(PLACE, &events, NOW).unwrap(), 0);
    home.run(&mut place, &mut source).unwrap();
    assert_eq!(source.copied, ["two", "one", "old"]);
    assert_eq!(
        files(&home),
        [
            "Spywake Backup/2026-12-26/17-04-33 Gate, person/details.json",
            "Spywake Backup/2026-12-26/17-04-33 Gate, person/video.mp4",
            "Spywake Backup/2026-12-27/17-04-33 Gate, person 2/details.json",
            "Spywake Backup/2026-12-27/17-04-33 Gate, person 2/video.mp4",
            "Spywake Backup/2026-12-27/17-04-33 Gate, person/details.json",
            "Spywake Backup/2026-12-27/17-04-33 Gate, person/video.mp4",
        ]
    );
    let figures = place.queue().figures(PLACE, NOW).unwrap();
    assert_eq!((figures.stored, figures.waiting), (3, 0));
    assert_eq!(
        (figures.stored_bytes, figures.oldest_us),
        (42, Some(NOW - DAY))
    );
}

#[test]
fn a_stop_in_the_middle_of_a_copy_leaves_no_half_of_it() {
    let home = Home::new();
    let mut place = home.place("a");
    place.queue().add(PLACE, &[event("one", NOW)], NOW).unwrap();
    let mut stops = Fake {
        cut_short: Some(false),
        ..Default::default()
    };
    assert!(matches!(
        home.run(&mut place, &mut stops),
        Err(Fault::Stopped)
    ));
    assert!(files(&home).is_empty());
    stops.cut_short = Some(true);
    assert!(matches!(
        home.run(&mut place, &mut stops),
        Err(Fault::Disk(_))
    ));
    // Half of it is in the hidden folder, and it is still waiting.
    assert_eq!(files(&home), ["Spywake Backup/.copying-one/video.mp4"]);
    assert_eq!(place.queue().figures(PLACE, NOW).unwrap().waiting, 1);

    let mut place = home.place("a");
    let mut source = Fake::default();
    home.run(&mut place, &mut source).unwrap();
    assert_eq!(files(&home).len(), 2);
    assert!(files(&home).iter().all(|f| f.contains("2026-12-27/")));

    // Stopped between getting its place and the server writing that down: it is there, so it isn't made again.
    let id = place.queue().oldest(PLACE, i64::MAX).unwrap().unwrap().id;
    place.queue().begin(id, NOW).unwrap();
    let mut place = home.place("a");
    home.run(&mut place, &mut source).unwrap();
    assert_eq!((source.copied.len(), files(&home).len()), (1, 2));
    assert_eq!(place.queue().figures(PLACE, NOW).unwrap().stored, 1);
    // The same, but one of its files isn't whole: made again, beside it.
    place.queue().begin(id, NOW).unwrap();
    let video = home.disk().join(&files(&home)[1]);
    fs::write(video, "half").unwrap();
    let mut place = home.place("a");
    home.run(&mut place, &mut source).unwrap();
    assert_eq!(source.copied.len(), 2);
}

#[test]
fn nothing_the_server_did_not_write_is_touched() {
    let home = Home::new();
    let disk = home.disk();
    // Somebody's own files, a folder and a link with the server's name, and another server's folder.
    fs::create_dir_all(disk.join("Spywake Backup/2026-12-27")).unwrap();
    fs::write(disk.join("Spywake Backup/2026-12-27/tax.pdf"), "tax").unwrap();
    fs::create_dir(home.root.join("elsewhere")).unwrap();
    symlink(home.root.join("elsewhere"), disk.join("Spywake Backup 2")).unwrap();
    fs::write(disk.join("photo.jpg"), "photo").unwrap();
    let mut other = home.place("b");
    other
        .queue()
        .add(PLACE, &[event("theirs", NOW - DAY)], NOW)
        .unwrap();
    home.run(&mut other, &mut Fake::default()).unwrap();
    let before = tree(&disk);
    assert!(before.contains_key("Spywake Backup 3/2026-12-26/17-04-33 Gate, person/video.mp4"));

    let mut place = home.place("a");
    let events = [event("one", NOW - DAY), event("two", NOW - DAY + HOUR)];
    place.queue().add(PLACE, &events, NOW).unwrap();
    home.run(&mut place, &mut Fake::default()).unwrap();
    assert!(disk.join("Spywake Backup 4/2026-12-26").is_dir());

    // Every copy of this server grows old and is cleared, and only those.
    place.clear_all(&home);
    let mut after = tree(&disk);
    after.remove("Spywake Backup 4/");
    assert_eq!(after, before);
    assert!(
        fs::read_dir(home.root.join("elsewhere"))
            .unwrap()
            .next()
            .is_none()
    );
}

impl Place {
    /// Clears every copy as if its time had come.
    fn clear_all(&mut self, home: &Home) {
        let chosen = Chosen::open(home.disk().to_str().unwrap()).unwrap();
        let made = self.queue.made(PLACE).unwrap().unwrap();
        let folder = Folder::open(&chosen, &made).unwrap();
        let mut source = Fake::default();
        while self.clear_old(&folder, i64::MAX, NOW, &mut source).unwrap() {}
        assert_eq!(self.queue.figures(PLACE, NOW).unwrap().stored, 0);
    }
}

#[test]
fn a_file_changed_added_or_swapped_for_a_link_in_a_copy_stays() {
    let home = Home::new();
    let mut place = home.place("a");
    let events: Vec<Event> = ["added", "changed", "same size", "linked", "day linked"]
        .iter()
        .zip(0..)
        .map(|(id, n)| event(id, NOW - n * DAY))
        .collect();
    place.queue().add(PLACE, &events, NOW).unwrap();
    home.run(&mut place, &mut Fake::default()).unwrap();
    let ours = home.disk().join("Spywake Backup");
    let copy = |day: &str| ours.join(day).join("17-04-33 Gate, person");
    fs::write(copy("2026-12-27").join("notes.txt"), "mine").unwrap();
    fs::write(copy("2026-12-26").join("video.mp4"), "cut shorter").unwrap();
    // The same size, with the data beside it as it was.
    fs::write(copy("2026-12-25").join("video.mp4"), "HALF OF same size").unwrap();
    // The copy's folder, and a whole day, moved away with a link in their place.
    let kept = home.root.join("kept");
    fs::create_dir(&kept).unwrap();
    fs::rename(copy("2026-12-24"), kept.join("copy")).unwrap();
    symlink(kept.join("copy"), copy("2026-12-24")).unwrap();
    fs::rename(ours.join("2026-12-23"), kept.join("day")).unwrap();
    symlink(kept.join("day"), ours.join("2026-12-23")).unwrap();
    let moved = tree(&kept);

    place.clear_all(&home);
    assert_eq!(tree(&kept), moved);
    let mut left = files(&home);
    left.retain(|name| !name.contains("2026-12-2") || tree(&home.disk())[name] != "link");
    assert_eq!(
        left,
        [
            "Spywake Backup/2026-12-25/17-04-33 Gate, person/video.mp4",
            "Spywake Backup/2026-12-26/17-04-33 Gate, person/video.mp4",
            "Spywake Backup/2026-12-27/17-04-33 Gate, person/notes.txt",
        ]
    );

    // A new copy for a day whose name is a link goes beside it, not through it.
    place
        .queue()
        .add(PLACE, &[event("new", NOW - 4 * DAY + HOUR)], NOW)
        .unwrap();
    home.run(&mut place, &mut Fake::default()).unwrap();
    assert!(
        ours.join("2026-12-23 2/18-04-33 Gate, person/video.mp4")
            .is_file()
    );
    assert_eq!(tree(&kept), moved);
}

#[test]
fn without_its_disk_nothing_is_written_and_the_folder_is_found_again() {
    let home = Home::new();
    let mut place = home.place("a");
    let mut source = Fake::default();
    place.queue().add(PLACE, &[event("one", NOW)], NOW).unwrap();
    let turn = |place: &mut Place, source: &mut Fake, apart: bool| {
        place.turn(&home.rules(), source, NOW, Duration::ZERO, &|_| apart)
    };
    // On the computer's own disk: never made there.
    assert!(matches!(
        turn(&mut place, &mut source, false),
        Err(Fault::SameDrive)
    ));
    assert!(files(&home).is_empty());
    home.run(&mut place, &mut source).unwrap();

    // The disk goes: its mount point is gone, or is an empty folder of the computer's own.
    let away = home.root.join("away");
    fs::rename(home.disk(), &away).unwrap();
    place
        .queue()
        .add(PLACE, &[event("two", NOW + HOUR)], NOW)
        .unwrap();
    assert!(matches!(
        turn(&mut place, &mut source, true),
        Err(Fault::NotConnected)
    ));
    fs::create_dir(home.disk()).unwrap();
    assert!(matches!(
        turn(&mut place, &mut source, false),
        Err(Fault::NotConnected)
    ));
    // Another disk under the same name.
    assert!(matches!(
        turn(&mut place, &mut source, true),
        Err(Fault::FolderGone)
    ));
    assert!(tree(&home.disk()).is_empty());

    // It comes back. While its mark can't be read, the folder isn't taken for gone.
    fs::remove_dir(home.disk()).unwrap();
    fs::rename(&away, home.disk()).unwrap();
    let mark = home.disk().join("Spywake Backup/.spywake-backup.json");
    let mode = |mode| fs::set_permissions(&mark, fs::Permissions::from_mode(mode)).unwrap();
    mode(0);
    assert!(matches!(
        turn(&mut place, &mut source, true),
        Err(Fault::NotWritable)
    ));
    mode(0o600);
    home.run(&mut place, &mut source).unwrap();
    assert_eq!(source.copied, ["one", "two"]);

    // The place is erased and the folder chosen again: its copies are still the server's.
    let queue = Queue::open(&home.root.join("a.sqlite")).unwrap();
    let mut again = Place::new("another", "a", queue);
    let events = [event("two", NOW + HOUR), event("three", NOW)];
    again.queue().add("another", &events, NOW).unwrap();
    home.run(&mut again, &mut source).unwrap();
    assert_eq!(source.copied, ["one", "two", "three"]);
    assert_eq!(again.queue().figures("another", NOW).unwrap().stored, 3);
    assert_eq!(fs::read_dir(home.disk()).unwrap().count(), 1);
}

#[test]
fn an_event_that_cannot_be_read_waits_its_turn_and_one_that_is_gone_is_counted() {
    let home = Home::new();
    let mut place = home.place("a");
    let mut source = Fake {
        gone: vec!["gone".into()],
        unreadable: vec!["later".into()],
        ..Default::default()
    };
    let events = [
        event("later", NOW),
        event("gone", NOW - HOUR),
        event("one", NOW - DAY),
    ];
    place.queue().add(PLACE, &events, NOW).unwrap();
    assert!(matches!(
        home.run(&mut place, &mut source),
        Err(Fault::Home(_))
    ));
    // It doesn't hold up the others.
    home.run(&mut place, &mut source).unwrap();
    assert_eq!(source.copied, ["one"]);
    let f = place.queue().figures(PLACE, NOW).unwrap();
    assert_eq!((f.stored, f.waiting, f.missed), (1, 1, 1));
    assert_eq!(f.missed_last_us, Some(NOW - HOUR));
    assert!(files(&home).iter().all(|name| !name.contains(".copying-")));
    source.unreadable.clear();
    home.run_at(&mut place, &mut source, NOW + 11_000_000)
        .unwrap();
    assert_eq!(source.copied, ["one", "later"]);

    // A month later, once the event is gone here too, the server forgets it.
    let later = NOW + 40 * DAY;
    place
        .queue()
        .forget(later, &["gone".to_string()].into())
        .unwrap();
    assert!(place.queue().known(PLACE, 0).unwrap().contains("gone"));
    place.queue().forget(later, &Default::default()).unwrap();
    assert!(!place.queue().known(PLACE, 0).unwrap().contains("gone"));
}

#[test]
fn copies_go_when_their_days_are_over_and_not_because_the_clock_jumped() {
    let home = Home::new();
    let mut place = home.place("a");
    let mut source = Fake::default();
    let events = [event("old", NOW - 80 * DAY), event("new", NOW)];
    place.queue().add(PLACE, &events, NOW).unwrap();
    home.run(&mut place, &mut source).unwrap();
    let mut turn = |now: i64, days: u64| {
        let up = Duration::from_secs(days * 86_400);
        while place
            .turn(&home.rules(), &mut source, now, up, &|_| true)
            .unwrap()
            == Turn::Worked
        {}
        place.queue().figures(PLACE, now).unwrap().stored
    };
    // A year ahead at once: everything stays.
    assert_eq!(turn(NOW + 365 * DAY, 0), 2);
    assert_eq!(turn(NOW, 0), 2);
    assert_eq!(turn(NOW + 11 * DAY, 11), 1);
    assert_eq!(files(&home).len(), 2);
    assert_eq!(turn(NOW + 100 * DAY, 100), 0);
    assert!(files(&home).is_empty());
}

#[test]
fn a_full_disk_loses_its_oldest_copies_and_never_a_newer_one_for_an_older_event() {
    let home = Home::new();
    let mut place = home.place("a");
    let mut source = Fake::default();
    let events = [1, 2, 3].map(|n| event(&n.to_string(), NOW + n * HOUR));
    place.queue().add(PLACE, &events, NOW).unwrap();
    home.run(&mut place, &mut source).unwrap();
    source.bytes = 9;

    // Each copy is 10 bytes; 20 of the disk's 1,000 are left free. Clearing frees nothing here: after what the new copy
    // needs was cleared, it stops, and doesn't clear more the next time.
    let free = Arc::new(AtomicU64::new(0));
    place.space = Some(Space(free.clone(), 1_000));
    place
        .queue()
        .add(PLACE, &[event("4", NOW + 4 * HOUR)], NOW)
        .unwrap();
    assert!(matches!(
        home.run(&mut place, &mut source),
        Err(Fault::Full)
    ));
    let stored = |place: &mut Place| place.queue().figures(PLACE, NOW).unwrap().stored;
    assert_eq!(stored(&mut place), 0);
    place
        .queue()
        .add(PLACE, &[event("5", NOW + 5 * HOUR)], NOW)
        .unwrap();
    free.store(1_000, Ordering::Relaxed);
    home.run(&mut place, &mut source).unwrap();
    assert_eq!(stored(&mut place), 2);

    // An event older than every copy isn't made room for, and it isn't waited for either.
    free.store(0, Ordering::Relaxed);
    place.queue().add(PLACE, &[event("0", NOW)], NOW).unwrap();
    home.run(&mut place, &mut source).unwrap();
    let f = place.queue().figures(PLACE, NOW).unwrap();
    assert_eq!((f.stored, f.waiting, f.missed), (2, 0, 0));
    assert!(f.cleared_early);
}

#[test]
fn a_folder_that_does_not_say_its_size_is_not_full() {
    let home = Home::new();
    let mut place = home.place("a");
    place.space = Some(Space(Arc::default(), 0));
    place.queue().add(PLACE, &[event("1", NOW)], NOW).unwrap();
    home.run(&mut place, &mut Fake::default()).unwrap();
    assert_eq!(place.queue().figures(PLACE, NOW).unwrap().stored, 1);
    assert_eq!(place.free(), None);
}

#[test]
fn a_helper_process_does_the_turns_with_what_the_server_reads() {
    use crate::helper::{Order, serve, turn};
    let home = Home::new();
    let (mut here, mut there) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut place = home.place("a");
    let events = ["one", "gone", "away"].map(|id| event(id, NOW));
    place.queue().add(PLACE, &events, NOW).unwrap();
    let helper = std::thread::spawn(move || {
        serve(&mut there, &mut place, &|_, kept| kept.is_empty()).unwrap();
        place
    });
    let mut source = Fake {
        gone: vec!["gone".into()],
        unreadable: vec!["away".into()],
        ..Default::default()
    };
    let mut order = Order {
        rules: home.rules(),
        kept: vec![],
        now_us: NOW,
        up: Duration::ZERO,
    };
    let mut results = vec![];
    for _ in 0..4 {
        let done = turn(&mut here, order.clone(), &mut source, &|| {}).unwrap();
        results.push(match done.result {
            Ok(Turn::Worked) => "worked".to_owned(),
            Ok(Turn::Idle) => "idle".to_owned(),
            Err(fault) => fault.to_string(),
        });
    }
    results.sort();
    let away = "the event couldn't be read: the drive is away";
    assert_eq!(results, ["idle", away, "worked", "worked"]);
    assert_eq!(files(&home).len(), 2);
    order.rules.directory.push_str("/nowhere");
    let done = turn(&mut here, order, &mut source, &|| {}).unwrap();
    assert!(matches!(done.result, Err(Fault::NotConnected)));

    // The server ends, and the helper with it.
    drop(here);
    let mut place = helper.join().unwrap();
    let f = place.queue().figures(PLACE, NOW).unwrap();
    assert_eq!((f.stored, f.missed, f.waiting), (1, 1, 1));
}

#[test]
fn another_places_folder_is_never_taken_over_while_it_is_configured() {
    let home = Home::new();
    let queue = || Queue::open(&home.root.join("queue.sqlite")).unwrap();
    let mut first = Place::new("first", "server", queue());
    first
        .queue()
        .add("first", &[event("one", NOW)], NOW)
        .unwrap();
    let mut second = Place::new("second", "server", queue());
    let mut rules = home.rules();
    let turn = |place: &mut Place, rules: &Rules| {
        let mut source = Fake::default();
        place
            .turn(rules, &mut source, NOW, Duration::ZERO, &|_| true)
            .unwrap()
    };
    turn(&mut first, &rules);
    // The same folder, reached by another path.
    rules.others = vec!["first".into()];
    turn(&mut second, &rules);
    let made = |id: &str| queue().made(id).unwrap().unwrap();
    assert_eq!(made("first").name, "Spywake Backup");
    assert_eq!(made("second").name, "Spywake Backup 2");
    assert_eq!(queue().figures("first", NOW).unwrap().stored, 1);

    // Gone from the settings, its folder and copies go to the next place there.
    rules.others.clear();
    turn(&mut Place::new("third", "server", queue()), &rules);
    assert_eq!(made("third").name, "Spywake Backup");
    assert_eq!(queue().figures("third", NOW).unwrap().stored, 1);
}

#[test]
fn a_place_that_had_a_disk_makes_no_new_folder_where_the_disk_was() {
    let home = Home::new();
    let mut place = home.place("a");
    let mut source = Fake::default();
    // The test's folder is on the computer's own disk, as a mount point without its disk is.
    let made = Made {
        mark: "mark".into(),
        parent: home.rules().directory,
        name: "Spywake Backup".into(),
        on_system: false,
    };
    place.queue().set_made(PLACE, &made).unwrap();
    assert!(matches!(
        home.run(&mut place, &mut source),
        Err(Fault::NotConnected)
    ));
    // Also after Make a New Folder.
    place.queue().start_over(PLACE).unwrap();
    assert!(matches!(
        home.run(&mut place, &mut source),
        Err(Fault::NotConnected)
    ));
    assert!(tree(&home.disk()).is_empty());
}

#[test]
fn keeping_copies_for_longer_brings_back_what_went_by_age_and_not_what_made_room() {
    let home = Home::new();
    let mut place = home.place("a");
    let queue = place.queue();
    let events = ["age", "room"].map(|id| event(id, NOW - 2 * DAY));
    queue.add(PLACE, &events, NOW).unwrap();
    for copy in queue.waiting(PLACE).unwrap() {
        queue
            .cleared(copy.id, copy.event.id == "room", NOW)
            .unwrap();
    }
    queue.bring_back(PLACE, NOW - DAY).unwrap();
    assert_eq!(queue.known(PLACE, 0).unwrap().len(), 2);
    queue.bring_back(PLACE, NOW - 90 * DAY).unwrap();
    assert_eq!(queue.add(PLACE, &events, NOW).unwrap(), 1);
    assert_eq!(queue.waiting(PLACE).unwrap()[0].event.id, "age");
}

#[cfg(target_os = "macos")]
#[test]
fn a_folder_is_found_however_its_name_is_written() {
    let home = Home::new();
    // "é" as one letter on the disk, as "e" and an accent in the path, and in capitals.
    fs::create_dir(home.root.join("Caf\u{e9}")).unwrap();
    for name in ["Cafe\u{301}", "CAF\u{c9}"] {
        assert!(Chosen::open(home.root.join(name).to_str().unwrap()).is_ok());
    }
    symlink(home.disk(), home.root.join("link")).unwrap();
    assert!(matches!(
        Chosen::open(home.root.join("link").to_str().unwrap()),
        Err(Fault::NotConnected)
    ));
}
