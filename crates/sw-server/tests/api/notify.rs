//! Notification delivery end to end: a scripted incident through the fake detector (`SW_TEST_ANALYSIS`, as in
//! `analysis.rs`) reaches webhook and ntfy receivers that this test starts on loopback. No outside host is named
//! anywhere here, and every secret the channels hold is checked for in the API's answers, the mirror and the log.
use super::Service;
use super::setup::{Fakecam, credential};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CAMERA: &str = "00000000-0000-4000-8000-0000000000a1";
const LOGIN: &str = "c0000000-0000-4000-8000-0000000000f1";
const HOOK: &str = "00000000-0000-4000-8000-0000000000e1";
const NTFY: &str = "00000000-0000-4000-8000-0000000000e2";
const REFUSING: &str = "00000000-0000-4000-8000-0000000000e3";
const PUSHOVER: &str = "00000000-0000-4000-8000-0000000000e4";
const HOOK_RULE: &str = "00000000-0000-4000-8000-0000000000f1";
const NTFY_RULE: &str = "00000000-0000-4000-8000-0000000000f2";
const REFUSING_RULE: &str = "00000000-0000-4000-8000-0000000000f3";
const SEC: i64 = 1_000_000;

/// Every secret the channels are given: none may appear outside the private settings files.
const SECRETS: [&str; 9] = [
    "secret-path-j10",
    "secret-query-j10",
    "secret-header-j10",
    "secret-signing-j10",
    "secret_topic_j10",
    "tk_secret_token_j10",
    "po_app_secret_n2",
    "po_user_secret_n2",
    "po_device_n2",
];

fn now_us() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64
}

/// One request a receiver got.
#[derive(Clone, Debug)]
pub(super) struct Got {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    /// The body read as JSON, or null when it is not (a picture).
    body: Value,
    raw: Vec<u8>,
}

impl Got {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// An HTTP receiver on `127.0.0.1` at an ephemeral port that answers every request with `status`.
pub(super) struct Receiver {
    port: u16,
    got: Arc<Mutex<Vec<Got>>>,
    /// Connections the client has closed.
    closed: Arc<std::sync::atomic::AtomicUsize>,
}

impl Receiver {
    pub(super) fn start(status: u16) -> Receiver {
        Receiver::slow(status, Duration::ZERO)
    }

    /// A receiver that waits `delay` before each answer.
    fn slow(status: u16, delay: Duration) -> Receiver {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let got: Arc<Mutex<Vec<Got>>> = Arc::default();
        let status = Arc::new(AtomicU16::new(status));
        let record = got.clone();
        let closed: Arc<std::sync::atomic::AtomicUsize> = Arc::default();
        let closing = closed.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let record = record.clone();
                let status = status.clone();
                let closing = closing.clone();
                std::thread::spawn(move || {
                    serve(stream, &record, status.load(Ordering::Relaxed), delay);
                    closing.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        Receiver { port, got, closed }
    }

    pub(super) fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub(super) fn got(&self) -> Vec<Got> {
        self.got.lock().unwrap().clone()
    }

    fn closed(&self) -> usize {
        self.closed.load(Ordering::SeqCst)
    }
}

/// Reads requests from one connection (kept alive by the client) until it closes.
fn serve(stream: TcpStream, record: &Mutex<Vec<Got>>, status: u16, delay: Duration) {
    let mut out = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let method = line.split(' ').next().unwrap_or_default().to_owned();
        let target = line.split(' ').nth(1).unwrap_or_default().to_owned();
        let mut headers = Vec::new();
        loop {
            let mut h = String::new();
            reader.read_line(&mut h).unwrap();
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            let (k, v) = h.split_once(':').unwrap();
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
        let length: usize = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
            .map_or(0, |(_, v)| v.parse().unwrap());
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        record.lock().unwrap().push(Got {
            method,
            target,
            headers,
            body: serde_json::from_slice(&body).unwrap_or(Value::Null),
            raw: body,
        });
        if closed_while_waiting(&mut reader, delay) {
            return;
        }
        write!(out, "HTTP/1.1 {status} Answer\r\ncontent-length: 0\r\n\r\n").unwrap();
    }
}

/// Waits `delay` before answering, watching the connection meanwhile: true when the client closed it.
fn closed_while_waiting(reader: &mut BufReader<TcpStream>, delay: Duration) -> bool {
    let until = Instant::now() + delay;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let stream = reader.get_ref();
        stream
            .set_read_timeout(Some(left.min(Duration::from_millis(100))))
            .unwrap();
        match reader.fill_buf() {
            Ok([]) => return true,
            // The client sent more meanwhile: it is still there.
            Ok(_) => {
                std::thread::sleep(left);
                break;
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return true,
        }
    }
    reader.get_ref().set_read_timeout(None).unwrap();
    false
}

fn wait<T>(seconds: u64, what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn get(s: &Service, owner: &str, path: &str) -> Value {
    let r = s.request("GET", path, &[("Authorization", owner)], None);
    assert_eq!(r.status, 200, "{path}: {}", r.json);
    r.json
}

pub(super) fn create(s: &Service, owner: &str, path: &str, body: &Value) -> crate::api::Reply {
    s.request(
        "PUT",
        path,
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(body),
    )
}

fn assert_no_secret(what: &str, text: &str) {
    for secret in SECRETS {
        assert!(!text.contains(secret), "{what} holds a secret: {text}");
    }
}

/// A server with the analysis hook on, signed in as its owner.
fn analysed() -> (Service, String) {
    let mut s = Service::with_env(&[("SW_TEST_ANALYSIS", "1")]);
    let (_, owner) = s.owner();
    (s, owner)
}

/// Adds `cam` recording incidents with a 2 s pre-roll and 3 s post-roll.
fn add_camera(s: &Service, owner: &str, cam: &Fakecam) {
    credential(s, owner, LOGIN, "fixture", "fixture-secret");
    let stream = |subtype: u8| {
        format!(
            "rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype={subtype}",
            cam.rtsp
        )
    };
    let main = json!([{"key":"mode","value":"incidents"},{"key":"pre_roll_us","value":2*SEC},{"key":"post_roll_us","value":3*SEC}]);
    let r = create(
        s,
        owner,
        &format!("/v0/cameras/{CAMERA}"),
        &json!({"name":"Camera 1","enabled":true,"credential_id":LOGIN,"endpoints":{"main":stream(0),"sub":stream(1)},"settings":{"main":main,"sub":[]}}),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

/// Scripts one walk across the picture from `from_us` to `to_us` for the fake detector.
fn walk(s: &Service, from_us: i64, to_us: i64) {
    let entries = json!([{"from_us":from_us,"to_us":to_us,"from":[0.1,0.4,0.1,0.25],"to":[0.7,0.4,0.1,0.25]}]);
    let part = s.dir.path().join("test-analysis.part");
    std::fs::write(&part, entries.to_string()).unwrap();
    std::fs::rename(part, s.dir.path().join("test-analysis.json")).unwrap();
}

fn rule(channel: &str, cooldown_us: i64) -> Value {
    json!({"name":"Driveway","enabled":true,"channel_ids":[channel],"send_end":true,"cameras":[CAMERA],"classes":[],"zones":[],"kinds":["object"],"cooldown_us":cooldown_us})
}

fn deliveries(s: &Service, owner: &str, rule: &str) -> Vec<Value> {
    get(
        s,
        owner,
        &format!("/v0/notification-deliveries?rule_id={rule}&limit=500"),
    )["items"]
        .as_array()
        .unwrap()
        .clone()
}

/// The incident ids of the webhook notifications a receiver got, in order, with their phase.
fn incidents_sent(r: &Receiver) -> Vec<(String, String)> {
    r.got()
        .iter()
        .filter_map(|g| {
            let id = g.body["id"].as_str()?;
            let (incident, phase) = id.rsplit_once('-')?;
            (phase == "start" || phase == "end").then(|| (incident.to_owned(), phase.to_owned()))
        })
        .collect()
}

#[test]
fn a_scripted_incident_reaches_each_channel_once_at_its_start_and_once_at_its_end() {
    let hook = Receiver::start(200);
    let ntfy = Receiver::start(200);
    let refusing = Receiver::start(401);
    let cam = Fakecam::start(&[]);
    let (mut s, owner) = analysed();
    add_camera(&s, &owner, &cam);

    // Channels: the answers and the mirror say what is set, never what it is.
    let r = create(
        &s,
        &owner,
        &format!("/v0/notification-channels/{HOOK}"),
        &json!({"name":"Hook","type":"webhook","settings":{
            "url":format!("{}/hook/secret-path-j10?token=secret-query-j10", hook.base()),
            "headers":[{"name":"Authorization","value":"Bearer secret-header-j10"}],
            "signing_secret":"secret-signing-j10"}}),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    assert_no_secret("the channel's answer", &r.json.to_string());
    assert!(r.json["value"].get("destination").is_none());
    assert_eq!(r.json["value"]["header_names"], json!(["Authorization"]));
    assert_eq!(r.json["value"]["signing_secret_set"], true);
    let r = create(
        &s,
        &owner,
        &format!("/v0/notification-channels/{NTFY}"),
        &json!({"name":"Phone","type":"ntfy","settings":{
            "server":format!("{}/", ntfy.base()),"topic":"secret_topic_j10","token":"tk_secret_token_j10"}}),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    assert_no_secret("the channel's answer", &r.json.to_string());
    assert_eq!(r.json["value"]["token_set"], true);
    let r = create(
        &s,
        &owner,
        &format!("/v0/notification-channels/{REFUSING}"),
        &json!({"name":"Refusing","type":"webhook","settings":{"url":format!("{}/in", refusing.base())}}),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    assert_no_secret(
        "the channel list",
        &get(&s, &owner, "/v0/notification-channels").to_string(),
    );
    // The settings are in private files.
    let files: Vec<_> = std::fs::read_dir(s.dir.path().join("secrets"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("channel-"))
        .collect();
    assert_eq!(files.len(), 3);
    for f in files {
        assert_eq!(f.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }

    // The channel test: one notification, with the configured header and signature, not queued.
    let key = s.key();
    let r = s.request(
        "POST",
        &format!("/v0/notification-channels/{HOOK}/test"),
        &[("Authorization", &owner), ("Idempotency-Key", &key)],
        Some(&json!({})),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(r.json, json!({"delivered":true,"status":200,"error":null}));
    let test = wait(5, "the test notification", || hook.got().pop());
    assert_eq!(test.target, "/hook/secret-path-j10?token=secret-query-j10");
    assert_eq!(
        test.header("authorization"),
        Some("Bearer secret-header-j10")
    );
    assert!(
        test.header("x-signature-256")
            .unwrap()
            .starts_with("sha256=")
    );
    assert!(test.body["id"].as_str().unwrap().starts_with("test-"));

    // Rules: the webhook's holds back a second incident for two minutes; the others send every one.
    for (id, channel, cooldown) in [
        (HOOK_RULE, HOOK, 120 * SEC),
        (NTFY_RULE, NTFY, 0),
        (REFUSING_RULE, REFUSING, 0),
    ] {
        let r = create(
            &s,
            &owner,
            &format!("/v0/notification-rules/{id}"),
            &rule(channel, cooldown),
        );
        assert_eq!(r.status, 201, "{}", r.json);
    }

    // The first incident.
    let t0 = now_us() + SEC;
    walk(&s, t0, t0 + 6 * SEC);
    let sent = wait(60, "the first incident's start and end", || {
        let sent = incidents_sent(&hook);
        (sent.len() >= 2).then_some(sent)
    });
    let incident = sent[0].0.clone();
    assert_eq!(
        sent,
        [
            (incident.clone(), "start".to_owned()),
            (incident.clone(), "end".to_owned())
        ]
    );
    let start = &hook.got()[1];
    assert_eq!(
        start.body["link"],
        format!("{}/events?incident={incident}", s.origin)
    );
    assert!(start.header("x-signature-256").is_some());
    // The webhook gets the snapshot's details (WebP, 320 wide), not its bytes.
    assert_eq!(start.body["image"]["media_type"], "image/webp");
    assert_eq!(start.body["image"]["width"], 320);
    // ntfy: the snapshot as an attachment PUT to the topic, the title and link in headers, with the access token.
    let phone = wait(20, "the phone's two notifications", || {
        let got = ntfy.got();
        (got.len() >= 2).then_some(got)
    });
    for got in &phone[..2] {
        assert_eq!(got.method, "PUT");
        assert_eq!(got.target, "/secret_topic_j10");
        assert_eq!(got.header("filename"), Some("snapshot.webp"));
        assert!(got.raw.starts_with(b"RIFF"), "a WebP picture");
        assert_eq!(
            got.header("authorization"),
            Some("Bearer tk_secret_token_j10")
        );
        assert_eq!(got.header("click"), start.body["link"].as_str());
        // With no zone names the notification has no body, and ntfy shows its title as the message.
        assert!(got.header("title").is_none());
    }
    assert!(!phone[0].header("message").unwrap().ends_with("ended"));
    assert!(phone[1].header("message").unwrap().ends_with("ended"));

    // A permanent refusal is recorded and not tried again, and the End of a refused Start is not sent.
    let refused = wait(20, "the refusals", || {
        let d = deliveries(&s, &owner, REFUSING_RULE);
        (d.len() == 2 && d.iter().all(|d| d["state"] == "failed")).then_some(d)
    });
    // Newest first: the End, then the Start.
    assert_eq!(refused[1]["phase"], "start");
    assert_eq!(
        (
            refused[1]["attempts"].as_u64(),
            refused[1]["status"].as_u64()
        ),
        (Some(1), Some(401))
    );
    assert_eq!(refused[1]["error"], "status");
    assert_eq!(refused[0]["phase"], "end");
    assert_eq!(refused[0]["attempts"].as_u64(), Some(0));
    assert_eq!(refused[0]["error"], "start_not_delivered");

    // A second incident within the webhook rule's cooldown: the phone gets it, the webhook does not.
    let t1 = now_us() + SEC;
    walk(&s, t1, t1 + 6 * SEC);
    wait(60, "the second incident on the phone", || {
        (ntfy.got().len() >= 4).then_some(())
    });
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(incidents_sent(&hook).len(), 2, "held back by the cooldown");
    assert_eq!(hook.got().len(), 3);
    assert_eq!(ntfy.got().len(), 4);
    assert_eq!(
        refusing.got().len(),
        2,
        "each refused Start was sent once, and no End"
    );
    for d in deliveries(&s, &owner, HOOK_RULE)
        .iter()
        .chain(&deliveries(&s, &owner, NTFY_RULE))
    {
        assert_eq!(
            (
                d["state"].as_str(),
                d["attempts"].as_u64(),
                d["picture"].as_str()
            ),
            (Some("delivered"), Some(1), Some("sent"))
        );
    }
    assert_eq!(deliveries(&s, &owner, NTFY_RULE).len(), 4);

    // No secret anywhere a person or client reads: the deliveries, the mirror, the log.
    assert_no_secret(
        "the deliveries",
        &get(&s, &owner, "/v0/notification-deliveries?limit=500").to_string(),
    );
    assert_no_secret(
        "the mirror",
        &get(&s, &owner, "/v0/snapshot?limit=200").to_string(),
    );
    s.restart(true);
    assert_no_secret("the server log", &s.log());
}

#[test]
fn rules_and_channels_are_checked_when_written_and_a_bad_origin_stops_the_start() {
    let hook = Receiver::start(200);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let channel = format!("/v0/notification-channels/{HOOK}");
    // A webhook address with a user and password in it is refused, without repeating it.
    let r = create(
        &s,
        &owner,
        &channel,
        &json!({"name":"Hook","type":"webhook","settings":{"url":format!("http://user:secret-path-j10@127.0.0.1:{}/in", hook.port)}}),
    );
    assert_eq!(r.status, 422, "{}", r.json);
    assert_no_secret("the refusal", &r.json.to_string());
    // Settings of the other type are refused.
    let r = create(
        &s,
        &owner,
        &channel,
        &json!({"name":"Hook","type":"webhook","settings":{"url":format!("{}/in", hook.base()),"topic":"secret_topic_j10"}}),
    );
    assert_eq!(r.status, 422, "{}", r.json);
    assert_no_secret("the refusal", &r.json.to_string());
    let r = create(
        &s,
        &owner,
        &channel,
        &json!({"name":"Hook","type":"webhook","settings":{"url":format!("{}/in", hook.base())}}),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    // A rule naming a channel that does not exist is refused.
    let r = create(
        &s,
        &owner,
        &format!("/v0/notification-rules/{HOOK_RULE}"),
        &json!({"name":"Any","enabled":true,"channel_ids":[NTFY],"cameras":[],"classes":[],"zones":[],"kinds":[],"cooldown_us":0}),
    );
    assert_eq!(r.status, 422, "{}", r.json);
    let body = json!({"name":"Any","enabled":true,"channel_ids":[HOOK],"cameras":[],"classes":[],"zones":[],"kinds":[],"cooldown_us":0});
    let rule = format!("/v0/notification-rules/{HOOK_RULE}");
    assert_eq!(create(&s, &owner, &rule, &body).status, 201);
    // A rule ID is unique: creating it again is refused.
    let r = create(&s, &owner, &rule, &body);
    assert_eq!(r.status, 412, "{}", r.json);
    // A channel a rule uses cannot be removed.
    let tag = s
        .request("GET", &channel, &[("Authorization", &owner)], None)
        .header("ETag")
        .unwrap()
        .to_owned();
    let r = s.request(
        "DELETE",
        &channel,
        &[("Authorization", &owner), ("If-Match", &tag)],
        None,
    );
    assert_eq!(r.status, 409, "{}", r.json);
    assert_eq!(r.json["code"], "in_use", "{}", r.json);
    // The test of a channel that does not exist is not found.
    let key = s.key();
    let r = s.request(
        "POST",
        &format!("/v0/notification-channels/{NTFY}/test"),
        &[("Authorization", &owner), ("Idempotency-Key", &key)],
        Some(&json!({})),
    );
    assert_eq!(r.status, 404, "{}", r.json);
    assert!(hook.got().is_empty());

    // The links' base address is the server's origin: one with a password or a path stops the start.
    s.stop();
    for origin in [
        "https://user:secret-path-j10@127.0.0.1:9443",
        "https://127.0.0.1:9443/prefix",
    ] {
        let binary = std::path::Path::new(env!("CARGO_BIN_EXE_spywake"));
        crate::api::require_hooks(binary);
        let out = std::process::Command::new(binary)
            .arg("--data-dir")
            .arg(s.dir.path())
            .args(["run", "--listen", "127.0.0.1:0", "--origin", origin])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(!out.status.success(), "{origin} was accepted");
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(said.to_lowercase().contains("origin"), "{said}");
        assert_no_secret("the start's error", &said);
    }
}

#[test]
fn a_setting_the_sender_would_refuse_is_refused_when_written() {
    let hook = Receiver::start(200);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let cases = [
        (
            HOOK,
            json!({"name":"Hook","type":"webhook","settings":{"url":format!("{}/in", hook.base()),"headers":[{"name":"X-Key","value":"secret-header-j10\tmore"}]}}),
        ),
        (
            NTFY,
            json!({"name":"Phone","type":"ntfy","settings":{"server":hook.base(),"topic":"alerts","token":"tk_secret_token_j10\tmore"}}),
        ),
        (
            PUSHOVER,
            json!({"name":"Pushover","type":"pushover","settings":{"application_token":"po_app_secret_n2\tmore","user_key":"po_user_secret_n2","device":"po_device_n2"}}),
        ),
    ];
    for (id, body) in cases {
        let path = format!("/v0/notification-channels/{id}");
        let r = create(&s, &owner, &path, &body);
        assert_eq!(r.status, 422, "{id}: {}", r.json);
        assert_eq!(r.json["code"], "invalid_value", "{id}: {}", r.json);
        assert_no_secret("the refusal", &r.json.to_string());
        let r = s.request("GET", &path, &[("Authorization", &owner)], None);
        assert_eq!(r.status, 404, "{id} was stored: {}", r.json);
    }
    assert!(hook.got().is_empty());
}

#[test]
fn a_channel_read_back_shows_nothing_of_its_receiver() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    for (id, body) in [
        (
            HOOK,
            json!({"name":"Hook","type":"webhook","settings":{"url":"https://private-label-j10.example.test:8443/in"}}),
        ),
        (
            NTFY,
            json!({"name":"Phone","type":"ntfy","settings":{"server":"https://ntfy-private-j10.example.test/prefix-j10?q=query-j10","topic":"t"}}),
        ),
        (
            PUSHOVER,
            json!({"name":"Pushover","type":"pushover","settings":{"application_token":"po_app_secret_n2","user_key":"po_user_secret_n2","device":"po_device_n2","priority":-2}}),
        ),
    ] {
        let r = create(
            &s,
            &owner,
            &format!("/v0/notification-channels/{id}"),
            &body,
        );
        assert_eq!(r.status, 201, "{}", r.json);
        for shown in [
            r.json.to_string(),
            get(&s, &owner, &format!("/v0/notification-channels/{id}")).to_string(),
            get(&s, &owner, "/v0/snapshot?limit=200").to_string(),
        ] {
            for private in [
                "private-label-j10",
                "ntfy-private-j10",
                "prefix-j10",
                "query-j10",
                "8443",
                "https",
                "po_app_secret_n2",
                "po_user_secret_n2",
                "po_device_n2",
            ] {
                assert!(!shown.contains(private), "{private} in {shown}");
            }
        }
    }
}

#[test]
fn a_channel_test_keeps_its_outcome_for_a_replay_even_when_the_client_left() {
    use std::io::Write as _;
    let hook = Receiver::slow(200, Duration::from_secs(2));
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let channel = format!("/v0/notification-channels/{HOOK}");
    let r = create(
        &s,
        &owner,
        &channel,
        &json!({"name":"Hook","type":"webhook","settings":{"url":format!("{}/in", hook.base())}}),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let test = format!("{channel}/test");
    // A client that sends the test and goes away before the answer.
    let key = s.key();
    let mut tls = s.tls();
    let body = "{}";
    write!(
        tls,
        "POST /v0/notification-channels/{HOOK}/test HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {owner}\r\nIdempotency-Key: {key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    tls.flush().unwrap();
    wait(5, "the receiver to get the test", || {
        (!hook.got().is_empty()).then_some(())
    });
    drop(tls);
    // The same key later answers the outcome the server kept, without sending again.
    let replay = wait(10, "the kept outcome", || {
        let r = s.request(
            "POST",
            &test,
            &[("Authorization", &owner), ("Idempotency-Key", &key)],
            Some(&json!({})),
        );
        (r.status != 409).then_some(r)
    });
    assert_eq!(replay.status, 200, "{}", replay.json);
    assert_eq!(replay.json["delivered"], true);
    assert_eq!(hook.got().len(), 1);
    // A finished test replays after its channel is gone.
    let tag = s
        .request("GET", &channel, &[("Authorization", &owner)], None)
        .header("ETag")
        .unwrap()
        .to_owned();
    let r = s.request(
        "DELETE",
        &channel,
        &[("Authorization", &owner), ("If-Match", &tag)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let r = s.request(
        "POST",
        &test,
        &[("Authorization", &owner), ("Idempotency-Key", &key)],
        Some(&json!({})),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(r.json["delivered"], true);
    assert_eq!(hook.got().len(), 1);
}

/// A channel test that never tried to send (its settings file could not be read) answers as before,
/// and releases its key: once the file is back, the same key sends the test.
#[test]
fn a_channel_test_that_could_not_load_its_settings_frees_its_key() {
    let hook = Receiver::start(200);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let channel = format!("/v0/notification-channels/{HOOK}");
    let r = create(
        &s,
        &owner,
        &channel,
        &json!({"name":"Hook","type":"webhook","settings":{"url":format!("{}/in", hook.base())}}),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let secrets = s.dir.path().join("secrets");
    let settings: Vec<_> = std::fs::read_dir(&secrets)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("channel-"))
        })
        .collect();
    assert_eq!(settings.len(), 1, "{settings:?}");
    let away = s.dir.path().join("channel-settings-away");
    std::fs::rename(&settings[0], &away).unwrap();
    let test = format!("{channel}/test");
    let key = s.key();
    let send = |s: &Service| {
        s.request(
            "POST",
            &test,
            &[("Authorization", &owner), ("Idempotency-Key", &key)],
            Some(&json!({})),
        )
    };
    let r = send(&s);
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(
        (&r.json["delivered"], &r.json["error"]),
        (&json!(false), &json!("channel_invalid")),
        "{}",
        r.json
    );
    assert!(hook.got().is_empty());
    std::fs::rename(&away, &settings[0]).unwrap();
    let r = send(&s);
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(r.json["delivered"], true, "{}", r.json);
    assert_eq!(hook.got().len(), 1);
}

/// The receiver accepts the test, then saving its outcome fails for a while. The server keeps
/// trying to save the known outcome and never sends again; once storage recovers, a replay answers that outcome.
#[test]
fn a_channel_test_outcome_that_could_not_be_saved_is_saved_later_without_a_second_send() {
    use std::io::Write as _;
    let hook = Receiver::start(200);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let channel = format!("/v0/notification-channels/{HOOK}");
    let r = create(
        &s,
        &owner,
        &channel,
        &json!({"name":"Hook","type":"webhook","settings":{"url":format!("{}/in", hook.base())}}),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let blocker = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    blocker.busy_timeout(Duration::from_secs(5)).unwrap();
    blocker
        .execute_batch(
            "CREATE TRIGGER block_outcomes BEFORE INSERT ON control_outcomes BEGIN SELECT RAISE(ABORT,'blocked'); END;",
        )
        .unwrap();
    let key = s.key();
    let mut tls = s.tls();
    let body = "{}";
    write!(
        tls,
        "POST /v0/notification-channels/{HOOK}/test HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {owner}\r\nIdempotency-Key: {key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    tls.flush().unwrap();
    wait(5, "the receiver to get the test", || {
        (!hook.got().is_empty()).then_some(())
    });
    std::thread::sleep(Duration::from_secs(1));
    drop(tls);
    blocker
        .execute_batch("DROP TRIGGER block_outcomes;")
        .unwrap();
    let test = format!("{channel}/test");
    let replay = wait(15, "the saved outcome", || {
        let r = s.request(
            "POST",
            &test,
            &[("Authorization", &owner), ("Idempotency-Key", &key)],
            Some(&json!({})),
        );
        (r.status != 409).then_some(r)
    });
    assert_eq!(replay.status, 200, "{}", replay.json);
    assert_eq!(replay.json["delivered"], true);
    assert_eq!(hook.got().len(), 1, "sent once");
}

/// Through the API: a channel removed while its delivery waits 10 s to retry. Its sender goes at
/// once, so the receiver sees the kept-alive connection closed within seconds, not after the retry and a minute idle.
#[test]
fn a_channel_removed_during_a_retry_wait_closes_its_connection_at_once() {
    let hook = Receiver::start(503);
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    add_camera(&s, &owner, &cam);
    let channel = format!("/v0/notification-channels/{HOOK}");
    let r = create(
        &s,
        &owner,
        &channel,
        &json!({"name":"Hook","type":"webhook","settings":{"url":format!("{}/in", hook.base())}}),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let rule_path = format!("/v0/notification-rules/{HOOK_RULE}");
    let r = create(&s, &owner, &rule_path, &rule(HOOK, 0));
    assert_eq!(r.status, 201, "{}", r.json);
    let t0 = now_us() + SEC;
    walk(&s, t0, t0 + 6 * SEC);
    // The first attempt's outcome is saved, so the delivery waits for its retry.
    wait(60, "the retry to be saved", || {
        deliveries(&s, &owner, HOOK_RULE).first().and_then(|d| {
            (d["state"] == "pending" && d["attempts"] == 1 && d["next_attempt_us"].is_i64())
                .then_some(())
        })
    });
    assert_eq!(incidents_sent(&hook).len(), 1);
    assert_eq!(
        hook.closed(),
        0,
        "the connection is kept alive for the retry"
    );
    for path in [&rule_path, &channel] {
        let tag = s
            .request("GET", path, &[("Authorization", &owner)], None)
            .header("ETag")
            .unwrap()
            .to_owned();
        let r = s.request(
            "DELETE",
            path,
            &[("Authorization", &owner), ("If-Match", &tag)],
            None,
        );
        assert_eq!(r.status, 200, "{}", r.json);
    }
    let removed = Instant::now();
    wait(5, "the connection to close", || {
        (hook.closed() > 0).then_some(())
    });
    assert!(removed.elapsed() < Duration::from_secs(5));
    assert_eq!(incidents_sent(&hook).len(), 1, "nothing more is sent");
}

/// Through the API: the channel is removed while the receiver holds its request. The request is
/// dropped at once, so the receiver sees the connection closed within seconds (not at the 30 s send timeout), and
/// nothing is sent again.
#[test]
fn a_channel_removed_during_a_request_drops_it_and_sends_nothing_more() {
    let hook = Receiver::slow(200, Duration::from_secs(60));
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    add_camera(&s, &owner, &cam);
    let channel = format!("/v0/notification-channels/{HOOK}");
    let r = create(
        &s,
        &owner,
        &channel,
        &json!({"name":"Hook","type":"webhook","settings":{"url":format!("{}/in", hook.base())}}),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let rule_path = format!("/v0/notification-rules/{HOOK_RULE}");
    let r = create(&s, &owner, &rule_path, &rule(HOOK, 0));
    assert_eq!(r.status, 201, "{}", r.json);
    let t0 = now_us() + SEC;
    walk(&s, t0, t0 + 6 * SEC);
    wait(60, "the request", || {
        (!incidents_sent(&hook).is_empty()).then_some(())
    });
    assert_eq!(hook.closed(), 0, "the request is held");
    for path in [&rule_path, &channel] {
        let tag = s
            .request("GET", path, &[("Authorization", &owner)], None)
            .header("ETag")
            .unwrap()
            .to_owned();
        let r = s.request(
            "DELETE",
            path,
            &[("Authorization", &owner), ("If-Match", &tag)],
            None,
        );
        assert_eq!(r.status, 200, "{}", r.json);
    }
    let removed = Instant::now();
    wait(5, "the connection to close", || {
        (hook.closed() > 0).then_some(())
    });
    assert!(removed.elapsed() < Duration::from_secs(5));
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(incidents_sent(&hook).len(), 1, "nothing is sent again");
}

/// A Hidden camera's incident sends its start and end notices as an active camera's does.
#[test]
fn a_hidden_cameras_incident_sends_its_start_and_end_notices() {
    let hook = Receiver::start(200);
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    add_camera(&s, &owner, &cam);
    let r = create(
        &s,
        &owner,
        &format!("/v0/notification-channels/{HOOK}"),
        &json!({"name":"Hook","type":"webhook","settings":{"url":format!("{}/in", hook.base())}}),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let r = create(
        &s,
        &owner,
        &format!("/v0/notification-rules/{HOOK_RULE}"),
        &rule(HOOK, 0),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    assert_eq!(
        super::states::set_state(&s, &owner, CAMERA, "hidden").status,
        200
    );
    let t0 = now_us() + SEC;
    walk(&s, t0, t0 + 4 * SEC);
    let sent = wait(60, "the incident's start and end notices", || {
        let sent = incidents_sent(&hook);
        (sent.len() >= 2).then_some(sent)
    });
    assert_eq!(sent[0].1, "start");
    assert_eq!(sent[1], (sent[0].0.clone(), "end".to_owned()));
}

/// An incident open when its camera is disabled ends after the change and its end notice
/// goes out as usual.
#[test]
fn an_incident_open_when_its_camera_is_disabled_ends_and_sends_its_end_notice() {
    let hook = Receiver::start(200);
    let cam = Fakecam::start(&[]);
    let (s, owner) = analysed();
    add_camera(&s, &owner, &cam);
    let r = create(
        &s,
        &owner,
        &format!("/v0/notification-channels/{HOOK}"),
        &json!({"name":"Hook","type":"webhook","settings":{"url":format!("{}/in", hook.base())}}),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let r = create(
        &s,
        &owner,
        &format!("/v0/notification-rules/{HOOK_RULE}"),
        &rule(HOOK, 0),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    // A walk that would last two minutes: the incident is open when the camera is disabled.
    let t0 = now_us() + SEC;
    walk(&s, t0, t0 + 120 * SEC);
    let started = wait(60, "the incident's start notice", || {
        incidents_sent(&hook).first().cloned()
    });
    assert_eq!(started.1, "start");
    assert_eq!(
        super::states::set_state(&s, &owner, CAMERA, "disabled").status,
        200
    );
    let sent = wait(60, "the incident's end notice", || {
        let sent = incidents_sent(&hook);
        (sent.len() >= 2).then_some(sent)
    });
    assert_eq!(
        sent,
        [started.clone(), (started.0.clone(), "end".to_owned())]
    );
    // Nothing more for it: the camera has no video and no analysis.
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(incidents_sent(&hook).len(), 2);
}

#[test]
fn apple_registration_http_exposes_readiness_and_keeps_the_token_private() {
    use base64::{Engine, engine::general_purpose::STANDARD};

    let mut service = Service::new();
    let (_, owner) = service.owner();
    let path = "/v0/apple-push/development";
    let token = "aa55aa55".repeat(8);
    let mut public = [0; 32];
    public[0] = 9;
    let body = json!({
        "topic":"com.spywake.app",
        "token":token,
        "key_id":HOOK,
        "public_key":STANDARD.encode(public),
    });
    let put = || service.request("PUT", path, &[("Authorization", &owner)], Some(&body));
    let first = put();
    assert_eq!(first.status, 200, "{}", first.json);
    assert_eq!(first.header("Cache-Control"), Some("no-store"));
    assert_eq!(first.json["relay_ready"], false);
    assert_eq!(first.json["sender_recovered"], false);
    assert!(!first.json.to_string().contains(&token));
    assert_eq!(put().json, first.json);
    let delete = service.request("DELETE", path, &[("Authorization", &owner)], None);
    assert_eq!(delete.status, 204);
    let replaced = put();
    assert_eq!(replaced.json["sender_key"], first.json["sender_key"]);
    assert_ne!(replaced.json["generation"], first.json["generation"]);
}
