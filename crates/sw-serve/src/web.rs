//! The browser application, embedded at build time with the `web-ui` feature (see `build.rs`) and served on the
//! HTTPS listener at `/`, at the browser page addresses, and at `/assets/...`. Only the files present at build time
//! are served, each looked up by its exact path in the generated table: nothing is read from the filesystem at run
//! time. A file the web build made a brotli copy of is embedded as that copy only, sent as it is to a client that takes
//! it and unpacked for any other. Without the
//! feature the table is empty, no route is added, and all those paths answer 404 like any other unknown path.
use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use sha2::{Digest, Sha256};

/// One embedded file: its exact route, MIME type, content, and whether that is packed with brotli.
type Embedded = (&'static str, &'static str, &'static [u8], bool);
include!(concat!(env!("OUT_DIR"), "/web_files.rs"));

/// The policy the browser application was verified against (its own scripts, workers, styles, images and API only),
/// plus `font-src 'self'` so the interface can ship its own fonts and `manifest-src 'self'` for its web app manifest,
/// which the MIME table allows.
const CSP: &str = "default-src 'none'; script-src 'self'; worker-src 'self'; style-src 'self'; connect-src 'self'; \
                   img-src 'self'; font-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";
const ASSET_CACHE: &str = "public, max-age=31536000, immutable";

/// Whether this build embeds the application.
pub(crate) fn embedded() -> bool {
    !FILES.is_empty()
}

/// How a browser page address matches.
#[derive(Clone, Copy)]
enum Page {
    /// This exact path.
    Exact(&'static str),
    /// `<prefix>/<segment>` (exactly one segment).
    One(&'static str),
    /// `<prefix>` and `<prefix>/<segment>/...` (zero, one or more segments).
    Subtree(&'static str),
}

impl Page {
    fn register(self, router: Router) -> Router {
        match self {
            Self::Exact(p) => router.route(p, any(serve)),
            Self::One(p) => router.route(&format!("{p}/{{segment}}"), any(serve)),
            Self::Subtree(p) => router
                .route(p, any(serve))
                .route(&format!("{p}/{{*rest}}"), any(serve)),
        }
    }

    fn matches(self, path: &str) -> bool {
        match self {
            Self::Exact(p) => path == p,
            Self::One(p) => path
                .strip_prefix(p)
                .and_then(|s| s.strip_prefix('/'))
                .is_some_and(valid_segment),
            Self::Subtree(p) => {
                path == p
                    || path
                        .strip_prefix(p)
                        .and_then(|s| s.strip_prefix('/'))
                        .is_some_and(|rest| rest.split('/').all(valid_segment))
            }
        }
    }
}

/// Page addresses that serve the entry document in addition to `/`. This list must match the routes of the web client.
const PAGES: &[Page] = &[
    Page::Exact("/sign-in"),
    Page::Exact("/password/setup"),
    Page::Exact("/password/reset"),
    Page::Exact("/events"),
    Page::Subtree("/settings"),
    Page::One("/camera"),
];

/// A segment in a page address: 1 to 64 characters from `A-Z`, `a-z`, `0-9` and `-`.
fn valid_segment(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Whether `path` is a browser page address that serves the entry document.
fn is_page(path: &str) -> bool {
    PAGES.iter().any(|p| p.matches(path))
}

/// The static routes, empty without the feature. Merged only into the HTTPS listener's router, after the API's.
pub(crate) fn routes() -> Router {
    if !embedded() {
        return Router::new();
    }
    let router = Router::new()
        .route("/", any(serve))
        .route("/assets/{*path}", any(serve));
    PAGES.iter().fold(router, |r, p| p.register(r))
}

/// The entry document's strong validator, from the bytes sent: its own, or its brotli copy's.
fn etag(sent: &[u8]) -> String {
    let digest = Sha256::digest(sent);
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

/// A file as it was before the web build packed it.
fn unpacked(br: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut plain = Vec::new();
    brotli_decompressor::BrotliDecompress(&mut &br[..], &mut plain)?;
    Ok(plain)
}

/// Whether the client takes this coding (`br`, `gzip`): it is in `Accept-Encoding`, unless with a quality of 0.
pub(crate) fn takes(headers: &HeaderMap, wanted: &str) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|coding| {
            let mut parts = coding.split(';').map(str::trim);
            parts.next().is_some_and(|c| c.eq_ignore_ascii_case(wanted))
                && parts.all(|p| match p.strip_prefix("q=") {
                    Some(q) => q.parse::<f32>().is_ok_and(|q| q > 0.0),
                    None => true,
                })
        })
}

/// Whether one `If-None-Match` line matches the entry document (weak comparison, as the header asks); every line of
/// the header is checked.
fn matches(if_none_match: &HeaderValue, etag: &str) -> bool {
    if_none_match.to_str().is_ok_and(|v| {
        v.split(',')
            .map(str::trim)
            .any(|t| t == "*" || t.strip_prefix("W/").unwrap_or(t) == etag)
    })
}

/// Headers every static response carries, the 405 included.
fn secured(mut response: Response) -> Response {
    let h = response.headers_mut();
    // Scripts, workers, styles, images, fonts and connections from this origin only; never framed. A worker
    // script's own response sets the worker's policy, so the assets carry it too.
    h.insert("content-security-policy", HeaderValue::from_static(CSP));
    // Keeps the Origin header on same-origin requests (WebKit drops it under stricter policies, and invitation
    // redemption checks it) while sending nothing to other origins.
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    // Every type comes from the fixed table, so the browser must never guess another.
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // A page opened from another origin gets no handle to this window, and this one none to it.
    h.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    // Other origins cannot load these files into their own pages.
    h.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    response
}

async fn serve(request: Request<Body>) -> Response {
    let path = request.uri().path();
    let lookup = if is_page(path) { "/" } else { path };
    let Some(&(route, mime, stored, packed)) = FILES.iter().find(|(r, ..)| *r == lookup) else {
        return crate::http::error(sw_control::Error::Rule("not_found"));
    };
    let head = request.method() == Method::HEAD;
    if !head && request.method() != Method::GET {
        let mut r = StatusCode::METHOD_NOT_ALLOWED.into_response();
        r.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return secured(r);
    }
    let br = packed && takes(request.headers(), "br");
    let body = if packed && !br {
        match unpacked(stored) {
            Ok(plain) => Bytes::from(plain),
            Err(_) => return crate::http::error(sw_control::Error::Unavailable),
        }
    } else {
        Bytes::from_static(stored)
    };
    let mut r = if route == "/" {
        let etag = etag(&body);
        let fresh = request
            .headers()
            .get_all(header::IF_NONE_MATCH)
            .iter()
            .any(|v| matches(v, &etag));
        let mut r = if fresh {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            sized(head, body)
        };
        let h = r.headers_mut();
        if let Ok(etag) = HeaderValue::from_str(&etag) {
            h.insert(header::ETAG, etag);
        }
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        r
    } else {
        let mut r = sized(head, body);
        r.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(ASSET_CACHE));
        r
    };
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    if packed {
        h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if br {
        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static("br"));
    }
    secured(r)
}

/// A 200 with the file, or for `HEAD` its length and no body.
fn sized(head: bool, body: Bytes) -> Response {
    let length = body.len();
    let mut r = if head {
        Body::empty().into_response()
    } else {
        Body::from(body).into_response()
    };
    r.headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    r
}

#[cfg(test)]
mod tests {
    use crate::web_list::{TYPES, list};
    use std::path::Path;

    fn dir() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("assets")).unwrap();
        std::fs::write(d.path().join("index.html"), b"<!doctype html>").unwrap();
        std::fs::write(d.path().join("assets/app-1a2b.js"), b"").unwrap();
        d
    }

    #[test]
    fn the_listing_serves_the_entry_document_at_the_root_and_every_asset_by_its_exact_path() {
        let d = dir();
        std::fs::create_dir(d.path().join("assets/fonts")).unwrap();
        std::fs::write(d.path().join("assets/fonts/ui-9f8e.woff2"), b"").unwrap();
        std::fs::write(d.path().join("assets/manifest-a1b2c3d4.webmanifest"), b"{}").unwrap();
        let files = list(d.path()).unwrap();
        assert_eq!(files[0].path, d.path().join("index.html"));
        let routes: Vec<(&str, &str)> = files.iter().map(|f| (f.route.as_str(), f.mime)).collect();
        assert_eq!(
            routes,
            [
                ("/", "text/html; charset=utf-8"),
                ("/assets/app-1a2b.js", "text/javascript; charset=utf-8"),
                ("/assets/fonts/ui-9f8e.woff2", "font/woff2"),
                (
                    "/assets/manifest-a1b2c3d4.webmanifest",
                    "application/manifest+json"
                ),
            ]
        );
    }

    #[test]
    fn a_build_directory_the_server_cannot_serve_exactly_is_refused_with_a_reason() {
        let missing = list(Path::new("/nonexistent/web/dist")).err().unwrap();
        assert!(missing.contains("is not a directory"), "{missing}");
        let d = dir();
        std::fs::remove_file(d.path().join("index.html")).unwrap();
        assert!(list(d.path()).err().unwrap().contains("has no index.html"));
        for (name, reason) in [
            ("assets/app.exe", "no MIME type"),
            ("assets/noextension", "no MIME type"),
            ("assets/.DS_Store", "not served"),
            ("assets/a b.js", "not served"),
            ("assets/gone-1a2b.js.br", "a file that is not there"),
            ("favicon.ico", "only index.html and files under assets/"),
        ] {
            let d = dir();
            std::fs::write(d.path().join(name), b"").unwrap();
            let e = list(d.path())
                .err()
                .unwrap_or_else(|| panic!("{name} was accepted"));
            assert!(e.contains(reason), "{name}: {e}");
        }
        assert!(
            TYPES.iter().all(|(e, _)| *e != "html"),
            "only the entry document is HTML"
        );
        // WebAssembly would need 'wasm-unsafe-eval' in the policy, which has not been decided.
        assert!(TYPES.iter().all(|(e, _)| *e != "wasm"));
        // A Unix socket inside assets/ is neither a file nor a directory.
        let d = dir();
        let _socket = std::os::unix::net::UnixListener::bind(d.path().join("assets/a.js")).unwrap();
        let e = list(d.path()).err().unwrap();
        assert!(e.contains("not a regular file or directory"), "{e}");
    }

    #[test]
    fn a_brotli_copy_belongs_to_its_file_and_has_no_path_of_its_own() {
        let d = dir();
        for name in ["index.html.br", "assets/app-1a2b.js.br"] {
            std::fs::write(d.path().join(name), b"").unwrap();
        }
        std::fs::write(d.path().join("assets/app-1a2b.css"), b"").unwrap();
        let files = list(d.path()).unwrap();
        let copies: Vec<(&str, bool)> = files
            .iter()
            .map(|f| (f.route.as_str(), f.br.is_some()))
            .collect();
        assert_eq!(
            copies,
            [
                ("/", true),
                ("/assets/app-1a2b.css", false),
                ("/assets/app-1a2b.js", true)
            ]
        );
        // A copy of a copy is a copy of nothing.
        std::fs::write(d.path().join("assets/app-1a2b.js.br.br"), b"").unwrap();
        assert!(list(d.path()).is_err());
    }

    /// The test build's `web-fixture/` has brotli copies of the entry document and the stylesheet, not of the scripts.
    #[cfg(web_fixture)]
    #[tokio::test]
    async fn a_client_that_takes_brotli_gets_the_copy_and_any_other_the_file() {
        const STYLE: &str = "/assets/index-4f3a9c2e.css";
        const SCRIPT: &str = "/assets/index-b71d05e3.js";
        let ask = async |method: &str, path: &str, headers: &[(&str, &str)]| {
            let mut request = axum::http::Request::builder().method(method).uri(path);
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            let r = super::serve(request.body(axum::body::Body::empty()).unwrap()).await;
            let (head, body) = r.into_parts();
            let header = |name: &str| {
                head.headers
                    .get(name)
                    .map(|v| v.to_str().unwrap().to_owned())
            };
            let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            (
                head.status.as_u16(),
                ["content-encoding", "vary", "content-length", "etag"].map(header),
                body,
            )
        };
        let file = |path: &str| {
            let name = path.strip_prefix('/').filter(|p| !p.is_empty());
            let path = Path::new("web-fixture").join(name.unwrap_or("index.html"));
            let copy = path.with_added_extension("br");
            (std::fs::read(path).unwrap(), std::fs::read(copy).ok())
        };
        let vary = Some("Accept-Encoding".to_owned());
        for path in ["/", STYLE] {
            let (plain, br) = file(path);
            let (plain, br) = (&plain[..], &br.unwrap()[..]);
            for (accept, sent) in [
                (Some("gzip, deflate, br, zstd"), br),
                (Some("BR;q=0.5"), br),
                (Some("gzip, br;q=0"), plain),
                (Some("br; q=0.000"), plain),
                (Some("gzip"), plain),
                (None, plain),
            ] {
                let headers: Vec<_> = accept.map(|a| ("accept-encoding", a)).into_iter().collect();
                for method in ["GET", "HEAD"] {
                    let (status, [encoding, varies, length, _], body) =
                        ask(method, path, &headers).await;
                    let what = format!("{method} {path} {accept:?}");
                    assert_eq!(status, 200, "{what}");
                    assert_eq!(encoding.as_deref(), (sent == br).then_some("br"), "{what}");
                    assert_eq!(varies, vary, "{what}");
                    assert_eq!(length, Some(sent.len().to_string()), "{what}");
                    let expected = if method == "GET" { sent } else { &[] };
                    assert_eq!(body, expected, "{what}");
                }
            }
        }
        // Each encoding of the entry document has its own tag, and only that one is still fresh.
        let br = ("accept-encoding", "br");
        let plain_tag = ask("GET", "/", &[]).await.1[3].clone().unwrap();
        let br_tag = ask("GET", "/", &[br]).await.1[3].clone().unwrap();
        assert_ne!(plain_tag, br_tag);
        let (status, [_, varies, length, tag], body) =
            ask("GET", "/", &[br, ("if-none-match", &br_tag)]).await;
        assert_eq!(
            (status, varies, length, tag),
            (304, vary, None, Some(br_tag))
        );
        assert!(body.is_empty());
        let other = ask("GET", "/", &[br, ("if-none-match", &plain_tag)]).await;
        assert_eq!(other.0, 200);
        // A file without a copy is sent as it is.
        let (status, [encoding, varies, _, _], body) = ask("GET", SCRIPT, &[br]).await;
        assert_eq!((status, encoding, varies), (200, None, None));
        assert_eq!(body, file(SCRIPT).0);
    }

    /// The error for a build directory, which must name a symbolic link.
    fn refused_as_a_link(d: &tempfile::TempDir) {
        let e = list(d.path())
            .err()
            .unwrap_or_else(|| panic!("a link inside the build directory was accepted"));
        assert!(e.contains("is a symbolic link"), "{e}");
    }

    #[test]
    fn a_link_to_a_file_outside_the_build_directory_is_refused() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), b"secret").unwrap();
        let d = dir();
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            d.path().join("assets/x.txt"),
        )
        .unwrap();
        refused_as_a_link(&d);
    }

    #[test]
    fn a_link_to_a_directory_outside_the_build_directory_is_refused() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), b"secret").unwrap();
        let d = dir();
        std::os::unix::fs::symlink(outside.path(), d.path().join("assets/sub")).unwrap();
        refused_as_a_link(&d);
    }

    #[test]
    fn a_link_that_loops_back_to_a_parent_is_refused_without_walking_it() {
        let d = dir();
        std::os::unix::fs::symlink("..", d.path().join("assets/loop")).unwrap();
        refused_as_a_link(&d);
    }

    #[test]
    fn a_link_named_index_html_is_refused_but_the_directory_itself_may_be_a_link() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("passwd"), b"secret").unwrap();
        let d = dir();
        std::fs::remove_file(d.path().join("index.html")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("passwd"), d.path().join("index.html"))
            .unwrap();
        refused_as_a_link(&d);
        // SW_WEB_DIST may name a link to the build directory (as a macOS temporary folder is reached through one).
        let real = dir();
        let link = outside.path().join("dist");
        std::os::unix::fs::symlink(real.path(), &link).unwrap();
        assert_eq!(list(&link).unwrap().len(), 2);
    }
}
