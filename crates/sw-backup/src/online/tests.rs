use super::*;
use crate::{
    age::Identity,
    fake_store::{FakeStore, Shelf},
    helper::{receive, send},
};
use std::io::Write;

/// The process, in a thread of the test.
struct Process {
    stream: UnixStream,
    key: Identity,
}

impl Process {
    fn start(store: &FakeStore) -> Process {
        let (mut stream, theirs) = UnixStream::pair().unwrap();
        std::thread::spawn(move || serve(theirs).unwrap());
        let key = Identity::new().unwrap();
        let open = Ask::Open {
            target: store.target(),
            locks_to: Some(key.recipient().text()),
            limit_bps: 0,
        };
        send(&mut stream, &open).unwrap();
        Process { stream, key }
    }
    fn say(&mut self) -> Say {
        loop {
            match receive(&mut self.stream).unwrap() {
                Say::Step => {}
                say => return say,
            }
        }
    }
    fn check(&mut self) -> Result<Check, Fault> {
        send(&mut self.stream, &Ask::Check { speed: false }).unwrap();
        match self.say() {
            Say::Checked(check) => check.map_err(Fault::from),
            _ => panic!("not a check"),
        }
    }
    fn put(&mut self, object: &str, body: &[u8]) -> Result<Stored, Fault> {
        let put = Put {
            job: 1,
            object: object.into(),
            small: true,
            lock: true,
            length: body.len(),
        };
        send(&mut self.stream, &Ask::Put(put)).unwrap();
        self.stream.write_all(body).unwrap();
        match self.say() {
            Say::Done(1, stored) => stored.map_err(Fault::from),
            _ => panic!("not a file"),
        }
    }
}

const NAME: &str = "events/2026-12-27/18-04-33-7f3a91c2/full-03.mp4.age";

#[test]
fn a_file_is_stored_locked_and_only_the_owners_key_opens_it() {
    let store = FakeStore::open(Shelf {
        locks: true,
        ..Default::default()
    })
    .unwrap();
    let mut process = Process::start(&store);
    let stored = process.put(NAME, b"a video").unwrap();
    let shelf = store.shelf();
    let file = &shelf.files[NAME][0];
    assert_eq!(process.key.open(&file.body).unwrap(), b"a video");
    assert_eq!(stored.size, file.body.len() as u64);
    assert_eq!(stored.sha256, Some(Sha256::digest(&file.body).into()));
    let (mode, until) = file.lock.clone().unwrap();
    assert_eq!(mode, "GOVERNANCE");
    let until: jiff::Timestamp = until.parse().unwrap();
    let days = (until.as_microsecond() - now_us()) as f64 / DAY_US as f64;
    assert!((29.9..30.1).contains(&days), "{days}");
    assert!(stored.locked_until_us.is_some() && stored.lock_refusal.is_none());
}

/// On 31 December 2026 a server and its helper waited for each other for two hours: both were writing, and neither read.
#[test]
fn files_go_on_arriving_while_nobody_reads_what_is_said() {
    let store = FakeStore::open(Shelf::default()).unwrap();
    let mut process = Process::start(&store);
    let soon = Some(std::time::Duration::from_secs(10));
    process.stream.set_write_timeout(soon).unwrap();
    // What is said about these is several times what the socket holds.
    let (files, body) = (600, vec![7; 20_000]);
    for job in 0..files {
        let put = Put {
            job,
            object: format!("events/b/{job}.mp4.age"),
            small: true,
            lock: false,
            length: body.len(),
        };
        send(&mut process.stream, &Ask::Put(put)).unwrap();
        process.stream.write_all(&body).unwrap();
    }
    for _ in 0..files {
        assert!(matches!(process.say(), Say::Done(_, Ok(_))));
    }
}

#[test]
fn a_refused_lock_is_said_and_the_file_is_stored_all_the_same() {
    let store = FakeStore::open(Shelf::default()).unwrap();
    let mut process = Process::start(&store);
    for name in [NAME, "events/b/full-04.mp4.age"] {
        let stored = process.put(name, b"a video").unwrap();
        assert_eq!(stored.lock_refusal.as_deref(), Some("InvalidRequest"));
        assert_eq!(stored.locked_until_us, None);
        assert!(store.shelf().files.contains_key(name));
    }
}

#[test]
fn only_a_refusal_about_the_lock_leaves_a_file_without_one() {
    let store = FakeStore::open(Shelf {
        locks: true,
        rules: Some(""),
        ..Default::default()
    })
    .unwrap();
    let mut process = Process::start(&store);
    for (status, code, fault) in [
        (503, "SlowDown", "busy"),
        (500, "InternalError", "busy"),
        (403, "StorageCapExceeded", "full"),
        (403, "RequestTimeTooSkewed", "clock"),
        (404, "NoSuchBucket", "not_found"),
        (403, "InvalidAccessKeyId", "auth"),
        (400, "RequestTimeout", "timeout"),
    ] {
        store.shelf().refuses_locked = Some((status, code));
        assert_eq!(process.put(NAME, b"x").unwrap_err().code(), Some(fault));
        assert!(!store.shelf().files.contains_key(NAME), "{code}");
        assert_eq!(process.check().unwrap_err().code(), Some(fault));
    }
    store.shelf().refuses_locked = None;
    let stored = process.put(NAME, b"x").unwrap();
    assert!(stored.locked_until_us.is_some() && stored.lock_refusal.is_none());
    assert_eq!(process.check().unwrap().clears, Some(false));
    // A key that may add and not lock.
    store.shelf().refuses_locked = Some((403, "AccessDenied"));
    store.shelf().rules = None;
    let stored = process.put("events/b/small-01.mp4.age", b"x").unwrap();
    assert_eq!(stored.lock_refusal.as_deref(), Some("AccessDenied"));
    assert_eq!(process.check().unwrap().clears, None);
}

#[test]
fn a_file_the_store_has_from_before_a_restart_counts_and_another_one_gets_another_name() {
    let store = FakeStore::open(Shelf {
        held: true,
        ..Default::default()
    })
    .unwrap();
    let mut process = Process::start(&store);
    process.put(NAME, b"a video").unwrap();
    // The same stretch cut again after a restart: another lock on it, the same size.
    let again = process.put(NAME, b"a video").unwrap();
    assert_eq!((again.object.as_str(), again.sha256), (NAME, None));
    let other = process.put(NAME, b"a longer video").unwrap();
    assert!(other.object.ends_with("/full-03-2.mp4.age"));
    assert_eq!(store.shelf().files[NAME].len(), 1);
}

#[test]
fn a_dropped_connection_is_tried_once_more_and_then_said() {
    let store = FakeStore::open(Shelf {
        cuts: 1,
        ..Default::default()
    })
    .unwrap();
    let mut process = Process::start(&store);
    process.put(NAME, b"a video").unwrap();
    store.shelf().cuts = 4;
    assert!(matches!(process.put(NAME, b"x"), Err(Fault::Connect)));
    store.shelf().cuts = 0;
    store.shelf().refuses = Some((403, "InvalidAccessKeyId"));
    assert!(matches!(process.put(NAME, b"x"), Err(Fault::Auth)));
    store.shelf().refuses = Some((403, "RequestTimeTooSkewed"));
    assert!(matches!(process.check(), Err(Fault::Clock)));
}

#[test]
fn trying_a_store_out_tells_what_a_thief_with_the_key_could_do() {
    let check = |shelf: Shelf| {
        let store = FakeStore::open(shelf).unwrap();
        let check = Process::start(&store).check().unwrap();
        assert!(check.can_read);
        let shelf = store.shelf();
        assert_eq!(shelf.files[PAGE_NAME][0].body, PAGE.as_bytes());
        assert!(shelf.files.contains_key(READ_ME_NAME));
        (check.lock, check.can_delete, check.can_lift)
    };
    let locks = || Shelf {
        locks: true,
        ..Default::default()
    };
    assert_eq!(check(locks()), (Lock::Copies, true, false));
    assert_eq!(
        check(Shelf {
            lifts: true,
            ..locks()
        }),
        (Lock::Copies, true, true)
    );
    assert_eq!(
        check(Shelf {
            adds_only: true,
            ..locks()
        }),
        (Lock::Copies, false, false)
    );
    assert_eq!(
        check(Shelf {
            held: true,
            ..Default::default()
        }),
        (Lock::Bucket, false, false)
    );
    assert_eq!(check(Shelf::default()), (Lock::None, true, false));
}

#[test]
fn a_page_the_bucket_holds_on_to_gets_the_new_one_beside_it() {
    let store = FakeStore::open(Shelf {
        held: true,
        ..Default::default()
    })
    .unwrap();
    Process::start(&store).check().unwrap();
    store.shelf().files.get_mut(PAGE_NAME).unwrap()[0].body = b"the old page".to_vec();
    for _ in 0..2 {
        Process::start(&store).check().unwrap();
        let shelf = store.shelf();
        assert_eq!(shelf.files[PAGE_NAME][0].body, b"the old page");
        assert_eq!(shelf.files["Open a backup 2.html"][0].body, PAGE.as_bytes());
        let pages = shelf.files.keys().filter(|name| name.starts_with("Open"));
        assert_eq!(pages.count(), 2);
    }
    // Once the lock is over, a newer one still goes where the highest number is.
    store.shelf().held = false;
    let second = "Open a backup 2.html";
    store.shelf().files.get_mut(second).unwrap()[0].body = b"old by now".to_vec();
    Process::start(&store).check().unwrap();
    let shelf = store.shelf();
    assert_eq!(shelf.files[PAGE_NAME][0].body, b"the old page");
    assert_eq!(shelf.files[second].last().unwrap().body, PAGE.as_bytes());
}

#[test]
fn what_goes_to_the_company_names_neither_the_program_nor_the_owner() {
    for text in [PAGE, READ_ME, PAGE_NAME, READ_ME_NAME, TEST] {
        assert!(!text.to_lowercase().contains("spywake"));
    }
}

/// Against a real store, for whoever has one: `SW_S3="https://… region bucket key-id secret" cargo test -p sw-backup -- --ignored
/// --nocapture a_real_store`. Prints what it answered; what it leaves there is in `events/setup-test/` and one test event.
#[test]
#[ignore = "needs a store: see its comment"]
fn a_real_store() {
    let given = std::env::var("SW_S3").unwrap();
    let given: Vec<&str> = given.split(' ').collect();
    let [endpoint, region, bucket, key_id, secret] = given[..] else {
        panic!("five things");
    };
    let (mut stream, theirs) = UnixStream::pair().unwrap();
    std::thread::spawn(move || serve(theirs).unwrap());
    let key = Identity::new().unwrap();
    let open = Ask::Open {
        target: Target {
            endpoint: endpoint.into(),
            region: region.into(),
            bucket: bucket.into(),
            key_id: key_id.into(),
            secret: secret.into(),
        },
        locks_to: Some(key.recipient().text()),
        limit_bps: 0,
    };
    send(&mut stream, &open).unwrap();
    let mut process = Process { stream, key };
    println!("trying it out: {:?}", process.check().unwrap());
    for size in [10, 1 << 20] {
        let started = Instant::now();
        let stored = process.put(NAME, &vec![7; size]);
        println!("{size} bytes: {stored:?}, {:?}", started.elapsed());
    }
}
