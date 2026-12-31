//! The browser application on the HTTPS listener, embedded from `crates/sw-serve/web-fixture` (a test build with the
//! `web-ui` feature and no `SW_WEB_DIST`). Without the feature, only the last test runs.
// Without the feature only the last test runs, and it needs few of the helpers.
#![cfg_attr(not(feature = "web-ui"), allow(dead_code))]
use super::api::Service;
use std::io::{Read, Write};

const INDEX: &str = include_str!("../../../sw-serve/web-fixture/index.html");
const SCRIPT: &str = "/assets/index-b71d05e3.js";
const STYLE: &str = "/assets/index-4f3a9c2e.css";
const WORKER: &str = "/assets/decoder-2c8e6a41.js";
const CSP: &str = "default-src 'none'; script-src 'self'; worker-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; font-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

struct Raw {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}
impl Raw {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    /// Every response header except `Date`, which can tick between two requests.
    fn stable_headers(&self) -> Vec<(String, String)> {
        self.headers
            .iter()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("date"))
            .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
            .collect()
    }
}

fn parse(bytes: &[u8]) -> Raw {
    let at = bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or_else(|| panic!("no response head in {:?}", String::from_utf8_lossy(bytes)));
    let head = std::str::from_utf8(&bytes[..at]).unwrap();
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
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.to_owned(), v.trim().to_owned()))
        .collect();
    Raw {
        status,
        headers,
        body: bytes[at + 4..].to_vec(),
    }
}

fn read_all(stream: &mut impl Read) -> Vec<u8> {
    let mut out = vec![];
    let mut buf = [0u8; 16384];
    // The server closes after the response (Connection: close); a TLS close without close_notify still ends it.
    while let Ok(n) = stream.read(&mut buf) {
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    out
}

/// One request on its own HTTPS connection, with its target sent exactly as given (curl would remove dot segments).
fn raw(s: &Service, method: &str, target: &str, headers: &[(&str, &str)]) -> Raw {
    let mut tls = s.tls();
    let extra: String = headers
        .iter()
        .map(|(k, v)| format!("{k}: {v}\r\n"))
        .collect();
    write!(
        tls,
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n{extra}\r\n"
    )
    .unwrap();
    tls.flush().unwrap();
    parse(&read_all(&mut tls))
}

fn get(s: &Service, target: &str) -> Raw {
    raw(s, "GET", target, &[])
}

fn version() -> String {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_spywake"))
        .arg("--version")
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

fn fixture(route: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/../sw-serve/web-fixture{route}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// The headers every static response carries.
fn secured(r: &Raw, what: &str) {
    assert_eq!(r.header("content-security-policy"), Some(CSP), "{what}");
    assert_eq!(r.header("referrer-policy"), Some("same-origin"), "{what}");
    assert_eq!(
        r.header("x-content-type-options"),
        Some("nosniff"),
        "{what}"
    );
    assert_eq!(
        r.header("cross-origin-opener-policy"),
        Some("same-origin"),
        "{what}"
    );
    assert_eq!(
        r.header("cross-origin-resource-policy"),
        Some("same-origin"),
        "{what}"
    );
}

#[cfg(feature = "web-ui")]
#[test]
fn the_entry_document_and_each_asset_are_served_with_their_type_caching_and_security_headers() {
    assert!(
        version()
            .lines()
            .any(|l| l == "web application: embedded (test fixture)")
    );
    let s = Service::new();
    let index = get(&s, "/");
    assert_eq!(index.status, 200);
    assert_eq!(index.body, INDEX.as_bytes());
    assert_eq!(
        index.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(index.header("cache-control"), Some("no-cache"));
    let etag = index.header("etag").unwrap();
    assert!(
        etag.starts_with('"') && etag.ends_with('"') && etag.len() == 34,
        "{etag}"
    );
    secured(&index, "/");
    for (route, mime) in [
        (SCRIPT, "text/javascript; charset=utf-8"),
        (STYLE, "text/css; charset=utf-8"),
        (WORKER, "text/javascript; charset=utf-8"),
    ] {
        let r = get(&s, route);
        assert_eq!(r.status, 200, "{route}");
        assert_eq!(r.body, fixture(route), "{route}");
        assert_eq!(r.header("content-type"), Some(mime), "{route}");
        assert_eq!(
            r.header("cache-control"),
            Some("public, max-age=31536000, immutable"),
            "{route}"
        );
        assert_eq!(
            r.header("content-length"),
            Some(r.body.len().to_string().as_str()),
            "{route}"
        );
        assert!(r.header("etag").is_none(), "{route}");
        secured(&r, route);
    }
    // A query string does not change which file is served.
    assert_eq!(get(&s, "/?from=invitation").body, INDEX.as_bytes());
    assert_eq!(get(&s, &format!("{SCRIPT}?v=2")).body, fixture(SCRIPT));
}

#[cfg(feature = "web-ui")]
#[test]
fn the_entry_document_revalidates_with_304_and_head_answers_headers_without_a_body() {
    let s = Service::new();
    let etag = get(&s, "/").header("etag").unwrap().to_owned();
    for validator in [
        etag.clone(),
        format!("W/{etag}"),
        format!("\"other\", {etag}"),
        "*".into(),
    ] {
        let r = raw(&s, "GET", "/", &[("If-None-Match", &validator)]);
        assert_eq!(r.status, 304, "{validator}");
        assert!(r.body.is_empty(), "{validator}");
        assert_eq!(r.header("etag"), Some(etag.as_str()));
        assert_eq!(r.header("cache-control"), Some("no-cache"));
        assert_eq!(
            r.header("content-type"),
            Some("text/html; charset=utf-8"),
            "{validator}"
        );
        assert!(r.header("content-length").is_none(), "{validator}");
        secured(&r, "304");
    }
    // A conditional HEAD revalidates the same way.
    let r = raw(&s, "HEAD", "/", &[("If-None-Match", &etag)]);
    assert_eq!(r.status, 304, "conditional HEAD");
    assert!(r.body.is_empty());
    // The matching tag on a second header line counts too.
    let r = raw(
        &s,
        "GET",
        "/",
        &[("If-None-Match", "\"old\""), ("If-None-Match", &etag)],
    );
    assert_eq!(r.status, 304, "second If-None-Match line");
    let r = raw(&s, "GET", "/", &[("If-None-Match", "\"something-else\"")]);
    assert_eq!((r.status, r.body.as_slice()), (200, INDEX.as_bytes()));
    for (route, length, mime, cache, tag) in [
        (
            "/",
            INDEX.len(),
            "text/html; charset=utf-8",
            "no-cache",
            Some(etag.as_str()),
        ),
        (
            STYLE,
            fixture(STYLE).len(),
            "text/css; charset=utf-8",
            "public, max-age=31536000, immutable",
            None,
        ),
    ] {
        let r = raw(&s, "HEAD", route, &[]);
        assert_eq!(r.status, 200, "{route}");
        assert!(r.body.is_empty(), "{route}");
        assert_eq!(
            r.header("content-length"),
            Some(length.to_string().as_str()),
            "{route}"
        );
        assert_eq!(r.header("content-type"), Some(mime), "{route}");
        assert_eq!(r.header("cache-control"), Some(cache), "{route}");
        assert_eq!(r.header("etag"), tag, "{route}");
        secured(&r, route);
    }
    // A Range request is not honoured: the whole file comes back with 200.
    let r = raw(&s, "GET", SCRIPT, &[("Range", "bytes=0-3")]);
    assert_eq!(r.status, 200);
    assert_eq!(r.body, fixture(SCRIPT));
    assert!(r.header("content-range").is_none());
}

#[cfg(feature = "web-ui")]
#[test]
fn methods_other_than_get_and_head_get_405_with_allow() {
    let s = Service::new();
    for (method, route) in [
        ("POST", "/"),
        ("PUT", "/"),
        ("DELETE", SCRIPT),
        ("OPTIONS", STYLE),
        ("PATCH", WORKER),
    ] {
        let r = raw(&s, method, route, &[("Content-Length", "0")]);
        assert_eq!(r.status, 405, "{method} {route}");
        assert_eq!(r.header("allow"), Some("GET, HEAD"), "{method} {route}");
        secured(&r, "405");
    }
    // Any method on a path that is not embedded is a 404, not a 405.
    for method in ["POST", "DELETE"] {
        let r = raw(&s, method, "/assets/missing.js", &[("Content-Length", "0")]);
        assert_eq!(r.status, 404, "{method} /assets/missing.js");
        assert!(r.header("allow").is_none());
    }
}

#[cfg(feature = "web-ui")]
#[test]
fn only_the_exact_paths_of_embedded_files_are_served_and_everything_else_is_a_404() {
    let s = Service::new();
    for target in [
        "/assets/index-00000000.js",
        "/index.html",
        "/favicon.ico",
        "/assets",
        "/assets/",
        "/assets/../index.html",
        "/assets/../assets/index-b71d05e3.js",
        "/assets/./index-b71d05e3.js",
        "/assets/%2e%2e/index.html",
        "/assets/%2E%2E%2Findex.html",
        "/assets/..%2findex.html",
        "/assets%2findex-b71d05e3.js",
        "/assets/index%2db71d05e3.js",
        "//",
        "//assets/index-b71d05e3.js",
        "/assets//index-b71d05e3.js",
        "/assets/index-b71d05e3.js/",
        "/assets/index-b71d05e3.js%00",
        "/web-fixture/index.html",
        "/v1/info",
        "/elsewhere",
    ] {
        let r = get(&s, target);
        assert_eq!(r.status, 404, "{target}");
        assert_ne!(
            r.body,
            INDEX.as_bytes(),
            "{target} answered the entry document"
        );
        assert_ne!(
            r.header("content-type"),
            Some("text/html; charset=utf-8"),
            "{target}"
        );
        assert_ne!(
            r.header("content-type"),
            Some("text/javascript; charset=utf-8"),
            "{target}"
        );
    }
}

#[cfg(feature = "web-ui")]
#[test]
fn page_addresses_answer_exactly_as_the_root_does_for_get_head_304_and_405() {
    let s = Service::new();
    let root = get(&s, "/");
    assert_eq!(root.status, 200);
    assert_eq!(root.body, INDEX.as_bytes());
    let etag = root.header("etag").unwrap().to_owned();
    let max_segment = "a".repeat(64);
    let settings_max = format!("/settings/{max_segment}");
    let camera_max = format!("/camera/{max_segment}");
    let pages = [
        "/sign-in",
        "/events",
        "/settings",
        "/settings/cameras",
        "/settings/devices/this",
        "/settings/a/b/c",
        "/settings/A-z-0-9",
        "/settings/x",
        settings_max.as_str(),
        "/camera/01234567-89ab-cdef-0123-456789abcdef",
        "/camera/A",
        "/camera/Cam-09",
        camera_max.as_str(),
        "/sign-in?next=%2Fevents",
        "/events?day=2026-12-13",
        "/settings?tab=1",
        "/settings/cameras?add=1",
        "/camera/cam-1?at=123",
    ];
    for target in pages {
        let r = get(&s, target);
        assert_eq!(r.status, root.status, "{target}");
        assert_eq!(r.body, root.body, "{target}");
        assert_eq!(r.stable_headers(), root.stable_headers(), "{target}");
        secured(&r, target);
    }
    let root_head = raw(&s, "HEAD", "/", &[]);
    let root_304 = raw(&s, "GET", "/", &[("If-None-Match", &etag)]);
    let representative = [
        "/sign-in",
        "/events",
        "/settings",
        "/settings/cameras",
        "/settings/devices/this",
        "/camera/cam-1",
        "/camera/cam-1?at=123",
    ];
    for target in representative {
        let head = raw(&s, "HEAD", target, &[]);
        assert_eq!(head.status, 200, "HEAD {target}");
        assert!(head.body.is_empty(), "HEAD {target}");
        assert_eq!(
            head.stable_headers(),
            root_head.stable_headers(),
            "HEAD {target}"
        );
        secured(&head, target);

        let not_modified = raw(&s, "GET", target, &[("If-None-Match", &etag)]);
        assert_eq!(not_modified.status, 304, "304 {target}");
        assert!(not_modified.body.is_empty(), "304 {target}");
        assert_eq!(
            not_modified.stable_headers(),
            root_304.stable_headers(),
            "304 {target}"
        );
        secured(&not_modified, target);

        let weak = raw(
            &s,
            "GET",
            target,
            &[("If-None-Match", &format!("W/{etag}"))],
        );
        assert_eq!(weak.status, 304, "weak 304 {target}");
        assert!(weak.body.is_empty(), "weak 304 {target}");
        secured(&weak, target);

        let cond_head = raw(&s, "HEAD", target, &[("If-None-Match", &etag)]);
        assert_eq!(cond_head.status, 304, "HEAD 304 {target}");
        assert!(cond_head.body.is_empty(), "HEAD 304 {target}");
        secured(&cond_head, target);

        let miss = raw(&s, "GET", target, &[("If-None-Match", "\"other\"")]);
        assert_eq!((miss.status, miss.body.as_slice()), (200, INDEX.as_bytes()));
    }
    for (method, target) in [
        ("POST", "/sign-in"),
        ("PUT", "/events"),
        ("DELETE", "/settings"),
        ("OPTIONS", "/settings/cameras"),
        ("PATCH", "/settings/devices/this"),
        ("POST", "/camera/cam-1"),
        ("DELETE", "/camera/cam-1?at=123"),
    ] {
        let r = raw(&s, method, target, &[("Content-Length", "0")]);
        assert_eq!(r.status, 405, "{method} {target}");
        assert_eq!(r.header("allow"), Some("GET, HEAD"), "{method} {target}");
        secured(&r, target);
    }
    // Non-GET methods on paths that are not page addresses still answer 404, not 405.
    for (method, target) in [
        ("POST", "/camera/a.b"),
        ("POST", "/settings/"),
        ("DELETE", "/camera/a/b"),
    ] {
        let r = raw(&s, method, target, &[("Content-Length", "0")]);
        assert_eq!(r.status, 404, "{method} {target}");
        assert!(r.header("allow").is_none(), "{method} {target}");
        assert!(
            r.header("content-security-policy").is_none(),
            "{method} {target}"
        );
        let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(body["code"], "not_found", "{method} {target}");
    }
}

#[cfg(feature = "web-ui")]
#[test]
fn non_page_addresses_and_invalid_segments_answer_404_not_found() {
    let s = Service::new();
    let too_long = "a".repeat(65);
    let camera_too_long = format!("/camera/{too_long}");
    let settings_too_long = format!("/settings/{too_long}");
    let settings_nested_too_long = format!("/settings/ok/{too_long}");
    let unknown = get(&s, "/no-such-path");
    assert_eq!(unknown.status, 404);
    let body: serde_json::Value = serde_json::from_slice(&unknown.body).unwrap();
    assert_eq!(body["code"], "not_found");
    assert!(unknown.header("content-security-policy").is_none());
    for target in [
        "/camera",
        "/camera/",
        "/camera/a/b",
        "/camera/a/",
        "/camera//a",
        "/camera/a.b",
        "/camera/..",
        "/camera/a%20b",
        "/camera/a%2fb",
        "/camera/a_b",
        camera_too_long.as_str(),
        "/settings/",
        "/settings/cameras/",
        "/settings/devices/this/",
        "/settings//cameras",
        "/settings/a//b",
        "/settings/a.b",
        "/settings/..",
        "/settings/cameras/a.b",
        "/settings/a%20b",
        "/settings/a%2fb",
        "/settings/a_b",
        settings_too_long.as_str(),
        settings_nested_too_long.as_str(),
        "/sign-in/",
        "/sign-inx",
        "/sign-in/1",
        "/sign%2din",
        "//sign-in",
        "/events/",
        "/eventsx",
        "/events/1",
        "//events",
        "/settingsx",
        "//settings",
        "/camerax",
        "/SIGN-IN",
        "/Events",
        "/Settings",
        "/Camera/a",
        "/camera/caf\u{e9}",
        "/index.html",
    ] {
        // Some of these reach the page handler and some only the router's fallback: both must answer as any
        // unknown path does.
        let r = get(&s, target);
        assert_eq!(r.status, 404, "{target}");
        assert_eq!(r.body, unknown.body, "{target}");
        assert_eq!(r.stable_headers(), unknown.stable_headers(), "{target}");
    }
}

#[cfg(feature = "web-ui")]
#[test]
fn the_api_and_both_sockets_still_answer_with_the_application_embedded_and_the_owner_socket_serves_no_page()
 {
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let r = s.request("GET", "/v0/info", &[("Authorization", &auth)], None);
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    // Every /v0 response sends nosniff on its own; the API gains none of the page's other headers.
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    for name in [
        "content-security-policy",
        "referrer-policy",
        "cross-origin-opener-policy",
        "cross-origin-resource-policy",
    ] {
        assert!(r.header(name).is_none(), "/v0/info has {name}");
    }
    assert_eq!(s.request("GET", "/v0/session", &[], None).status, 401);
    assert_eq!(s.request("GET", "/v0/nothing-here", &[], None).status, 404);
    let snapshot = s.request("GET", "/v0/snapshot", &[("Authorization", &auth)], None);
    let events = format!(
        "/v0/events?generation={}&after={}",
        snapshot.json["generation"].as_str().unwrap(),
        snapshot.json["revision"]
    );
    assert!(s.try_socket(&events, &auth, "sw.events.v0").is_ok());
    let media = format!(
        "/v0/media?instance=c0000000-0000-4000-8000-000000000f01&purpose=live&initial={}",
        url::form_urlencoded::byte_serialize(br#"{"request":1,"lanes":[]}"#).collect::<String>()
    );
    assert!(s.try_socket(&media, &auth, "sw.media.v0").is_ok());
    // The owner's Unix socket serves no page: no browser can reach it.
    for path in ["/", "/sign-in"] {
        let mut local =
            std::os::unix::net::UnixStream::connect(s.dir.path().join("control.sock")).unwrap();
        write!(
            local,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        assert_eq!(parse(&read_all(&mut local)).status, 404, "{path}");
    }
}

#[cfg(not(feature = "web-ui"))]
#[test]
fn without_the_feature_the_application_paths_answer_404() {
    assert!(
        version()
            .lines()
            .any(|l| l == "web application: not embedded")
    );
    let s = Service::new();
    let unknown = get(&s, "/no-such-path");
    assert_eq!(unknown.status, 404);
    let body: serde_json::Value = serde_json::from_slice(&unknown.body).unwrap();
    assert_eq!(body["code"], "not_found");
    assert!(unknown.header("content-security-policy").is_none());
    for target in [
        "/",
        "/sign-in",
        "/events",
        "/settings",
        "/settings/cameras",
        "/settings/devices/this",
        "/camera/cam-1",
        SCRIPT,
        STYLE,
        WORKER,
    ] {
        let r = get(&s, target);
        assert_eq!(r.status, 404, "{target}");
        assert_eq!(r.body, unknown.body, "{target}");
        assert_eq!(r.stable_headers(), unknown.stable_headers(), "{target}");
    }
}
