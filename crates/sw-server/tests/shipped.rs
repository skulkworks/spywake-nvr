//! The shipped build: the release binary built with default features, so without the test hooks. This is the only
//! test that runs it, and only by name:
//!
//! `cargo test --locked -p sw-server --test shipped -- --ignored`
//!
//! It builds the binary into `target/shipped`, and starts it (and the camera simulator) only under `sandbox-exec`
//! with `tests/sandbox/loopback.sb`, which `tests/recorder.py` uses too: no traffic to any address but loopback,
//! multicast and broadcast included, no multicast group joined, and no Unix socket outside the test's own temporary
//! folder. Before anything else runs, `tests/sandbox/proof.py` proves that profile from inside it; if the profile
//! cannot be applied or does not hold, the test refuses to run. The profile's comments list what it cannot refuse.
//!
//! It never starts a discovery of any kind, never passes an address that is not loopback, and never uses a real
//! camera's login: the only camera is `tools/fakecam` on 127.0.0.1 with the simulator's own synthetic login.
use serde_json::{Value, json};
use std::{
    io::{BufRead, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const SANDBOX: &str = "/usr/bin/sandbox-exec";
const CAMERA: &str = "5a000000-0000-4000-8000-0000000000c1";
const PAIR: &str = "5a000000-0000-4000-8000-0000000000c2";
/// The simulator's own synthetic login (`FAKECAM_USERNAME`/`FAKECAM_PASSWORD` below), not any real camera's.
const FAKECAM_USER: &str = "fixture";
const FAKECAM_SECRET: &str = "fixture-secret";

/// The loopback-only profile and its proof, shared with `tests/recorder.py`.
fn sandbox_file(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/sandbox")
        .join(name)
}

/// The profile, and the run's own folder it confines Unix sockets to.
struct Sandbox {
    profile: PathBuf,
    root: PathBuf,
}

/// Prove the loopback-only profile for `root` (a canonical path) before anything else runs.
fn guard(root: &Path) -> Sandbox {
    let root_text = root.to_str().unwrap();
    assert!(
        !root_text.contains('"') && !root_text.contains('\\'),
        "unexpected temporary path"
    );
    let sandbox = Sandbox {
        profile: sandbox_file("loopback.sb"),
        root: root.to_owned(),
    };
    // First that the profile applies at all, with a command that touches no network.
    let applied = sandboxed(&sandbox, Path::new("/usr/bin/true")).output();
    match applied {
        Ok(o) if o.status.success() => {}
        Ok(o) => panic!(
            "refusing to run the shipped build: sandbox-exec could not apply the loopback profile ({}): {}",
            o.status,
            String::from_utf8_lossy(&o.stderr)
        ),
        Err(e) => panic!("refusing to run the shipped build: sandbox-exec is unavailable: {e}"),
    }
    let out = sandboxed(&sandbox, Path::new("/usr/bin/python3"))
        .arg("-I")
        .arg(sandbox_file("proof.py"))
        .arg(root)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && text.lines().last() == Some("proven"),
        "refusing to run the shipped build: the loopback profile did not hold:\n{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    sandbox
}

/// Build the release binary with default features into its own target directory.
fn build() -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = workspace.join("target/shipped");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = Command::new("nice")
        .args(["-n", "15"])
        .arg(cargo)
        .args([
            "build",
            "--release",
            "--locked",
            "--offline",
            "-p",
            "sw-server",
            "--bin",
            "spywake",
            "--target-dir",
        ])
        .arg(&target)
        .current_dir(&workspace)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .status()
        .unwrap();
    assert!(status.success(), "the shipped build failed");
    target.join("release/spywake")
}

/// The binary was built without the test hooks: no hook names in it, and `--version` says nothing of them (only the
/// version and that the browser application is not embedded, as the default features build it).
fn hookless(binary: &Path, profile: &Sandbox) {
    let bytes = std::fs::read(binary).unwrap();
    for needle in [
        &b"SW_TEST_"[..],
        b"fixture-",
        b"test hooks",
        b"test-fixtures",
    ] {
        assert!(
            !bytes.windows(needle.len()).any(|w| w == needle),
            "the shipped binary contains {:?}",
            String::from_utf8_lossy(needle)
        );
    }
    let version = sandboxed(profile, binary)
        .arg("--version")
        .output()
        .unwrap();
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout).unwrap(),
        format!(
            "{} {}\nweb application: not embedded\n",
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION")
        )
    );
}

fn sandboxed(sandbox: &Sandbox, program: &Path) -> Command {
    let mut c = Command::new(SANDBOX);
    c.arg("-D")
        .arg(format!("ROOT={}", sandbox.root.display()))
        .arg("-f")
        .arg(&sandbox.profile)
        .arg(program);
    c
}

/// Panics unless `url` names 127.0.0.1: nothing this test passes may name another address.
fn loopback(url: &str) -> &str {
    let host = url::Url::parse(url).unwrap().host_str().map(str::to_owned);
    assert_eq!(host.as_deref(), Some("127.0.0.1"), "not a loopback address");
    url
}

fn now_us() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64
}

struct Fakecam {
    child: Child,
    http: u16,
    rtsp: u16,
}
impl Fakecam {
    fn start(profile: &Sandbox, root: &Path) -> Self {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/fakecam/camera.py");
        let mut child = sandboxed(profile, Path::new("/usr/bin/python3"))
            .arg(script)
            .env("FAKECAM_AUDIT", root.join("fakecam-events"))
            .env("FAKECAM_USERNAME", FAKECAM_USER)
            .env("FAKECAM_PASSWORD", FAKECAM_SECRET)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let ports: std::collections::BTreeMap<String, u16> = serde_json::from_str(&line).unwrap();
        Self {
            child,
            http: ports["http"],
            rtsp: ports["rtsp"],
        }
    }
}
impl Drop for Fakecam {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    json: Value,
    bytes: Vec<u8>,
}

type Ws = tungstenite::WebSocket<
    tokio_rustls::rustls::StreamOwned<tokio_rustls::rustls::ClientConnection, std::net::TcpStream>,
>;

struct Shipped {
    dir: PathBuf,
    child: Option<Child>,
    origin: String,
    spki: String,
    code: String,
    action: u64,
}
impl Shipped {
    fn start(binary: &Path, profile: &Sandbox, root: &Path) -> Self {
        let dir = root.join("data");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut p = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        p.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        std::fs::write(
            dir.join("tls-chain.pem"),
            p.self_signed(&key).unwrap().pem(),
        )
        .unwrap();
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(dir.join("tls-key.pem"))
            .unwrap()
            .write_all(key.serialize_pem().as_bytes())
            .unwrap();
        let log = std::fs::File::create(dir.join("server.log")).unwrap();
        let mut child = sandboxed(profile, binary)
            .arg("--data-dir")
            .arg(&dir)
            .args(["run", "--listen", "127.0.0.1:0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let payload = loop {
            if let Some(status) = child.try_wait().unwrap() {
                panic!(
                    "the shipped build exited during startup ({status}):\n{}",
                    std::fs::read_to_string(dir.join("server.log")).unwrap_or_default()
                );
            }
            if dir.join("control.sock").exists() {
                let out = sandboxed(profile, binary)
                    .arg("--data-dir")
                    .arg(&dir)
                    .arg("setup")
                    .output()
                    .unwrap();
                if out.status.success() {
                    break serde_json::from_slice::<Value>(&out.stdout).unwrap();
                }
            }
            assert!(Instant::now() < deadline, "local owner setup failed");
            std::thread::sleep(Duration::from_millis(25));
        };
        let invitation = &payload["invitation"]["payload"];
        Self {
            dir,
            child: Some(child),
            origin: loopback(invitation["origin"].as_str().unwrap()).to_owned(),
            spki: invitation["spki_sha256"].as_str().unwrap().to_owned(),
            code: invitation["code"].as_str().unwrap().to_owned(),
            action: 0,
        }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("server.log")).unwrap_or_default()
    }

    fn key(&mut self) -> String {
        self.action += 1;
        format!("5a5a5a5a-0000-4000-8000-{:012x}", self.action)
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Reply {
        // Codes, tokens and headers stay in the private stdin pipe.
        let mut config = Vec::new();
        let mut line = |k: &str, v: &str| {
            writeln!(config, "{k} = {}", serde_json::to_string(v).unwrap()).unwrap()
        };
        line("url", loopback(&format!("{}{path}", self.origin)));
        line("request", method);
        line("cacert", self.dir.join("tls-chain.pem").to_str().unwrap());
        line("pinnedpubkey", &format!("sha256//{}", self.spki));
        for (k, v) in headers {
            line("header", &format!("{k}: {v}"));
        }
        if let Some(body) = body {
            line("header", "Content-Type: application/json");
            line("header", "Expect:");
            line("data-binary", &body.to_string());
        }
        let mut curl = Command::new("curl")
            .args([
                "-q",
                "--silent",
                "--show-error",
                "--noproxy",
                "*",
                "--proto",
                "=https",
                "--http1.1",
                "--max-time",
                "30",
                "--include",
                "--config",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        curl.stdin.take().unwrap().write_all(&config).unwrap();
        let out = curl.wait_with_output().unwrap();
        assert!(out.status.success(), "TLS request failed");
        let at = out
            .stdout
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap();
        let head = std::str::from_utf8(&out.stdout[..at]).unwrap();
        let bytes = out.stdout[at + 4..].to_vec();
        let mut lines = head.lines();
        let status = lines
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let headers = lines
            .filter_map(|s| s.split_once(':'))
            .map(|(k, v)| (k.to_owned(), v.trim().to_owned()))
            .collect();
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Reply {
            status,
            headers,
            json,
            bytes,
        }
    }

    fn socket(&self, path: &str, auth: &str, protocol: &str) -> Ws {
        use tokio_rustls::rustls::{
            self,
            pki_types::{CertificateDer, ServerName, pem::PemObject},
        };
        use tungstenite::client::IntoClientRequest;
        let port = url::Url::parse(&self.origin).unwrap().port().unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_file(self.dir.join("tls-chain.pem")).unwrap())
            .unwrap();
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let config = rustls::ClientConfig::builder_with_provider(provider.into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let conn = rustls::ClientConnection::new(
            config.into(),
            ServerName::try_from("127.0.0.1").unwrap(),
        )
        .unwrap();
        let tcp = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let url = loopback(&format!("wss://127.0.0.1:{port}{path}")).to_owned();
        let mut request = url.into_client_request().unwrap();
        request
            .headers_mut()
            .insert("authorization", auth.parse().unwrap());
        request
            .headers_mut()
            .insert("sec-websocket-protocol", protocol.parse().unwrap());
        let (socket, _) = tungstenite::client(request, rustls::StreamOwned::new(conn, tcp))
            .unwrap_or_else(|_| panic!("the socket handshake failed"));
        socket
    }

    fn media(&mut self, auth: &str, purpose: &str, lanes: Value) -> Ws {
        let instance = self.key();
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("instance", &instance)
            .append_pair("purpose", purpose)
            .append_pair("initial", &json!({"request":1,"lanes":lanes}).to_string())
            .finish();
        let mut w = self.socket(&format!("/v0/media?{query}"), auth, "sw.media.v0");
        assert_eq!(
            next(&mut w),
            Got::Text(json!({"type":"accepted","request":1}))
        );
        w
    }

    /// Stop the server as the service manager would and wait for it to exit by itself.
    fn shut_down(&mut self) -> std::process::ExitStatus {
        let mut child = self.child.take().unwrap();
        let pid = rustix::process::Pid::from_raw(child.id() as i32).unwrap();
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "the shipped build did not stop within 20 s of SIGTERM:\n{}",
                    self.log()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
impl Drop for Shipped {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if std::thread::panicking() {
            eprintln!("shipped server log:\n{}", self.log());
        }
    }
}

#[derive(Debug, PartialEq)]
enum Got {
    Text(Value),
    Picture { key: bool, reset: bool },
    Closed(Option<(u16, String)>),
}
fn next(w: &mut Ws) -> Got {
    loop {
        match w.read() {
            Ok(tungstenite::Message::Text(t)) => {
                return Got::Text(serde_json::from_str(&t).unwrap());
            }
            Ok(tungstenite::Message::Binary(b)) => {
                if let sw_wire::Payload::Picture(p) = sw_wire::Record::decode(b).unwrap().payload {
                    return Got::Picture {
                        key: p.key,
                        reset: p.reset && !p.config.is_empty() && !p.data.is_empty(),
                    };
                }
            }
            Ok(tungstenite::Message::Close(frame)) => {
                return Got::Closed(frame.map(|c| (u16::from(c.code), c.reason.to_string())));
            }
            Ok(_) => {}
            Err(e) => panic!("socket read failed: {e}"),
        }
    }
}

fn wait_for<T>(what: &str, seconds: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
#[ignore = "builds the shipped binary and runs it under a loopback-only sandbox; run by name"]
fn the_shipped_build_records_plays_back_and_serves_on_loopback_without_test_hooks() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    // Nothing runs before the guard is proven.
    let profile = guard(&root);
    let binary = build();
    hookless(&binary, &profile);

    // Starts, pairs, signs in and serves health.
    let mut s = Shipped::start(&binary, &profile, &root);
    let code = s.code.clone();
    let key = s.key();
    let r = s.request(
        "POST",
        "/v0/pairings/redeem",
        &[("Idempotency-Key", &key)],
        Some(&json!({"code":code,"name":"Shipped test","delivery":"bearer"})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let owner = format!("Bearer {}", r.json["token"].as_str().unwrap());
    let h = [("Authorization", owner.as_str())];
    let session = s.request("GET", "/v0/session", &h, None);
    assert_eq!(session.status, 200, "{}", session.json);
    let user = session.json["user_id"].clone();
    let status = s.request("GET", "/v0/status", &h, None);
    assert_eq!(status.status, 200, "{}", status.json);
    assert_eq!(s.request("GET", "/v0/session", &[], None).status, 401);

    // A camera added by hand at a loopback address records.
    let cam = Fakecam::start(&profile, &root);
    let r = s.request(
        "PUT",
        &format!("/v0/credentials/{PAIR}"),
        &[h[0], ("If-None-Match", "*")],
        Some(&json!({"name":"Simulator","username":FAKECAM_USER,"password":FAKECAM_SECRET})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let stream = |subtype: u8| {
        loopback(&format!(
            "rtsp://127.0.0.1:{}/cam/realmonitor?channel=1&subtype={subtype}",
            cam.rtsp
        ))
        .to_owned()
    };
    let management = loopback(&format!(
        "http://127.0.0.1:{}/onvif/device_service",
        cam.http
    ))
    .to_owned();
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{CAMERA}"),
        &[h[0], ("If-None-Match", "*")],
        Some(&json!({
            "name":"Simulator","enabled":true,"credential_id":PAIR,
            "management":{"url":management,"driver":"dahua"},
            "endpoints":{"main":stream(0),"sub":stream(1)},
            "settings":{"main":[],"sub":[]},
        })),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let live_at = wait_for("the camera to record", 40, || {
        let r = s.request("GET", &format!("/v0/cameras/{CAMERA}/health"), &h, None);
        let main = &r.json["value"]["streams"]["main"];
        (r.status == 200 && main["state"] == "live")
            .then(|| main["last_picture_us"].as_i64().unwrap())
    });
    let (start, end) = wait_for("archive coverage", 40, || {
        let r = s.request(
            "GET",
            &format!(
                "/v0/cameras/{CAMERA}/coverage?stream=main&start_us={}&end_us={}",
                live_at - 60_000_000,
                now_us() + 60_000_000
            ),
            &h,
            None,
        );
        let item = r.json["items"].as_array()?.first()?.clone();
        let (start, end) = (item["start_us"].as_i64()?, item["end_us"].as_i64()?);
        (end - start >= 3_000_000).then_some((start, end))
    });

    // It serves live: a key picture that resets the decoder.
    let mut live = s.media(
        &owner,
        "live",
        json!([{"lane":1,"camera_id":CAMERA,"stream":"main","source":{"kind":"live"},"tracks":false,"codecs":["avc","hevc"]}]),
    );
    assert_eq!(
        next(&mut live),
        Got::Picture {
            key: true,
            reset: true
        }
    );
    drop(live);

    // It plays back: a seek inside the recording, then the pictures one credit allows.
    let mut archive = s.media(
        &owner,
        "archive",
        json!([{"lane":1,"camera_id":CAMERA,"stream":"main","source":{"kind":"recorded","range":{"start_us":start,"end_us":end}},"tracks":false,"codecs":["avc","hevc"]}]),
    );
    let send = |w: &mut Ws, request: u64, action: Value| {
        let v = json!({"type":"playback","lane":1,"request":request,"action":action});
        w.send(tungstenite::Message::text(v.to_string())).unwrap();
    };
    send(
        &mut archive,
        2,
        json!({"op":"seek","at_us":start + 1_000_000}),
    );
    let Got::Text(positioned) = next(&mut archive) else {
        panic!("expected a positioned reply")
    };
    assert_eq!(positioned["type"], "positioned", "{positioned}");
    send(
        &mut archive,
        3,
        json!({"op":"credit","for_request":2,"pictures":1}),
    );
    assert_eq!(
        next(&mut archive),
        Got::Text(json!({"type":"accepted","request":3}))
    );
    assert!(matches!(next(&mut archive), Got::Picture { .. }));
    drop(archive);

    // And it exports the same footage.
    let export = s.request(
        "GET",
        &format!(
            "/v0/cameras/{CAMERA}/export?stream=main&start_us={start}&end_us={}",
            start + 3_000_000
        ),
        &h,
        None,
    );
    assert_eq!(export.status, 200, "{}", export.json);
    let length: usize = export
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| v.parse().unwrap())
        .unwrap();
    assert!(length > 0 && export.bytes.len() == length);

    // A video plan previews against the camera.
    let key = s.key();
    let r = s.request(
        "POST",
        "/v0/video-plans",
        &[h[0], ("Idempotency-Key", &key)],
        Some(&json!({
            "targets":[{"camera_id":CAMERA,"version":1}],
            "stream":"main",
            "settings":[{"key":"bitrate_bps","value":2_048_000}],
        })),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    assert_eq!(
        r.json["value"]["outcomes"][0]["state"], "ready",
        "{}",
        r.json
    );

    // The credential deadline: sockets of a key that lapses in a few seconds close on their own, with no client
    // message and no clock change.
    let key = s.key();
    let r = s.request(
        "POST",
        "/v0/keys",
        &[h[0], ("Idempotency-Key", &key)],
        Some(
            &json!({"user_id":user,"name":"Short key","expires_us":now_us() + 4_000_000,
            "grants":[{"camera_id":CAMERA,"live":true,"playback":true}]}),
        ),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let short = format!("Bearer {}", r.json["token"].as_str().unwrap());
    let snapshot = s.request(
        "GET",
        "/v0/snapshot",
        &[("Authorization", short.as_str())],
        None,
    );
    assert_eq!(snapshot.status, 200, "{}", snapshot.json);
    let mut events = s.socket(
        &format!(
            "/v0/events?generation={}&after={}",
            snapshot.json["generation"].as_str().unwrap(),
            snapshot.json["revision"]
        ),
        &short,
        "sw.events.v0",
    );
    let mut media = s.media(&short, "live", json!([]));
    let opened = Instant::now();
    let unauthenticated = Got::Closed(Some((1008, "unauthenticated".into())));
    for w in [&mut media, &mut events] {
        let got = loop {
            match next(w) {
                Got::Text(_) => continue,
                other => break other,
            }
        };
        assert_eq!(got, unauthenticated);
    }
    assert!(opened.elapsed() < Duration::from_secs(15));

    // It shuts down cleanly.
    drop(cam);
    let exit = s.shut_down();
    let log = s.log();
    assert!(
        exit.success(),
        "the shipped build exited with {exit}:\n{log}"
    );
    assert!(!log.contains("panicked"), "{log}");
}
