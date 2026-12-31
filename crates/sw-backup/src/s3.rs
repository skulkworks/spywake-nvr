//! The few requests a store that speaks S3 needs to hear, signed by hand (AWS Signature Version 4), and the limit that
//! every upload takes its turn from. An upload is signed over its bytes and carries their MD5, so a damaged one is refused.
use crate::Fault;
use bytes::Bytes;
use md5::Md5;
use reqwest::{Client, Method};
use ring::hmac;
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    task::Poll,
    time::{Duration, Instant},
};

/// What the store is told is asking. It says nothing about whose it is.
const USER_AGENT: &str = "backup-client/1";
/// How much of an upload goes at a time.
const PIECE: usize = 16 * 1024;
/// Without a sign of life for this long, a request is given up.
const SILENT: Duration = Duration::from_secs(60);
/// How much of an answer that isn't a file is read.
const ANSWER: usize = 4 << 20;
/// Small uploads go first, but a large one under way still gets a piece through this often: a store gives up on an upload
/// that stands still (Backblaze with `RequestTimeout`, 29 December 2026).
const TRICKLE: Duration = Duration::from_millis(250);

/// Where a store is and how to sign in to it. Its debug text leaves the secret out.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Target {
    /// Like `https://s3.us-west-004.backblazeb2.com`, with nothing behind the name.
    pub endpoint: String,
    /// The region a signature names.
    pub region: String,
    /// The bucket.
    pub bucket: String,
    /// The storage key's ID.
    pub key_id: String,
    /// The storage key itself.
    pub secret: String,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.endpoint, self.bucket)
    }
}

/// The upload limit, shared by everything that goes to a store. Small things go before large ones.
#[derive(Clone)]
pub struct Limit(Arc<Mutex<Allowance>>);

struct Allowance {
    /// Bytes a second; 0 for no limit.
    rate: f64,
    /// When the next piece may go.
    free: Instant,
    /// Small uploads under way.
    small: usize,
    /// When a large one last got a piece through.
    large: Option<Instant>,
}

impl Limit {
    /// `bits` a second, 0 for no limit.
    pub fn new(bits: u64) -> Limit {
        Limit(Arc::new(Mutex::new(Allowance {
            rate: bits as f64 / 8.0,
            free: Instant::now(),
            small: 0,
            large: None,
        })))
    }

    fn lock(&self) -> MutexGuard<'_, Allowance> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Changes it, also for what is on its way.
    pub fn set(&self, bits: u64) {
        self.lock().rate = bits as f64 / 8.0;
    }

    /// When `n` bytes may go, or when to ask again. At most 50 ms of unused allowance is saved up.
    fn turn(&self, n: usize, small: bool) -> Result<Instant, Instant> {
        let mut a = self.lock();
        let now = Instant::now();
        if !small && a.small > 0 && a.large.is_some_and(|at| now < at + TRICKLE) {
            return Err(now + Duration::from_millis(20));
        }
        if a.rate <= 0.0 {
            if !small {
                a.large = Some(now);
            }
            return Ok(now);
        }
        let from = a
            .free
            .max(now.checked_sub(Duration::from_millis(50)).unwrap_or(now));
        // Never booked further ahead than this, so a new limit counts soon.
        if from > now + Duration::from_millis(200) {
            return Err(now + Duration::from_millis(100));
        }
        a.free = from + Duration::from_secs_f64(n as f64 / a.rate);
        if !small {
            a.large = Some(now);
        }
        Ok(from)
    }
}

/// Counts a small upload while it is under way.
struct Small(Limit);
impl Small {
    fn new(limit: &Limit) -> Small {
        limit.lock().small += 1;
        Small(limit.clone())
    }
}
impl Drop for Small {
    fn drop(&mut self) {
        self.0.lock().small -= 1;
    }
}

/// A request's body, handed over in pieces, each at its turn.
struct Paced {
    data: Bytes,
    limit: Limit,
    small: Option<Small>,
    /// Milliseconds since the start of the request when the last piece was taken.
    moved: Arc<AtomicU64>,
    started: Instant,
    wait: Option<Pin<Box<tokio::time::Sleep>>>,
    /// The wait is for asking again, not for sending.
    ask: bool,
}

impl http_body::Body for Paced {
    type Data = Bytes;
    type Error = std::convert::Infallible;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        if self.data.is_empty() {
            self.small = None;
            return Poll::Ready(None);
        }
        let n = self.data.len().min(PIECE);
        loop {
            if self.wait.is_none() {
                let turn = self.limit.turn(n, self.small.is_some());
                self.ask = turn.is_err();
                let at = turn.unwrap_or_else(|again| again);
                // A timer waits out the millisecond even when nothing is left to wait for.
                if !self.ask && at <= Instant::now() {
                    break;
                }
                self.wait = Some(Box::pin(tokio::time::sleep_until(at.into())));
            }
            if let Some(wait) = &mut self.wait
                && wait.as_mut().poll(cx).is_pending()
            {
                // Waiting for its turn isn't silence.
                self.mark();
                return Poll::Pending;
            }
            self.wait = None;
            if !self.ask {
                break;
            }
        }
        self.mark();
        Poll::Ready(Some(Ok(http_body::Frame::data(self.data.split_to(n)))))
    }
    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact(self.data.len() as u64)
    }
}

impl Paced {
    fn mark(&self) {
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.moved.store(ms, Ordering::Relaxed);
    }
}

/// What a store answered.
pub struct Answer {
    /// The HTTP status.
    pub status: u16,
    /// The error's code, like `AccessDenied`: letters and digits only. Empty when it gave none.
    pub code: String,
    /// The body.
    pub body: Bytes,
    headers: reqwest::header::HeaderMap,
}

impl Answer {
    /// Whether it did what was asked.
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    /// A header's text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }
    /// It, or why it didn't do what was asked.
    pub fn or_fault(self) -> Result<Answer, Fault> {
        if self.ok() {
            Ok(self)
        } else {
            Err(self.fault())
        }
    }
    /// What its error means to the store's owner.
    pub fn fault(&self) -> Fault {
        fault(self.status, &self.code)
    }
}

/// What an error of the store means to its owner.
fn fault(status: u16, code: &str) -> Fault {
    match (status, code) {
        (_, "RequestTimeTooSkewed" | "RequestExpired") => Fault::Clock,
        (_, "NoSuchBucket") => Fault::NoBucket,
        (_, "RequestTimeout") => Fault::Timeout,
        // Before the plain 403, which some stores give with it.
        (_, "QuotaExceeded" | "StorageCapExceeded" | "TransactionCapExceeded") | (507, _) => {
            Fault::Full
        }
        (
            _,
            "InvalidAccessKeyId"
            | "SignatureDoesNotMatch"
            | "AccessDenied"
            | "Unauthorized"
            | "InvalidToken"
            | "ExpiredToken"
            | "AuthorizationHeaderMalformed",
        )
        | (401 | 403, _) => Fault::Auth,
        (404, "") => Fault::NoBucket,
        (408 | 429 | 500..=599, _) => Fault::Busy,
        (_, "") => Fault::Refused(status.to_string()),
        (_, code) => Fault::Refused(code.into()),
    }
}

/// Why no answer came.
fn unreached(e: &reqwest::Error) -> Fault {
    let mut text = String::new();
    let mut at: Option<&dyn std::error::Error> = Some(e);
    while let Some(e) = at {
        let _ = write!(text, "{e} ");
        at = e.source();
    }
    let text = text.to_lowercase();
    if text.contains("certificate") || text.contains("tls") {
        Fault::Tls
    } else if e.is_timeout() {
        Fault::Timeout
    } else {
        Fault::Connect
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn base64(bytes: &[u8]) -> String {
    let mut text = crate::age::b64(bytes);
    while !text.len().is_multiple_of(4) {
        text.push('=');
    }
    text
}

fn mac(key: &[u8], data: &str) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data.as_bytes())
        .as_ref()
        .to_vec()
}

fn encode(text: &str, slash: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char);
            }
            b'/' if slash => out.push('/'),
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

/// A request, ready to be signed.
struct Request<'a> {
    method: &'a str,
    /// Encoded already.
    path: &'a str,
    /// Encoded and in order already.
    query: &'a str,
    /// Small letters, in any order, with `host`.
    headers: Vec<(&'a str, String)>,
    /// The body's SHA-256, in hexadecimal.
    sum: &'a str,
    /// `20261227T180433Z`.
    stamp: &'a str,
}

/// The `authorization` header of a request, and the headers it covers.
fn sign<'a>(target: &Target, request: Request<'a>) -> (String, Vec<(&'a str, String)>) {
    let Request {
        method,
        path,
        query,
        mut headers,
        sum,
        stamp,
    } = request;
    headers.sort();
    let signed: Vec<&str> = headers.iter().map(|h| h.0).collect();
    let signed = signed.join(";");
    let listed: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let canonical = format!("{method}\n{path}\n{query}\n{listed}\n{signed}\n{sum}");
    let day = stamp.get(..8).unwrap_or_default();
    let scope = format!("{day}/{}/s3/aws4_request", target.region);
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let key = [target.region.as_str(), "s3", "aws4_request"].iter().fold(
        mac(format!("AWS4{}", target.secret).as_bytes(), day),
        |key, part| mac(&key, part),
    );
    let signature = hex(&mac(&key, &to_sign));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={signature}",
        target.key_id
    );
    (authorization, headers)
}

/// Tests: the header a request ought to have.
#[cfg(any(test, feature = "test-fixtures"))]
pub(crate) fn authorization(
    target: &Target,
    method: &str,
    path: &str,
    query: &str,
    headers: Vec<(&str, String)>,
    sum: &str,
    stamp: &str,
) -> String {
    let request = Request {
        method,
        path,
        query,
        headers,
        sum,
        stamp,
    };
    sign(target, request).0
}

/// A body's MD5 as the `content-md5` header has it.
pub(crate) fn md5_of(body: &[u8]) -> String {
    base64(&Md5::digest(body))
}

/// The kind of lock a copy gets: one the storage account's owner can still lift.
const LOCK_MODE: &str = "GOVERNANCE";

/// An object in a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// Its name.
    pub name: String,
    /// Its size.
    pub size: u64,
}

/// A store that speaks S3, signed in to.
#[derive(Clone)]
pub struct Store {
    http: Client,
    target: Target,
    /// The limit its uploads share.
    pub limit: Limit,
}

impl Store {
    /// Nothing is asked of it yet.
    pub fn new(target: Target, limit: Limit) -> Result<Store, Fault> {
        let http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            .pool_idle_timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| Fault::Tls)?;
        Ok(Store {
            http,
            target,
            limit,
        })
    }

    async fn send(
        &self,
        method: Method,
        object: &str,
        query: &[(&str, &str)],
        extra: &[(&'static str, String)],
        body: Bytes,
        small: bool,
    ) -> Result<Answer, Fault> {
        let stamp = jiff::Timestamp::now()
            .strftime("%Y%m%dT%H%M%SZ")
            .to_string();
        let endpoint = self.target.endpoint.trim_end_matches('/');
        let host = endpoint.split("//").nth(1).unwrap_or(endpoint);
        let path = encode(&format!("/{}/{object}", self.target.bucket), true);
        let path = path.trim_end_matches('/');
        let mut query: Vec<String> = query
            .iter()
            .map(|(k, v)| format!("{}={}", encode(k, false), encode(v, false)))
            .collect();
        query.sort();
        let query = query.join("&");
        let sum = hex(&Sha256::digest(&body));
        let mut headers = vec![
            ("host", host.to_owned()),
            ("x-amz-content-sha256", sum.clone()),
            ("x-amz-date", stamp.clone()),
        ];
        headers.extend(extra.iter().cloned());
        let (authorization, headers) = sign(
            &self.target,
            Request {
                method: method.as_str(),
                path,
                query: &query,
                headers,
                sum: &sum,
                stamp: &stamp,
            },
        );
        let mark = if query.is_empty() { "" } else { "?" };
        let mut request = self
            .http
            .request(method.clone(), format!("{endpoint}{path}{mark}{query}"))
            .header("authorization", authorization);
        for (name, value) in headers.iter().filter(|h| h.0 != "host") {
            request = request.header(*name, value);
        }
        let (started, moved) = (Instant::now(), Arc::new(AtomicU64::new(0)));
        let paced = Paced {
            small: small.then(|| Small::new(&self.limit)),
            data: body,
            limit: self.limit.clone(),
            moved: moved.clone(),
            started,
            wait: None,
            ask: false,
        };
        let answer = async {
            let mut answer = request.body(reqwest::Body::wrap(paced)).send().await?;
            let (status, headers) = (answer.status().as_u16(), answer.headers().clone());
            let file = (200..300).contains(&status);
            let mut body = Vec::new();
            while let Some(piece) = answer.chunk().await? {
                let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                moved.store(ms, Ordering::Relaxed);
                body.extend_from_slice(&piece);
                if !file && body.len() > ANSWER {
                    break;
                }
            }
            Ok::<_, reqwest::Error>((status, headers, body))
        };
        tokio::pin!(answer);
        let (status, headers, body) = loop {
            tokio::select! {
                answer = &mut answer => break answer.map_err(|e| unreached(&e))?,
                () = tokio::time::sleep(Duration::from_secs(5)) => {
                    let last = Duration::from_millis(moved.load(Ordering::Relaxed));
                    if started.elapsed().saturating_sub(last) > SILENT {
                        return Err(Fault::Timeout);
                    }
                }
            }
        };
        let code = if (200..300).contains(&status) {
            String::new()
        } else {
            tag(&String::from_utf8_lossy(&body), "Code")
                .unwrap_or_default()
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(64)
                .collect()
        };
        Ok(Answer {
            status,
            code,
            body: body.into(),
            headers,
        })
    }

    /// Adds a file, locked until `until_us` when that is given. The answer may be a refusal.
    pub async fn put(
        &self,
        object: &str,
        body: Bytes,
        until_us: Option<i64>,
        small: bool,
    ) -> Result<Answer, Fault> {
        let mut extra = vec![("content-md5", md5_of(&body))];
        if let Some(until) = until_us.and_then(|us| jiff::Timestamp::from_microsecond(us).ok()) {
            extra.push(("x-amz-object-lock-mode", LOCK_MODE.into()));
            extra.push((
                "x-amz-object-lock-retain-until-date",
                until.strftime("%Y-%m-%dT%H:%M:%SZ").to_string(),
            ));
        }
        self.send(Method::PUT, object, &[], &extra, body, small)
            .await
    }

    /// Fetches a file.
    pub async fn get(&self, object: &str) -> Result<Answer, Fault> {
        self.send(Method::GET, object, &[], &[], Bytes::new(), false)
            .await
    }

    /// What the store says of a file, without the file.
    pub async fn head(&self, object: &str) -> Result<Answer, Fault> {
        self.send(Method::HEAD, object, &[], &[], Bytes::new(), false)
            .await
    }

    /// Deletes one version of a file, or the file where there are no versions. `lift` also asks to lift its lock.
    pub async fn delete(
        &self,
        object: &str,
        version: Option<&str>,
        lift: bool,
    ) -> Result<Answer, Fault> {
        let query: Vec<_> = version.map(|v| ("versionId", v)).into_iter().collect();
        let lift: Vec<_> = lift
            .then(|| ("x-amz-bypass-governance-retention", "true".to_owned()))
            .into_iter()
            .collect();
        self.send(Method::DELETE, object, &query, &lift, Bytes::new(), false)
            .await
    }

    /// Whether a rule of the bucket deletes what is in `folder` by age. None when this key may not look, or the store
    /// doesn't say.
    pub async fn clears(&self, folder: &str) -> Result<Option<bool>, Fault> {
        let query = [("lifecycle", "")];
        let answer = self
            .send(Method::GET, "", &query, &[], Bytes::new(), false)
            .await?;
        Ok(match answer.code.as_str() {
            "NoSuchLifecycleConfiguration" => Some(false),
            _ if answer.ok() => Some(clears(&String::from_utf8_lossy(&answer.body), folder)),
            _ => None,
        })
    }

    /// Every file whose name starts with `prefix`.
    pub async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Fault> {
        let mut all = vec![];
        let mut next: Option<String> = None;
        loop {
            let mut query = vec![("list-type", "2"), ("prefix", prefix)];
            if let Some(next) = &next {
                query.push(("continuation-token", next));
            }
            let answer = self
                .send(Method::GET, "", &query, &[], Bytes::new(), false)
                .await?
                .or_fault()?;
            let text = String::from_utf8_lossy(&answer.body);
            all.extend(listed(&text));
            next = tag(&text, "NextContinuationToken").filter(|t| !t.is_empty());
            if next.is_none() {
                return Ok(all);
            }
        }
    }
}

/// Whether a bucket's rules have one that is on, for all of `folder`, and deletes by age.
fn clears(rules: &str, folder: &str) -> bool {
    rules.split("<Rule>").skip(1).any(|rule| {
        let rule = rule.split("</Rule>").next().unwrap_or_default();
        let expires = rule.split_once("<Expiration>").map(|(_, rest)| rest);
        let days = expires.and_then(|e| e.split("</Expiration>").next());
        tag(rule, "Status").as_deref() == Some("Enabled")
            && folder.starts_with(tag(rule, "Prefix").unwrap_or_default().trim())
            && days.is_some_and(|e| e.contains("<Days>"))
            && !["<Tag>", "<ObjectSize"]
                .iter()
                .any(|only| rule.contains(only))
    })
}

/// The files in an answer to a list.
fn listed(text: &str) -> impl Iterator<Item = Listed> + '_ {
    text.split("<Contents>").skip(1).filter_map(|entry| {
        Some(Listed {
            name: tag(entry, "Key")?,
            size: tag(entry, "Size")?.parse().ok()?,
        })
    })
}

/// The text between a tag's first opening and its end, as S3 writes its few flat answers.
fn tag(text: &str, name: &str) -> Option<String> {
    let after = text.split_once(&format!("<{name}>"))?.1;
    let inside = after.split_once(&format!("</{name}>"))?.0;
    Some(
        inside
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&#39;", "'")
            .replace("&amp;", "&"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Amazon's published example, "PUT Object" with the headers of its documentation of Signature Version 4.
    #[test]
    fn a_request_is_signed_as_amazons_own_example_is() {
        let target = Target {
            endpoint: "https://examplebucket.s3.amazonaws.com".into(),
            region: "us-east-1".into(),
            bucket: String::new(),
            key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        };
        let sum = "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072";
        let headers = vec![
            ("x-amz-date", "20130524T000000Z".to_owned()),
            ("host", "examplebucket.s3.amazonaws.com".into()),
            ("x-amz-storage-class", "REDUCED_REDUNDANCY".into()),
            ("date", "Fri, 24 May 2013 00:00:00 GMT".into()),
            ("x-amz-content-sha256", sum.into()),
        ];
        let (authorization, _) = sign(
            &target,
            Request {
                method: "PUT",
                path: &encode("/test$file.text", true),
                query: "",
                headers,
                sum,
                stamp: "20130524T000000Z",
            },
        );
        assert_eq!(
            authorization,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, \
             SignedHeaders=date;host;x-amz-content-sha256;x-amz-date;x-amz-storage-class, \
             Signature=98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
        );
        let said = format!("{target:?}");
        assert!(!said.contains("wJalr") && !said.contains("AKIA"));
    }

    #[test]
    fn a_stores_error_is_told_as_what_the_owner_can_do_about_it() {
        let code = |status, code| fault(status, code).code().unwrap();
        assert_eq!(code(403, "RequestTimeTooSkewed"), "clock");
        assert_eq!(code(404, "NoSuchBucket"), "not_found");
        assert_eq!(code(403, "SignatureDoesNotMatch"), "auth");
        assert_eq!(code(403, ""), "auth");
        assert_eq!(code(503, "SlowDown"), "busy");
        assert_eq!(code(403, "StorageCapExceeded"), "full");
        assert_eq!(code(400, "InvalidRequest"), "refused");
    }

    #[test]
    fn a_rule_counts_when_it_is_on_and_deletes_all_the_events() {
        let rule = |status: &str, prefix: &str, what: &str| {
            let rule = format!(
                "<Rule><ID>a</ID><Filter>{prefix}</Filter><Status>{status}</Status>{what}</Rule>"
            );
            clears(
                &format!("<LifecycleConfiguration>{rule}</LifecycleConfiguration>"),
                "events/",
            )
        };
        let days = "<Expiration><Days>90</Days></Expiration>";
        assert!(rule("Enabled", "<Prefix>events/</Prefix>", days));
        assert!(rule("Enabled", "<Prefix/>", days) && rule("Enabled", "", days));
        assert!(!rule("Disabled", "<Prefix>events/</Prefix>", days));
        assert!(!rule(
            "Enabled",
            "<Prefix>events/setup-test/</Prefix>",
            days
        ));
        let multipart = "<AbortIncompleteMultipartUpload/>";
        assert!(!rule("Enabled", "", multipart) && !clears("", "events/"));
    }

    #[test]
    fn a_list_is_read_with_its_names_as_they_are() {
        let text = "<ListBucketResult><IsTruncated>true</IsTruncated><Contents><Key>a &amp; b</Key><Size>12</Size></Contents>\
                    <Contents><Size>3</Size><Key>c</Key></Contents><NextContinuationToken>x=</NextContinuationToken></ListBucketResult>";
        let found: Vec<_> = listed(text).map(|l| (l.name, l.size)).collect();
        assert_eq!(found, [("a & b".to_owned(), 12), ("c".to_owned(), 3)]);
        assert_eq!(tag(text, "NextContinuationToken").as_deref(), Some("x="));
    }

    #[test]
    fn uploads_keep_to_the_limit_and_small_ones_go_first() {
        let limit = Limit::new(8_000_000);
        // A megabyte a second: 40 pieces of 10 KB are booked over 0.4 s, less the 50 ms saved up.
        let start = Instant::now();
        let mut last = start;
        let mut sent = 0;
        while sent < 40 {
            match limit.turn(10_000, false) {
                Ok(at) => (last, sent) = (at, sent + 1),
                Err(again) => std::thread::sleep(again.saturating_duration_since(Instant::now())),
            }
        }
        let took = last.saturating_duration_since(start);
        assert!(
            took > Duration::from_millis(300) && took < Duration::from_millis(450),
            "{took:?}"
        );
        let small = Small::new(&limit);
        limit.set(0);
        assert!(limit.turn(10_000, false).is_err());
        // A large one that is under way never stands still.
        std::thread::sleep(TRICKLE);
        assert!(limit.turn(10_000, false).is_ok());
        assert!(limit.turn(10_000, false).is_err());
        drop(small);
        assert!(limit.turn(10_000, false).is_ok());
    }
}
