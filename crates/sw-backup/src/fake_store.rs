//! Tests only: a small store that speaks as much S3 as copies need, in this process. It checks every signature and every
//! MD5, and behaves as it is told to.
use crate::s3::{Target, hex};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Mutex, MutexGuard},
};

/// How the store behaves, and what it has.
#[derive(Default)]
pub struct Shelf {
    /// Each version of each file, the newest last.
    pub files: BTreeMap<String, Vec<File>>,
    /// The names of the files as they came.
    pub order: Vec<String>,
    /// It takes locks, and keeps versions.
    pub locks: bool,
    /// A rule of the bucket itself that nothing in it is replaced or deleted.
    pub held: bool,
    /// The key may not delete.
    pub adds_only: bool,
    /// The key may lift a lock.
    pub lifts: bool,
    /// Answers every upload with this status and code.
    pub refuses: Option<(u16, &'static str)>,
    /// Answers locked uploads so, and takes the others.
    pub refuses_locked: Option<(u16, &'static str)>,
    /// The bucket's own rules, as it answers with them. None when the key may not look.
    pub rules: Option<&'static str>,
    /// Closes the connection in the middle of the next uploads, this many times.
    pub cuts: usize,
    /// Forgets to answer: keeps the next upload, and closes the connection.
    pub mute: usize,
}

/// A file in the store.
#[derive(Clone)]
pub struct File {
    /// Its contents.
    pub body: Vec<u8>,
    /// Its lock, as it was asked for: the kind and the end.
    pub lock: Option<(String, String)>,
}

/// The store, for as long as the test runs.
pub struct FakeStore {
    at: SocketAddr,
    shelf: Arc<Mutex<Shelf>>,
}

const SECRET: &str = "a made-up secret";

impl FakeStore {
    /// Opens one on a port of its own.
    pub fn open(shelf: Shelf) -> std::io::Result<FakeStore> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let at = listener.local_addr()?;
        let shelf = Arc::new(Mutex::new(shelf));
        let own = shelf.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let shelf = own.clone();
                std::thread::spawn(move || while answer(&stream, &shelf).unwrap_or(false) {});
            }
        });
        Ok(FakeStore { at, shelf })
    }

    /// Where it is, with the key it takes.
    pub fn target(&self) -> Target {
        Target {
            endpoint: format!("http://{}", self.at),
            region: "test-1".into(),
            bucket: "copies".into(),
            key_id: "made-up-key".into(),
            secret: SECRET.into(),
        }
    }

    /// What it has and how it behaves.
    pub fn shelf(&self) -> MutexGuard<'_, Shelf> {
        self.shelf.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Answers a request. `false` when the connection is to end.
fn answer(stream: &TcpStream, shelf: &Mutex<Shelf>) -> std::io::Result<bool> {
    let mut from = BufReader::new(stream);
    let mut line = String::new();
    if from.read_line(&mut line)? == 0 {
        return Ok(false);
    }
    let mut first = line.split_whitespace().map(str::to_owned);
    let (method, whole) = (
        first.next().unwrap_or_default(),
        first.next().unwrap_or_default(),
    );
    let mut headers = BTreeMap::new();
    loop {
        line.clear();
        from.read_line(&mut line)?;
        match line.trim_end().split_once(':') {
            Some((name, value)) => {
                headers.insert(name.to_lowercase(), value.trim().to_owned());
            }
            None => break,
        }
    }
    let header = |name: &str| headers.get(name).cloned().unwrap_or_default();
    let mut body = vec![0; header("content-length").parse().unwrap_or(0)];
    {
        let mut shelf = lock(shelf);
        if method == "PUT" && shelf.cuts > 0 {
            shelf.cuts -= 1;
            return Ok(false);
        }
    }
    from.read_exact(&mut body)?;
    let mut shelf = lock(shelf);
    let (path, query) = whole.split_once('?').unwrap_or((&whole, ""));
    let (path, query) = (path.to_owned(), query.to_owned());
    let reply = |status: u16, extra: &str, code: &str, text: &[u8]| {
        let error = format!("<Error><Code>{code}</Code></Error>");
        let body = if code.is_empty() || method == "HEAD" {
            text
        } else {
            error.as_bytes()
        };
        let length = match extra.contains("content-length") {
            true => String::new(),
            false => format!("content-length: {}\r\n", body.len()),
        };
        let mut to = stream;
        write!(to, "HTTP/1.1 {status} X\r\n{length}{extra}\r\n")?;
        if method != "HEAD" {
            to.write_all(body)?;
        }
        std::io::Result::Ok(true)
    };
    if !signed(&method, &path, &query, &headers, &body) {
        return reply(403, "", "SignatureDoesNotMatch", b"");
    }
    let name = decode(path.trim_start_matches("/copies").trim_start_matches('/'));
    match method.as_str() {
        "PUT" => {
            if let Some((status, code)) = shelf.refuses {
                return reply(status, "", code, b"");
            }
            let mode = header("x-amz-object-lock-mode");
            if let Some((status, code)) = shelf.refuses_locked.filter(|_| !mode.is_empty()) {
                return reply(status, "", code, b"");
            }
            if !mode.is_empty() && !shelf.locks {
                return reply(400, "", "InvalidRequest", b"");
            }
            if header("content-md5") != md5(&body) {
                return reply(400, "", "BadDigest", b"");
            }
            if shelf.held && shelf.files.contains_key(&name) {
                return reply(409, "", "ObjectLockedByBucketPolicy", b"");
            }
            let until = header("x-amz-object-lock-retain-until-date");
            let lock = (!mode.is_empty()).then_some((mode.clone(), until));
            shelf.order.push(name.clone());
            let versions = shelf.files.entry(name).or_default();
            versions.push(File { body, lock });
            let version = versions.len();
            if shelf.mute > 0 {
                shelf.mute -= 1;
                return Ok(false);
            }
            let version = match shelf.locks {
                true => format!("x-amz-version-id: {version}\r\n"),
                false => String::new(),
            };
            reply(200, &version, "", b"")
        }
        "GET" if name.is_empty() && query.starts_with("lifecycle") => match shelf.rules {
            Some("") => reply(404, "", "NoSuchLifecycleConfiguration", b""),
            Some(rules) => reply(200, "", "", rules.as_bytes()),
            None => reply(403, "", "AccessDenied", b""),
        },
        "GET" if name.is_empty() => {
            let prefix = query.split('&').find_map(|q| q.strip_prefix("prefix="));
            let prefix = decode(prefix.unwrap_or_default());
            let found: String = shelf
                .files
                .iter()
                .filter(|(name, _)| name.starts_with(&prefix))
                .filter_map(|(name, files)| {
                    let size = files.last()?.body.len();
                    Some(format!(
                        "<Contents><Key>{name}</Key><Size>{size}</Size></Contents>"
                    ))
                })
                .collect();
            reply(200, "", "", format!("<List>{found}</List>").as_bytes())
        }
        "GET" | "HEAD" => match shelf.files.get(&name).and_then(|f| f.last()) {
            Some(file) => {
                let lock = file.lock.as_ref().map(|(mode, until)| {
                    format!("x-amz-object-lock-mode: {mode}\r\nx-amz-object-lock-retain-until-date: {until}\r\n")
                });
                let size = format!("content-length: {}\r\n", file.body.len());
                reply(200, &(size + &lock.unwrap_or_default()), "", &file.body)
            }
            None => reply(404, "", "NoSuchKey", b""),
        },
        "DELETE" => {
            if shelf.held {
                return reply(409, "", "ObjectLockedByBucketPolicy", b"");
            }
            if shelf.adds_only {
                return reply(403, "", "AccessDenied", b"");
            }
            let lift = shelf.lifts && !header("x-amz-bypass-governance-retention").is_empty();
            let locked = shelf.files.get(&name).and_then(|f| f.last());
            if locked.is_some_and(|f| f.lock.is_some()) && !lift {
                return reply(403, "", "AccessDenied", b"");
            }
            shelf.files.remove(&name);
            reply(204, "", "", b"")
        }
        _ => reply(405, "", "MethodNotAllowed", b""),
    }
}

fn lock(shelf: &Mutex<Shelf>) -> MutexGuard<'_, Shelf> {
    shelf.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the request is signed with the key, over just these headers and this body.
fn signed(
    method: &str,
    path: &str,
    query: &str,
    headers: &BTreeMap<String, String>,
    body: &[u8],
) -> bool {
    let given = headers.get("authorization").cloned().unwrap_or_default();
    let names = given
        .split("SignedHeaders=")
        .nth(1)
        .and_then(|rest| rest.split(',').next())
        .unwrap_or_default();
    let get = |name: &str| headers.get(name).cloned().unwrap_or_default();
    let covered: Vec<(&str, String)> = names.split(';').map(|n| (n, get(n))).collect();
    let sum = hex(&Sha256::digest(body));
    let target = Target {
        endpoint: String::new(),
        region: "test-1".into(),
        bucket: String::new(),
        key_id: "made-up-key".into(),
        secret: SECRET.into(),
    };
    let stamp = get("x-amz-date");
    let wanted = crate::s3::authorization(&target, method, path, query, covered, &sum, &stamp);
    given == wanted && get("x-amz-content-sha256") == sum
}

fn md5(body: &[u8]) -> String {
    crate::s3::md5_of(body)
}

fn decode(text: &str) -> String {
    let mut out = vec![];
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let pair = [bytes.next().unwrap_or(b'0'), bytes.next().unwrap_or(b'0')];
            let pair = String::from_utf8_lossy(&pair).into_owned();
            out.push(u8::from_str_radix(&pair, 16).unwrap_or(b'?'));
        } else {
            out.push(b);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
