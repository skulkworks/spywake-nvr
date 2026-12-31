//! Tests only: a model download host on 127.0.0.1, HTTPS with a certificate from a test authority made by `rcgen` that
//! only the test's own client trusts. It serves the archives a test puts in it, records every request's headers, and
//! can be told to misbehave: cut a body halfway, ignore `Range`, answer a `Range` with the wrong `Content-Range` or a
//! `416`, send more bytes than the file holds (with or without a `Content-Length`), refuse connections, or hold its
//! first answer until the test lets it go. The unit tests include it from here, and the
//! server's API tests by path.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::{self, ServerConfig};

/// How the host answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// As a well-behaved host does: `206` for a `Range`, `416` for a range past the end.
    Serve,
    /// Its next answer sends the full `Content-Length` but only the first half of the body, then drops the
    /// connection; after that it serves.
    CutOnce,
    /// Answers `200` with the whole file whatever `Range` asks.
    IgnoreRange,
    /// Sends this many bytes more than the file holds, with a `Content-Length` that says so.
    Longer(usize),
    /// Closes every connection as it arrives, before TLS: the host is down.
    Down,
    /// Holds its next answer until [`Host::release`], then serves.
    HoldOnce,
    /// Its next answer to a `Range` is a `206` with the rest of the file and a `Content-Range` that is wrong as the
    /// [`RangeField`] says; after that it serves.
    RangeOffOnce(RangeField),
    /// Its next answer to a `Range` is a `416`; after that it serves.
    UnsatisfiableOnce,
    /// Answers `200` with this many bytes more than the file holds and no `Content-Length`, the body ending where the
    /// connection closes.
    LongerUnsized(usize),
}

/// How a `Content-Range: bytes <start>-<end>/<total>` is wrong: one field one more than it should be, or the header
/// malformed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeField {
    /// The first byte one more.
    Start,
    /// The last byte one more.
    End,
    /// The file's length one more.
    Total,
    /// No field: the start written with a `+` sign, `bytes +<start>-<end>/<total>`.
    Signed,
    /// No field: the right header, then a second `Content-Range` giving another start.
    Doubled,
}

/// One request the host received: its path and its headers, names in lowercase, in order.
#[derive(Clone, Debug)]
pub struct Request {
    /// The request target.
    pub path: String,
    /// Every header line.
    pub headers: Vec<(String, String)>,
}

impl Request {
    /// The value of header `name` (lowercase).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

struct State {
    files: HashMap<String, Vec<u8>>,
    mode: Mode,
    requests: Vec<Request>,
    connections: usize,
}

/// The running host; stops with its runtime when dropped.
pub struct Host {
    /// The base address, `https://127.0.0.1:<port>/`.
    pub base: String,
    /// The test authority's certificate in PEM: the only root the test client trusts.
    pub root_pem: String,
    state: Arc<Mutex<State>>,
    release: Arc<tokio::sync::Notify>,
    _runtime: tokio::runtime::Runtime,
}

impl Host {
    /// Starts a host on a free loopback port.
    pub fn start() -> Host {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (acceptor, root_pem) = tls();
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State {
            files: HashMap::new(),
            mode: Mode::Serve,
            requests: vec![],
            connections: 0,
        }));
        let release = Arc::new(tokio::sync::Notify::new());
        let (s, r) = (state.clone(), release.clone());
        runtime.spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    continue;
                };
                let down = {
                    let mut s = s.lock().unwrap();
                    s.connections += 1;
                    s.mode == Mode::Down
                };
                if down {
                    drop(stream);
                    continue;
                }
                let (acceptor, s, r) = (acceptor.clone(), s.clone(), r.clone());
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor.accept(stream).await {
                        let _ = answer(tls, s, r).await;
                    }
                });
            }
        });
        Host {
            base: format!("https://127.0.0.1:{port}/"),
            root_pem,
            state,
            release,
            _runtime: runtime,
        }
    }

    /// Serves `bytes` at `path` (below the base, no leading `/`).
    pub fn put(&self, path: &str, bytes: Vec<u8>) {
        self.state
            .lock()
            .unwrap()
            .files
            .insert(format!("/{path}"), bytes);
    }

    /// Serves nothing at `path` any more.
    pub fn remove(&self, path: &str) {
        self.state.lock().unwrap().files.remove(&format!("/{path}"));
    }

    /// Changes how the host answers.
    pub fn set_mode(&self, mode: Mode) {
        self.state.lock().unwrap().mode = mode;
    }

    /// Lets an answer held by [`Mode::HoldOnce`] go.
    pub fn release(&self) {
        self.release.notify_one();
    }

    /// Every connection so far, refused ones included.
    pub fn connections(&self) -> usize {
        self.state.lock().unwrap().connections
    }

    /// Every request so far.
    pub fn requests(&self) -> Vec<Request> {
        self.state.lock().unwrap().requests.clone()
    }
}

/// Reads one request, records it, and answers it as the mode says; the connection is closed after the answer.
async fn answer(
    mut tls: tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    state: Arc<Mutex<State>>,
    release: Arc<tokio::sync::Notify>,
) -> std::io::Result<()> {
    let mut head = vec![];
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if tls.read(&mut byte).await? == 0 || head.len() > 16_384 {
            return Ok(());
        }
        head.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = text.split("\r\n");
    let path = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .unwrap_or("")
        .to_owned();
    let headers: Vec<(String, String)> = lines
        .filter(|l| !l.is_empty())
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let request = Request { path, headers };
    let (file, mode) = {
        let mut s = state.lock().unwrap();
        s.requests.push(request.clone());
        let mode = s.mode;
        if matches!(
            mode,
            Mode::CutOnce | Mode::HoldOnce | Mode::RangeOffOnce(_) | Mode::UnsatisfiableOnce
        ) {
            s.mode = Mode::Serve;
        }
        (s.files.get(&request.path).cloned(), mode)
    };
    if mode == Mode::HoldOnce {
        release.notified().await;
    }
    let Some(file) = file else {
        return respond(&mut tls, "404 Not Found", &[], b"").await;
    };
    let start = request
        .header("range")
        .and_then(|r| r.strip_prefix("bytes="))
        .and_then(|r| r.strip_suffix('-'))
        .and_then(|r| r.parse::<usize>().ok());
    match (start, mode) {
        (Some(_), Mode::UnsatisfiableOnce) => {
            let range = format!("bytes */{}", file.len());
            respond(
                &mut tls,
                "416 Range Not Satisfiable",
                &[("Content-Range", &range)],
                b"",
            )
            .await
        }
        (Some(start), Mode::RangeOffOnce(field)) if start < file.len() => {
            let (mut first, mut last, mut total) = (start, file.len() - 1, file.len());
            match field {
                RangeField::Start => first += 1,
                RangeField::End => last += 1,
                RangeField::Total => total += 1,
                RangeField::Signed | RangeField::Doubled => {}
            }
            let range = match field {
                RangeField::Signed => format!("bytes +{first}-{last}/{total}"),
                _ => format!("bytes {first}-{last}/{total}"),
            };
            let other = format!("bytes {}-{last}/{total}", first + 1);
            let mut headers = vec![("Content-Range", range.as_str())];
            if field == RangeField::Doubled {
                headers.push(("Content-Range", other.as_str()));
            }
            respond(&mut tls, "206 Partial Content", &headers, &file[start..]).await
        }
        (Some(start), m) if m != Mode::IgnoreRange && !matches!(m, Mode::LongerUnsized(_)) => {
            if start >= file.len() {
                let range = format!("bytes */{}", file.len());
                return respond(
                    &mut tls,
                    "416 Range Not Satisfiable",
                    &[("Content-Range", &range)],
                    b"",
                )
                .await;
            }
            let range = format!("bytes {start}-{}/{}", file.len() - 1, file.len());
            respond(
                &mut tls,
                "206 Partial Content",
                &[("Content-Range", &range)],
                &file[start..],
            )
            .await
        }
        (_, Mode::CutOnce) => {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                file.len()
            );
            tls.write_all(head.as_bytes()).await?;
            tls.write_all(&file[..file.len() / 2]).await?;
            tls.flush().await?;
            // Dropped without a TLS close: the body is cut.
            Ok(())
        }
        (_, Mode::LongerUnsized(extra)) => {
            let head = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
            tls.write_all(head.as_bytes()).await?;
            tls.write_all(&file).await?;
            tls.write_all(&vec![0xAB; extra]).await?;
            tls.flush().await?;
            tls.shutdown().await
        }
        (_, Mode::Longer(extra)) => {
            let mut body = file;
            body.extend(std::iter::repeat_n(0xAB, extra));
            respond(&mut tls, "200 OK", &[], &body).await
        }
        _ => respond(&mut tls, "200 OK", &[], &file).await,
    }
}

async fn respond(
    tls: &mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    status: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    tls.write_all(head.as_bytes()).await?;
    tls.write_all(body).await?;
    tls.flush().await?;
    tls.shutdown().await
}

/// A test authority and a leaf certificate for 127.0.0.1 signed by it: the acceptor, and the authority in PEM.
fn tls() -> (TlsAcceptor, String) {
    use rcgen::{
        BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
        KeyUsagePurpose,
    };
    let ca_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca_pem = ca_params.self_signed(&ca_key).unwrap().pem();
    let issuer = Issuer::new(ca_params, ca_key);
    let leaf_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let mut leaf_params = CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    let leaf = leaf_params.signed_by(&leaf_key, &issuer).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
        )
        .unwrap();
    (TlsAcceptor::from(Arc::new(config)), ca_pem)
}

/// A fake package's files: `model.mlmodelc/` of a few bytes, `classes.toml`, and a `manifest.json` with its true
/// `package_sha256`, family `fake` (which the analysis test hook runs with a fake detector) and licence `licence`.
pub fn package_files(name: &str, version: &str, licence: &str) -> Vec<(String, Vec<u8>)> {
    let classes = b"[labels]\n0 = 1\n".to_vec();
    let model = b"not a model".to_vec();
    let weights = format!("weights of {name}@{version}").into_bytes();
    let hash = sw_vision::package_sha256(&[
        ("classes.toml".to_owned(), classes.clone()),
        ("model.mlmodelc/model.mil".to_owned(), model.clone()),
        (
            "model.mlmodelc/weights/weight.bin".to_owned(),
            weights.clone(),
        ),
    ]);
    let manifest = serde_json::json!({
        "name": name, "version": version, "family": "fake", "input": 512, "letterbox": "black",
        "compute": ["gpu"], "licence": licence, "source": "https://example.invalid/source",
        "checkpoint_url": "https://example.invalid/checkpoint", "checkpoint_sha256": "a".repeat(64),
        "classes": "coco", "converter": {}, "built": "2026-12-17", "package_sha256": hash,
    });
    package_files_with(manifest, classes, model, weights)
}

/// The Neural Engine package `<model>-ane` of [`package_files`]' model: the same checkpoint, built for `ane`.
pub fn neural_package_files(model: &str, version: &str) -> Vec<(String, Vec<u8>)> {
    let mut files = package_files(&format!("{model}-ane"), version, "MIT");
    for (path, bytes) in &mut files {
        if path == "manifest.json" {
            let mut manifest: serde_json::Value = serde_json::from_slice(bytes).unwrap();
            manifest["compute"] = serde_json::json!(["ane", "all"]);
            *bytes = manifest.to_string().into_bytes();
        }
    }
    files
}

/// [`package_files`] with its manifest's `field` set to `value` (which leaves the package hash alone).
pub fn package_files_where(
    name: &str,
    version: &str,
    field: &str,
    value: &str,
) -> Vec<(String, Vec<u8>)> {
    let mut files = package_files(name, version, "MIT");
    for (path, bytes) in &mut files {
        if path == "manifest.json" {
            let mut manifest: serde_json::Value = serde_json::from_slice(bytes).unwrap();
            manifest[field] = serde_json::Value::String(value.to_owned());
            *bytes = manifest.to_string().into_bytes();
        }
    }
    files
}

fn package_files_with(
    manifest: serde_json::Value,
    classes: Vec<u8>,
    model: Vec<u8>,
    weights: Vec<u8>,
) -> Vec<(String, Vec<u8>)> {
    vec![
        ("classes.toml".to_owned(), classes),
        (
            "manifest.json".to_owned(),
            manifest.to_string().into_bytes(),
        ),
        ("model.mlmodelc/model.mil".to_owned(), model),
        ("model.mlmodelc/weights/weight.bin".to_owned(), weights),
    ]
}

/// The package hash `package_files` wrote into its manifest.
pub fn package_hash(files: &[(String, Vec<u8>)]) -> String {
    let manifest = files.iter().find(|(p, _)| p == "manifest.json").unwrap();
    let value: serde_json::Value = serde_json::from_slice(&manifest.1).unwrap();
    value["package_sha256"].as_str().unwrap().to_owned()
}

/// A ustar archive of `files` as `publish.sh` lays one out (sorted, directories before what they hold, owner and
/// times 0), written here by hand; `extra` headers (already sealed, with their data) are appended before the end.
pub fn archive(files: &[(String, Vec<u8>)], extra: &[u8]) -> Vec<u8> {
    let mut entries: Vec<(String, Option<Vec<u8>>)> = vec![];
    let mut dirs = std::collections::BTreeSet::new();
    for (path, _) in files {
        let mut at = String::new();
        let parts: Vec<&str> = path.split('/').collect();
        for part in &parts[..parts.len() - 1] {
            at = if at.is_empty() {
                (*part).to_owned()
            } else {
                format!("{at}/{part}")
            };
            dirs.insert(at.clone());
        }
    }
    for dir in dirs {
        entries.push((dir, None));
    }
    for (path, bytes) in files {
        entries.push((path.clone(), Some(bytes.clone())));
    }
    entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut out = vec![];
    for (path, data) in &entries {
        match data {
            Some(data) => {
                out.extend(header(path, b'0', data.len() as u64));
                out.extend(data);
                out.resize(out.len().div_ceil(512) * 512, 0);
            }
            None => out.extend(header(&format!("{path}/"), b'5', 0)),
        }
    }
    out.extend(extra);
    out.extend([0u8; 1024]);
    out
}

/// One sealed ustar header for `name` (at most 100 bytes).
pub fn header(name: &str, kind: u8, size: u64) -> [u8; 512] {
    let mut h = [0u8; 512];
    h[..name.len()].copy_from_slice(name.as_bytes());
    h[100..108].copy_from_slice(if kind == b'5' {
        b"0000755\0"
    } else {
        b"0000644\0"
    });
    h[108..116].copy_from_slice(b"0000000\0");
    h[116..124].copy_from_slice(b"0000000\0");
    h[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
    h[136..148].copy_from_slice(b"00000000000\0");
    h[156] = kind;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].copy_from_slice(b"        ");
    let sum: u64 = h.iter().map(|&b| u64::from(b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    h
}

/// The hex SHA-256 of `bytes`.
pub fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A catalogue entry's TOML for an archive of `archive`'s bytes, at its usual path.
pub fn entry_toml(
    name: &str,
    version: &str,
    archive: &[u8],
    package_sha256: &str,
    extra: &str,
) -> String {
    format!(
        "[[model]]\nname = \"{name}\"\nversion = \"{version}\"\nplatform = \"macos-arm64-coreml\"\npath = \"macos-arm64-coreml/{name}/{version}.tar\"\nsize = {}\nsha256 = \"{}\"\npackage_sha256 = \"{package_sha256}\"\nlicence = \"MIT\"\nmin_os = \"12.0\"\n{extra}\n",
        archive.len(),
        sha256(archive)
    )
}
