//! Black-box client. Process setup uses private synthetic storage and runtime-assigned loopback ports.
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use sw_api::{Invitation, IssuedToken};

pub struct Service {
    pub dir: tempfile::TempDir,
    child: Child,
    pub invite: Invitation,
    pub origin: String,
    action: u64,
    env: Vec<(String, String)>,
}
impl Service {
    /// The running server's process id.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }
}
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub json: Value,
    pub bytes: Vec<u8>,
}
impl Reply {
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }
}
/// The recorder's standard error, appended across restarts to `server.log` in its data directory.
pub(crate) fn server_log(dir: &Path) -> fs::File {
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("server.log"))
        .unwrap()
}
/// The line `--version` prints only in a build with the test hooks (`sw_serve::BUILD`).
const HOOKS: &str = "test hooks: test-fixtures";

/// Panics unless `binary --version` reports the test hooks. This suite drives hooks a shipped build does not have,
/// and a shipped build answers a discovery request with real discovery on the local network, so it must never be run
/// against one. The suite only ever runs cargo's own build of the binary; there is deliberately no way to name another.
pub fn require_hooks(binary: &Path) {
    let out = Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .output();
    let says = match &out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).into_owned(),
        Err(e) => e.to_string(),
    };
    assert!(
        out.as_ref().is_ok_and(|o| o.status.success()) && says.lines().any(|l| l == HOOKS),
        "the API tests only run against a build with the test hooks (`{HOOKS}` in `--version`); {} printed {says:?}. \
         A build without them would answer discovery requests with real network discovery. Run the shipped build only \
         through tests/shipped.rs.",
        binary.display()
    );
}

pub(crate) fn command(dir: &Path) -> Command {
    static CHECKED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    let binary = Path::new(env!("CARGO_BIN_EXE_spywake"));
    CHECKED.get_or_init(|| require_hooks(binary));
    let mut c = Command::new(binary);
    c.arg("--data-dir").arg(dir);
    #[cfg(feature = "benchmark-fixture")]
    c.env("SW_BENCH_FIXTURE", dir);
    c
}

struct Starting(Option<Child>);
impl Drop for Starting {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Service {
    pub fn new() -> Self {
        Self::with_env(&[])
    }
    /// Start the recorder with extra environment variables, kept across restarts.
    pub fn with_env(env: &[(&str, &str)]) -> Self {
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut p = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        p.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        fs::write(
            dir.path().join("tls-chain.pem"),
            p.self_signed(&key).unwrap().pem(),
        )
        .unwrap();
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(dir.path().join("tls-key.pem"))
            .unwrap()
            .write_all(key.serialize_pem().as_bytes())
            .unwrap();
        let mut child = Starting(Some(
            command(dir.path())
                .envs(env.iter().cloned())
                .args(["run", "--listen", "127.0.0.1:0"])
                .stdout(Stdio::null())
                .stderr(server_log(dir.path()))
                .spawn()
                .unwrap(),
        ));
        // A ceiling for a server that never starts, not a measure of how fast it does: a starved machine is slow.
        let deadline = Instant::now() + Duration::from_secs(30);
        let payload = loop {
            assert!(
                child.0.as_mut().unwrap().try_wait().unwrap().is_none(),
                "recorder exited during startup"
            );
            if dir.path().join("control.sock").exists() {
                let result = command(dir.path()).arg("setup").output().unwrap();
                if result.status.success() {
                    break serde_json::from_slice::<Value>(&result.stdout).unwrap();
                }
            }
            assert!(Instant::now() < deadline, "local owner setup failed");
            std::thread::sleep(Duration::from_millis(25));
        };
        let invite: Invitation = serde_json::from_value(payload["invitation"].clone()).unwrap();
        assert_eq!(payload["certificate_sha256"].as_str().unwrap().len(), 95);
        let origin = invite.payload.origin.clone();
        Self {
            dir,
            child: child.0.take().unwrap(),
            invite,
            origin,
            action: 0,
            env,
        }
    }

    pub fn key(&mut self) -> String {
        self.action += 1;
        format!("11111111-0000-4000-8000-{:012x}", self.action)
    }
    pub fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Reply {
        let body = body.map(|v| ("application/json", v.to_string()));
        self.request_text(
            method,
            path,
            headers,
            body.as_ref().map(|(t, b)| (*t, b.as_str())),
        )
    }
    /// Send a request whose body is any text with the given `Content-Type`.
    pub fn request_text(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<(&str, &str)>,
    ) -> Reply {
        self.request_text_within(method, path, headers, body, 5)
    }
    /// [`Service::request`], waiting up to `seconds` for the answer instead of 5.
    pub fn request_within(
        &self,
        seconds: u32,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Reply {
        let body = body.map(|v| v.to_string());
        let body = body.as_deref().map(|b| ("application/json", b));
        self.request_text_within(method, path, headers, body, seconds)
    }
    /// [`Service::request_text`], waiting up to `seconds` for the answer instead of 5.
    pub fn request_text_within(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<(&str, &str)>,
        seconds: u32,
    ) -> Reply {
        // Keep codes, tokens and headers in the private stdin pipe, including while curl is running.
        let mut config = Vec::new();
        // Read after the command line's `--max-time 5`, so it takes its place.
        writeln!(config, "max-time = {seconds}").unwrap();
        if method == "HEAD" {
            // curl reads a body after a HEAD sent as a plain request; `head` tells it there is none.
            writeln!(config, "head").unwrap();
        }
        let mut line = |k: &str, v: &str| {
            writeln!(config, "{k} = {}", serde_json::to_string(v).unwrap()).unwrap()
        };
        line("url", &format!("{}{path}", self.origin));
        if method != "HEAD" {
            line("request", method);
        }
        line(
            "cacert",
            self.dir.path().join("tls-chain.pem").to_str().unwrap(),
        );
        line(
            "pinnedpubkey",
            &format!(
                "sha256//{}",
                String::from(self.invite.payload.spki_sha256.clone())
            ),
        );
        for (k, v) in headers {
            line("header", &format!("{k}: {v}"));
        }
        if let Some((content_type, text)) = body {
            line("header", &format!("Content-Type: {content_type}"));
            // No interim 100 Continue for large bodies: the reply parser reads one response head.
            line("header", "Expect:");
            line("data-binary", text);
        }
        let mut cmd = Command::new("curl")
            .args([
                "-q",
                "--silent",
                "--show-error",
                "--noproxy",
                "*",
                "--proto",
                "=https",
                "--http1.1",
                // A ceiling for a request that never answers, not a check on how long one takes.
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
        cmd.stdin.take().unwrap().write_all(&config).unwrap();
        let output = cmd.wait_with_output().unwrap();
        assert!(output.status.success(), "TLS request failed");
        let at = output
            .stdout
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap();
        let head = std::str::from_utf8(&output.stdout[..at]).unwrap();
        let bytes = output.stdout[at + 4..].to_vec();
        let body = std::str::from_utf8(&bytes).unwrap_or("");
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
            .map(|(k, v)| (k.into(), v.trim().into()))
            .collect();
        let json = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(body).unwrap_or_else(|_| Value::String(body.into()))
        };
        Reply {
            status,
            bytes,
            headers,
            json,
        }
    }

    pub fn owner(&mut self) -> (IssuedToken, String) {
        let key = self.key();
        let r = self.request(
            "POST",
            "/v0/pairings/redeem",
            &[("Idempotency-Key", &key)],
            Some(
                &json!({"code":self.invite.payload.code,"name":"Test device","delivery":"bearer"}),
            ),
        );
        assert_eq!(r.status, 201);
        let token: IssuedToken = serde_json::from_value(r.json).unwrap();
        let auth = format!("Bearer {}", token.token.as_ref().unwrap().expose());
        (token, auth)
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if std::thread::panicking() {
            eprintln!("recorder log:\n{}", self.log());
        }
    }
}

pub type Ws = tungstenite::WebSocket<
    tokio_rustls::rustls::StreamOwned<tokio_rustls::rustls::ClientConnection, std::net::TcpStream>,
>;

impl Service {
    /// Everything the recorder has written to standard error so far.
    pub fn log(&self) -> String {
        fs::read_to_string(self.dir.path().join("server.log")).unwrap_or_default()
    }
    /// A TLS connection to the service that trusts its certificate, with a three-second read timeout.
    pub fn tls(
        &self,
    ) -> tokio_rustls::rustls::StreamOwned<
        tokio_rustls::rustls::ClientConnection,
        std::net::TcpStream,
    > {
        use tokio_rustls::rustls::{
            self,
            pki_types::{CertificateDer, ServerName, pem::PemObject},
        };
        let url = url::Url::parse(&self.origin).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        let cert = CertificateDer::from_pem_file(self.dir.path().join("tls-chain.pem")).unwrap();
        roots.add(cert).unwrap();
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
        let tcp = std::net::TcpStream::connect(("127.0.0.1", url.port().unwrap())).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        rustls::StreamOwned::new(conn, tcp)
    }
    /// A media upgrade at its credential's cap of instances: the server accepts the upgrade and closes the socket with
    /// 4429 and the limit's name before any other message, so a browser can tell it from any other failed socket.
    pub fn refused_at_cap(&self, path: &str, auth: &str) {
        let mut w = self
            .try_socket(path, auth, "sw.media.v0")
            .unwrap_or_else(|status| panic!("the upgrade at the cap answered HTTP {status}"));
        w.get_ref()
            .sock
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        loop {
            match w.read() {
                Ok(tungstenite::Message::Close(Some(frame))) => {
                    assert_eq!(
                        (u16::from(frame.code), frame.reason.as_str()),
                        (4429, "media_instances_per_credential")
                    );
                    return;
                }
                Ok(tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_)) => {}
                other => panic!("expected the cap's close, got {other:?}"),
            }
        }
    }
    pub fn socket(&self, path: &str, auth: &str, protocol: &str) -> Ws {
        self.try_socket(path, auth, protocol).unwrap()
    }
    pub fn try_socket(&self, path: &str, auth: &str, protocol: &str) -> Result<Ws, u16> {
        self.try_socket_with(path, &[("authorization", auth)], protocol)
    }
    pub fn try_socket_with(
        &self,
        path: &str,
        headers: &[(&str, &str)],
        protocol: &str,
    ) -> Result<Ws, u16> {
        use tungstenite::client::IntoClientRequest;
        let url = url::Url::parse(&self.origin).unwrap();
        let stream = self.tls();
        let mut request = format!("wss://127.0.0.1:{}{path}", url.port().unwrap())
            .into_client_request()
            .unwrap();
        for (name, value) in headers {
            request.headers_mut().insert(
                tungstenite::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        request
            .headers_mut()
            .insert("sec-websocket-protocol", protocol.parse().unwrap());
        let (socket, reply) = match tungstenite::client(request, stream) {
            Ok(pair) => pair,
            Err(tungstenite::HandshakeError::Failure(tungstenite::Error::Http(response))) => {
                return Err(response.status().as_u16());
            }
            Err(_) => panic!("socket handshake failed without HTTP response"),
        };
        assert_eq!(reply.headers()["sec-websocket-protocol"], protocol);
        Ok(socket)
    }
}

impl Service {
    pub fn cli(&self, args: &[&str]) -> std::process::Output {
        command(self.dir.path()).args(args).output().unwrap()
    }
    /// Run a local command on a terminal of its own (`script` gives it one), typing `answer`.
    pub fn at_terminal(&self, args: &[&str], answer: &str) -> std::process::Output {
        let binary = env!("CARGO_BIN_EXE_spywake");
        let mut command = Command::new("script");
        if cfg!(target_os = "linux") {
            // util-linux's `script` takes the command as one line for the shell, and passes on its status only with -e.
            let dir = self.dir.path().to_str().unwrap();
            let line: Vec<_> = [binary, "--data-dir", dir]
                .iter()
                .chain(args)
                .map(|word| format!("'{}'", word.replace('\'', r"'\''")))
                .collect();
            command.args(["-q", "-e", "-c", &line.join(" "), "/dev/null"]);
        } else {
            command.args(["-q", "/dev/null", binary, "--data-dir"]);
            command.arg(self.dir.path()).args(args);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(answer.as_bytes()).unwrap();
        // `script` passes its input on until it ends; the command reads one line.
        std::thread::sleep(Duration::from_millis(500));
        drop(stdin);
        child.wait_with_output().unwrap()
    }
    /// `spywake camera remove --purge <key>` answered "y" at a terminal, through the running server or offline:
    /// the CLI's one way to remove a camera.
    pub fn purge_camera(&self, key: &str) {
        let out = self.at_terminal(&["camera", "remove", "--purge", key], "y\n");
        assert!(out.status.success(), "{out:?}");
    }
    /// Run a local command with `env` set.
    pub fn cli_env(&self, env: &[(&str, &str)], args: &[&str]) -> std::process::Output {
        command(self.dir.path())
            .envs(env.iter().copied())
            .args(args)
            .output()
            .unwrap()
    }
    /// Run a local command from the working directory `cwd`.
    pub fn cli_in(&self, cwd: &Path, args: &[&str]) -> std::process::Output {
        command(self.dir.path())
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap()
    }
    /// Run a local command with `input` on its standard input.
    pub fn cli_with_input(&self, args: &[&str], input: &str) -> std::process::Output {
        use std::io::Write;
        let mut child = command(self.dir.path())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
    /// Whether the recorder process is still running.
    pub fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }
    pub fn stop(&mut self) {
        terminate(&mut self.child);
    }
    /// Stops the server as [`Service::stop`] does and says whether it ended within `limit`; one that did not is killed.
    pub fn stop_within(&mut self, limit: Duration) -> bool {
        if self.child.try_wait().unwrap().is_some() {
            return true;
        }
        let pid = rustix::process::Pid::from_raw(self.child.id() as i32).unwrap();
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if self.child.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        false
    }
    /// Stops the server and starts it again on the same data, expecting the start to fail by itself: whether the new
    /// process ended within `limit` (one that did not is killed).
    pub fn restart_failing_within(&mut self, limit: Duration) -> bool {
        terminate(&mut self.child);
        let url = url::Url::parse(&self.origin).unwrap();
        let addr = format!("127.0.0.1:{}", url.port().unwrap());
        self.child = command(self.dir.path())
            .envs(self.env.iter().cloned())
            .args(["run", "--listen", &addr])
            .stdout(Stdio::null())
            .stderr(server_log(self.dir.path()))
            .spawn()
            .unwrap();
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if self.child.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        false
    }
    pub fn restart(&mut self, clean: bool) {
        if clean {
            terminate(&mut self.child);
        } else {
            self.child.kill().unwrap();
            self.child.wait().unwrap();
        }
        let url = url::Url::parse(&self.origin).unwrap();
        let addr = format!("127.0.0.1:{}", url.port().unwrap());
        self.child = command(self.dir.path())
            .envs(self.env.iter().cloned())
            .args(["run", "--listen", &addr])
            .stdout(Stdio::null())
            .stderr(server_log(self.dir.path()))
            .spawn()
            .unwrap();
        // A ceiling for a server that never comes back, not a check on how fast it does.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "recorder failed on restart"
            );
            if self.cli(&["status"]).status.success() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "private control unavailable after restart"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
fn terminate(child: &mut Child) {
    if child.try_wait().unwrap().is_none() {
        let pid = rustix::process::Pid::from_raw(child.id() as i32).unwrap();
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
        child.wait().unwrap();
    }
}

pub struct Simulator {
    child: Child,
    pub port: u16,
}
impl Simulator {
    pub fn new(count: u16) -> Self {
        Self::with(count, &[])
    }
    /// A simulator given `extra` arguments as well, such as `--skip-keyframes` for main streams with 12 s and 30 s
    /// between keys.
    pub fn with(count: u16, extra: &[&str]) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/camsim/camsim.py");
        let child = Command::new("python3")
            .arg(path)
            .args([
                "serve",
                "--mix",
                "mixed",
                "--cameras",
                &count.to_string(),
                "--bind",
                "127.0.0.1",
                "--port",
                &port.to_string(),
            ])
            .args(extra)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self { child, port }
    }
}
impl Drop for Simulator {
    fn drop(&mut self) {
        terminate(&mut self.child);
    }
}
