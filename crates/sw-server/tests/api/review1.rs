//! Regression tests for the findings of an outside review, against the running binary.
use super::{Service, api::Ws};
use serde_json::json;
use std::time::Duration;
use sw_api::{Event, Snapshot};

/// Pair another admin device for the owner and return its bearer header value.
pub fn admin_device(s: &mut Service, auth: &str) -> String {
    let session = s.request("GET", "/v0/session", &[("Authorization", auth)], None);
    let key = s.key();
    let invite = s.request(
        "POST",
        "/v0/pairings",
        &[("Authorization", auth), ("Idempotency-Key", &key)],
        Some(&json!({"user_id":session.json["user_id"]})),
    );
    assert_eq!(invite.status, 201);
    let key = s.key();
    let r = s.request(
        "POST",
        "/v0/pairings/redeem",
        &[("Idempotency-Key", &key)],
        Some(&json!({"code":invite.json["payload"]["code"],"name":"Extra device","delivery":"bearer"})),
    );
    assert_eq!(r.status, 201);
    format!("Bearer {}", r.json["token"].as_str().unwrap())
}

pub fn events(s: &Service, auth: &str) -> (Snapshot, String) {
    let snap: Snapshot = serde_json::from_value(
        s.request("GET", "/v0/snapshot", &[("Authorization", auth)], None)
            .json,
    )
    .unwrap();
    let path = format!(
        "/v0/events?generation={}&after={}",
        snap.generation.as_str(),
        u64::from(snap.revision)
    );
    (snap, path)
}

pub fn timeout(w: &Ws, seconds: u64) {
    w.get_ref()
        .sock
        .set_read_timeout(Some(Duration::from_secs(seconds)))
        .unwrap();
}

#[test]
fn sixty_four_event_sockets_from_four_principals_all_receive_one_change() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let mut principals = vec![owner.clone()];
    for _ in 0..3 {
        principals.push(admin_device(&mut s, &owner));
    }
    let mut sockets = vec![];
    let mut paths = vec![];
    for auth in &principals {
        let (snap, path) = events(&s, auth);
        for _ in 0..16 {
            let w = s.socket(&path, auth, "sw.events.v0");
            timeout(&w, 15);
            sockets.push((w, snap.revision));
        }
        paths.push((path, auth.clone()));
    }
    let user = "11111111-0000-4000-8000-0000000000aa";
    let r = s.request(
        "PUT",
        &format!("/v0/users/{user}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Load fixture","role":"viewer","grants":[]})),
    );
    assert_eq!(r.status, 201);
    for (w, revision) in &mut sockets {
        let message = w.read().unwrap();
        let event: Event = serde_json::from_str(message.to_text().unwrap()).unwrap();
        let Event::Transaction {
            previous, changes, ..
        } = event
        else {
            panic!("expected a transaction, got {message:?}")
        };
        assert_eq!(previous, *revision);
        assert!(
            serde_json::to_string(&changes).unwrap().contains(user),
            "change missing"
        );
    }
    // The seventeenth socket for one principal is refused at the upgrade; the open ones are untouched.
    for (path, auth) in &paths {
        assert_eq!(s.try_socket(path, auth, "sw.events.v0").err(), Some(429));
    }
    // None closed: each still answers a ping.
    for (w, _) in &mut sockets {
        w.send(tungstenite::Message::Ping(b"t".to_vec().into()))
            .unwrap();
        assert!(matches!(w.read().unwrap(), tungstenite::Message::Pong(_)));
    }
}

/// Total bytes of footage files written so far.
pub fn footage_bytes(s: &Service) -> u64 {
    fn walk(dir: &std::path::Path) -> u64 {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => walk(&e.path()),
                Ok(_) if e.path().extension().is_some_and(|x| x == "mp4") => {
                    e.metadata().map(|m| m.len()).unwrap_or(0)
                }
                _ => 0,
            })
            .sum()
    }
    walk(&s.dir.path().join("footage"))
}

pub fn wait_gone(s: &Service, file: &str) {
    let url = url::Url::parse(&s.origin).unwrap();
    let address = format!("127.0.0.1:{}", url.port().unwrap());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while s.dir.path().join(file).exists() {
        assert!(std::time::Instant::now() < deadline, "{file} never used");
        // Each bare connection completes one accept, so the listener reaches its next iteration.
        drop(std::net::TcpStream::connect(&address));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Inject a failing TCP accept, a failing certificate reload and a panicking listener; the recorder keeps running and the API answers after each.
fn listener_faults(s: &mut Service, auth: &str) {
    let h = [("Authorization", auth)];
    std::fs::write(s.dir.path().join("fixture-fail-tcp-accept"), []).unwrap();
    wait_gone(s, "fixture-fail-tcp-accept");
    assert_eq!(s.request("GET", "/v0/info", &h, None).status, 200);
    std::fs::write(s.dir.path().join("fixture-reload"), b"fail").unwrap();
    wait_gone(s, "fixture-reload");
    // The harness pins the original key, so this also shows the identity in use was kept.
    assert_eq!(s.request("GET", "/v0/info", &h, None).status, 200);
    std::fs::write(s.dir.path().join("fixture-panic-listener"), []).unwrap();
    wait_gone(s, "fixture-panic-listener");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    // Connections queue in the listener's backlog while the service restarts the task after a one-second pause.
    while s.request("GET", "/v0/info", &h, None).status != 200 {
        assert!(
            std::time::Instant::now() < deadline,
            "listener not restarted"
        );
    }
    assert!(s.running(), "recorder exited after a listener fault");
}

#[test]
fn listener_faults_leave_the_recorder_running_and_the_api_answering() {
    let mut s = Service::new();
    let (_, auth) = s.owner();
    listener_faults(&mut s, &auth);
}

/// Add the simulator's first camera through the CLI and wait until footage is being written.
pub fn recording(s: &mut Service, sim: &super::api::Simulator) {
    let base = format!("rtsp://127.0.0.1:{}/cam01", sim.port);
    assert!(
        s.cli(&[
            "camera",
            "add",
            "gate",
            "--main",
            &format!("{base}/main"),
            "--sub",
            &format!("{base}/sub")
        ])
        .status
        .success()
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    while footage_bytes(s) == 0 {
        assert!(std::time::Instant::now() < deadline, "no footage written");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Footage keeps growing over the next few seconds.
pub fn still_writing(s: &Service) {
    let before = footage_bytes(s);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while footage_bytes(s) <= before {
        assert!(
            std::time::Instant::now() < deadline,
            "footage stopped growing"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
#[ignore = "starts the synthetic RTSP camera simulator"]
fn listener_faults_leave_footage_being_written() {
    let sim = super::api::Simulator::new(1);
    let mut s = Service::new();
    let (_, auth) = s.owner();
    recording(&mut s, &sim);
    listener_faults(&mut s, &auth);
    still_writing(&s);
}

/// Hold the control database's write lock from a second connection for ten seconds; the service keeps running and answers reads meanwhile.
pub fn hold_control_lock(s: &mut Service, auth: &str, during: impl FnOnce(&Service)) {
    let db = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = std::time::Instant::now();
    during(s);
    while started.elapsed() < Duration::from_secs(10) {
        assert!(
            s.running(),
            "recorder exited while the control database was locked"
        );
        assert_eq!(
            s.request("GET", "/v0/info", &[("Authorization", auth)], None)
                .status,
            200
        );
        std::thread::sleep(Duration::from_millis(500));
    }
    db.execute_batch("ROLLBACK").unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert!(s.running(), "recorder exited after the lock was released");
}

/// Errors the recorder rode through, from its local status.
pub fn faults(s: &Service) -> u64 {
    let status: serde_json::Value =
        serde_json::from_slice(&s.cli(&["status", "--diagnostic"]).stdout).unwrap();
    status["faults"].as_u64().unwrap()
}

/// With a camera's health published every second, a held write lock refuses those commits: the recorder rides
/// through them, counts them as faults, and publishes again once the lock is released. The simulator variant below
/// does the same with footage being written.
#[test]
fn a_held_control_write_lock_does_not_stop_the_recorder() {
    let mut s = Service::with_env(&[("SW_TEST_HEALTH_REPUBLISH_MS", "1")]);
    let (_, auth) = s.owner();
    // A camera on a loopback port where nothing listens: its lanes run and its health is published each second.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let base = format!("rtsp://127.0.0.1:{port}/cam01");
    let added = s.cli(&[
        "camera",
        "add",
        "gate",
        "--main",
        &format!("{base}/main"),
        "--sub",
        &format!("{base}/sub"),
    ]);
    assert!(added.status.success());
    let h = [("Authorization", auth.as_str())];
    let id = s.request("GET", "/v0/cameras", &h, None).json["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let health = |s: &Service| {
        let r = s.request("GET", &format!("/v0/cameras/{id}/health"), &h, None);
        (r.status == 200).then(|| r.json["version"].as_u64().unwrap())
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while health(&s).is_none() {
        assert!(std::time::Instant::now() < deadline, "no health published");
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(faults(&s), 0);
    hold_control_lock(&mut s, &auth, |_| {});
    assert!(faults(&s) > 0, "no refused commit was counted");
    let after = health(&s).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while health(&s).unwrap() == after {
        assert!(
            std::time::Instant::now() < deadline,
            "health never published again"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
#[ignore = "starts the synthetic RTSP camera simulator"]
fn a_held_control_write_lock_leaves_footage_being_written() {
    let sim = super::api::Simulator::new(1);
    let mut s = Service::new();
    let (_, auth) = s.owner();
    recording(&mut s, &sim);
    hold_control_lock(&mut s, &auth, still_writing);
    still_writing(&s);
    // Health commits were refused while the lock was held; the local status counts them.
    assert!(faults(&s) > 0);
}

/// Pair a browser for the owner and return its `Cookie` header value.
pub fn browser(s: &mut Service, auth: &str) -> String {
    let session = s.request("GET", "/v0/session", &[("Authorization", auth)], None);
    let key = s.key();
    let invite = s.request(
        "POST",
        "/v0/pairings",
        &[("Authorization", auth), ("Idempotency-Key", &key)],
        Some(&json!({"user_id":session.json["user_id"]})),
    );
    let key = s.key();
    let origin = s.origin.clone();
    let r = s.request(
        "POST",
        "/v0/pairings/redeem",
        &[("Idempotency-Key", &key), ("Origin", &origin)],
        Some(&json!({"code":invite.json["payload"]["code"],"name":"Browser","delivery":"cookie"})),
    );
    assert_eq!(r.status, 201);
    r.header("Set-Cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

pub fn move_clock(s: &Service, days: i64) {
    set_clock(s, (days * 86_400_000_000).to_string());
}

/// Move the server clock without signalling a change, so nothing rechecks until a client acts.
pub fn move_clock_quietly(s: &Service, days: i64) {
    set_clock(s, format!("{} quiet", days * 86_400_000_000));
}

/// Move the server clock as a real step of the wall clock does in the shipped build: nothing is signalled at all.
pub fn move_clock_silently(s: &Service, days: i64) {
    set_clock(s, format!("{} silent", days * 86_400_000_000));
}

pub fn set_clock(s: &Service, content: String) {
    std::fs::write(s.dir.path().join("fixture-clock"), content).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while s.dir.path().join("fixture-clock").exists() {
        assert!(std::time::Instant::now() < deadline, "clock fixture unused");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_silent_wall_clock_step_ends_a_browser_session_within_the_recheck_interval() {
    // The shipped build has no clock signal; sockets look at the wall clock again every ten minutes, here 300 ms.
    let mut s = Service::with_env(&[("SW_TEST_CLOCK_RECHECK_MS", "300")]);
    let (_, owner) = s.owner();
    let cookie = browser(&mut s, &owner);
    let snap: Snapshot = serde_json::from_value(
        s.request("GET", "/v0/snapshot", &[("Cookie", &cookie)], None)
            .json,
    )
    .unwrap();
    let path = format!(
        "/v0/events?generation={}&after={}",
        snap.generation.as_str(),
        u64::from(snap.revision)
    );
    let origin = s.origin.clone();
    let headers = [("cookie", cookie.as_str()), ("origin", origin.as_str())];
    let mut events = s.try_socket_with(&path, &headers, "sw.events.v0").unwrap();
    let instance = s.key();
    let mut media = s
        .try_socket_with(
            &media_path(&instance, "live", &json!({"request":1,"lanes":[]})),
            &headers,
            "sw.media.v0",
        )
        .unwrap();
    timeout(&media, 5);
    assert_eq!(next_text(&mut media).unwrap()["type"], "accepted");
    // A backward step changes nothing: the session is still valid.
    move_clock_silently(&s, -2);
    for w in [&mut events, &mut media] {
        timeout(w, 1);
        assert!(
            matches!(w.read(), Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock),
            "a socket closed after a backward step"
        );
    }
    // A forward step past the seven-day idle limit, with nothing signalled, ends both within the interval.
    move_clock_silently(&s, 8);
    for w in [&mut events, &mut media] {
        timeout(w, 3);
        let close = loop {
            match w.read().unwrap() {
                tungstenite::Message::Close(frame) => break frame,
                tungstenite::Message::Ping(_) => continue,
                other => panic!("unexpected {other:?}"),
            }
        };
        assert_eq!(close.map(|c| u16::from(c.code)), Some(1008));
    }
}

#[test]
fn an_idle_browser_socket_expires_after_seven_days_without_client_messages() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let cookie = browser(&mut s, &owner);
    let snap: Snapshot = serde_json::from_value(
        s.request("GET", "/v0/snapshot", &[("Cookie", &cookie)], None)
            .json,
    )
    .unwrap();
    let path = format!(
        "/v0/events?generation={}&after={}",
        snap.generation.as_str(),
        u64::from(snap.revision)
    );
    let origin = s.origin.clone();
    let headers = [("cookie", cookie.as_str()), ("origin", origin.as_str())];
    let mut events = s.try_socket_with(&path, &headers, "sw.events.v0").unwrap();
    let instance = s.key();
    let mut media = s
        .try_socket_with(
            &media_path(&instance, "live", &json!({"request":1,"lanes":[]})),
            &headers,
            "sw.media.v0",
        )
        .unwrap();
    timeout(&media, 5);
    assert_eq!(next_text(&mut media).unwrap()["type"], "accepted");
    // The clock moves without signalling a change, so each socket must notice on its own deadline. Six idle days in,
    // both are still open: the server's own rechecks must not restart the idle clock.
    move_clock_quietly(&s, 6);
    for w in [&mut events, &mut media] {
        timeout(w, 1);
        assert!(
            matches!(w.read(), Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock),
            "a socket closed or spoke before the session expired"
        );
    }
    move_clock_quietly(&s, 8);
    for w in [&mut events, &mut media] {
        timeout(w, 5);
        let close = loop {
            match w.read().unwrap() {
                tungstenite::Message::Close(frame) => break frame,
                tungstenite::Message::Ping(_) => continue,
                other => panic!("unexpected {other:?}"),
            }
        };
        assert_eq!(close.map(|c| u16::from(c.code)), Some(1008));
    }
    assert_eq!(
        s.request("GET", "/v0/info", &[("Cookie", &cookie)], None)
            .status,
        401
    );
}

pub const CAMERA_A: &str = "aaaaaaaa-0000-4000-8000-00000000000a";
pub const CAMERA_B: &str = "bbbbbbbb-0000-4000-8000-00000000000b";

pub fn camera(name: &str) -> serde_json::Value {
    json!({"name":name,"enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}})
}

/// Create cameras A and B and an integration key that may watch and play back only A. Returns the key's bearer header value.
pub fn restricted_key(s: &mut Service, owner: &str) -> String {
    for (id, name) in [(CAMERA_A, "Camera A"), (CAMERA_B, "Camera B")] {
        assert_eq!(
            s.request(
                "PUT",
                &format!("/v0/cameras/{id}"),
                &[("Authorization", owner), ("If-None-Match", "*")],
                Some(&camera(name)),
            )
            .status,
            201
        );
    }
    let session = s.request("GET", "/v0/session", &[("Authorization", owner)], None);
    let key = s.key();
    let r = s.request(
        "POST",
        "/v0/keys",
        &[("Authorization", owner), ("Idempotency-Key", &key)],
        Some(
            &json!({"user_id":session.json["user_id"],"name":"Camera A only","expires_us":null,
            "grants":[{"camera_id":CAMERA_A,"live":true,"playback":true}]}),
        ),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    format!("Bearer {}", r.json["token"].as_str().unwrap())
}

/// Rename a camera, reading its current version first.
pub fn rename(s: &Service, owner: &str, id: &str, name: &str) {
    let path = format!("/v0/cameras/{id}");
    let current = s.request("GET", &path, &[("Authorization", owner)], None);
    let version = format!("\"{}\"", current.json["version"]);
    let mut value = current.json["value"].clone();
    // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
    value.as_object_mut().unwrap().remove("state");
    value["name"] = name.into();
    assert_eq!(
        s.request(
            "PUT",
            &path,
            &[("Authorization", owner), ("If-Match", &version)],
            Some(&value)
        )
        .status,
        200
    );
}

#[test]
fn a_restricted_viewer_receives_nothing_for_changes_it_cannot_see() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let key = restricted_key(&mut s, &owner);
    let (snap, path) = events(&s, &key);
    let mut w = s.socket(&path, &key, "sw.events.v0");
    timeout(&w, 2);
    // The recorder publishes camera A's first health entry on its own schedule; take what is visible until the socket is quiet.
    let mut sent = snap.revision;
    while let Ok(message) = w.read() {
        if let Ok(Event::Transaction { revision, .. }) =
            serde_json::from_str(message.to_text().unwrap())
        {
            sent = revision;
        }
    }
    for n in 0..5 {
        rename(&s, &owner, CAMERA_B, &format!("Camera B {n}"));
    }
    let user = s.request(
        "PUT",
        "/v0/users/11111111-0000-4000-8000-0000000000bb",
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Unseen","role":"viewer","grants":[]})),
    );
    assert_eq!(user.status, 201);
    // Nothing arrives for the six invisible commits, not even an empty transaction.
    match w.read() {
        Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        other => panic!("restricted viewer was told about an invisible change: {other:?}"),
    }
    rename(&s, &owner, CAMERA_A, "Camera A renamed");
    let event: Event = serde_json::from_str(w.read().unwrap().to_text().unwrap()).unwrap();
    let Event::Transaction {
        previous, changes, ..
    } = event
    else {
        panic!("expected a transaction")
    };
    // The cursor chains to the last revision the viewer was sent.
    assert_eq!(previous, sent);
    let text = serde_json::to_string(&changes).unwrap();
    assert!(text.contains(CAMERA_A) && !text.contains(CAMERA_B));
}

/// Stop the service, write `runs` separate one-second runs of synthetic footage for `camera`'s main stream ten seconds apart, and restart. Returns the first run's start.
pub fn seed_runs(s: &mut Service, camera: &str, runs: i64) -> i64 {
    seed_frames(s, camera, runs, 20, 2, 20)
}

/// Like `seed_runs`, with `frames` pictures a run of `payload` bytes each and a key every `key_every` pictures.
pub fn seed_frames(
    s: &mut Service,
    camera: &str,
    runs: i64,
    frames: i64,
    payload: usize,
    key_every: i64,
) -> i64 {
    use sw_media::UnitSink;
    seed_with(
        s,
        camera,
        runs * 10_000_000 + frames * 50_000,
        |w, base, params| {
            let mut sequence = 0;
            for run in 0..runs {
                if run > 0 {
                    w.discontinuity().unwrap();
                }
                for n in 0..frames {
                    let wall = base + run * 10_000_000 + n * 50_000;
                    w.push(picture(
                        params,
                        base,
                        wall,
                        sequence,
                        n % key_every == 0,
                        payload,
                    ))
                    .unwrap();
                    sequence += 1;
                }
            }
        },
    )
}

/// The synthetic AVC decoder configuration the store's tests use, at the given width.
pub fn avc_parameters(width: u16) -> std::sync::Arc<sw_media::Parameters> {
    let init = include_bytes!("../../../sw-store/tests/synthetic-avc.init");
    let at = init.windows(4).rposition(|p| p == b"avc1").unwrap() - 4;
    let len = u32::from_be_bytes(init[at..at + 4].try_into().unwrap()) as usize;
    let mut entry = init[at..at + len].to_vec();
    entry[32..34].copy_from_slice(&width.to_be_bytes());
    std::sync::Arc::new(sw_media::Parameters {
        codec: sw_media::Codec::H264,
        width,
        height: 360,
        sample_entry: entry.into(),
    })
}

/// One recorded picture at `wall`: a length-prefixed slice of `payload` bytes after its NAL header.
pub fn picture(
    params: &std::sync::Arc<sw_media::Parameters>,
    base: i64,
    wall: i64,
    sequence: u64,
    key: bool,
    payload: usize,
) -> sw_media::AccessUnit {
    let mut data = ((payload + 1) as u32).to_be_bytes().to_vec();
    data.push(0x65);
    data.resize(data.len() + payload, 1);
    sw_media::AccessUnit {
        parameters: params.clone(),
        key,
        wall_us: wall,
        arrival_us: wall,
        sequence,
        camera_tick: (wall - base) * 9 / 100,
        nominal_ticks: 4500,
        data: data.into(),
    }
}

/// Stop the service, let `write` record footage for `camera` ending a minute ago (given its writer, the first picture's time and 640-wide parameters), then restart. Returns that first time.
pub fn seed_with(
    s: &mut Service,
    camera: &str,
    span_us: i64,
    write: impl FnOnce(&sw_store::Writer, i64, &std::sync::Arc<sw_media::Parameters>),
) -> i64 {
    seed_into(s, camera, span_us, None, write)
}

/// Like `seed_with`, into the given footage directory and index of a location the server has already marked.
pub fn seed_into(
    s: &mut Service,
    camera: &str,
    span_us: i64,
    place: Option<(std::path::PathBuf, std::path::PathBuf)>,
    write: impl FnOnce(&sw_store::Writer, i64, &std::sync::Arc<sw_media::Parameters>),
) -> i64 {
    use sw_media::{StreamKey, StreamKind};
    s.stop();
    let (root, index, volume) = match place {
        None => {
            let root = s.dir.path().join("footage");
            let volume = sw_store::initialize(&root).unwrap();
            (root, s.dir.path().join("index.db"), volume)
        }
        Some((root, index)) => {
            let marker = std::fs::read_dir(&root)
                .unwrap()
                .flatten()
                .find_map(|e| {
                    e.file_name()
                        .to_str()
                        .and_then(|n| n.strip_prefix(".sw-volume-"))
                        .map(str::to_owned)
                })
                .unwrap();
            let volume = sw_store::VolumeId::parse(&marker).unwrap();
            (root, index, volume)
        }
    };
    let mut archive = sw_store::Archive::open(sw_store::Config {
        volume: Some(volume),
        root,
        index,
        segment_seconds: 60,
        quota_bytes: None,
        retention: Default::default(),
        removing: Default::default(),
    })
    .unwrap();
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        * 1_000_000
        - span_us
        - 60_000_000;
    let key = StreamKey::new(camera, StreamKind::Main).unwrap();
    let w = archive.writer(&key, false).unwrap();
    write(&w, base, &avc_parameters(640));
    archive.close_writer(&key).unwrap();
    archive.shutdown().unwrap();
    drop(archive);
    s.restart(true);
    base
}

#[test]
fn coverage_pages_read_only_their_limit_and_store_nothing() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let h = [("Authorization", owner.as_str())];
    assert_eq!(
        s.request(
            "PUT",
            &format!("/v0/cameras/{CAMERA_A}"),
            &[h[0], ("If-None-Match", "*")],
            Some(&camera("Camera A")),
        )
        .status,
        201
    );
    let base = seed_runs(&mut s, CAMERA_A, 12);
    let range = format!(
        "/v0/cameras/{CAMERA_A}/coverage?stream=main&start_us={}&end_us={}",
        base - 1_000_000,
        base + 200_000_000
    );
    for limit in [1, 5, 200] {
        let mut seen = vec![];
        let mut path = format!("{range}&limit={limit}");
        loop {
            let r = s.request("GET", &path, &h, None);
            assert_eq!(r.status, 200, "{}", r.json);
            let items = r.json["items"].as_array().unwrap();
            assert!(items.len() <= limit);
            seen.extend(items.iter().map(|i| i["start_us"].as_i64().unwrap()));
            match r.json["next_cursor"].as_str() {
                Some(cursor) => path = format!("{range}&limit={limit}&cursor={cursor}"),
                None => break,
            }
        }
        let expected: Vec<i64> = (0..12).map(|n| base + n * 10_000_000).collect();
        assert_eq!(seen, expected, "limit {limit}");
    }
    // No page of coverage was copied into the control database.
    let db = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    let stored: i64 = db
        .query_row("SELECT count(*) FROM control_pages", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored, 0);
    // A cursor from another query is refused.
    let r = s.request("GET", &format!("{range}&limit=1"), &h, None);
    let cursor = r.json["next_cursor"].as_str().unwrap();
    let other = format!(
        "/v0/cameras/{CAMERA_A}/coverage?stream=sub&start_us={}&end_us={}&limit=1&cursor={cursor}",
        base - 1_000_000,
        base + 200_000_000
    );
    assert_eq!(
        s.request("GET", &other, &h, None).json["code"],
        "invalid_cursor"
    );
}

/// Pair a bearer device for `user` and return its header value.
pub fn device_for(s: &mut Service, owner: &str, user: &str) -> String {
    let key = s.key();
    let invite = s.request(
        "POST",
        "/v0/pairings",
        &[("Authorization", owner), ("Idempotency-Key", &key)],
        Some(&json!({"user_id":user})),
    );
    assert_eq!(invite.status, 201, "{}", invite.json);
    let key = s.key();
    let r = s.request(
        "POST",
        "/v0/pairings/redeem",
        &[("Idempotency-Key", &key)],
        Some(&json!({"code":invite.json["payload"]["code"],"name":"Viewer device","delivery":"bearer"})),
    );
    assert_eq!(r.status, 201);
    format!("Bearer {}", r.json["token"].as_str().unwrap())
}

pub fn media_path(instance: &str, purpose: &str, set: &serde_json::Value) -> String {
    let q = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("instance", instance)
        .append_pair("purpose", purpose)
        .append_pair("initial", &set.to_string())
        .finish();
    format!("/v0/media?{q}")
}

pub fn next_text(w: &mut Ws) -> Result<serde_json::Value, Option<(u16, String)>> {
    loop {
        match w.read().unwrap() {
            tungstenite::Message::Text(t) => return Ok(serde_json::from_str(&t).unwrap()),
            tungstenite::Message::Close(frame) => {
                return Err(frame.map(|c| (u16::from(c.code), c.reason.to_string())));
            }
            _ => continue,
        }
    }
}

#[test]
fn a_withdrawn_live_grant_closes_the_lane_as_forbidden() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    // An RTSP endpoint that accepts nothing: the camera is enabled, no picture ever arrives.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("rtsp://{}/main", listener.local_addr().unwrap());
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA_A}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Camera A","enabled":true,"endpoints":{"main":endpoint,"sub":null},"settings":{"main":[],"sub":[]}})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let user = "11111111-0000-4000-8000-0000000000cc";
    let path = format!("/v0/users/{user}");
    let r = s.request(
        "PUT",
        &path,
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Viewer","role":"viewer","grants":[{"camera_id":CAMERA_A,"live":true,"playback":false}]})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let viewer = device_for(&mut s, &owner, user);
    let set = json!({"request":1,"lanes":[{"lane":1,"camera_id":CAMERA_A,"stream":"main","source":{"kind":"live"},"tracks":false,"codecs":["avc","hevc"]}]});
    let instance = s.key();
    let mut w = s.socket(&media_path(&instance, "live", &set), &viewer, "sw.media.v0");
    timeout(&w, 5);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    let current = s.request("GET", &path, &[("Authorization", &owner)], None);
    let version = format!("\"{}\"", current.json["version"]);
    let r = s.request(
        "PUT",
        &path,
        &[("Authorization", &owner), ("If-Match", &version)],
        Some(&json!({"name":"Viewer","role":"viewer","grants":[]})),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let closed = next_text(&mut w).unwrap();
    assert_eq!(closed["type"], "closed", "{closed}");
    assert_eq!(closed["lane"], 1);
    assert_eq!(closed["reason"], "forbidden");
}

#[test]
fn a_subscribe_after_the_credential_lapsed_closes_the_media_socket() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let cookie = browser(&mut s, &owner);
    let origin = s.origin.clone();
    let instance = s.key();
    let mut w = s
        .try_socket_with(
            &media_path(&instance, "live", &json!({"request":1,"lanes":[]})),
            &[("cookie", &cookie), ("origin", &origin)],
            "sw.media.v0",
        )
        .unwrap();
    timeout(&w, 5);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    // The browser session lapses (eight idle days) with no change signalled, so only the Subscribe finds out.
    move_clock_quietly(&s, 8);
    w.send(tungstenite::Message::text(
        json!({"type":"subscribe","request":2,"lanes":[]}).to_string(),
    ))
    .unwrap();
    assert_eq!(
        next_text(&mut w).err(),
        Some(Some((1008, "unauthenticated".to_owned())))
    );
}

#[test]
fn an_occasional_excess_clock_probe_never_closes_a_long_live_session() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let instance = s.key();
    let mut w = s.socket(
        &media_path(&instance, "live", &json!({"request":1,"lanes":[]})),
        &owner,
        "sw.media.v0",
    );
    timeout(&w, 5);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    let mut probe = 0u64;
    let mut send = |w: &mut Ws| {
        probe += 1;
        w.send(tungstenite::Message::text(
            json!({"type":"clock","id":probe,"client_us":1_700_000_000_000_000u64}).to_string(),
        ))
        .unwrap();
    };
    // Drain the five-token bucket, and one probe more is ignored.
    for _ in 0..6 {
        send(&mut w);
    }
    for _ in 0..5 {
        assert_eq!(next_text(&mut w).unwrap()["type"], "clock");
    }
    // Every two seconds one token returns: one probe is answered, the next one over is ignored. Six isolated excess probes in all.
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(2100));
        send(&mut w);
        send(&mut w);
        let reply = next_text(&mut w);
        assert!(
            reply.as_ref().is_ok_and(|r| r["type"] == "clock"),
            "healthy session closed: {reply:?}"
        );
    }
    // Still open after the sixth.
    std::thread::sleep(Duration::from_millis(2100));
    send(&mut w);
    let reply = next_text(&mut w);
    assert!(
        reply.as_ref().is_ok_and(|r| r["type"] == "clock"),
        "healthy session closed: {reply:?}"
    );
    // Persistent flooding still closes: six excess probes in a row.
    for _ in 0..6 {
        send(&mut w);
    }
    assert_eq!(next_text(&mut w).err(), Some(Some((1008, String::new()))));
}

#[test]
fn configuration_media_type_and_foreign_snapshot_cursors_follow_the_contract() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let h = ("Authorization", owner.as_str());
    let _ = restricted_key(&mut s, &owner);
    for content_type in ["Application/TOML", "application/toml ; charset=utf-8"] {
        let current = s.request("GET", "/v0/configuration", &[h], None);
        assert_eq!(current.status, 200);
        let etag = current.header("ETag").unwrap().to_owned();
        let text = String::from_utf8(current.bytes).unwrap();
        let r = s.request_text(
            "PUT",
            "/v0/configuration",
            &[h, ("If-Match", &etag)],
            Some((content_type, &text)),
        );
        assert_eq!(r.status, 200, "{content_type}: {}", r.json);
    }
    // A cursor issued by /v0/catalog is not a snapshot cursor.
    let catalog = s.request("GET", "/v0/catalog?limit=1", &[h], None);
    let cursor = catalog.json["next_cursor"].as_str().unwrap();
    let r = s.request(
        "GET",
        &format!("/v0/snapshot?limit=1&cursor={cursor}"),
        &[h],
        None,
    );
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (400, Some("invalid_cursor"))
    );
}

#[test]
fn a_mismatched_owner_key_on_reload_keeps_the_identity_in_use() {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let h = [("Authorization", owner.as_str())];
    let other = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let staged = s.dir.path().join("tls-key.staged");
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&staged)
        .unwrap()
        .write_all(other.serialize_pem().as_bytes())
        .unwrap();
    std::fs::rename(&staged, s.dir.path().join("tls-key.pem")).unwrap();
    std::fs::write(s.dir.path().join("fixture-reload"), b"reload").unwrap();
    wait_gone(&s, "fixture-reload");
    // The harness pins the original key: these succeed only if the old identity is still serving.
    for _ in 0..3 {
        assert_eq!(s.request("GET", "/v0/info", &h, None).status, 200);
    }
    assert!(s.running());
}

#[test]
fn an_owner_key_of_an_unusable_type_on_reload_is_refused_clearly_and_the_identity_kept() {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let h = [("Authorization", owner.as_str())];
    // A PKCS#8 X25519 key: well formed, but it can only agree keys, never sign.
    let mut der = vec![
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x04, 0x22, 0x04,
        0x20,
    ];
    der.extend([7u8; 32]);
    let pem = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &der)
    );
    let staged = s.dir.path().join("tls-key.staged");
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&staged)
        .unwrap()
        .write_all(pem.as_bytes())
        .unwrap();
    std::fs::rename(&staged, s.dir.path().join("tls-key.pem")).unwrap();
    std::fs::write(s.dir.path().join("fixture-reload"), b"reload").unwrap();
    wait_gone(&s, "fixture-reload");
    for _ in 0..3 {
        assert_eq!(s.request("GET", "/v0/info", &h, None).status, 200);
    }
    assert!(s.running());
    let log = s.log();
    assert!(
        log.contains("TLS identity reload kept the current identity: tls-key.pem holds a key type this server cannot use"),
        "{log}"
    );
}

/// Seconds until the server closes `stream`, waiting at most `limit`.
pub fn closed_after(
    stream: &mut tokio_rustls::rustls::StreamOwned<
        tokio_rustls::rustls::ClientConnection,
        std::net::TcpStream,
    >,
    limit: u64,
) -> Option<f64> {
    use std::io::Read;
    let started = std::time::Instant::now();
    stream
        .sock
        .set_read_timeout(Some(Duration::from_secs(limit)))
        .unwrap();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return Some(started.elapsed().as_secs_f64()),
            Ok(_) => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return None;
            }
            Err(_) => return Some(started.elapsed().as_secs_f64()),
        }
    }
}

#[test]
fn idle_keep_alive_connections_are_closed() {
    use std::io::{Read, Write};
    let mut s = Service::new();
    let (_, owner) = s.owner();
    // One connection completes a request and then keeps quiet; another completes the handshake and sends nothing.
    let mut used = s.tls();
    used.write_all(
        format!("GET /v0/info HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {owner}\r\n\r\n")
            .as_bytes(),
    )
    .unwrap();
    let mut response = Vec::new();
    let mut buf = [0u8; 4096];
    while !response.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = used.read(&mut buf).unwrap();
        response.extend_from_slice(&buf[..n]);
    }
    assert!(response.starts_with(b"HTTP/1.1 200"));
    let mut silent = s.tls();
    while silent.conn.is_handshaking() {
        silent.conn.complete_io(&mut silent.sock).unwrap();
    }
    let started = std::time::Instant::now();
    let silent_closed = closed_after(&mut silent, 40);
    let used_closed = closed_after(&mut used, 40).map(|_| started.elapsed().as_secs_f64());
    eprintln!(
        "silent connection closed after {silent_closed:?} s, idle keep-alive after {used_closed:?} s"
    );
    // hyper's 5 s header read timeout runs while waiting for every request, the first and each kept-alive one, so a quiet connection gives its slot back.
    assert!(
        silent_closed.is_some_and(|t| t < 10.0),
        "a silent connection was not closed"
    );
    assert!(
        used_closed.is_some_and(|t| t < 10.0),
        "an idle keep-alive connection was not closed"
    );
}

#[test]
fn deeply_nested_two_mebibyte_documents_are_refused_without_exhausting_the_stack() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let h = ("Authorization", owner.as_str());
    let limit = 2 * 1024 * 1024;
    let depth = (limit - 16) / 2;
    let arrays = format!("x = {}{}", "[".repeat(depth), "]".repeat(depth));
    let depth = (limit - 16) / 4;
    let tables = format!("x = {}1{}", "{a=".repeat(depth), "}".repeat(depth));
    for document in [arrays, tables] {
        assert!(document.len() <= limit);
        let current = s.request("GET", "/v0/configuration", &[h], None);
        let etag = current.header("ETag").unwrap().to_owned();
        let r = s.request_text(
            "PUT",
            "/v0/configuration",
            &[h, ("If-Match", &etag)],
            Some(("application/toml", &document)),
        );
        assert_eq!(
            (r.status, r.json["code"].as_str()),
            (400, Some("malformed"))
        );
        assert!(s.running(), "the service exited on a nested document");
    }
    // The same on a JSON route, within its 256 KiB body limit.
    let depth = (256 * 1024 - 16) / 2;
    let json = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let r = s.request_text(
        "PUT",
        &format!("/v0/cameras/{CAMERA_A}"),
        &[h, ("If-None-Match", "*")],
        Some(("application/json", &json)),
    );
    assert_eq!(r.status, 400);
    assert!(s.running());
    assert_eq!(s.request("GET", "/v0/info", &[h], None).status, 200);
}

const MISSING: &str = "cccccccc-0000-4000-8000-00000000000c";

/// Every camera route and media path, as (label, answer) pairs, for camera `id`.
pub fn camera_answers(s: &mut Service, auth: &str, id: &str) -> Vec<(String, serde_json::Value)> {
    let h = [("Authorization", auth)];
    let range = "stream=main&start_us=0&end_us=1000000";
    let mut out = vec![];
    for (method, path) in [
        ("GET", format!("/v0/cameras/{id}")),
        ("DELETE", format!("/v0/cameras/{id}")),
        ("GET", format!("/v0/cameras/{id}/effective")),
        ("GET", format!("/v0/cameras/{id}/health")),
        ("GET", format!("/v0/cameras/{id}/coverage?{range}")),
        ("GET", format!("/v0/cameras/{id}/export?{range}")),
    ] {
        let r = s.request(method, &path, &h, None);
        out.push((
            format!("{method} {}", path.replace(id, "{id}")),
            json!([r.status, r.json]),
        ));
    }
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[h[0], ("If-Match", "\"1\"")],
        Some(&camera("Probe")),
    );
    out.push(("PUT /v0/cameras/{id}".into(), json!([r.status, r.json])));
    // Group 5 actions that name a camera, as source and as target.
    let other = "dddddddd-0000-4000-8000-00000000000d";
    let target = |c: &str| json!({"camera_id":c,"version":1});
    for (label, path, body) in [
        (
            "copy from {id}",
            "/v0/settings/copy",
            json!({"source":target(id),"targets":[target(other)],"sections":["recording"]}),
        ),
        (
            "copy to {id}",
            "/v0/settings/copy",
            json!({"source":target(other),"targets":[target(id)],"sections":["recording"]}),
        ),
        (
            "plan {id}",
            "/v0/video-plans",
            json!({"targets":[target(id)],"stream":"main","settings":[{"key":"fps","value":15.0}]}),
        ),
    ] {
        let key = s.key();
        let r = s.request(
            "POST",
            path,
            &[h[0], ("Idempotency-Key", &key)],
            Some(&body),
        );
        out.push((label.into(), json!([r.status, r.json])));
    }
    let lane = |source: serde_json::Value| json!({"lane":1,"camera_id":id,"stream":"main","source":source,"tracks":false,"codecs":["avc","hevc"]});
    let recorded = json!({"kind":"recorded","range":{"start_us":0,"end_us":1_000_000}});
    for (purpose, source) in [("live", json!({"kind":"live"})), ("archive", recorded)] {
        // At the upgrade.
        let instance = s.key();
        let set = json!({"request":1,"lanes":[lane(source.clone())]});
        let upgrade = s
            .try_socket(&media_path(&instance, purpose, &set), auth, "sw.media.v0")
            .err();
        out.push((format!("upgrade {purpose}"), json!(upgrade)));
        // In a Subscribe on an open socket.
        let instance = s.key();
        let mut w = s.socket(
            &media_path(&instance, purpose, &json!({"request":1,"lanes":[]})),
            auth,
            "sw.media.v0",
        );
        timeout(&w, 5);
        assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
        w.send(tungstenite::Message::text(
            json!({"type":"subscribe","request":2,"lanes":[lane(source)]}).to_string(),
        ))
        .unwrap();
        out.push((
            format!("subscribe {purpose}"),
            json!(format!("{:?}", next_text(&mut w))),
        ));
    }
    out
}

pub fn same_answers(s: &mut Service, auth: &str, who: &str, hidden: &str) {
    let hidden_answers = camera_answers(s, auth, hidden);
    let missing = camera_answers(s, auth, MISSING);
    for ((label, a), (_, b)) in hidden_answers.iter().zip(&missing) {
        assert_eq!(
            a, b,
            "{who}: {label} tells a hidden camera from a missing one"
        );
    }
}

#[test]
fn a_camera_restricted_principal_gets_the_same_answer_for_a_hidden_camera_as_for_a_missing_one() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let key = restricted_key(&mut s, &owner);
    let viewer_user = "11111111-0000-4000-8000-0000000000dd";
    let r = s.request(
        "PUT",
        &format!("/v0/users/{viewer_user}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Viewer","role":"viewer","grants":[{"camera_id":CAMERA_A,"live":true,"playback":false}]})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let viewer = device_for(&mut s, &owner, viewer_user);
    // The routes answer for the permitted camera, so a 404 for B is concealment, not a broken route.
    let r = s.request(
        "GET",
        &format!("/v0/cameras/{CAMERA_A}/coverage?stream=main&start_us=0&end_us=1000000"),
        &[("Authorization", &key)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    same_answers(&mut s, &key, "key", CAMERA_B);
    same_answers(&mut s, &viewer, "viewer", CAMERA_B);
    // Reading or applying a plan for the hidden camera answers as a plan that does not exist does.
    let k = s.key();
    let r = s.request(
        "POST",
        "/v0/video-plans",
        &[("Authorization", &owner), ("Idempotency-Key", &k)],
        Some(&json!({"targets":[{"camera_id":CAMERA_B,"version":1}],"stream":"main","settings":[{"key":"fps","value":15.0}]})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let hidden_plan = r.json["id"].as_str().unwrap().to_owned();
    for auth in [&key, &viewer] {
        for plan_answers in [
            |s: &mut Service, auth: &str, plan: &str| {
                let r = s.request(
                    "GET",
                    &format!("/v0/video-plans/{plan}"),
                    &[("Authorization", auth)],
                    None,
                );
                (r.status, r.json)
            },
            |s: &mut Service, auth: &str, plan: &str| {
                let k = s.key();
                let r = s.request(
                    "POST",
                    &format!("/v0/video-plans/{plan}/apply"),
                    &[("Authorization", auth), ("Idempotency-Key", &k)],
                    None,
                );
                (r.status, r.json)
            },
        ] {
            assert_eq!(
                plan_answers(&mut s, auth, &hidden_plan),
                plan_answers(&mut s, auth, MISSING),
                "a plan for a hidden camera answers differently from a missing plan"
            );
        }
    }
    // A live-only grant hides recorded footage of the camera it can watch: coverage, export and archive lanes.
    let live_only = camera_answers(&mut s, &viewer, CAMERA_A);
    let missing = camera_answers(&mut s, &viewer, MISSING);
    for ((label, a), (_, b)) in live_only.iter().zip(&missing) {
        if label.contains("coverage") || label.contains("export") || label.ends_with("archive") {
            assert_eq!(a, b, "viewer: {label} on a live-only camera");
        }
    }
    // The collections and the mirror list only camera A.
    for auth in [&key, &viewer] {
        let h = [("Authorization", auth.as_str())];
        let catalog = s.request("GET", "/v0/catalog", &h, None).json.to_string();
        let snapshot = s.request("GET", "/v0/snapshot", &h, None).json.to_string();
        for text in [catalog, snapshot] {
            assert!(
                text.contains(CAMERA_A) && !text.contains(CAMERA_B),
                "{text}"
            );
        }
    }
}

pub fn principal(s: &Service, auth: &str) -> String {
    let r = s.request("GET", "/v0/session", &[("Authorization", auth)], None);
    r.json["principal_id"].as_str().unwrap().to_owned()
}

/// Read until the socket closes; returns its close code.
pub fn close_code(w: &mut Ws) -> Option<u16> {
    loop {
        match w.read() {
            Ok(tungstenite::Message::Close(frame)) => return frame.map(|c| u16::from(c.code)),
            Ok(_) => continue,
            Err(e) => panic!("socket ended without a close frame: {e}"),
        }
    }
}

#[test]
fn key_grants_follow_the_user_devices_stay_with_their_owner_and_revocation_closes_sockets() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let _ = restricted_key(&mut s, &owner);
    let user = "11111111-0000-4000-8000-0000000000ee";
    let path = format!("/v0/users/{user}");
    let grant = json!([{"camera_id":CAMERA_A,"live":true,"playback":true}]);
    let r = s.request(
        "PUT",
        &path,
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Viewer","role":"viewer","grants":grant})),
    );
    assert_eq!(r.status, 201);
    let idem = s.key();
    let r = s.request(
        "POST",
        "/v0/keys",
        &[("Authorization", &owner), ("Idempotency-Key", &idem)],
        Some(&json!({"user_id":user,"name":"Viewer key","expires_us":null,"grants":grant})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let key = format!("Bearer {}", r.json["token"].as_str().unwrap());
    let coverage = format!("/v0/cameras/{CAMERA_A}/coverage?stream=main&start_us=0&end_us=1000000");
    assert_eq!(
        s.request("GET", &coverage, &[("Authorization", &key)], None)
            .status,
        200
    );
    // The user's grants shrink: the key's own grant is intersected away at once.
    let current = s.request("GET", &path, &[("Authorization", &owner)], None);
    let version = format!("\"{}\"", current.json["version"]);
    let r = s.request(
        "PUT",
        &path,
        &[("Authorization", &owner), ("If-Match", &version)],
        Some(&json!({"name":"Viewer","role":"viewer","grants":[{"camera_id":CAMERA_A,"live":true,"playback":false}]})),
    );
    assert_eq!(r.status, 200);
    assert_eq!(
        s.request("GET", &coverage, &[("Authorization", &key)], None)
            .status,
        404
    );
    let session = s.request("GET", "/v0/session", &[("Authorization", &key)], None);
    assert_eq!(
        session.json["grants"][0]["playback"], false,
        "{}",
        session.json
    );

    // A viewer lists and revokes only its own user's devices.
    let first = device_for(&mut s, &owner, user);
    let second = device_for(&mut s, &owner, user);
    let (first_id, second_id, owner_id) = (
        principal(&s, &first),
        principal(&s, &second),
        principal(&s, &owner),
    );
    let listed = s
        .request("GET", "/v0/devices", &[("Authorization", &first)], None)
        .json
        .to_string();
    assert!(listed.contains(&first_id) && listed.contains(&second_id));
    assert!(
        !listed.contains(&owner_id),
        "a viewer saw another user's device"
    );
    let r = s.request(
        "DELETE",
        &format!("/v0/devices/{owner_id}"),
        &[("Authorization", &first)],
        None,
    );
    assert_eq!(r.status, 404);

    // Revoking a device closes its open event and media sockets.
    let (_, events_path) = events(&s, &second);
    let mut events_socket = s.socket(&events_path, &second, "sw.events.v0");
    let instance = s.key();
    let mut media_socket = s.socket(
        &media_path(&instance, "live", &json!({"request":1,"lanes":[]})),
        &second,
        "sw.media.v0",
    );
    timeout(&events_socket, 5);
    timeout(&media_socket, 5);
    assert_eq!(next_text(&mut media_socket).unwrap()["type"], "accepted");
    let r = s.request(
        "DELETE",
        &format!("/v0/devices/{second_id}"),
        &[("Authorization", &first)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(close_code(&mut events_socket), Some(1008));
    assert_eq!(close_code(&mut media_socket), Some(1008));
    assert_eq!(
        s.request("GET", "/v0/info", &[("Authorization", &second)], None)
            .status,
        401
    );

    // Logging out does the same for the caller's own sockets.
    let (_, events_path) = events(&s, &first);
    let mut events_socket = s.socket(&events_path, &first, "sw.events.v0");
    timeout(&events_socket, 5);
    let idem = s.key();
    let r = s.request(
        "POST",
        "/v0/logout",
        &[("Authorization", &first), ("Idempotency-Key", &idem)],
        None,
    );
    assert_eq!(r.status, 204, "{}", r.json);
    assert_eq!(close_code(&mut events_socket), Some(1008));
}

/// The next catalog change for `id` on an event socket.
pub fn next_catalog_change(w: &mut Ws, id: &str) -> serde_json::Value {
    loop {
        let message = w.read().unwrap();
        let Ok(event) = serde_json::from_str::<serde_json::Value>(message.to_text().unwrap_or(""))
        else {
            continue;
        };
        for change in event["changes"].as_array().into_iter().flatten() {
            let kind = change["kind"]
                .as_str()
                .or(change["entry"]["resource"]["kind"].as_str());
            let target = change["id"].as_str().or(change["entry"]["id"].as_str());
            if kind == Some("catalog") && target == Some(id) {
                return change.clone();
            }
        }
    }
}

#[test]
fn removing_a_camera_removes_it_from_the_catalog_for_live_only_and_playback_viewers() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let _ = restricted_key(&mut s, &owner);
    let mut viewers = vec![];
    for (n, playback) in [(1, false), (2, true)] {
        let user = format!("11111111-0000-4000-8000-0000000001{n:02}");
        let r = s.request(
            "PUT",
            &format!("/v0/users/{user}"),
            &[("Authorization", &owner), ("If-None-Match", "*")],
            Some(&json!({"name":format!("Viewer {n}"),"role":"viewer","grants":[{"camera_id":CAMERA_A,"live":true,"playback":playback}]})),
        );
        assert_eq!(r.status, 201);
        let auth = device_for(&mut s, &owner, &user);
        let (_, path) = events(&s, &auth);
        let w = s.socket(&path, &auth, "sw.events.v0");
        timeout(&w, 5);
        viewers.push(w);
    }
    let key = s.key();
    let r = s.request(
        "POST",
        &format!("/v0/cameras/{CAMERA_A}/remove"),
        &[
            ("Authorization", &owner),
            ("If-Match", "\"1\""),
            ("Idempotency-Key", &key),
        ],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    // A removed camera leaves the catalog for everyone, playback grant or not.
    for viewer in &mut viewers {
        let change = next_catalog_change(viewer, CAMERA_A);
        assert_eq!(change["op"], "remove", "{change}");
    }
}

#[test]
fn staged_successor_pins_are_advertised_without_the_active_key_and_withdrawn_by_an_empty_list() {
    // Standard base64 of 32 bytes each of 1 to 5.
    const PINS: [&str; 5] = [
        "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=",
        "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=",
        "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=",
        "BAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ=",
        "BQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQU=",
    ];
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let h = [("Authorization", owner.as_str())];
    let active = String::from(s.invite.payload.spki_sha256.clone());
    let pin = |n: usize| PINS[n - 1].to_owned();
    let advertised =
        |s: &Service| s.request("GET", "/v0/info", &h, None).json["next_spki_sha256"].clone();
    assert_eq!(advertised(&s), json!([]));
    let staged = s.cli(&["stage-pins", &pin(1), &active, &pin(2)]);
    assert!(
        staged.status.success(),
        "{}",
        String::from_utf8_lossy(&staged.stderr)
    );
    let mut expected = vec![pin(1), pin(2)];
    expected.sort();
    assert_eq!(
        advertised(&s),
        json!(expected),
        "the active key is never a successor"
    );
    // More than four, or a repeat, is refused and the staged set is kept.
    for bad in [
        vec![pin(1), pin(2), pin(3), pin(4), pin(5)],
        vec![pin(1), pin(1)],
    ] {
        let mut args = vec!["stage-pins".to_owned()];
        args.extend(bad);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        assert!(!s.cli(&refs).status.success());
        assert_eq!(advertised(&s), json!(expected));
    }
    // The staging route exists only on the owner's local socket.
    assert_eq!(
        s.request("PUT", "/local/next-pins", &h, Some(&json!([pin(3)])))
            .status,
        404
    );
    assert!(s.cli(&["stage-pins"]).status.success());
    assert_eq!(advertised(&s), json!([]));
}

#[test]
fn media_caps_and_hostile_inputs_are_refused_without_harming_other_sockets() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let empty = json!({"request":1,"lanes":[]});
    // Sixteen archive connections across the installation, four per credential; the seventeenth is refused.
    let mut principals = vec![owner.clone()];
    let user = s
        .request("GET", "/v0/session", &[("Authorization", &owner)], None)
        .json["user_id"]
        .clone();
    for n in 0..4 {
        let idem = s.key();
        let r = s.request(
            "POST",
            "/v0/keys",
            &[("Authorization", &owner), ("Idempotency-Key", &idem)],
            Some(&json!({"user_id":user,"name":format!("Key {n}"),"expires_us":null,"grants":[]})),
        );
        assert_eq!(r.status, 201, "{}", r.json);
        principals.push(format!("Bearer {}", r.json["token"].as_str().unwrap()));
    }
    let mut archive = vec![];
    for auth in &principals[..4] {
        for _ in 0..4 {
            let instance = s.key();
            let mut w = s.socket(
                &media_path(&instance, "archive", &empty),
                auth,
                "sw.media.v0",
            );
            timeout(&w, 5);
            assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
            archive.push(w);
        }
    }
    let instance = s.key();
    assert_eq!(
        s.try_socket(
            &media_path(&instance, "archive", &empty),
            &principals[4],
            "sw.media.v0"
        )
        .err(),
        Some(429)
    );
    // A live connection is a separate pool.
    let instance = s.key();
    let mut live = s.socket(
        &media_path(&instance, "live", &empty),
        &principals[4],
        "sw.media.v0",
    );
    timeout(&live, 5);
    assert_eq!(next_text(&mut live).unwrap()["type"], "accepted");
    drop(archive);

    // Oversized initial set (over 4,096 decoded bytes) and request target (over 16 KiB).
    let big = json!({"request":1,"lanes":[],"pad":"x".repeat(4100)});
    let instance = s.key();
    assert_eq!(
        s.try_socket(&media_path(&instance, "live", &big), &owner, "sw.media.v0")
            .err(),
        Some(413)
    );
    let long = format!(
        "{}&pad={}",
        media_path(&instance, "live", &empty),
        "x".repeat(17_000)
    );
    assert_eq!(s.try_socket(&long, &owner, "sw.media.v0").err(), Some(413));

    // A cookie upgrade needs the configured Origin.
    let cookie = browser(&mut s, &owner);
    let instance = s.key();
    assert_eq!(
        s.try_socket_with(
            &media_path(&instance, "live", &empty),
            &[("cookie", &cookie)],
            "sw.media.v0"
        )
        .err(),
        Some(403)
    );

    // A text frame over 64 KiB closes that socket only.
    let instance = s.key();
    let mut w = s.socket(
        &media_path(&instance, "live", &empty),
        &owner,
        "sw.media.v0",
    );
    timeout(&w, 5);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    let _ = w.send(tungstenite::Message::text("x".repeat(70_000)));
    let ended = loop {
        match w.read() {
            Ok(tungstenite::Message::Close(frame)) => break frame.map(|c| u16::from(c.code)),
            Ok(_) => continue,
            Err(_) => break None,
        }
    };
    assert_eq!(ended, Some(1002));

    // Past the 64-command burst each command gets rate_limited, and continued flooding closes with 1008.
    let instance = s.key();
    let mut w = s.socket(
        &media_path(&instance, "live", &empty),
        &owner,
        "sw.media.v0",
    );
    timeout(&w, 5);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    let mut codes = vec![];
    let closed = loop {
        let request = codes.len() + 2;
        assert!(request < 2000, "never throttled");
        let _ = w.send(tungstenite::Message::text(
            json!({"type":"playback","request":request,"lane":9,"action":{"op":"pause"}})
                .to_string(),
        ));
        match next_text(&mut w) {
            Ok(reply) => codes.push(reply["error"]["code"].as_str().unwrap_or("").to_owned()),
            Err(close) => break close,
        }
    };
    assert!(codes.len() >= 64, "{codes:?}");
    assert!(codes[..64].iter().all(|c| c == "not_found"), "{codes:?}");
    assert!(codes[64..].iter().any(|c| c == "rate_limited"), "{codes:?}");
    assert_eq!(closed.map(|(code, _)| code), Some(1008));
    // The 32-command queue is exercised on its own, inside the command budget, by
    // `playback::thirty_two_commands_may_queue_behind_a_busy_lane_and_the_thirty_third_closes_the_socket`: a burst
    // like the one above trips the budget first.

    // The other connection was untouched throughout.
    live.send(tungstenite::Message::Ping(b"t".to_vec().into()))
        .unwrap();
    assert!(matches!(
        live.read().unwrap(),
        tungstenite::Message::Pong(_)
    ));
    assert!(s.running());
}

#[test]
fn a_media_socket_with_an_empty_set_closes_after_thirty_seconds_even_with_traffic() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let instance = s.key();
    let mut w = s.socket(
        &media_path(&instance, "live", &json!({"request":1,"lanes":[]})),
        &owner,
        "sw.media.v0",
    );
    timeout(&w, 3);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    let started = std::time::Instant::now();
    let mut probe = 0;
    let closed = loop {
        assert!(started.elapsed() < Duration::from_secs(45), "never closed");
        probe += 1;
        // Clock probes keep traffic flowing; they do not keep an empty socket open.
        let _ = w.send(tungstenite::Message::text(
            json!({"type":"clock","id":probe,"client_us":1_700_000_000_000_000u64}).to_string(),
        ));
        match w.read() {
            Ok(tungstenite::Message::Close(frame)) => break frame.map(|c| u16::from(c.code)),
            Ok(_) => std::thread::sleep(Duration::from_secs(2)),
            Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => panic!("{e}"),
        }
    };
    let elapsed = started.elapsed().as_secs_f64();
    assert!((29.0..40.0).contains(&elapsed), "closed after {elapsed} s");
    assert_eq!(closed, Some(1000));
}

pub fn media_record(w: &mut Ws) -> sw_wire::Record {
    loop {
        match w.read().unwrap() {
            tungstenite::Message::Binary(data) => return sw_wire::Record::decode(data).unwrap(),
            tungstenite::Message::Text(t) => panic!("unexpected control message {t}"),
            _ => continue,
        }
    }
}

#[test]
#[ignore = "starts the synthetic RTSP camera simulator"]
fn live_lanes_share_the_socket_start_on_reset_keys_and_a_never_reading_client_is_dropped() {
    let sim = super::api::Simulator::new(1);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    // The simulator's first camera: main is HEVC, sub is AVC.
    recording(&mut s, &sim);
    let catalog = s.request("GET", "/v0/catalog", &[("Authorization", &owner)], None);
    let id = catalog.json["items"][0]["id"].as_str().unwrap().to_owned();
    let lane = |n: u16, stream: &str, codecs: serde_json::Value| json!({"lane":n,"camera_id":id,"stream":stream,"source":{"kind":"live"},"tracks":false,"codecs":codecs});
    let instance = s.key();
    let set = json!({"request":1,"lanes":[lane(1,"main",json!(["avc","hevc"])),lane(2,"sub",json!(["avc"]))]});
    let mut w = s.socket(&media_path(&instance, "live", &set), &owner, "sw.media.v0");
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    // Each lane opens with Timing and a configured reset key in its own codec; after that the lanes take turns.
    let mut started = std::collections::BTreeMap::new();
    let mut order = vec![];
    while order.len() < 60 {
        let record = media_record(&mut w);
        match record.payload {
            sw_wire::Payload::Timing { .. } => {
                assert!(
                    !started.contains_key(&record.lane),
                    "Timing after the first picture"
                );
            }
            sw_wire::Payload::Picture(p) => {
                if let std::collections::btree_map::Entry::Vacant(first) =
                    started.entry(record.lane)
                {
                    assert!(
                        p.key && p.reset && !p.config.is_empty(),
                        "lane {} began without a reset key",
                        record.lane
                    );
                    first.insert(p.codec);
                }
                order.push(record.lane);
            }
            _ => {}
        }
    }
    assert_eq!(started.get(&1), Some(&sw_wire::Codec::Hevc));
    assert_eq!(started.get(&2), Some(&sw_wire::Codec::Avc));
    let tail = &order[order.len() - 30..];
    assert!(
        tail.contains(&1) && tail.contains(&2),
        "one lane starved the other: {order:?}"
    );
    // A codec the client did not offer is refused before any bytes are sent.
    w.send(tungstenite::Message::text(
        json!({"type":"subscribe","request":2,"lanes":[lane(1,"main",json!(["avc","hevc"])),lane(2,"sub",json!(["avc"])),lane(3,"main",json!(["avc"]))]}).to_string(),
    ))
    .unwrap();
    let rejected = loop {
        match w.read().unwrap() {
            tungstenite::Message::Text(t) => {
                break serde_json::from_str::<serde_json::Value>(&t).unwrap();
            }
            _ => continue,
        }
    };
    assert_eq!(
        rejected["error"]["code"], "unsupported_feature",
        "{rejected}"
    );
    drop(w);

    // A client that never reads: once the server's write has been blocked for 3 s the connection is dropped.
    let instance = s.key();
    let set = json!({"request":1,"lanes":[lane(1,"main",json!(["avc","hevc"]))]});
    let mut idle = s.socket(&media_path(&instance, "live", &set), &owner, "sw.media.v0");
    std::thread::sleep(Duration::from_secs(10));
    timeout(&idle, 5);
    let reading = std::time::Instant::now();
    loop {
        match idle.read() {
            Ok(tungstenite::Message::Close(_)) | Err(_) => break,
            Ok(_) => assert!(
                reading.elapsed() < Duration::from_secs(5),
                "a blocked connection was never dropped"
            ),
        }
    }
    // The recorder and other clients are unaffected.
    still_writing(&s);
    let instance = s.key();
    let mut w = s.socket(&media_path(&instance, "live", &set), &owner, "sw.media.v0");
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    assert!(matches!(
        media_record(&mut w).payload,
        sw_wire::Payload::Timing { .. }
    ));
}

#[test]
fn revoking_a_key_cuts_off_its_export_between_fragments() {
    use std::io::{Read, Write};
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let key = restricted_key(&mut s, &owner);
    // Twenty seconds of 64 KiB pictures with a key every ten: about 25 MiB in many fragments.
    let base = seed_frames(&mut s, CAMERA_A, 1, 400, 64 * 1024, 10);
    let path = format!(
        "/v0/cameras/{CAMERA_A}/export?stream=main&start_us={base}&end_us={}",
        base + 400 * 50_000
    );
    let whole = s.request("GET", &path, &[("Authorization", &key)], None);
    assert_eq!(whole.status, 200);
    let length: usize = whole.header("Content-Length").unwrap().parse().unwrap();
    assert_eq!(whole.bytes.len(), length);
    assert!(length > 20 * 1024 * 1024);
    // A slow client reads the start, the key is revoked, and the rest never arrives.
    let mut tls = s.tls();
    tls.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {key}\r\n\r\n")
            .as_bytes(),
    )
    .unwrap();
    let mut received = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    while received.len() < 256 * 1024 {
        let n = tls.read(&mut buf).unwrap();
        assert!(n > 0);
        received.extend_from_slice(&buf[..n]);
    }
    let key_id = principal(&s, &key);
    let r = s.request(
        "DELETE",
        &format!("/v0/keys/{key_id}"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    std::thread::sleep(Duration::from_millis(500));
    tls.sock
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    loop {
        match tls.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => received.extend_from_slice(&buf[..n]),
        }
    }
    let head = received.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    assert!(
        received.len() - head < length,
        "the whole export arrived after the key was revoked"
    );
}

#[test]
fn a_recorded_lane_binds_at_most_seven_days() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    restricted_key(&mut s, &owner);
    let r = s.request(
        "GET",
        "/v0/info",
        &[("Authorization", owner.as_str())],
        None,
    );
    let week = 7 * 86_400_000_000_i64;
    assert_eq!(r.json["limits"]["playback_max_duration_us"], week);
    let end = s
        .request(
            "GET",
            "/v0/info",
            &[("Authorization", owner.as_str())],
            None,
        )
        .json["now_us"]
        .as_i64()
        .unwrap();
    let lane = |n: u16, span: i64| json!({"lane":n,"camera_id":CAMERA_A,"stream":"main","tracks":false,"codecs":["avc","hevc"],"source":{"kind":"recorded","range":{"start_us":end - span,"end_us":end}}});
    // At the upgrade an over-long binding is refused before the socket opens.
    let too_long = json!({"request":1,"lanes":[lane(1, week + 1)]});
    let instance = s.key();
    assert_eq!(
        s.try_socket(
            &media_path(&instance, "archive", &too_long),
            &owner,
            "sw.media.v0"
        )
        .err(),
        Some(422)
    );
    let set = json!({"request":1,"lanes":[lane(1, week)]});
    let instance = s.key();
    let mut w = s.socket(
        &media_path(&instance, "archive", &set),
        &owner,
        "sw.media.v0",
    );
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    // On an open socket an 8-day binding is rejected and the 7-day lane carries on.
    w.send(tungstenite::Message::text(
        json!({"type":"subscribe","request":2,"lanes":[lane(1, week), lane(2, 8 * 86_400_000_000)]})
            .to_string(),
    ))
    .unwrap();
    let reply = next_text(&mut w).unwrap();
    assert_eq!(reply["type"], "rejected", "{reply}");
    assert_eq!(reply["error"]["code"], "invalid_value", "{reply}");
    w.send(tungstenite::Message::text(
        json!({"type":"subscribe","request":3,"lanes":[lane(1, week), lane(2, week)]}).to_string(),
    ))
    .unwrap();
    let reply = next_text(&mut w).unwrap();
    assert_eq!(reply["type"], "accepted", "{reply}");
}
