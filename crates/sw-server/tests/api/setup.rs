//! Group 5: camera setup routes. Camera work only ever talks to tools/fakecam on loopback.
use super::api::{Reply, Service};
use super::review1::camera;
use serde_json::json;
use std::path::Path;

const CREDENTIAL: &str = "c0000000-0000-4000-8000-000000000001";
const FIRST_SECRET: &str = "synthetic-first-Qx7#secret";
const SECOND_SECRET: &str = "synthetic-second-Zp4!secret";

/// Every file under `dir` whose bytes contain `needle`, by name, skipping the private secret files themselves.
fn files_containing(dir: &Path, needle: &[u8]) -> Vec<String> {
    let mut found = vec![];
    for entry in walk(dir) {
        if entry.components().any(|c| c.as_os_str() == "secrets") {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&entry)
            && bytes.windows(needle.len()).any(|w| w == needle)
        {
            found.push(entry.display().to_string());
        }
    }
    found
}
fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}
fn secret_files(s: &Service) -> Vec<String> {
    walk(&s.dir.path().join("secrets"))
        .iter()
        .map(|p| std::fs::read_to_string(p).unwrap())
        .collect()
}

#[test]
fn a_credential_secret_is_written_only_and_appears_in_no_response_journal_or_log() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let h = ("Authorization", owner.as_str());
    let path = format!("/v0/credentials/{CREDENTIAL}");
    let mut replies: Vec<Reply> = vec![];
    let mut send = |s: &Service,
                    method: &str,
                    p: &str,
                    extra: &[(&str, &str)],
                    body: Option<serde_json::Value>| {
        let mut headers = vec![];
        if !extra.iter().any(|(k, _)| *k == "Authorization") {
            headers.push(h);
        }
        headers.extend_from_slice(extra);
        let r = s.request(method, p, &headers, body.as_ref());
        let status = r.status;
        let json = r.json.clone();
        replies.push(r);
        (status, json)
    };
    let create = ("If-None-Match", "*");
    // A create needs a password.
    let (status, json) = send(
        &s,
        "PUT",
        &path,
        &[create],
        Some(json!({"name":"Yard","username":"viewer"})),
    );
    assert_eq!(
        (status, json["code"].as_str()),
        (422, Some("invalid_value"))
    );
    let (status, json) = send(
        &s,
        "PUT",
        &path,
        &[create],
        Some(json!({"name":"Yard","username":"viewer","password":null})),
    );
    assert_eq!(
        (status, json["code"].as_str()),
        (422, Some("invalid_value"))
    );
    let long = "x".repeat(1025);
    let (status, _) = send(
        &s,
        "PUT",
        &path,
        &[create],
        Some(json!({"name":"Yard","username":"viewer","password":long})),
    );
    assert_eq!(status, 422);
    assert!(
        secret_files(&s).is_empty(),
        "a refused write leaves no secret file"
    );
    // An unknown field is refused like every other write.
    let (status, _) = send(
        &s,
        "PUT",
        &path,
        &[create],
        Some(json!({"name":"Yard","username":"viewer","password":FIRST_SECRET,"secret":"x"})),
    );
    assert_eq!(status, 400);
    let (status, json) = send(
        &s,
        "PUT",
        &path,
        &[create],
        Some(json!({"name":"Yard","username":"viewer","password":FIRST_SECRET})),
    );
    assert_eq!(status, 201, "{json}");
    assert_eq!(json["value"], json!({"name":"Yard","username":"viewer"}));
    assert_eq!(
        secret_files(&s),
        vec![json!(["viewer", FIRST_SECRET]).to_string()]
    );
    let (status, json) = send(&s, "GET", &path, &[], None);
    assert_eq!(
        (status, &json["value"]),
        (200, &json!({"name":"Yard","username":"viewer"}))
    );
    let (status, json) = send(&s, "GET", "/v0/credentials", &[], None);
    assert_eq!(status, 200);
    assert_eq!(json["items"][0]["id"], CREDENTIAL);
    // A second create is a conflict, and its password is not kept.
    let (status, _) = send(
        &s,
        "PUT",
        &path,
        &[create],
        Some(json!({"name":"Yard","username":"viewer","password":SECOND_SECRET})),
    );
    assert_eq!(status, 412);
    assert_eq!(secret_files(&s).len(), 1);
    // An edit that keeps the password but renames the account rewrites the file from the stored password.
    let (status, json) = send(
        &s,
        "PUT",
        &path,
        &[("If-Match", "\"1\"")],
        Some(json!({"name":"Yard gate","username":"operator"})),
    );
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        secret_files(&s),
        vec![json!(["operator", FIRST_SECRET]).to_string()]
    );
    // Null keeps it too; a stale edit changes nothing.
    let (status, _) = send(
        &s,
        "PUT",
        &path,
        &[("If-Match", "\"2\"")],
        Some(json!({"name":"Yard gate","username":"operator","password":null})),
    );
    assert_eq!(status, 200);
    let (status, _) = send(
        &s,
        "PUT",
        &path,
        &[("If-Match", "\"2\"")],
        Some(json!({"name":"Stale","username":"stale","password":SECOND_SECRET})),
    );
    assert_eq!(status, 412);
    assert_eq!(
        secret_files(&s),
        vec![json!(["operator", FIRST_SECRET]).to_string()]
    );
    let (status, _) = send(
        &s,
        "PUT",
        &path,
        &[("If-Match", "\"3\"")],
        Some(json!({"name":"Yard gate","username":"operator","password":SECOND_SECRET})),
    );
    assert_eq!(status, 200);
    assert_eq!(
        secret_files(&s),
        vec![json!(["operator", SECOND_SECRET]).to_string()]
    );
    // A camera that refers to it keeps it; the mirror, the backup and the snapshot carry only the metadata.
    let cam = "c0000000-0000-4000-8000-0000000000ca";
    let mut value = camera("Yard");
    value["credential_id"] = json!(CREDENTIAL);
    let (status, json) = send(
        &s,
        "PUT",
        &format!("/v0/cameras/{cam}"),
        &[create],
        Some(value),
    );
    assert_eq!(status, 201, "{json}");
    // The plan routes log in with it (the simulator refuses it) and never return it.
    let device = Fakecam::start(&[]);
    let mut value = json["value"].clone();
    // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
    value.as_object_mut().unwrap().remove("state");
    value["management"] = json!({"url":format!("http://127.0.0.1:{}/onvif/device_service", device.http),"driver":"dahua"});
    value["endpoints"]["main"] = json!(format!(
        "rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype=0",
        device.rtsp
    ));
    // Disabled, so ingest does not log in first and suspend the login before the plan's own attempt.
    value["enabled"] = json!(false);
    let (status, json) = send(
        &s,
        "PUT",
        &format!("/v0/cameras/{cam}"),
        &[("If-Match", "\"1\"")],
        Some(value),
    );
    assert_eq!(status, 200, "{json}");
    let key = s.key();
    let (status, json) = send(
        &s,
        "POST",
        "/v0/video-plans",
        &[("Idempotency-Key", &key)],
        Some(
            json!({"targets":[{"camera_id":cam,"version":2}],"stream":"main","settings":[{"key":"fps","value":12.0}]}),
        ),
    );
    assert_eq!(status, 201, "{json}");
    assert_eq!(
        json["value"]["outcomes"][0]["warnings"],
        json!(["login_refused"]),
        "{json}"
    );
    assert!(
        !device.logins().is_empty(),
        "the plan never used the secret"
    );
    let plan = format!("/v0/video-plans/{}", json["id"].as_str().unwrap());
    let key = s.key();
    let (status, json) = send(
        &s,
        "POST",
        &format!("{plan}/apply"),
        &[("Idempotency-Key", &key)],
        None,
    );
    // Its only target failed the preview, so there is nothing to apply; the answer is searched like every other.
    assert_eq!(
        (status, json["code"].as_str()),
        (409, Some("conflict")),
        "{json}"
    );
    let (status, _) = send(&s, "GET", &plan, &[], None);
    assert_eq!(status, 200);
    let (status, json) = send(&s, "DELETE", &path, &[("If-Match", "\"4\"")], None);
    assert_eq!((status, json["code"].as_str()), (409, Some("in_use")));
    for p in [
        "/v0/snapshot",
        "/v0/configuration",
        "/v0/credentials",
        "/v0/session",
        "/v0/info",
    ] {
        let (status, _) = send(&s, "GET", p, &[], None);
        assert_eq!(status, 200, "{p}");
    }
    let (status, _) = send(
        &s,
        "POST",
        &format!("/v0/cameras/{cam}/remove"),
        &[
            ("If-Match", "\"2\""),
            ("Idempotency-Key", &uuid::Uuid::new_v4().to_string()),
        ],
        None,
    );
    assert_eq!(status, 200);
    let (status, json) = send(&s, "DELETE", &path, &[("If-Match", "\"4\"")], None);
    assert_eq!(status, 200, "{json}");
    assert!(
        secret_files(&s).is_empty(),
        "deleting the credential removes its file"
    );
    // A principal that is not an admin cannot read or write credential metadata at all.
    let viewer = super::review1::restricted_key(&mut s, &owner);
    let v = ("Authorization", viewer.as_str());
    for (method, p, body) in [
        ("GET", "/v0/credentials".to_owned(), None),
        ("GET", path.clone(), None),
        (
            "PUT",
            path.clone(),
            Some(json!({"name":"Yard","username":"viewer","password":FIRST_SECRET})),
        ),
        ("DELETE", path.clone(), None),
        (
            "POST",
            "/v0/video-plans".to_owned(),
            Some(
                json!({"targets":[{"camera_id":cam,"version":2}],"stream":"main","settings":[{"key":"fps","value":12.0}]}),
            ),
        ),
        ("GET", plan.clone(), None),
        ("POST", format!("{plan}/apply"), None),
    ] {
        let (status, json) = send(&s, method, &p, &[v, create], body);
        assert_eq!(
            (status, json["code"].as_str()),
            (403, Some("forbidden")),
            "{method} {p}"
        );
    }
    assert!(
        secret_files(&s).is_empty(),
        "a refused write leaves no secret file"
    );
    // The search: every response, the database and its journal files, and the log.
    for secret in [FIRST_SECRET, SECOND_SECRET] {
        for r in &replies {
            let text = String::from_utf8_lossy(&r.bytes);
            assert!(
                !text.contains(secret),
                "a response carried the secret: {text}"
            );
            assert!(r.headers.iter().all(|(_, v)| !v.contains(secret)));
        }
        assert!(!s.log().contains(secret), "the log carried the secret");
        assert_eq!(
            files_containing(s.dir.path(), secret.as_bytes()),
            Vec::<String>::new()
        );
    }
    let db = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    let journal: Vec<String> = db
        .prepare("SELECT changes FROM control_journal")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(
        journal.iter().any(|j| j.contains("operator")),
        "the journal recorded the metadata"
    );
    assert!(
        journal
            .iter()
            .all(|j| !j.contains(FIRST_SECRET) && !j.contains(SECOND_SECRET))
    );
}

const SOURCE: &str = "c0000000-0000-4000-8000-0000000000a1";
const FIRST: &str = "c0000000-0000-4000-8000-0000000000b1";
const SECOND: &str = "c0000000-0000-4000-8000-0000000000b2";

/// One profile's overrides as a map from key to value.
fn leaves(
    camera: &serde_json::Value,
    profile: &str,
) -> std::collections::BTreeMap<String, serde_json::Value> {
    camera["value"]["settings"][profile]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["key"].as_str().unwrap().to_owned(), l["value"].clone()))
        .collect()
}

#[test]
fn settings_copy_writes_the_sources_effective_sections_to_every_target_or_to_none() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let h = ("Authorization", owner.as_str());
    let put = |s: &Service, id: &str, settings: serde_json::Value| {
        let mut value = camera(id);
        value["settings"] = settings;
        let r = s.request(
            "PUT",
            &format!("/v0/cameras/{id}"),
            &[h, ("If-None-Match", "*")],
            Some(&value),
        );
        assert_eq!(r.status, 201, "{}", r.json);
    };
    put(
        &s,
        SOURCE,
        json!({"main":[{"key":"mode","value":"incidents"},{"key":"pre_roll_us","value":2_000_000},{"key":"fps","value":15.0}],"sub":[{"key":"max_age_us","value":86_400_000_000u64}]}),
    );
    put(
        &s,
        FIRST,
        json!({"main":[{"key":"mode","value":"off"},{"key":"quality","value":3}],"sub":[]}),
    );
    put(
        &s,
        SECOND,
        json!({"main":[],"sub":[{"key":"max_bytes","value":1000}]}),
    );
    let effective = s
        .request(
            "GET",
            &format!("/v0/cameras/{SOURCE}/effective"),
            &[h],
            None,
        )
        .json;
    let value_of = |profile: &str, key: &str| {
        effective["values"][profile]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["setting"]["key"] == key)
            .unwrap()["setting"]["value"]
            .clone()
    };
    let copy = |targets: serde_json::Value, sections: serde_json::Value| json!({"source":{"camera_id":SOURCE,"version":1},"targets":targets,"sections":sections});
    let both = json!([{"camera_id":FIRST,"version":1},{"camera_id":SECOND,"version":1}]);
    let request = copy(both.clone(), json!(["recording", "retention"]));
    let post = |s: &mut Service, key: Option<String>, body: &serde_json::Value| {
        let key = key.unwrap_or_else(|| s.key());
        (
            s.request(
                "POST",
                "/v0/settings/copy",
                &[h, ("Idempotency-Key", &key)],
                Some(body),
            ),
            key,
        )
    };
    // Refusals before anything is written: no key, invalid requests and a stale target.
    assert_eq!(
        s.request("POST", "/v0/settings/copy", &[h], Some(&request))
            .status,
        428
    );
    for bad in [
        copy(json!([]), json!(["recording"])),
        copy(both.clone(), json!([])),
        copy(
            json!([{"camera_id":FIRST,"version":1},{"camera_id":FIRST,"version":1}]),
            json!(["recording"]),
        ),
        copy(
            json!([{"camera_id":SOURCE,"version":1}]),
            json!(["recording"]),
        ),
        copy(both.clone(), json!(["recording", "recording"])),
    ] {
        let (r, _) = post(&mut s, None, &bad);
        assert_eq!(
            (r.status, r.json["code"].as_str()),
            (422, Some("invalid_value")),
            "{bad}"
        );
    }
    let (r, _) = post(
        &mut s,
        None,
        &json!({"source":{"camera_id":SOURCE,"version":1},"targets":both,"sections":["recording"],"extra":1}),
    );
    assert_eq!(r.status, 400);
    let stale = copy(
        json!([{"camera_id":FIRST,"version":1},{"camera_id":SECOND,"version":9}]),
        json!(["recording"]),
    );
    let (r, _) = post(&mut s, None, &stale);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (412, Some("stale_version"))
    );
    let first = s
        .request("GET", &format!("/v0/cameras/{FIRST}"), &[h], None)
        .json;
    assert_eq!(
        first["version"], 1,
        "a stale sibling leaves every target unchanged"
    );
    // The copy itself.
    let (r, key) = post(&mut s, None, &request);
    assert_eq!(r.status, 200, "{}", r.json);
    let items = r.json.as_array().unwrap().clone();
    assert_eq!(items.len(), 2);
    for (item, id) in items.iter().zip([FIRST, SECOND]) {
        assert_eq!(
            (item["id"].as_str(), &item["version"]),
            (Some(id), &json!(2))
        );
        for profile in ["main", "sub"] {
            let l = leaves(item, profile);
            for k in [
                "mode",
                "pre_roll_us",
                "post_roll_us",
                "max_age_us",
                "max_bytes",
                "location_id",
            ] {
                assert_eq!(l.get(k), Some(&value_of(profile, k)), "{id} {profile} {k}");
            }
            assert!(!l.contains_key("fps"), "the video section was not selected");
        }
    }
    assert_eq!(
        leaves(&items[0], "main")["quality"],
        json!(3),
        "unselected overrides stay"
    );
    assert_eq!(leaves(&items[0], "main")["mode"], json!("incidents"));
    assert_eq!(
        leaves(&items[1], "sub")["max_age_us"],
        json!(86_400_000_000u64)
    );
    // A replay returns the original items and writes nothing; the same key with another body is refused.
    let (again, _) = post(&mut s, Some(key.clone()), &request);
    assert_eq!((again.status, &again.json), (200, &r.json));
    let first = s
        .request("GET", &format!("/v0/cameras/{FIRST}"), &[h], None)
        .json;
    assert_eq!(first["version"], 2);
    let (other, _) = post(&mut s, Some(key), &copy(both, json!(["video"])));
    assert_eq!(
        (other.status, other.json["code"].as_str()),
        (409, Some("idempotency_mismatch"))
    );
    // Video copies the desired camera settings, including the source's explicit frame rate.
    let (r, _) = post(
        &mut s,
        None,
        &copy(json!([{"camera_id":FIRST,"version":2}]), json!(["video"])),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(leaves(&r.json[0], "main")["fps"], json!(15.0));
    assert_eq!(
        leaves(&r.json[0], "main")["quality"],
        value_of("main", "quality")
    );
}

/// tools/fakecam on ephemeral loopback ports, with its own audit of every request it receives.
pub struct Fakecam {
    child: std::process::Child,
    audit: tempfile::TempDir,
    pub http: u16,
    pub ws: u16,
    pub rtsp: u16,
}
impl Fakecam {
    pub fn start(args: &[&str]) -> Self {
        Self::start_with_login(args, "fixture", "fixture-secret")
    }
    pub fn start_with_login(args: &[&str], user: &str, password: &str) -> Self {
        use std::io::BufRead;
        let audit = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tools/fakecam/camera.py"
            ))
            .args(args)
            .env("FAKECAM_AUDIT", audit.path().join("events"))
            .env("FAKECAM_USERNAME", user)
            .env("FAKECAM_PASSWORD", password)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let ports: std::collections::BTreeMap<String, u16> = serde_json::from_str(&line).unwrap();
        Self {
            child,
            audit,
            http: ports["http"],
            ws: ports["ws"],
            rtsp: ports["rtsp"],
        }
    }
    /// Management requests that carried a login, by operation and scheme. RTSP sessions, which the recorder opens once
    /// a camera exists, are left out.
    /// The simulator's audit file.
    pub fn events(&self) -> std::path::PathBuf {
        self.audit.path().join("events")
    }
    pub fn logins(&self) -> Vec<String> {
        std::fs::read_to_string(self.audit.path().join("events"))
            .unwrap_or_default()
            .lines()
            .filter(|l| {
                !l.starts_with("rtsp")
                    && !l.starts_with("caps-")
                    && !l.starts_with("write-")
                    && !l.starts_with("widget-")
                    && !l.ends_with("-anonymous")
            })
            .map(str::to_owned)
            .collect()
    }
}
impl Drop for Fakecam {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A service whose discovery reaches only this fakecam.
fn discovering(cam: &Fakecam) -> Service {
    let ws = format!("127.0.0.1:{}", cam.ws);
    Service::with_env(&[
        ("SW_TEST_DISCOVERY_WS", &ws),
        ("SW_TEST_DISCOVERY_MS", "500"),
    ])
}

/// An add of one candidate with the owner's approval of the simulator's RTSP port, which is never 554.
fn approved(cam: &Fakecam, candidate: &str, credential: serde_json::Value) -> serde_json::Value {
    json!({
        "candidates": [candidate],
        "credential_id": credential,
        "rtsp_ports": [{"candidate_id": candidate, "port": cam.rtsp}],
    })
}

pub fn credential(s: &Service, owner: &str, id: &str, username: &str, password: &str) {
    let r = s.request(
        "PUT",
        &format!("/v0/credentials/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&json!({"name":username,"username":username,"password":password})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

/// Start a discovery and poll it until it finishes. Returns its ID and final state.
fn discover(s: &mut Service, owner: &str) -> (String, serde_json::Value) {
    let key = s.key();
    let r = s.request(
        "POST",
        "/v0/discoveries",
        &[("Authorization", owner), ("Idempotency-Key", &key)],
        Some(&json!({"methods":["onvif"]})),
    );
    assert_eq!(r.status, 202, "{}", r.json);
    let id = r.json["id"].as_str().unwrap().to_owned();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let r = s.request(
            "GET",
            &format!("/v0/discoveries/{id}"),
            &[("Authorization", owner)],
            None,
        );
        assert_eq!(r.status, 200, "{}", r.json);
        if r.json["value"]["state"] == "complete" || r.json["value"]["state"] == "failed" {
            return (id, r.json["value"].clone());
        }
        assert!(
            std::time::Instant::now() < deadline,
            "discovery did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn add(s: &mut Service, owner: &str, job: &str, body: serde_json::Value) -> Reply {
    let key = s.key();
    s.request(
        "POST",
        &format!("/v0/discoveries/{job}/add"),
        &[("Authorization", owner), ("Idempotency-Key", &key)],
        Some(&body),
    )
}

const WRONG: &str = "c0000000-0000-4000-8000-0000000000e1";
const RIGHT: &str = "c0000000-0000-4000-8000-0000000000e2";

#[test]
fn discovery_sends_no_login_and_add_tries_saved_pairs_once_each_at_the_selected_address() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, WRONG, "fixture", "not-the-password");
    // Refusals before any work: no key, an empty or repeated method list, an unknown job.
    let r = s.request(
        "POST",
        "/v0/discoveries",
        &[("Authorization", &owner)],
        Some(&json!({"methods":["onvif"]})),
    );
    assert_eq!(r.status, 428);
    for methods in [json!([]), json!(["onvif", "onvif"])] {
        let key = s.key();
        let r = s.request(
            "POST",
            "/v0/discoveries",
            &[("Authorization", owner.as_str()), ("Idempotency-Key", &key)],
            Some(&json!({"methods":methods})),
        );
        assert_eq!(
            (r.status, r.json["code"].as_str()),
            (422, Some("invalid_value"))
        );
    }
    let r = s.request(
        "GET",
        "/v0/discoveries/c0000000-0000-4000-8000-0000000000ff",
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(r.status, 404);
    // An add before the scan completes is a conflict; nothing is tried.
    let key = s.key();
    let started = s.request(
        "POST",
        "/v0/discoveries",
        &[("Authorization", owner.as_str()), ("Idempotency-Key", &key)],
        Some(&json!({"methods":["onvif"]})),
    );
    assert_eq!(started.status, 202);
    let early = started.json["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &early,
        json!({"candidates":["c0000000-0000-4000-8000-0000000000ff"],"credential_id":null}),
    );
    assert_eq!((r.status, r.json["code"].as_str()), (409, Some("conflict")));
    // A replay of the start returns the same job.
    let again = s.request(
        "POST",
        "/v0/discoveries",
        &[("Authorization", owner.as_str()), ("Idempotency-Key", &key)],
        Some(&json!({"methods":["onvif"]})),
    );
    assert_eq!(
        (again.status, again.json["id"].as_str()),
        (202, Some(early.as_str()))
    );
    let (job, found) = discover(&mut s, &owner);
    assert_eq!(found["state"], "complete");
    let candidates = found["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1, "{found}");
    let c = &candidates[0];
    assert_eq!(
        (c["address"].as_str(), &c["methods"]),
        (Some("127.0.0.1"), &json!(["onvif"]))
    );
    let management = format!("http://127.0.0.1:{}/onvif/device_service", cam.http);
    assert_eq!(c["management"]["url"], management);
    let candidate = c["id"].as_str().unwrap().to_owned();
    assert!(
        cam.logins().is_empty(),
        "discovery sent a login: {:?}",
        cam.logins()
    );
    // Unknown selections and references are refused before any login.
    let r = add(
        &mut s,
        &owner,
        &job,
        json!({"candidates":["c0000000-0000-4000-8000-0000000000ff"],"credential_id":null}),
    );
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (422, Some("invalid_value"))
    );
    let r = add(
        &mut s,
        &owner,
        &job,
        json!({"candidates":[candidate],"credential_id":"c0000000-0000-4000-8000-0000000000ee"}),
    );
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (422, Some("invalid_value"))
    );
    let r = add(
        &mut s,
        &owner,
        &job,
        json!({"candidates":[candidate, candidate],"credential_id":null}),
    );
    assert_eq!(r.status, 422);
    assert!(cam.logins().is_empty());
    // The only saved pair is wrong: one login, refused, counted.
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(null)),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(
        (
            r.json[0]["camera_id"].is_null(),
            r.json[0]["error"]["code"].as_str()
        ),
        (true, Some("forbidden")),
        "{}",
        r.json
    );
    let refused = cam.logins();
    assert_eq!(refused.len(), 1, "one refused login: {refused:?}");
    assert!(
        refused.iter().all(|l| l.ends_with("-digest")),
        "{refused:?}"
    );
    // The refused pair is never sent to this device again, pinned or not.
    for pin in [json!(WRONG), json!(null)] {
        let r = add(&mut s, &owner, &job, approved(&cam, &candidate, json!(pin)));
        assert_eq!(r.json[0]["error"]["code"], "forbidden", "{}", r.json);
    }
    assert_eq!(cam.logins(), refused, "a refused pair was sent again");
    // With the right pair saved, the next add uses it and creates the camera.
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let key = s.key();
    let body = approved(&cam, &candidate, json!(null));
    let path = format!("/v0/discoveries/{job}/add");
    let r = s.request(
        "POST",
        &path,
        &[("Authorization", owner.as_str()), ("Idempotency-Key", &key)],
        Some(&body),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let camera = r.json[0]["camera_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{}", r.json))
        .to_owned();
    let used = cam.logins();
    assert!(
        used.len() > refused.len() && used.iter().all(|l| l.ends_with("-digest")),
        "{used:?}"
    );
    let item = s
        .request(
            "GET",
            &format!("/v0/cameras/{camera}"),
            &[("Authorization", &owner)],
            None,
        )
        .json;
    assert_eq!(item["value"]["credential_id"], RIGHT);
    assert_eq!(
        item["value"]["management"]["url"]
            .as_str()
            .map(|u| u.starts_with(&format!("http://127.0.0.1:{}/", cam.http))),
        Some(true),
        "{item}"
    );
    assert!(
        item["value"]["endpoints"]["main"]
            .as_str()
            .unwrap()
            .starts_with(&format!("rtsp://127.0.0.1:{}/", cam.rtsp)),
        "{item}"
    );
    // A replay returns the receipt; a repeated selection returns the same camera without a login.
    let replay = s.request(
        "POST",
        &path,
        &[("Authorization", owner.as_str()), ("Idempotency-Key", &key)],
        Some(&body),
    );
    assert_eq!((replay.status, &replay.json), (200, &r.json));
    let before = cam.logins();
    let r = add(&mut s, &owner, &job, body.clone());
    assert_eq!(r.json[0]["camera_id"], camera.as_str());
    assert_eq!(cam.logins(), before, "an existing camera needs no login");
    // Results expire after five minutes.
    super::review1::set_clock(&s, "360000000".into());
    let r = s.request(
        "GET",
        &format!("/v0/discoveries/{job}"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!((r.status, r.json["code"].as_str()), (410, Some("expired")));
    let r = add(&mut s, &owner, &job, body);
    assert_eq!(r.status, 410);
    assert!(!s.log().contains("fixture-secret") && !s.log().contains("not-the-password"));
}

#[test]
fn a_camera_that_offers_only_basic_gets_no_login() {
    let cam = Fakecam::start(&["--http-auth", "basic"]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(null)),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(
        r.json[0]["error"]["code"], "unsupported_feature",
        "{}",
        r.json
    );
    // A sentence a person can read, not the bare code.
    assert_eq!(r.json[0]["error"]["reason"], "basic_only", "{}", r.json);
    assert_eq!(
        r.json[0]["error"]["message"],
        "This camera only accepts a password sent in a form anyone on the network can read, so the server didn't send it.",
        "{}",
        r.json
    );
    assert!(
        cam.logins().iter().all(|l| !l.ends_with("-basic")),
        "{:?}",
        cam.logins()
    );
}

/// Every fakecam request for an operation, whatever its scheme.
pub fn requests(cam: &Fakecam, op: &str) -> usize {
    std::fs::read_to_string(cam.audit.path().join("events"))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with(&format!("{op}-")))
        .count()
}

#[test]
fn a_refusal_or_lockout_from_the_media_service_is_recorded_against_the_pair() {
    // The device service answers without a login, so connecting proves nothing; only the media service asks.
    let cam = Fakecam::start(&["--onvif-only", "--anonymous-device"]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, WRONG, "fixture", "not-the-password");
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let body = approved(&cam, &candidate, json!(null));
    let r = add(&mut s, &owner, &job, body.clone());
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(r.json[0]["error"]["code"], "forbidden", "{}", r.json);
    assert_eq!(cam.logins(), ["GetProfiles-digest"], "{:?}", cam.logins());
    // The refusal was recorded against the pair: a second add sends it nowhere, pinned or not.
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    for pinned in [json!(null), json!(WRONG)] {
        let r = add(
            &mut s,
            &owner,
            &job,
            approved(&cam, &candidate, json!(pinned)),
        );
        assert_eq!(r.json[0]["error"]["code"], "forbidden", "{}", r.json);
    }
    assert_eq!(cam.logins(), ["GetProfiles-digest"], "{:?}", cam.logins());

    // A lockout answer from the media service stops every later attempt at that device.
    let locked = Fakecam::start(&["--onvif-only", "--anonymous-device", "--lock-after", "0"]);
    let mut s = discovering(&locked);
    let (_, owner) = s.owner();
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&locked, &candidate, json!(null)),
    );
    assert_eq!(r.json[0]["error"]["code"], "forbidden", "{}", r.json);
    let asked = requests(&locked, "GetProfiles");
    assert!(asked >= 1);
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&locked, &candidate, json!(null)),
    );
    assert_eq!(r.json[0]["error"]["code"], "forbidden", "{}", r.json);
    assert_eq!(requests(&locked, "GetProfiles"), asked);
    assert!(
        locked.logins().iter().all(|l| !l.starts_with("GetDevice")),
        "{:?}",
        locked.logins()
    );
}

/// Add the fakecam's only candidate with a pinned pair, or with every saved pair when `pinned` is null.
fn add_candidate(s: &mut Service, owner: &str, cam: &Fakecam, pinned: serde_json::Value) -> Reply {
    let (job, found) = discover(s, owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    add(s, owner, &job, approved(cam, &candidate, pinned))
}

/// The stored value of the camera an add created.
fn created(s: &Service, owner: &str, r: &Reply) -> serde_json::Value {
    let camera = r.json[0]["camera_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{}", r.json));
    s.request(
        "GET",
        &format!("/v0/cameras/{camera}"),
        &[("Authorization", owner)],
        None,
    )
    .json["value"]
        .clone()
}

#[test]
fn a_device_that_never_asks_for_a_login_has_the_pair_proven_on_the_stream_it_will_record() {
    // Device and media services answer without a login; RTSP asks for digest.
    let cam = Fakecam::start(&["--onvif-only", "--anonymous-onvif"]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let r = add_candidate(&mut s, &owner, &cam, json!(null));
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(created(&s, &owner, &r)["credential_id"], RIGHT);
    // No management request carried the pair; the stream did.
    assert!(cam.logins().is_empty(), "{:?}", cam.logins());
    let events = std::fs::read_to_string(cam.events()).unwrap();
    assert!(events.lines().any(|l| l == "rtsp-PLAY-digest"), "{events}");
}

#[test]
fn a_device_that_never_asks_records_a_stream_refusal_and_the_next_add_tries_the_next_pair() {
    let cam = Fakecam::start(&["--onvif-only", "--anonymous-onvif"]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, WRONG, "fixture", "not-the-password");
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    // Before the fix the device's anonymous answers counted as acceptance and the camera was created with WRONG.
    let r = add_candidate(&mut s, &owner, &cam, json!(WRONG));
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(r.json[0]["error"]["code"], "forbidden", "{}", r.json);
    assert!(cam.logins().is_empty(), "{:?}", cam.logins());
    let refused = |cam: &Fakecam| {
        std::fs::read_to_string(cam.events())
            .unwrap()
            .lines()
            .filter(|l| l.starts_with("rtsp-") && l.ends_with("-digest"))
            .count()
    };
    assert_eq!(refused(&cam), 1);
    // The refusal is recorded against WRONG: pinned again, nothing is sent.
    let r = add_candidate(&mut s, &owner, &cam, json!(WRONG));
    assert_eq!(r.json[0]["error"]["code"], "forbidden", "{}", r.json);
    assert_eq!(refused(&cam), 1);
    // Unpinned, WRONG is skipped and RIGHT is proven on the stream.
    let r = add_candidate(&mut s, &owner, &cam, json!(null));
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(created(&s, &owner, &r)["credential_id"], RIGHT);
}

/// The camera vault's catalog as stored: per-pair success ranks and per-device refusals and lockouts.
fn vault_catalog(s: &Service) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(s.dir.path().join("camera-vault/catalog.json")).unwrap())
        .unwrap()
}

#[test]
fn a_stream_that_accepts_the_pair_and_then_refuses_or_locks_it_creates_no_camera() {
    for (fault, locked) in [("refuse-setup", false), ("lock-setup", true)] {
        // DESCRIBE accepts the pair, which proves it; SETUP then refuses it or locks the account.
        let cam = Fakecam::start(&["--onvif-only", "--anonymous-onvif", "--fault", fault]);
        let mut s = discovering(&cam);
        let (_, owner) = s.owner();
        credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
        let r = add_candidate(&mut s, &owner, &cam, json!(null));
        assert_eq!(r.status, 200, "{}", r.json);
        assert_eq!(
            r.json[0]["error"]["code"], "forbidden",
            "{fault}: {}",
            r.json
        );
        assert!(cameras(&s, &owner).is_empty(), "{fault}");
        let catalog = vault_catalog(&s);
        assert_eq!(
            catalog["entries"][RIGHT]["success"], 0,
            "{fault}: {catalog}"
        );
        let states = catalog["states"].as_object().unwrap();
        assert_eq!(states.len(), 1, "{fault}: {catalog}");
        let state = states.values().next().unwrap();
        if locked {
            assert_eq!(state["locked"], true, "{fault}: {catalog}");
        } else {
            assert_eq!(
                state["refused"].as_array().map(Vec::len),
                Some(1),
                "{fault}: {catalog}"
            );
        }
        // Recorded: the next add sends the pair nowhere.
        let sent = |cam: &Fakecam| {
            std::fs::read_to_string(cam.events())
                .unwrap()
                .lines()
                .filter(|l| l.starts_with("rtsp-") && l.ends_with("-digest"))
                .count()
        };
        let before = sent(&cam);
        let r = add_candidate(&mut s, &owner, &cam, json!(null));
        assert_eq!(
            r.json[0]["error"]["code"], "forbidden",
            "{fault}: {}",
            r.json
        );
        assert_eq!(sent(&cam), before, "{fault}");
        assert!(cameras(&s, &owner).is_empty(), "{fault}");
    }
}

#[test]
fn a_device_and_stream_that_never_ask_for_a_login_make_a_camera_with_no_credential() {
    let cam = Fakecam::start(&["--onvif-only", "--anonymous-onvif", "--rtsp-auth", "none"]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let r = add_candidate(&mut s, &owner, &cam, json!(null));
    assert_eq!(r.status, 200, "{}", r.json);
    assert!(
        created(&s, &owner, &r)["credential_id"].is_null(),
        "{}",
        r.json
    );
    let events = std::fs::read_to_string(cam.events()).unwrap();
    assert!(
        events
            .lines()
            .all(|l| !l.ends_with("-digest") && !l.ends_with("-basic")),
        "{events}"
    );
    assert!(
        events.lines().any(|l| l == "rtsp-PLAY-anonymous"),
        "{events}"
    );
}

/// Send an add on a raw connection and hang up before the answer, as a client that goes away does.
fn add_and_hang_up(s: &Service, owner: &str, job: &str, key: &str, body: &serde_json::Value) {
    use std::io::Write;
    let body = body.to_string();
    let mut tls = s.tls();
    write!(
        tls,
        "POST /v0/discoveries/{job}/add HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {owner}\r\nIdempotency-Key: {key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    tls.flush().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    tls.conn.send_close_notify();
    let _ = tls.flush();
    let _ = tls.sock.shutdown(std::net::Shutdown::Both);
}

pub fn cameras(s: &Service, owner: &str) -> Vec<serde_json::Value> {
    s.request("GET", "/v0/cameras", &[("Authorization", owner)], None)
        .json["items"]
        .as_array()
        .unwrap()
        .clone()
}

/// A service with a wrong and a right saved pair, in the order the vault tries them: the wrong one is refused and
/// the vault's pause before the next makes each add take a couple of seconds.
fn slow_add(cam: &Fakecam, env: &[(&str, &str)]) -> (Service, String, String, serde_json::Value) {
    let ws = format!("127.0.0.1:{}", cam.ws);
    let mut all = vec![
        ("SW_TEST_DISCOVERY_WS", ws.as_str()),
        ("SW_TEST_DISCOVERY_MS", "500"),
    ];
    all.extend_from_slice(env);
    let mut s = Service::with_env(&all);
    let (_, owner) = s.owner();
    credential(&s, &owner, WRONG, "fixture", "not-the-password");
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let body = approved(cam, &candidate, json!(null));
    (s, owner, job, body)
}

#[test]
fn an_add_whose_client_goes_away_still_stores_its_outcome_and_wakes_the_sockets() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner, job, body) = slow_add(&cam, &[]);
    let (_, path) = super::review1::events(&s, &owner);
    let mut w = s.socket(&path, &owner, "sw.events.v0");
    super::review1::timeout(&w, 1);
    let key = s.key();
    add_and_hang_up(&s, &owner, &job, &key, &body);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while cameras(&s, &owner).is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the add never finished"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let created = cameras(&s, &owner)[0]["id"].as_str().unwrap().to_owned();
    // The event socket hears of the camera without anything else happening.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match w.read() {
            Ok(m) if m.is_text() && m.to_text().unwrap().contains(&created) => break,
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(e) => panic!("events socket failed: {e}"),
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the event socket was not woken for the new camera"
        );
    }
    // Wait for the stored outcome, then replay it: the same camera, no further login.
    std::thread::sleep(std::time::Duration::from_millis(300));
    let sent = cam.logins();
    let r = s.request(
        "POST",
        &format!("/v0/discoveries/{job}/add"),
        &[("Authorization", owner.as_str()), ("Idempotency-Key", &key)],
        Some(&body),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(r.json[0]["camera_id"], created.as_str(), "{}", r.json);
    assert_eq!(cam.logins(), sent);
    assert_eq!(cameras(&s, &owner).len(), 1);
    let _ = &mut s;
}

#[test]
fn an_add_dropped_right_after_its_reservation_still_runs_and_a_retry_gets_its_outcome() {
    // The server pauses between committing the reservation and starting the worker; the client hangs up inside that
    // pause, so the request is dropped there.
    let cam = Fakecam::start(&[]);
    let (mut s, owner, job, body) = slow_add(&cam, &[("SW_TEST_ADD_RESERVED_MS", "1500")]);
    let key = s.key();
    add_and_hang_up(&s, &owner, &job, &key, &body);
    let started = std::time::Instant::now();
    let r = s.request(
        "POST",
        &format!("/v0/discoveries/{job}/add"),
        &[("Authorization", owner.as_str()), ("Idempotency-Key", &key)],
        Some(&body),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(cameras(&s, &owner).len(), 1);
    assert_eq!(r.json[0]["camera_id"], cameras(&s, &owner)[0]["id"]);
}

#[test]
fn an_add_whose_worker_panics_releases_its_key_and_a_retry_runs_the_add() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner, job, body) = slow_add(&cam, &[]);
    let key = s.key();
    let post = |s: &Service| {
        s.request(
            "POST",
            &format!("/v0/discoveries/{job}/add"),
            &[("Authorization", owner.as_str()), ("Idempotency-Key", &key)],
            Some(&body),
        )
    };
    let fixture = s.dir.path().join("fixture-add-panic");
    std::fs::write(&fixture, []).unwrap();
    // The worker dies: the request is told so, and the same key is not left stuck behind a dead add.
    for _ in 0..2 {
        let r = post(&s);
        assert_eq!(r.status, 503, "{}", r.json);
        assert_eq!(r.json["code"], "unavailable", "{}", r.json);
    }
    assert!(cameras(&s, &owner).is_empty());
    std::fs::remove_file(&fixture).unwrap();
    let r = post(&s);
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(cameras(&s, &owner).len(), 1);
}

/// The writer fails a finished add's settle twice, then takes it. The outcome is kept, and the same key replays it
/// with no further login and no second camera.
#[test]
fn an_add_whose_settle_fails_twice_keeps_its_outcome_and_its_key_replays_it() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner, job, body) = slow_add(&cam, &[]);
    let post = |s: &Service, key: &str| {
        s.request(
            "POST",
            &format!("/v0/discoveries/{job}/add"),
            &[("Authorization", owner.as_str()), ("Idempotency-Key", key)],
            Some(&body),
        )
    };
    let failing = s.dir.path().join("fixture-settle-fail");
    std::fs::write(&failing, "2").unwrap();
    let key = s.key();
    let r = post(&s, &key);
    assert_eq!(r.status, 200, "{}", r.json);
    assert!(r.json[0]["camera_id"].is_string(), "{}", r.json);
    assert!(!failing.exists(), "the settle was not tried twice");
    let logins = cam.logins();
    let replay = post(&s, &key);
    assert_eq!((replay.status, &replay.json), (200, &r.json));
    assert_eq!(cam.logins(), logins, "the replay logged in again");
    assert_eq!(cameras(&s, &owner).len(), 1);
}

/// An add that stops before doing anything (the camera vault can't be opened) releases its key although the
/// writer fails the release twice, so once the vault opens the same key adds the camera.
#[test]
fn an_add_that_stops_early_releases_its_key_after_its_release_fails_twice() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner, job, body) = slow_add(&cam, &[]);
    let post = |s: &Service, key: &str| {
        s.request(
            "POST",
            &format!("/v0/discoveries/{job}/add"),
            &[("Authorization", owner.as_str()), ("Idempotency-Key", key)],
            Some(&body),
        )
    };
    let vault = s.dir.path().join("camera-vault");
    std::fs::write(&vault, b"not a directory").unwrap();
    let failing = s.dir.path().join("fixture-settle-fail");
    std::fs::write(&failing, "2").unwrap();
    let key = s.key();
    let r = post(&s, &key);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (503, Some("unavailable")),
        "{}",
        r.json
    );
    assert!(cam.logins().is_empty(), "{:?}", cam.logins());
    assert!(!failing.exists(), "the release was not tried twice");
    std::fs::remove_file(&vault).unwrap();
    let retry = post(&s, &key);
    assert_eq!(retry.status, 200, "{}", retry.json);
    assert_eq!(cameras(&s, &owner).len(), 1);
}

/// A service whose only saved pair is the simulator's right one, a finished discovery and an add of its candidate.
fn one_pair_add(cam: &Fakecam) -> (Service, String, String, serde_json::Value) {
    let mut s = discovering(cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let body = approved(cam, &candidate, json!(null));
    (s, owner, job, body)
}

/// An add whose worker panics after the camera got a login keeps its key, with no outcome. The
/// request is told the add failed, and a repeat with the key answers 409 and sends the camera nothing.
#[test]
fn an_add_that_panics_after_a_login_keeps_its_key_and_a_repeat_sends_nothing() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner, job, body) = one_pair_add(&cam);
    let post = |s: &Service, key: &str| {
        s.request(
            "POST",
            &format!("/v0/discoveries/{job}/add"),
            &[("Authorization", owner.as_str()), ("Idempotency-Key", key)],
            Some(&body),
        )
    };
    std::fs::write(s.dir.path().join("fixture-add-panic-after-login"), []).unwrap();
    let key = s.key();
    let r = post(&s, &key);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (503, Some("unavailable")),
        "{}",
        r.json
    );
    let logins = cam.logins();
    assert!(
        !logins.is_empty(),
        "the camera got no login before the panic"
    );
    let repeat = post(&s, &key);
    assert_eq!(
        (repeat.status, repeat.json["code"].as_str()),
        (409, Some("conflict")),
        "{}",
        repeat.json
    );
    assert_eq!(cam.logins(), logins, "the repeat sent the camera a login");
}

/// An add whose outcome the storage limits refuse answers its result all the same, and its key stays
/// reserved: a repeat answers 409, and the camera got only the one add's logins (its one saved pair, used for each
/// request the add made), none from the repeat.
#[test]
fn an_add_whose_outcome_is_refused_answers_its_result_and_a_repeat_sends_nothing() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner, job, body) = one_pair_add(&cam);
    // The discovery kept its outcome for the owner, so the owner's room for outcomes can be filled now.
    super::retention::fill_outcomes(&s.dir.path().join("config.db"));
    let post = |s: &Service, key: &str| {
        s.request(
            "POST",
            &format!("/v0/discoveries/{job}/add"),
            &[("Authorization", owner.as_str()), ("Idempotency-Key", key)],
            Some(&body),
        )
    };
    let key = s.key();
    let r = post(&s, &key);
    assert_eq!(r.status, 200, "{}", r.json);
    assert!(r.json[0]["camera_id"].is_string(), "{}", r.json);
    let logins = cam.logins();
    assert!(!logins.is_empty());
    let repeat = post(&s, &key);
    assert_eq!(
        (repeat.status, repeat.json["code"].as_str()),
        (409, Some("conflict")),
        "{}",
        repeat.json
    );
    assert_eq!(cam.logins(), logins, "the repeat sent the camera a login");
    assert_eq!(cameras(&s, &owner).len(), 1);
}

/// An add whose worker panics just before its first contact with a camera (here the login-gate
/// admission for its one candidate, after the duplicate lookup and the management-address check) sent nothing, so its
/// key is released: the camera got no request, and once the hook is gone a repeat with the same key runs the add.
#[test]
fn an_add_that_panics_just_before_its_first_camera_contact_releases_its_key_and_the_repeat_runs() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner, job, body) = one_pair_add(&cam);
    let post = |s: &Service, key: &str| {
        s.request(
            "POST",
            &format!("/v0/discoveries/{job}/add"),
            &[("Authorization", owner.as_str()), ("Idempotency-Key", key)],
            Some(&body),
        )
    };
    let hook = s.dir.path().join("fixture-add-panic-before-contact");
    std::fs::write(&hook, []).unwrap();
    let key = s.key();
    let r = post(&s, &key);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (503, Some("unavailable")),
        "{}",
        r.json
    );
    assert!(cam.logins().is_empty(), "{:?}", cam.logins());
    std::fs::remove_file(&hook).unwrap();
    let repeat = post(&s, &key);
    assert_eq!(repeat.status, 200, "{}", repeat.json);
    assert!(repeat.json[0]["camera_id"].is_string(), "{}", repeat.json);
    assert_eq!(cameras(&s, &owner).len(), 1);
}

/// An add whose worker panics just after that boundary (the flag is set, nothing has been sent yet)
/// keeps its key with no outcome: the request is told the add failed, and a repeat with the key answers 409 and the
/// camera gets no signed-in request from it.
#[test]
fn an_add_that_panics_just_after_its_first_camera_contact_keeps_its_key_and_the_repeat_sends_nothing()
 {
    let cam = Fakecam::start(&[]);
    let (mut s, owner, job, body) = one_pair_add(&cam);
    let post = |s: &Service, key: &str| {
        s.request(
            "POST",
            &format!("/v0/discoveries/{job}/add"),
            &[("Authorization", owner.as_str()), ("Idempotency-Key", key)],
            Some(&body),
        )
    };
    std::fs::write(s.dir.path().join("fixture-add-panic-after-contact"), []).unwrap();
    let key = s.key();
    let r = post(&s, &key);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (503, Some("unavailable")),
        "{}",
        r.json
    );
    let logins = cam.logins();
    let repeat = post(&s, &key);
    assert_eq!(
        (repeat.status, repeat.json["code"].as_str()),
        (409, Some("conflict")),
        "{}",
        repeat.json
    );
    assert_eq!(cam.logins(), logins, "the repeat sent the camera a login");
    assert!(cameras(&s, &owner).is_empty());
}

/// An add whose every candidate is already a camera contacts and creates nothing. When the storage
/// limits refuse its outcome it answers its result and releases its key, like an early failure: the receipt is gone,
/// and a repeat with the key runs the add again (finding the same camera) rather than answering 409.
#[test]
fn a_duplicate_only_add_whose_outcome_is_refused_releases_its_key() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner, job, body) = one_pair_add(&cam);
    let post = |s: &Service, key: &str| {
        s.request(
            "POST",
            &format!("/v0/discoveries/{job}/add"),
            &[("Authorization", owner.as_str()), ("Idempotency-Key", key)],
            Some(&body),
        )
    };
    let first_key = s.key();
    let first = post(&s, &first_key);
    assert_eq!(first.status, 200, "{}", first.json);
    let camera_id = first.json[0]["camera_id"].clone();
    assert!(camera_id.is_string(), "{}", first.json);
    let logins = cam.logins();
    let config = s.dir.path().join("config.db");
    super::retention::fill_outcomes(&config);
    let key = s.key();
    let reserved = || -> i64 {
        rusqlite::Connection::open(&config)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM control_receipts WHERE key=?",
                [key.as_str()],
                |r| r.get(0),
            )
            .unwrap()
    };
    for _ in 0..2 {
        let r = post(&s, &key);
        assert_eq!(r.status, 200, "{}", r.json);
        assert_eq!(r.json[0]["camera_id"], camera_id, "{}", r.json);
        assert_eq!(reserved(), 0, "the key is still reserved");
    }
    assert_eq!(
        cam.logins(),
        logins,
        "a duplicate add sent the camera a login"
    );
    assert_eq!(cameras(&s, &owner).len(), 1);
}

#[test]
fn two_requests_with_one_add_key_get_the_one_outcome() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner, job, body) = slow_add(&cam, &[]);
    let key = s.key();
    let s = std::sync::Arc::new(s);
    let send = |s: std::sync::Arc<Service>| {
        let (owner, job, key, body) = (owner.clone(), job.clone(), key.clone(), body.clone());
        std::thread::spawn(move || {
            s.request(
                "POST",
                &format!("/v0/discoveries/{job}/add"),
                &[("Authorization", owner.as_str()), ("Idempotency-Key", &key)],
                Some(&body),
            )
        })
    };
    let first = send(s.clone());
    std::thread::sleep(std::time::Duration::from_millis(400));
    let second = send(s.clone());
    let (first, second) = (first.join().unwrap(), second.join().unwrap());
    assert_eq!(first.status, 200, "{}", first.json);
    assert_eq!(
        (second.status, &second.json),
        (200, &first.json),
        "{}",
        second.json
    );
    assert_eq!(cameras(&s, &owner).len(), 1);
}

#[test]
fn an_add_that_stops_before_doing_anything_releases_its_key() {
    let cam = Fakecam::start(&[]);
    let (mut s, owner, job, body) = slow_add(&cam, &[("SW_TEST_ADD_WAIT_MS", "500")]);
    let post = |s: &Service, key: &str| {
        s.request(
            "POST",
            &format!("/v0/discoveries/{job}/add"),
            &[("Authorization", owner.as_str()), ("Idempotency-Key", key)],
            Some(&body),
        )
    };
    // The server waits at most `SW_TEST_ADD_WAIT_MS` (here 500 ms, so that the last step below can time out) for its
    // add turn and the vault, which work it started after an earlier request (a camera's removal brings its
    // credentials up to date) can hold longer on a busy machine. The answer is then 429, and the same key is asked
    // again, as a client does; only the step that means to be rate limited is asked once.
    let served = |s: &Service, key: &str| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let r = post(s, key);
            if r.status != 429 || std::time::Instant::now() >= deadline {
                return r;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    // The camera vault cannot be opened: unavailable, then the same key works once it can.
    let vault = s.dir.path().join("camera-vault");
    std::fs::write(&vault, b"not a directory").unwrap();
    let key = s.key();
    let r = post(&s, &key);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (503, Some("unavailable"))
    );
    assert!(cam.logins().is_empty(), "{:?}", cam.logins());
    std::fs::remove_file(&vault).unwrap();
    let r = served(&s, &key);
    assert_eq!(r.status, 200, "{}", r.json);
    let created = r.json[0]["camera_id"].as_str().unwrap().to_owned();
    // The job has expired: expired, and the same key answers again (not conflict) once the clock is back.
    super::review1::set_clock(&s, "600000000".into());
    let key = s.key();
    let r = post(&s, &key);
    assert_eq!((r.status, r.json["code"].as_str()), (410, Some("expired")));
    super::review1::set_clock(&s, "0".into());
    let r = served(&s, &key);
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(r.json[0]["camera_id"], created.as_str());
    // The wait for a running add on the same job times out: rate limited, then the same key works. A fresh login to
    // the device just before makes the vault pause the next one, which holds the running add for a while.
    let forget = |s: &Service| {
        let c = cameras(s, &owner)[0].clone();
        let r = s.request(
            "POST",
            &format!("/v0/cameras/{}/remove", c["id"].as_str().unwrap()),
            &[
                ("Authorization", owner.as_str()),
                ("If-Match", &format!("\"{}\"", c["version"])),
                ("Idempotency-Key", &uuid::Uuid::new_v4().to_string()),
            ],
            None,
        );
        assert!(r.status < 300, "{}", r.json);
    };
    forget(&s);
    let r = served(&s, &uuid_like(6));
    assert_eq!(r.status, 200, "{}", r.json);
    forget(&s);
    let s = std::sync::Arc::new(s);
    let slow = {
        let (s, owner, job, body) = (s.clone(), owner.clone(), job.clone(), body.clone());
        std::thread::spawn(move || {
            s.request(
                "POST",
                &format!("/v0/discoveries/{job}/add"),
                &[
                    ("Authorization", owner.as_str()),
                    ("Idempotency-Key", &uuid_like(7)),
                ],
                Some(&body),
            )
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(600));
    let key = uuid_like(8);
    let r = post(&s, &key);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (429, Some("rate_limited")),
        "{}",
        r.json
    );
    let first = slow.join().unwrap();
    assert_eq!(first.status, 200, "{}", first.json);
    let r = served(&s, &key);
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(r.json[0]["camera_id"], first.json[0]["camera_id"]);
}

fn uuid_like(n: u8) -> String {
    format!("d0000000-0000-4000-8000-0000000000{n:02x}")
}

/// Every file anywhere under `dir`, the private secret files and the camera vault included, whose bytes contain
/// `needle`.
fn copies(dir: &Path, needle: &str) -> Vec<String> {
    walk(dir)
        .into_iter()
        .filter(|p| {
            std::fs::read(p).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
        })
        .map(|p| p.display().to_string())
        .collect()
}

/// Replace the configuration with `edit` applied to the current one.
fn import(s: &Service, owner: &str, edit: impl FnOnce(&mut toml::Table)) {
    let current = s.request(
        "GET",
        "/v0/configuration",
        &[("Authorization", owner)],
        None,
    );
    let etag = current.header("ETag").unwrap().to_owned();
    let mut table: toml::Table = String::from_utf8(current.bytes).unwrap().parse().unwrap();
    edit(&mut table);
    let r = s.request_text(
        "PUT",
        "/v0/configuration",
        &[("Authorization", owner), ("If-Match", &etag)],
        Some(("application/toml", &table.to_string())),
    );
    assert_eq!(r.status, 200, "{}", r.json);
}

const NEW_SECRET: &str = "synthetic-third-Lm2%secret";
const CLI_SECRET: &str = "synthetic-fourth-Vb8&secret";
const DROPPED_SECRET: &str = "synthetic-fifth-Hn5*secret";

#[test]
fn a_changed_or_dropped_password_leaves_no_copy_under_the_data_directory_by_any_route() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let data = s.dir.path().to_owned();
    let vault = data.join("camera-vault");
    let h = ("Authorization", owner.as_str());
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(null)),
    );
    assert!(r.json[0]["camera_id"].is_string(), "{}", r.json);
    assert!(
        !copies(&vault, "fixture-secret").is_empty(),
        "the add left the camera vault holding its own copy"
    );
    // A new password: once answered, the old one is nowhere, and the vault holds the new one.
    let path = format!("/v0/credentials/{RIGHT}");
    let r = s.request(
        "PUT",
        &path,
        &[h, ("If-Match", "\"1\"")],
        Some(&json!({"name":"fixture","username":"fixture","password":NEW_SECRET})),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(copies(&data, "fixture-secret"), Vec::<String>::new());
    assert!(!copies(&vault, NEW_SECRET).is_empty());
    // A new username, by the route and by an import: the file and the vault both carry it.
    let r = s.request(
        "PUT",
        &path,
        &[h, ("If-Match", "\"2\"")],
        Some(&json!({"name":"fixture","username":"renamed","password":null})),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert!(!copies(&vault, "renamed").is_empty());
    import(&s, &owner, |t| {
        t["credentials"][RIGHT]["username"] = "imported".into();
    });
    assert_eq!(
        secret_files(&s),
        vec![json!(["imported", NEW_SECRET]).to_string()]
    );
    // The journal keeps the old name as metadata; no password copy carries it.
    for dir in [data.join("secrets"), vault.clone()] {
        assert_eq!(copies(&dir, "renamed"), Vec::<String>::new());
    }
    assert!(!copies(&vault, "imported").is_empty());
    // An import that drops the credential takes its file and the vault's copy with it.
    for c in cameras(&s, &owner) {
        let id = c["id"].as_str().unwrap();
        let version = format!("\"{}\"", c["version"]);
        let r = s.request(
            "POST",
            &format!("/v0/cameras/{id}/remove"),
            &[
                h,
                ("If-Match", &version),
                ("Idempotency-Key", &uuid::Uuid::new_v4().to_string()),
            ],
            None,
        );
        assert_eq!(r.status, 200, "{}", r.json);
    }
    import(&s, &owner, |t| {
        t["credentials"].as_table_mut().unwrap().remove(RIGHT);
    });
    assert_eq!(copies(&data, NEW_SECRET), Vec::<String>::new());
    assert!(secret_files(&s).is_empty());
    // The local commands: removing a camera added with an account removes its file, and an import from a file that
    // drops a credential removes that one's.
    let added = s.cli_with_input(
        &[
            "camera",
            "add",
            "cli0",
            "--main",
            "rtsp://127.0.0.1:9/cli0/main",
            "--sub",
            "rtsp://127.0.0.1:9/cli0/sub",
            "--username",
            "local",
        ],
        CLI_SECRET,
    );
    assert!(added.status.success(), "{added:?}");
    assert!(!copies(&data, CLI_SECRET).is_empty());
    s.purge_camera("cli0");
    assert_eq!(copies(&data, CLI_SECRET), Vec::<String>::new());
    credential(&s, &owner, WRONG, "dropped", DROPPED_SECRET);
    let current = s.request("GET", "/v0/configuration", &[h], None);
    let mut table: toml::Table = String::from_utf8(current.bytes).unwrap().parse().unwrap();
    table["credentials"].as_table_mut().unwrap().remove(WRONG);
    let file = data.join("import.toml");
    std::fs::write(&file, table.to_string()).unwrap();
    let imported = s.cli(&["config", "import", "--replace", file.to_str().unwrap()]);
    assert!(imported.status.success(), "{imported:?}");
    assert_eq!(copies(&data, DROPPED_SECRET), Vec::<String>::new());
    assert!(secret_files(&s).is_empty());
}

#[test]
fn a_start_removes_password_files_and_vault_copies_no_credential_refers_to() {
    use std::os::unix::fs::OpenOptionsExt;
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let data = s.dir.path().to_owned();
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(null)),
    );
    let camera = r.json[0]["camera_id"].as_str().unwrap().to_owned();
    let r = s.request(
        "POST",
        &format!("/v0/cameras/{camera}/remove"),
        &[
            ("Authorization", &owner),
            ("If-Match", "\"1\""),
            ("Idempotency-Key", &uuid::Uuid::new_v4().to_string()),
        ],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    s.stop();
    // A delete whose follow-up never ran: the row is gone, its file and the vault's copy are not. And a file a crash
    // left behind with no row at all.
    let db = rusqlite::Connection::open(data.join("config.db")).unwrap();
    db.execute(
        "UPDATE control_items SET value=NULL WHERE kind='credential' AND id=?",
        [RIGHT],
    )
    .unwrap();
    db.execute("DELETE FROM control_vault WHERE id=?", [RIGHT])
        .unwrap();
    drop(db);
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(data.join("secrets/login-planted0"))
        .unwrap();
    std::fs::write(
        data.join("secrets/login-planted0"),
        json!(["x", "planted-secret"]).to_string(),
    )
    .unwrap();
    assert!(!copies(&data, "fixture-secret").is_empty());
    s.restart(true);
    assert_eq!(copies(&data, "fixture-secret"), Vec::<String>::new());
    assert_eq!(copies(&data, "planted-secret"), Vec::<String>::new());
}

const HAND_ADDED: &str = "c0000000-0000-4000-8000-0000000000d1";

#[test]
fn an_add_to_a_device_that_is_already_a_camera_goes_through_that_cameras_login_gate() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let h = ("Authorization", owner.as_str());
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    credential(&s, &owner, WRONG, "fixture", "not-the-password");
    // The same device, added by hand with the right account: the recorder runs it and keeps its login gate.
    let stream = |subtype: u8| {
        format!(
            "rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype={subtype}",
            cam.rtsp
        )
    };
    let mut value = camera("By hand");
    value["enabled"] = json!(true);
    value["credential_id"] = json!(RIGHT);
    value["endpoints"] = json!({"main":stream(0),"sub":stream(1)});
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{HAND_ADDED}"),
        &[h, ("If-None-Match", "*")],
        Some(&value),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while s
        .request(
            "GET",
            &format!("/v0/cameras/{HAND_ADDED}/health"),
            &[h],
            None,
        )
        .status
        != 200
    {
        assert!(std::time::Instant::now() < deadline, "the camera never ran");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    // A wrong pair sent by an add is refused by the camera and counted against the camera's own budget.
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(WRONG)),
    );
    assert_eq!(r.json[0]["error"]["code"], "forbidden", "{}", r.json);
    let sent = cam.logins();
    assert!(!sent.is_empty());
    // With that refusal counted the camera's gate is closed: the right pair is not sent either.
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(RIGHT)),
    );
    assert_eq!(r.json[0]["error"]["code"], "forbidden", "{}", r.json);
    assert_eq!(cam.logins(), sent, "a login was sent past a closed gate");
    assert_eq!(cameras(&s, &owner).len(), 1);
}

#[test]
fn an_add_to_the_address_of_a_disabled_suspended_camera_sends_nothing() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let h = ("Authorization", owner.as_str());
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    credential(&s, &owner, WRONG, "fixture", "not-the-password");
    // The same device, configured by hand and disabled: the recorder does not run it.
    let mut value = camera("By hand");
    value["enabled"] = json!(false);
    value["credential_id"] = json!(RIGHT);
    value["endpoints"] = json!({
        "main": format!("rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype=0", cam.rtsp),
    });
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{HAND_ADDED}"),
        &[h, ("If-None-Match", "*")],
        Some(&value),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    // A wrong pair sent by an add is refused and counted against the disabled camera's stored budget.
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(WRONG)),
    );
    assert_eq!(r.json[0]["error"]["code"], "forbidden", "{}", r.json);
    let sent = cam.logins();
    assert!(!sent.is_empty());
    // The suspension is stored: after a restart an add with the right pair still sends nothing.
    s.restart(false);
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(RIGHT)),
    );
    assert_eq!(r.json[0]["error"]["code"], "forbidden", "{}", r.json);
    assert_eq!(
        cam.logins(),
        sent,
        "a login was sent to a disabled, suspended camera"
    );
    assert_eq!(cameras(&s, &owner).len(), 1);
}

#[test]
fn a_username_changed_by_an_import_reaches_the_recorder_which_never_loses_its_credentials() {
    // The camera accepts the account under either name, so a refusal plays no part.
    let cam = Fakecam::start(&["--also-user", "renamed"]);
    // The file work waits long enough for the recorder to read the committed import first.
    let mut s = Service::with_env(&[("SW_TEST_FOLLOW_DELAY_MS", "800")]);
    let (_, owner) = s.owner();
    let h = ("Authorization", owner.as_str());
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let stream = |subtype: u8| {
        format!(
            "rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype={subtype}",
            cam.rtsp
        )
    };
    let mut value = camera("Renamed");
    value["enabled"] = json!(true);
    value["credential_id"] = json!(RIGHT);
    value["endpoints"] = json!({"main":stream(0),"sub":stream(1)});
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{HAND_ADDED}"),
        &[h, ("If-None-Match", "*")],
        Some(&value),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let logged_in_as = |user: &str| {
        std::fs::read_to_string(cam.events())
            .unwrap_or_default()
            .lines()
            .any(|l| l == format!("rtsp-as-{user}"))
    };
    // Every look at the camera's health while the engine polls: its credentials are never unavailable.
    let state = || {
        let r = s.request(
            "GET",
            &format!("/v0/cameras/{HAND_ADDED}/health"),
            &[h],
            None,
        );
        r.json["value"]["streams"]["main"]["state"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !(logged_in_as("fixture") && state() == "live") {
        assert!(std::time::Instant::now() < deadline, "the camera never ran");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    import(&s, &owner, |t| {
        t["credentials"][RIGHT]["username"] = "renamed".into();
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut seen = std::collections::BTreeSet::new();
    while !logged_in_as("renamed") {
        seen.insert(state());
        assert!(
            std::time::Instant::now() < deadline,
            "the recorder never logged in with the new username; states seen: {seen:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let settle = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while std::time::Instant::now() < settle {
        seen.insert(state());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        !seen.contains("authentication_failed"),
        "the camera's credentials went missing: {seen:?}"
    );
}

#[test]
fn an_add_reserves_against_every_camera_configured_at_the_address_and_any_suspended_one_refuses_it()
{
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let h = ("Authorization", owner.as_str());
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    credential(&s, &owner, WRONG, "fixture", "not-the-password");
    // Channels of one device, configured by hand and disabled.
    let configure = |s: &Service, id: &str, name: &str| {
        let mut value = camera(name);
        value["enabled"] = json!(false);
        value["credential_id"] = json!(RIGHT);
        value["endpoints"] = json!({
            "main": format!("rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype=0", cam.rtsp),
        });
        let r = s.request(
            "PUT",
            &format!("/v0/cameras/{id}"),
            &[h, ("If-None-Match", "*")],
            Some(&value),
        );
        assert_eq!(r.status, 201, "{}", r.json);
    };
    const FIRST: &str = "c0000000-0000-4000-8000-0000000000d0";
    const SECOND: &str = "c0000000-0000-4000-8000-0000000000d2";
    const THIRD: &str = "c0000000-0000-4000-8000-0000000000d1";
    configure(&s, FIRST, "First");
    configure(&s, SECOND, "Second");
    // A refused add is counted against both.
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(WRONG)),
    );
    assert_eq!(r.json[0]["error"]["code"], "forbidden", "{}", r.json);
    let sent = cam.logins();
    assert!(!sent.is_empty());
    // With the first gone, the second's own count still refuses an add with the right pair.
    let r = s.request(
        "POST",
        &format!("/v0/cameras/{FIRST}/remove"),
        &[
            h,
            ("If-Match", "\"1\""),
            ("Idempotency-Key", &uuid::Uuid::new_v4().to_string()),
        ],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(RIGHT)),
    );
    assert_eq!(r.json[0]["error"]["code"], "forbidden", "{}", r.json);
    // So does it when another camera at the address, one with nothing counted, comes before it.
    configure(&s, THIRD, "Third");
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(RIGHT)),
    );
    assert_eq!(r.json[0]["error"]["code"], "forbidden", "{}", r.json);
    assert_eq!(
        cam.logins(),
        sent,
        "a login was sent past a suspended camera"
    );
    assert_eq!(cameras(&s, &owner).len(), 2);
}

#[test]
fn a_replayed_discovery_start_returns_its_job_even_at_the_job_cap() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let start = |s: &Service, key: &str| {
        s.request(
            "POST",
            "/v0/discoveries",
            &[("Authorization", owner.as_str()), ("Idempotency-Key", key)],
            Some(&json!({"methods":["onvif"]})),
        )
    };
    let first = s.key();
    let r = start(&s, &first);
    assert_eq!(r.status, 202, "{}", r.json);
    let job = r.json["id"].clone();
    // Sixteen live jobs: a new start is refused, a replay of the first still returns it.
    for _ in 1..16 {
        let key = s.key();
        assert_eq!(start(&s, &key).status, 202);
    }
    let key = s.key();
    let r = start(&s, &key);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (429, Some("rate_limited"))
    );
    let r = start(&s, &first);
    assert_eq!((r.status, &r.json["id"]), (202, &job), "{}", r.json);
    // The refused start left no job and no key behind: it is refused again, not replayed.
    let r = start(&s, &key);
    assert_eq!(r.status, 429, "{}", r.json);
}

#[test]
fn a_replayed_discovery_start_whose_job_has_gone_answers_expired() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let start = |s: &Service, key: &str| {
        s.request(
            "POST",
            "/v0/discoveries",
            &[("Authorization", owner.as_str()), ("Idempotency-Key", key)],
            Some(&json!({"methods":["onvif"]})),
        )
    };
    let first = s.key();
    assert_eq!(start(&s, &first).status, 202);
    // Eleven minutes on, a new start forgets the old job (kept five minutes past its expiry); its key is kept.
    super::review1::set_clock(&s, (11 * 60 * 1_000_000_i64).to_string());
    let key = s.key();
    assert_eq!(start(&s, &key).status, 202);
    let r = start(&s, &first);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (410, Some("expired")),
        "{}",
        r.json
    );
}

#[test]
fn an_unapproved_rtsp_port_comes_back_as_data_and_an_approved_add_creates_the_camera_with_one_login()
 {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    // An approval must name a selected candidate and a real port; neither request sends anything.
    let other = "c0000000-0000-4000-8000-0000000000ff";
    for approval in [
        json!({"candidate_id": other, "port": cam.rtsp}),
        json!({"candidate_id": candidate, "port": 0}),
    ] {
        let body = json!({"candidates":[candidate],"credential_id":null,"rtsp_ports":[approval]});
        let r = add(&mut s, &owner, &job, body);
        assert_eq!(r.status, 422, "{}", r.json);
        assert_eq!(r.json["code"], "invalid_value", "{}", r.json);
    }
    assert!(cam.logins().is_empty(), "{:?}", cam.logins());
    // Without the approval: no camera, and the port the camera streams on comes back for the owner to approve.
    let r = add(
        &mut s,
        &owner,
        &job,
        json!({"candidates":[candidate],"credential_id":null}),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(
        r.json[0]["camera_id"],
        serde_json::Value::Null,
        "{}",
        r.json
    );
    assert_eq!(
        r.json[0]["error"]["code"], "unsupported_feature",
        "{}",
        r.json
    );
    assert_eq!(r.json[0]["rtsp_port"], cam.rtsp, "{}", r.json);
    assert!(cameras(&s, &owner).is_empty());
    let before = cam.logins();
    assert!(!before.is_empty());
    // The pair worked, so nothing was counted against it: the approved add is an ordinary add with one login.
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(null)),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert!(r.json[0]["camera_id"].is_string(), "{}", r.json);
    assert!(r.json[0].get("rtsp_port").is_none(), "{}", r.json);
    let logins = cam.logins();
    let first_logins = |l: &[String]| {
        l.iter()
            .filter(|x| x.starts_with("GetDeviceInformation"))
            .count()
    };
    assert_eq!(
        first_logins(&logins),
        first_logins(&before) + 1,
        "{before:?} then {logins:?}"
    );
    assert_eq!(cameras(&s, &owner).len(), 1);
}

/// Put a disabled camera by hand whose main stream is at `main`.
fn hand_camera(s: &Service, owner: &str, id: &str, name: &str, main: &str) {
    let mut value = camera(name);
    value["enabled"] = json!(false);
    value["endpoints"] = json!({"main": main, "sub": null});
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[("Authorization", owner), ("If-None-Match", "*")],
        Some(&value),
    );
    assert_eq!(r.status, 201, "{}", r.json);
}

/// A candidate an earlier add made into a camera names that camera, by the add's own duplicate key, at every
/// read of a job: the job it was added from and a new scan, after the camera has moved to another address and been
/// renamed.
#[test]
fn a_candidate_added_before_names_its_camera_by_the_duplicate_key() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let h = ("Authorization", owner.as_str());
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    let first = &found["candidates"][0];
    assert!(first.get("camera_id").is_none(), "{found}");
    assert!(first.get("camera_name").is_none(), "{found}");
    let candidate = first["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(RIGHT)),
    );
    let id = r.json[0]["camera_id"].as_str().unwrap().to_owned();
    // The job it was added from says so at its next read, without another scan.
    let again = s.request("GET", &format!("/v0/discoveries/{job}"), &[h], None);
    assert_eq!(again.status, 200, "{}", again.json);
    let name = cameras(&s, &owner)[0]["value"]["name"].clone();
    // The add's own answer names the camera.
    assert_eq!(r.json[0]["camera_name"], name, "{}", r.json);
    assert_eq!(again.json["value"]["candidates"][0]["camera_id"], id);
    assert_eq!(again.json["value"]["candidates"][0]["camera_name"], name);
    assert_eq!(again.json["value"]["candidates"][0]["camera_match"], "key");
    // Moved off the device's address and renamed, it is still the camera the key names.
    let current = s.request("GET", &format!("/v0/cameras/{id}"), &[h], None);
    let mut value = current.json["value"].clone();
    value["name"] = json!("Front door");
    value["enabled"] = json!(false);
    value["state"] = json!("disabled");
    value["endpoints"] = json!({"main": "rtsp://192.0.2.30/", "sub": null});
    value["management"] =
        json!({"url": "http://192.0.2.30/onvif/device_service", "driver": "onvif"});
    let etag = current.header("etag").unwrap().to_owned();
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[h, ("If-Match", &etag)],
        Some(&value),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let (_, found) = discover(&mut s, &owner);
    assert_eq!(found["candidates"][0]["camera_id"], id, "{found}");
    assert_eq!(
        found["candidates"][0]["camera_name"], "Front door",
        "{found}"
    );
    assert_eq!(found["candidates"][0]["camera_match"], "key", "{found}");
    // Added again from the job: the add answers the camera the key names, by its name now.
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(RIGHT)),
    );
    assert_eq!(r.json[0]["camera_id"], id, "{}", r.json);
    assert_eq!(r.json[0]["camera_name"], "Front door", "{}", r.json);
}

/// The add's answer names the camera from the step that created it, so it never depends on a read
/// after the add. With every read unavailable from the moment the camera exists, the add still names it, and a replay
/// of the same idempotency key answers the same named result.
#[test]
fn an_add_names_its_camera_when_reads_fail_after_it_and_its_replay_does_too() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let unavailable = s.dir.path().join("fixture-add-then-reads-unavailable");
    std::fs::write(&unavailable, b"").unwrap();
    let key = s.key();
    let body = approved(&cam, &candidate, json!(RIGHT));
    let path = format!("/v0/discoveries/{job}/add");
    let h = [
        ("Authorization", owner.as_str()),
        ("Idempotency-Key", key.as_str()),
    ];
    let first = s.request("POST", &path, &h, Some(&body));
    std::fs::remove_file(&unavailable).unwrap();
    assert_eq!(first.status, 200, "{}", first.json);
    assert!(first.json[0]["camera_id"].is_string(), "{}", first.json);
    let name = cameras(&s, &owner)[0]["value"]["name"].clone();
    assert!(name.is_string(), "{name}");
    assert_eq!(first.json[0]["camera_name"], name, "{}", first.json);
    let replay = s.request("POST", &path, &h, Some(&body));
    assert_eq!(replay.status, 200, "{}", replay.json);
    assert_eq!(replay.json, first.json);
}

/// A poll of a job with candidates is one authorized control read (`SW_TEST_TRACE_CONTROL` logs each
/// control operation), and a viewer is refused that job and sees none of it.
#[test]
fn a_poll_of_a_populated_job_is_one_authorized_read_and_a_viewer_is_refused_it() {
    let cam = Fakecam::start(&[]);
    let ws = format!("127.0.0.1:{}", cam.ws);
    let mut s = Service::with_env(&[
        ("SW_TEST_DISCOVERY_WS", &ws),
        ("SW_TEST_DISCOVERY_MS", "500"),
        ("SW_TEST_TRACE_CONTROL", "1"),
    ]);
    let (_, owner) = s.owner();
    let (job, found) = discover(&mut s, &owner);
    assert!(
        !found["candidates"].as_array().unwrap().is_empty(),
        "{found}"
    );
    let operations = |s: &Service| s.log().matches("control operation: ").count();
    let path = format!("/v0/discoveries/{job}");
    for _ in 0..3 {
        let before = operations(&s);
        let r = s.request("GET", &path, &[("Authorization", owner.as_str())], None);
        assert_eq!(r.status, 200, "{}", r.json);
        assert_eq!(r.json["value"]["candidates"], found["candidates"]);
        assert_eq!(operations(&s) - before, 1, "one control operation per poll");
    }
    let viewer = super::review1::restricted_key(&mut s, &owner);
    let r = s.request("GET", &path, &[("Authorization", viewer.as_str())], None);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (403, Some("forbidden")),
        "{}",
        r.json
    );
    assert!(r.json.get("value").is_none(), "{}", r.json);
    assert!(
        !r.json
            .to_string()
            .contains(found["candidates"][0]["address"].as_str().unwrap())
    );
}

const ELSEWHERE: &str = "c0000000-0000-4000-8000-0000000000d2";
const ATTIC: &str = "c0000000-0000-4000-8000-0000000000d3";

/// A camera added by its RTSP address, never through discovery (as from a configuration file), is found by the
/// address the device answered from; a camera at another address is not; of several at the address, the first by
/// name.
#[test]
fn a_candidate_at_the_address_of_a_camera_added_by_hand_names_it_and_one_elsewhere_names_none() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    hand_camera(
        &s,
        &owner,
        ELSEWHERE,
        "Elsewhere",
        "rtsp://192.0.2.10/stream1",
    );
    let (_, found) = discover(&mut s, &owner);
    assert_eq!(found["candidates"].as_array().unwrap().len(), 1, "{found}");
    assert!(found["candidates"][0].get("camera_id").is_none(), "{found}");
    assert!(
        found["candidates"][0].get("camera_name").is_none(),
        "{found}"
    );
    assert!(
        found["candidates"][0].get("camera_match").is_none(),
        "{found}"
    );
    let at = format!(
        "rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype=0",
        cam.rtsp
    );
    hand_camera(&s, &owner, HAND_ADDED, "Garage", &at);
    let (_, found) = discover(&mut s, &owner);
    assert_eq!(found["candidates"][0]["camera_id"], HAND_ADDED, "{found}");
    assert_eq!(found["candidates"][0]["camera_name"], "Garage", "{found}");
    assert_eq!(found["candidates"][0]["camera_match"], "address", "{found}");
    hand_camera(&s, &owner, ATTIC, "Attic", &at);
    let (_, found) = discover(&mut s, &owner);
    assert_eq!(found["candidates"][0]["camera_id"], ATTIC, "{found}");
    assert_eq!(found["candidates"][0]["camera_name"], "Attic", "{found}");
    assert_eq!(found["candidates"][0]["camera_match"], "address", "{found}");
}

/// An address match is likely, not certain. A device at the address of a camera configured by hand,
/// whose key names no camera, is an address match, and adding it anyway creates a second camera, which the next scan
/// names by the key.
#[test]
fn an_address_match_can_still_be_added_as_a_new_camera_that_then_matches_by_key() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let at = format!(
        "rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype=0",
        cam.rtsp
    );
    hand_camera(&s, &owner, HAND_ADDED, "Old porch", &at);
    let (job, found) = discover(&mut s, &owner);
    let first = &found["candidates"][0];
    assert_eq!(first["camera_id"], HAND_ADDED, "{found}");
    assert_eq!(first["camera_match"], "address", "{found}");
    let candidate = first["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(RIGHT)),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let made = r.json[0]["camera_id"].as_str().unwrap().to_owned();
    assert_ne!(made, HAND_ADDED, "{}", r.json);
    assert_eq!(r.json[0]["camera_name"], "Synthetic", "{}", r.json);
    assert_eq!(cameras(&s, &owner).len(), 2);
    let (_, found) = discover(&mut s, &owner);
    assert_eq!(found["candidates"][0]["camera_id"], made, "{found}");
    assert_eq!(found["candidates"][0]["camera_match"], "key", "{found}");
}

/// A job's ETag stands for its whole answer. Read twice with nothing changed it is the same; around
/// an add and around a rename of the camera, which change the candidate's camera fields, it differs, and the old one
/// in If-None-Match gets the whole answer, never a 304.
#[test]
fn a_jobs_etag_changes_when_its_candidates_cameras_do() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let h = ("Authorization", owner.as_str());
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    let path = format!("/v0/discoveries/{job}");
    let read = |s: &Service, headers: &[(&str, &str)]| {
        let r = s.request("GET", &path, headers, None);
        assert_eq!(r.status, 200, "{}", r.json);
        (r.header("etag").unwrap().to_owned(), r.json)
    };
    let (first, _) = read(&s, &[h]);
    assert_eq!(read(&s, &[h]).0, first, "nothing changed");
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(RIGHT)),
    );
    let id = r.json[0]["camera_id"].as_str().unwrap().to_owned();
    let (added, body) = read(&s, &[h, ("If-None-Match", &first)]);
    assert_ne!(added, first, "{body}");
    assert_eq!(body["value"]["candidates"][0]["camera_id"], id);
    let current = s.request("GET", &format!("/v0/cameras/{id}"), &[h], None);
    let mut value = current.json["value"].clone();
    value["name"] = json!("Porch");
    let etag = current.header("etag").unwrap().to_owned();
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[h, ("If-Match", &etag)],
        Some(&value),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    let (renamed, body) = read(&s, &[h, ("If-None-Match", &added)]);
    assert_ne!(renamed, added, "{body}");
    assert_eq!(body["value"]["candidates"][0]["camera_name"], "Porch");
}

/// An add refused by one of the camera's checks says which check and which field, in a sentence that says what
/// was being saved, and the server logs one line for it naming the check and the field and holding no address or login.
#[test]
fn an_add_refused_by_a_camera_check_says_which_check_and_field_and_logs_one_line_without_values() {
    // The camera reports stream URIs with a parameter the server doesn't take.
    let cam = Fakecam::start(&["--stream-query", "extra=1"]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let r = add_candidate(&mut s, &owner, &cam, json!(null));
    assert_eq!(r.status, 200, "{}", r.json);
    let error = &r.json[0]["error"];
    assert_eq!(error["code"], "invalid_value", "{}", r.json);
    assert_eq!(error["reason"], "stream_query", "{}", r.json);
    assert_eq!(error["field"], "endpoints.main", "{}", r.json);
    let message = error["message"].as_str().unwrap();
    assert!(
        message.starts_with(
            "The server couldn't save this camera: the main stream address has a query parameter"
        ),
        "{message}"
    );
    assert!(cameras(&s, &owner).is_empty());
    let log = s.log();
    let lines: Vec<&str> = log
        .lines()
        .filter(|l| l.starts_with("an add was refused"))
        .collect();
    assert_eq!(
        lines,
        [format!(
            "an add was refused: invalid_value (reason stream_query, field endpoints.main): {message}"
        )],
        "{log}"
    );
    for value in ["127.0.0.1", "rtsp", "fixture", "extra"] {
        assert!(!lines[0].contains(value), "{}", lines[0]);
    }
}

/// The parameters a Dahua-family camera (Lorex among them) adds to every stream URI it reports over ONVIF.
const DAHUA_QUERY: &str = "unicast=true&proto=Onvif";

/// Why adding a camera that asks for a login failed: a Lorex or other Dahua-family camera reports
/// `…/cam/realmonitor?channel=1&subtype=0&unicast=true&
/// proto=Onvif`, and the camera is created with the stream address it reported, which the recorder then records.
#[test]
fn a_dahua_style_camera_whose_stream_uris_carry_unicast_and_proto_is_added_and_recorded() {
    let cam = Fakecam::start(&["--stream-query", DAHUA_QUERY]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let r = add_candidate(&mut s, &owner, &cam, json!(null));
    assert_eq!(r.status, 200, "{}", r.json);
    assert!(r.json[0]["error"].is_null(), "{}", r.json);
    let value = created(&s, &owner, &r);
    assert_eq!(
        value["endpoints"]["main"],
        format!(
            "rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype=0&{DAHUA_QUERY}",
            cam.rtsp
        ),
        "{value}"
    );
    assert_eq!(value["credential_id"], RIGHT, "{value}");
    let camera = r.json[0]["camera_id"].as_str().unwrap().to_owned();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let health = s.request(
            "GET",
            &format!("/v0/cameras/{camera}/health"),
            &[("Authorization", &owner)],
            None,
        );
        if health.json["value"]["streams"]["main"]["state"] == "live" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the camera never recorded: {}",
            health.json
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

const TRIAL_LOCATION: &str = "c0000000-0000-4000-8000-0000000000f1";

/// Nine cameras that came from a configuration file (RTSP addresses, one shared login,
/// no management address), the server's defaults edited since in Settings to record to a second footage location, and
/// that location's drive away. None of it stops an add of a Dahua-style camera.
#[test]
fn an_add_to_a_server_configured_like_the_trial_creates_the_camera() {
    let cam = Fakecam::start(&["--stream-query", DAHUA_QUERY]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let h = ("Authorization", owner.as_str());
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let external = s.dir.path().join("external");
    std::fs::create_dir(&external).unwrap();
    let external = external.canonicalize().unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{TRIAL_LOCATION}"),
        &[h, ("If-None-Match", "*")],
        Some(
            &json!({"name":"External","directory":external,"purpose":"footage","reserve_bytes":0}),
        ),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    for n in 1..=9u8 {
        let mut value = camera(&format!("cam{n}"));
        // Disabled, so the recorder doesn't connect to addresses no camera answers at.
        value["enabled"] = json!(false);
        value["credential_id"] = json!(RIGHT);
        value["endpoints"] = json!({
            "main": format!("rtsp://192.0.2.{n}:554/cam/realmonitor?channel=1&subtype=0"),
            "sub": format!("rtsp://192.0.2.{n}:554/cam/realmonitor?channel=1&subtype=1"),
        });
        let r = s.request(
            "PUT",
            &format!("/v0/cameras/{}", uuid_like(0x40 + n)),
            &[h, ("If-None-Match", "*")],
            Some(&value),
        );
        assert_eq!(r.status, 201, "{}", r.json);
    }
    // Edited since in Settings: the defaults record to the external location.
    let defaults = s.request("GET", "/v0/defaults", &[h], None);
    let mut value = defaults.json["value"].clone();
    for profile in ["main", "sub"] {
        for leaf in value[profile].as_array_mut().unwrap() {
            if leaf["key"] == "location_id" {
                leaf["value"] = json!(TRIAL_LOCATION);
            }
        }
    }
    let r = s.request(
        "PUT",
        "/v0/defaults",
        &[h, ("If-Match", defaults.header("etag").unwrap())],
        Some(&value),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    // The drive goes away.
    std::fs::rename(&external, external.with_file_name("external-away")).unwrap();
    let r = add_candidate(&mut s, &owner, &cam, json!(null));
    assert_eq!(r.status, 200, "{}", r.json);
    assert!(r.json[0]["error"].is_null(), "{}", r.json);
    let value = created(&s, &owner, &r);
    assert_eq!(value["credential_id"], RIGHT, "{value}");
    assert_eq!(cameras(&s, &owner).len(), 10);
}

/// When no saved login fits, the candidate's error says so with a reason a client can offer a login for: none to
/// try, or every one refused.
#[test]
fn an_add_with_no_login_that_fits_says_why() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let error = |r: &Reply| r.json[0]["error"].clone();
    // No saved login at all.
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(null)),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(error(&r)["reason"], "no_credential", "{}", r.json);
    assert_eq!(error(&r)["code"], "invalid_value", "{}", r.json);
    assert_eq!(
        error(&r)["message"],
        "None of the server's saved logins could be tried at this camera.",
        "{}",
        r.json
    );
    // A saved login the camera refuses.
    credential(&s, &owner, WRONG, "fixture", "not-the-password");
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(null)),
    );
    assert_eq!(error(&r)["reason"], "credential_refused", "{}", r.json);
    assert_eq!(error(&r)["code"], "forbidden", "{}", r.json);
    assert_eq!(
        error(&r)["message"],
        "The camera refused the saved logins the server tried.",
        "{}",
        r.json
    );
}

/// An add of one candidate with a login entered for it, and the owner's approval of the simulator's RTSP port.
fn with_login(cam: &Fakecam, candidate: &str, username: &str, password: &str) -> serde_json::Value {
    let mut body = approved(cam, candidate, json!(null));
    body.as_object_mut().unwrap().remove("credential_id");
    body["login"] = json!({"username": username, "password": password});
    body
}

/// Every saved credential, as GET /v0/credentials lists it.
fn credentials(s: &Service, owner: &str) -> Vec<serde_json::Value> {
    let r = s.request("GET", "/v0/credentials", &[("Authorization", owner)], None);
    assert_eq!(r.status, 200, "{}", r.json);
    r.json["items"].as_array().unwrap().clone()
}

const ENTERED_USER: &str = "synthetic-entered-user";
const ENTERED_WRONG: &str = "synthetic-entered-Wq3!wrong";

/// A login entered for a row goes with the add. The server tries that login and only that
/// one, keeps nothing when the camera refuses it (and never sends the same refused entry again), and saves it as a
/// credential named for the camera only once the camera accepted it, with the camera that uses it. Neither the
/// username nor the password is in the server's log, the answer, the job or any file outside the secret stores.
#[test]
fn a_login_entered_with_an_add_is_tried_alone_and_kept_only_once_the_camera_accepts_it() {
    // Locks the account at the second refusal, so a second send of the refused entry would lock out the right one.
    let cam = Fakecam::start(&["--lock-after", "2"]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let data = s.dir.path().to_owned();
    // A saved login that would fit: an entered login never falls back to it.
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let error = |r: &Reply| r.json[0]["error"].clone();
    let r = add(
        &mut s,
        &owner,
        &job,
        with_login(&cam, &candidate, ENTERED_USER, ENTERED_WRONG),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(error(&r)["reason"], "credential_refused", "{}", r.json);
    assert_eq!(
        error(&r)["message"],
        "The camera refused this login.",
        "{}",
        r.json
    );
    assert!(cameras(&s, &owner).is_empty());
    assert_eq!(credentials(&s, &owner).len(), 1, "a refused login is kept");
    let sent = cam.logins().len();
    assert!(sent > 0);
    // The same entry again is refused without being sent.
    let r = add(
        &mut s,
        &owner,
        &job,
        with_login(&cam, &candidate, ENTERED_USER, ENTERED_WRONG),
    );
    assert_eq!(error(&r)["reason"], "credential_refused", "{}", r.json);
    assert_eq!(cam.logins().len(), sent, "a refused entry was sent again");
    // The right login, entered: saved as a new credential named for the camera, and the camera made with it.
    let r = add(
        &mut s,
        &owner,
        &job,
        with_login(&cam, &candidate, "fixture", "fixture-secret"),
    );
    assert!(error(&r).is_null(), "{}", r.json);
    let camera = created(&s, &owner, &r);
    let saved = credentials(&s, &owner);
    assert_eq!(saved.len(), 2, "{saved:?}");
    let entered = saved.iter().find(|c| c["id"] != RIGHT).unwrap();
    assert_eq!(camera["credential_id"], entered["id"]);
    assert_eq!(entered["value"]["username"], "fixture");
    assert_eq!(entered["value"]["name"], "Synthetic at 127.0.0.1");
    // Nothing of either login in the log, the answer, the job, or a file outside the secret stores.
    let job_now = s.request(
        "GET",
        &format!("/v0/discoveries/{job}"),
        &[("Authorization", &owner)],
        None,
    );
    for text in [ENTERED_USER, ENTERED_WRONG, "fixture-secret"] {
        assert!(!s.log().contains(text), "the log holds {text}");
        assert!(
            !r.json.to_string().contains(text),
            "the answer holds {text}"
        );
        assert!(
            !job_now.json.to_string().contains(text),
            "the job holds {text}"
        );
    }
    for text in [ENTERED_USER, ENTERED_WRONG] {
        assert_eq!(
            files_containing(&data, text.as_bytes()),
            Vec::<String>::new(),
            "a refused login was kept"
        );
    }
}

/// A login the camera accepted is not kept when its camera can't be saved: no credential, and
/// no copy of the password anywhere under the data directory. The row says why the camera wasn't saved.
#[test]
fn a_login_accepted_for_a_camera_that_cant_be_saved_is_not_kept() {
    let cam = Fakecam::start(&["--stream-query", "extra=1"]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let data = s.dir.path().to_owned();
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        with_login(&cam, &candidate, "fixture", "fixture-secret"),
    );
    assert_eq!(r.json[0]["error"]["reason"], "stream_query", "{}", r.json);
    assert!(cameras(&s, &owner).is_empty());
    assert!(credentials(&s, &owner).is_empty());
    assert_eq!(copies(&data, "fixture-secret"), Vec::<String>::new());
}

/// When the camera's answer to a login is lost, the row says in words that the camera didn't
/// answer and that adding again tries once more, and each add tries once: nothing is counted as refused.
#[test]
fn an_add_whose_login_got_no_clear_answer_says_so_and_another_add_tries_once_more() {
    let cam = Fakecam::start(&["--http-auth", "malformed"]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let words = "The camera didn't answer after the server sent the login, so it isn't known whether the camera \
                 accepted it. Adding again tries it once more.";
    for body in [
        approved(&cam, &candidate, json!(null)),
        approved(&cam, &candidate, json!(null)),
        with_login(&cam, &candidate, "fixture", "fixture-secret"),
    ] {
        let r = add(&mut s, &owner, &job, body);
        let error = &r.json[0]["error"];
        assert_eq!(error["reason"], "login_unknown", "{}", r.json);
        assert_eq!(error["message"], words, "{}", r.json);
    }
    assert!(cameras(&s, &owner).is_empty());
}

/// The login files in the server's secret store under `data`.
fn login_files(data: &Path) -> Vec<String> {
    std::fs::read_dir(data.join("secrets"))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("login"))
                .collect()
        })
        .unwrap_or_default()
}

/// An add that stops after writing an accepted login's password file and before its
/// transaction commits leaves the file only until the server's next start, which removes it: no credential and no
/// camera refer to it.
#[test]
fn a_password_file_written_for_an_add_that_never_committed_is_removed_at_start() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let data = s.dir.path().to_owned();
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    std::fs::write(data.join("fixture-add-panic-after-secret"), []).unwrap();
    let r = add(
        &mut s,
        &owner,
        &job,
        with_login(&cam, &candidate, "fixture", "fixture-secret"),
    );
    assert_eq!(r.status, 503, "{}", r.json);
    assert_eq!(login_files(&data).len(), 1, "the add stopped elsewhere");
    assert!(credentials(&s, &owner).is_empty());
    std::fs::remove_file(data.join("fixture-add-panic-after-secret")).unwrap();
    s.restart(false);
    assert_eq!(login_files(&data), Vec::<String>::new());
    assert!(credentials(&s, &owner).is_empty());
    assert!(cameras(&s, &owner).is_empty());
}

/// A login goes with one candidate and no saved credential, and its own limits hold.
#[test]
fn a_login_entered_with_an_add_is_for_one_candidate_and_no_saved_credential() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let refused = |r: &Reply| {
        assert_eq!(r.status, 422, "{}", r.json);
        assert_eq!(r.json["code"], "invalid_value", "{}", r.json);
        assert_eq!(r.json["field"], "login", "{}", r.json);
        assert!(!r.json.to_string().contains("fixture-secret"));
    };
    let mut two = with_login(&cam, &candidate, "fixture", "fixture-secret");
    two["candidates"] = json!([candidate, "c0000000-0000-4000-8000-0000000000f9"]);
    refused(&add(&mut s, &owner, &job, two));
    // An empty selection with a login is the login's refusal too.
    let mut none = with_login(&cam, &candidate, "fixture", "fixture-secret");
    none["candidates"] = json!([]);
    none["rtsp_ports"] = json!([]);
    refused(&add(&mut s, &owner, &job, none));
    let mut pinned = with_login(&cam, &candidate, "fixture", "fixture-secret");
    pinned["credential_id"] = json!(RIGHT);
    refused(&add(&mut s, &owner, &job, pinned));
    for (user, password) in [
        (String::new(), "fixture-secret".to_owned()),
        ("u".repeat(257), "fixture-secret".to_owned()),
        ("fixture".to_owned(), String::new()),
        ("fixture".to_owned(), "p".repeat(1025)),
    ] {
        refused(&add(
            &mut s,
            &owner,
            &job,
            with_login(&cam, &candidate, &user, &password),
        ));
    }
    assert!(cameras(&s, &owner).is_empty());
    assert_eq!(credentials(&s, &owner).len(), 1);
}

/// A login entered with an add whose camera streams on a port nobody approved yet answers
/// with the port, as without one; the approval repeats the add with the same login, which then makes the camera.
#[test]
fn a_port_approval_after_a_login_entry_repeats_the_add_with_the_same_login() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let mut first = with_login(&cam, &candidate, "fixture", "fixture-secret");
    first["rtsp_ports"] = json!([]);
    let r = add(&mut s, &owner, &job, first);
    assert_eq!(r.json[0]["rtsp_port"], cam.rtsp, "{}", r.json);
    assert!(r.json[0]["camera_id"].is_null(), "{}", r.json);
    assert!(
        credentials(&s, &owner).is_empty(),
        "a login kept without its camera"
    );
    let r = add(
        &mut s,
        &owner,
        &job,
        with_login(&cam, &candidate, "fixture", "fixture-secret"),
    );
    assert!(r.json[0]["error"].is_null(), "{}", r.json);
    let saved = credentials(&s, &owner);
    assert_eq!(saved.len(), 1);
    assert_eq!(created(&s, &owner, &r)["credential_id"], saved[0]["id"]);
}

/// A repeat with the same key and the same login is the same add, answered with its kept
/// outcome, which holds no part of the login; the same key with another login is another request.
#[test]
fn a_repeated_add_with_a_login_is_the_same_add_only_with_the_same_login() {
    let cam = Fakecam::start(&[]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let key = s.key();
    let send = |s: &Service, body: &serde_json::Value| {
        s.request(
            "POST",
            &format!("/v0/discoveries/{job}/add"),
            &[("Authorization", &owner), ("Idempotency-Key", &key)],
            Some(body),
        )
    };
    let body = with_login(&cam, &candidate, ENTERED_USER, ENTERED_WRONG);
    let first = send(&s, &body);
    assert_eq!(
        first.json[0]["error"]["reason"], "credential_refused",
        "{}",
        first.json
    );
    let sent = cam.logins().len();
    let again = send(&s, &body);
    assert_eq!(again.status, 200, "{}", again.json);
    assert_eq!(again.json, first.json);
    assert_eq!(cam.logins().len(), sent);
    for text in [ENTERED_USER, ENTERED_WRONG] {
        assert!(!again.json.to_string().contains(text));
        assert!(!s.log().contains(text), "the log holds {text}");
    }
    let other = send(
        &s,
        &with_login(&cam, &candidate, ENTERED_USER, "synthetic-other-Rr8$"),
    );
    assert_eq!(
        (other.status, other.json["code"].as_str()),
        (409, Some("idempotency_mismatch")),
        "{}",
        other.json
    );
    assert_eq!(cam.logins().len(), sent);
    // No file under the data directory, the kept outcome and request identity included, holds the password.
    let data = s.dir.path().to_owned();
    assert!(files_containing(&data, ENTERED_WRONG.as_bytes()).is_empty());
}

/// A finished add with a login is answered from its receipt while another add holds the camera
/// work: the same key and login replay the kept outcome, and the same key with another login is 409
/// idempotency_mismatch, neither waiting for the other add (which the server waits for only 500 ms here).
#[test]
fn a_finished_login_add_is_answered_from_its_receipt_while_another_add_holds_the_camera_work() {
    let cam = Fakecam::start(&["--lock-after", "5"]);
    let ws = format!("127.0.0.1:{}", cam.ws);
    let mut s = Service::with_env(&[
        ("SW_TEST_DISCOVERY_WS", ws.as_str()),
        ("SW_TEST_DISCOVERY_MS", "500"),
        ("SW_TEST_ADD_WAIT_MS", "500"),
    ]);
    let (_, owner) = s.owner();
    credential(&s, &owner, WRONG, "fixture", "not-the-password");
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let key = s.key();
    let post = |s: &Service, key: &str, body: &serde_json::Value| {
        s.request(
            "POST",
            &format!("/v0/discoveries/{job}/add"),
            &[("Authorization", owner.as_str()), ("Idempotency-Key", key)],
            Some(body),
        )
    };
    let entered = with_login(&cam, &candidate, ENTERED_USER, ENTERED_WRONG);
    let first = post(&s, &key, &entered);
    assert_eq!(
        first.json[0]["error"]["reason"], "credential_refused",
        "{}",
        first.json
    );
    // Another add, with the saved logins: the vault's pause before each of its two tries holds the camera work for
    // a few seconds.
    let s = std::sync::Arc::new(s);
    let slow = {
        let (s, owner, job) = (s.clone(), owner.clone(), job.clone());
        let body = approved(&cam, &candidate, json!(null));
        std::thread::spawn(move || {
            s.request(
                "POST",
                &format!("/v0/discoveries/{job}/add"),
                &[
                    ("Authorization", owner.as_str()),
                    ("Idempotency-Key", &uuid::Uuid::new_v4().to_string()),
                ],
                Some(&body),
            )
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(600));
    let replay = post(&s, &key, &entered);
    assert_eq!(
        (replay.status, &replay.json),
        (200, &first.json),
        "{}",
        replay.json
    );
    let other = post(
        &s,
        &key,
        &with_login(&cam, &candidate, ENTERED_USER, "synthetic-other-Rr8$"),
    );
    assert_eq!(
        (other.status, other.json["code"].as_str()),
        (409, Some("idempotency_mismatch")),
        "{}",
        other.json
    );
    let slow = slow.join().unwrap();
    assert!(
        slow.json[0]["camera_id"].is_string(),
        "the other add was not still running: {}",
        slow.json
    );
}

/// The name of a login saved with an add is "<model> at <address>", bounded in UTF-8
/// bytes to a credential name's limit, with the address whole and the model cut on a character boundary.
#[test]
fn a_login_saved_with_an_add_is_named_for_a_long_multibyte_model_within_the_limit() {
    let model = "é".repeat(128);
    let cam = Fakecam::start(&["--hardware", &model]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    let (job, found) = discover(&mut s, &owner);
    assert_eq!(found["candidates"][0]["model"], model.as_str(), "{found}");
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        with_login(&cam, &candidate, "fixture", "fixture-secret"),
    );
    assert!(r.json[0]["error"].is_null(), "{}", r.json);
    let saved = credentials(&s, &owner);
    let name = saved[0]["value"]["name"].as_str().unwrap();
    assert_eq!(name, format!("{} at 127.0.0.1", "é".repeat(121)));
    assert!(name.len() <= 256);
}

/// A device whose hardware scope is percent-encoded is listed and added under the model it meant.
#[test]
fn a_percent_encoded_model_is_listed_and_named_decoded() {
    let cam = Fakecam::start(&["--hardware", "MacBook%20Pro%20Camera"]);
    let mut s = discovering(&cam);
    let (_, owner) = s.owner();
    credential(&s, &owner, RIGHT, "fixture", "fixture-secret");
    let (job, found) = discover(&mut s, &owner);
    assert_eq!(
        found["candidates"][0]["model"], "MacBook Pro Camera",
        "{found}"
    );
    let candidate = found["candidates"][0]["id"].as_str().unwrap().to_owned();
    let r = add(
        &mut s,
        &owner,
        &job,
        approved(&cam, &candidate, json!(null)),
    );
    assert_eq!(r.json[0]["camera_name"], "MacBook Pro Camera", "{}", r.json);
    assert_eq!(created(&s, &owner, &r)["name"], "MacBook Pro Camera");
}
