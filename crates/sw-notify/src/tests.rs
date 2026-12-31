// Loopback guard: every test server in this file binds 127.0.0.1 on port 0 inside the test.
// No test resolves a host name, and nothing in this crate connects anywhere except loopback.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes as AxumBytes;
use axum::extract::State;
use axum::http::{HeaderMap as AxumHeaderMap, Method, StatusCode, Uri};
use axum::response::IntoResponse;
use axum::routing::any;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use hmac::{Hmac, Mac};
use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

use crate::http::{MAX_RESPONSE_BODY_BYTES, parse_retry_after, retry_after_at};
use crate::types::{
    is_forbidden_header_name, is_http_token, parse_extra_header_name, parse_header_value,
    redacted_url, validate_http_url, validate_notification, validate_topic,
};
use crate::{
    Channel, ConfigError, Delivered, Image, ImageType, Notification, Ntfy, NtfyConfig, Priority,
    Reason, SendError, Webhook, WebhookConfig,
};

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: Method,
    path_and_query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn header_values(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

async fn spawn_recording_server(
    status: StatusCode,
) -> (SocketAddr, Arc<Mutex<Vec<RecordedRequest>>>) {
    let recorded: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let state = (recorded.clone(), status);

    let app = Router::new()
        .fallback(any(
            |State((log, status)): State<(Arc<Mutex<Vec<RecordedRequest>>>, StatusCode)>,
             method: Method,
             uri: Uri,
             headers: AxumHeaderMap,
             body: AxumBytes| async move {
                let mut pairs = Vec::new();
                for (name, value) in &headers {
                    pairs.push((
                        name.as_str().to_string(),
                        String::from_utf8_lossy(value.as_bytes()).into_owned(),
                    ));
                }
                log.lock().unwrap().push(RecordedRequest {
                    method,
                    path_and_query: uri
                        .path_and_query()
                        .map(|pq| pq.as_str().to_string())
                        .unwrap_or_default(),
                    headers: pairs,
                    body: body.to_vec(),
                });
                status
            },
        ))
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, recorded)
}

fn sample_notification() -> Notification {
    Notification {
        id: "evt-001".to_string(),
        time_us: 1_700_000_000_123_456,
        title: "Person at front door".to_string(),
        body: "Detected on driveway camera".to_string(),
        link: Some(Url::parse("https://nvr.example.invalid/events/evt-001").unwrap()),
        priority: Priority::Normal,
        tags: vec!["person".to_string(), "front-door".to_string()],
        image: Some(Image {
            bytes: Bytes::from_static(&[0xFF, 0xD8, 0xFF, 0xD9]),
            media_type: ImageType::Jpeg,
            width: 1280,
            height: 720,
        }),
        event: serde_json::json!({"camera": "front", "score": 0.92}),
    }
}

#[test]
fn notification_limits_boundaries_pass() {
    let mut n = sample_notification();
    n.id = "a".repeat(128);
    n.title = "é".repeat(200);
    n.body = "ü".repeat(2000);
    n.tags = (0..16)
        .map(|i| format!("t{i:02}_{}", "x".repeat(60)))
        .collect();
    assert_eq!(n.tags.len(), 16);
    assert!(n.tags.iter().all(|t| t.chars().count() == 64));
    assert_eq!(validate_notification(&n), Ok(()));

    // Minimum valid boundaries: 1-char id, 1-char title, empty body, empty tags.
    n.id = "1".to_string();
    n.title = "!".to_string();
    n.body = String::new();
    n.tags = Vec::new();
    assert_eq!(validate_notification(&n), Ok(()));
}

#[test]
fn notification_limits_reject_invalid_fields() {
    // Empty id
    let mut n = sample_notification();
    n.id = String::new();
    assert_eq!(validate_notification(&n), Err(SendError::Invalid("id")));

    // 129-char id
    let mut n = sample_notification();
    n.id = "a".repeat(129);
    assert_eq!(validate_notification(&n), Err(SendError::Invalid("id")));

    // Non-ASCII id
    let mut n = sample_notification();
    n.id = "evt-é".to_string();
    assert_eq!(validate_notification(&n), Err(SendError::Invalid("id")));

    // Empty title
    let mut n = sample_notification();
    n.title = String::new();
    assert_eq!(validate_notification(&n), Err(SendError::Invalid("title")));

    // 201-char title
    let mut n = sample_notification();
    n.title = "a".repeat(201);
    assert_eq!(validate_notification(&n), Err(SendError::Invalid("title")));

    // 2001-char body
    let mut n = sample_notification();
    n.body = "b".repeat(2001);
    assert_eq!(validate_notification(&n), Err(SendError::Invalid("body")));

    // 17 tags
    let mut n = sample_notification();
    n.tags = (0..17).map(|i| format!("tag-{i}")).collect();
    assert_eq!(validate_notification(&n), Err(SendError::Invalid("tags")));

    // Empty tag
    let mut n = sample_notification();
    n.tags = vec!["ok".to_string(), String::new()];
    assert_eq!(validate_notification(&n), Err(SendError::Invalid("tags")));

    // 65-char tag
    let mut n = sample_notification();
    n.tags = vec!["z".repeat(65)];
    assert_eq!(validate_notification(&n), Err(SendError::Invalid("tags")));
}

#[test]
fn config_validators_enforce_rules() {
    // URL scheme
    let ftp = Url::parse("ftp://127.0.0.1/hook").unwrap();
    assert_eq!(
        validate_http_url(&ftp, "url"),
        Err(ConfigError::InvalidUrlScheme { field: "url" })
    );
    let http = Url::parse("http://127.0.0.1/hook").unwrap();
    assert_eq!(validate_http_url(&http, "url"), Ok(()));
    let https = Url::parse("https://127.0.0.1/hook").unwrap();
    assert_eq!(validate_http_url(&https, "url"), Ok(()));

    // User info
    let with_user = Url::parse("https://alice@127.0.0.1/hook").unwrap();
    assert_eq!(
        validate_http_url(&with_user, "url"),
        Err(ConfigError::UrlHasUserInfo { field: "url" })
    );
    let with_pass = Url::parse("https://:secret@127.0.0.1/hook").unwrap();
    assert_eq!(
        validate_http_url(&with_pass, "server"),
        Err(ConfigError::UrlHasUserInfo { field: "server" })
    );

    // Header names
    assert!(is_http_token("X-Custom-Header_1"));
    assert!(!is_http_token(""));
    assert!(!is_http_token("Bad Header"));
    assert!(!is_http_token("Bad:Header"));
    assert_eq!(
        parse_extra_header_name("Bad Header"),
        Err(ConfigError::InvalidHeaderName)
    );
    for forbidden in [
        "host",
        "Host",
        "CONTENT-LENGTH",
        "Content-Type",
        "user-agent",
        "X-Signature-256",
        "x-signature-256",
    ] {
        assert!(is_forbidden_header_name(forbidden));
        assert_eq!(
            parse_extra_header_name(forbidden),
            Err(ConfigError::ForbiddenHeaderName)
        );
    }

    // Header values with control characters
    assert_eq!(
        parse_header_value("val\r\nX-Evil: 1", "headers"),
        Err(ConfigError::InvalidHeaderValue { field: "headers" })
    );
    assert_eq!(
        parse_header_value("val\0null", "headers"),
        Err(ConfigError::InvalidHeaderValue { field: "headers" })
    );
    assert_eq!(
        parse_header_value("val\x7fdel", "headers"),
        Err(ConfigError::InvalidHeaderValue { field: "headers" })
    );
    assert!(parse_header_value("Bearer token-123", "headers").is_ok());

    // Topic rules
    assert_eq!(validate_topic(""), Err(ConfigError::InvalidTopic));
    assert_eq!(
        validate_topic(&"a".repeat(65)),
        Err(ConfigError::InvalidTopic)
    );
    assert_eq!(validate_topic("has/slash"), Err(ConfigError::InvalidTopic));
    assert_eq!(validate_topic("has space"), Err(ConfigError::InvalidTopic));
    assert_eq!(validate_topic("has.dot"), Err(ConfigError::InvalidTopic));
    assert_eq!(validate_topic(&"A".repeat(64)), Ok(()));
    assert_eq!(validate_topic("cam_01-alerts"), Ok(()));

    // URL redaction prints only scheme, host, and optional explicit port.
    let messy = Url::parse("https://user:pass@127.0.0.1:8443/ntfy/hook?token=SECRET#frag").unwrap();
    assert_eq!(redacted_url(&messy), "https://127.0.0.1:8443");
    let no_port = Url::parse("https://hooks.example.invalid/services/secret/path?k=v").unwrap();
    assert_eq!(redacted_url(&no_port), "https://hooks.example.invalid");
}

#[test]
fn retry_after_parsing() {
    let mut headers = HeaderMap::new();
    assert_eq!(parse_retry_after(&headers), None);

    headers.insert(RETRY_AFTER, HeaderValue::from_static("30"));
    assert_eq!(parse_retry_after(&headers), Some(30));

    headers.insert(RETRY_AFTER, HeaderValue::from_static(" 120 "));
    assert_eq!(parse_retry_after(&headers), Some(120));

    // A date in the past asks for no wait.
    headers.insert(
        RETRY_AFTER,
        HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
    );
    assert_eq!(parse_retry_after(&headers), Some(0));

    headers.insert(RETRY_AFTER, HeaderValue::from_static("-5"));
    assert_eq!(parse_retry_after(&headers), None);

    headers.insert(RETRY_AFTER, HeaderValue::from_static("not-a-number"));
    assert_eq!(parse_retry_after(&headers), None);

    // A valid number too large for the type is the longest wait, not no Retry-After at all.
    for huge in ["4294967296", "999999999999999999999999999999"] {
        headers.insert(RETRY_AFTER, HeaderValue::from_static(huge));
        assert_eq!(parse_retry_after(&headers), Some(u32::MAX), "{huge}");
    }
}

/// The three HTTP-date forms (RFC 9110 section 5.6.7), as seconds from a fixed now.
#[test]
fn retry_after_dates() {
    // 2015-10-21 07:26:00 UTC.
    let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_445_412_360);
    for raw in [
        "Wed, 21 Oct 2015 07:28:00 GMT",
        "Wednesday, 21-Oct-15 07:28:00 GMT",
        "Wed Oct 21 07:28:00 2015",
    ] {
        assert_eq!(retry_after_at(raw, now), Some(120), "{raw}");
    }
    // A date before now asks for no wait.
    assert_eq!(retry_after_at("Thu Oct  1 07:28:00 2015", now), Some(0));
    assert_eq!(
        retry_after_at("Wed, 21 Oct 2015 07:26:00 GMT", now),
        Some(0)
    );
    for bad in [
        "Wed, 32 Oct 2015 07:28:00 GMT",
        "Wed, 21 Okt 2015 07:28:00 GMT",
        "Wed, 21 Oct 2015 25:28:00 GMT",
        "Wed, 21 Oct 2015 07:28:00 PST",
        "",
    ] {
        assert_eq!(retry_after_at(bad, now), None, "{bad}");
    }
}

fn independent_hmac_sha256_header(secret: &[u8], body: &[u8]) -> String {
    type TestHmac = Hmac<Sha256>;
    let mut mac = TestHmac::new_from_slice(secret).unwrap();
    mac.update(body);
    let bytes = mac.finalize().into_bytes();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256={hex}")
}

#[tokio::test]
async fn webhook_full_notification_signed_and_extra_headers() {
    let (addr, recorded) = spawn_recording_server(StatusCode::OK).await;
    let secret = "webhook-test-secret-42";
    let channel = Webhook::new(WebhookConfig {
        url: Url::parse(&format!("http://{addr}/hooks/events?source=test")).unwrap(),
        headers: vec![
            (
                "Authorization".to_string(),
                "Bearer extra-token".to_string(),
            ),
            ("X-Custom".to_string(), "val-1".to_string()),
            ("X-Custom".to_string(), "val-2".to_string()),
        ],
        signing_secret: Some(secret.to_string()),
    })
    .unwrap();

    let mut notification = sample_notification();
    notification.priority = Priority::High;

    let delivered = channel.send(&notification).await.unwrap();
    assert_eq!(delivered, Delivered { status: 200 });

    let requests = recorded.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let req = &requests[0];

    assert_eq!(req.method, Method::POST);
    assert_eq!(req.path_and_query, "/hooks/events?source=test");
    assert_eq!(req.header("user-agent"), Some("nvr-notify/1"));
    assert_eq!(req.header("content-type"), Some("application/json"));
    assert_eq!(req.header("authorization"), Some("Bearer extra-token"));
    assert_eq!(req.header_values("x-custom"), vec!["val-1", "val-2"]);

    // Exact JSON bytes including key order and no extra keys.
    let expected_body = concat!(
        r#"{"id":"evt-001","#,
        r#""time_us":1700000000123456,"#,
        r#""title":"Person at front door","#,
        r#""body":"Detected on driveway camera","#,
        r#""link":"https://nvr.example.invalid/events/evt-001","#,
        r#""priority":"high","#,
        r#""tags":["person","front-door"],"#,
        r#""image":{"media_type":"image/jpeg","width":1280,"height":720},"#,
        r#""event":{"camera":"front","score":0.92}}"#
    );
    assert_eq!(req.body, expected_body.as_bytes());

    // Signature verified against a second HMAC computation AND an out-of-code constant.
    const EXPECTED_SIGNATURE: &str =
        "sha256=75eabd858bb91caac0158ca1b0861737e3b90853503c55e2f70d1d77ca98f664";
    let received_sig = req.header("x-signature-256").expect("signature header");
    assert_eq!(received_sig, EXPECTED_SIGNATURE);
    assert_eq!(
        received_sig,
        independent_hmac_sha256_header(secret.as_bytes(), &req.body)
    );
}

#[tokio::test]
async fn webhook_minimal_notification_without_secret() {
    let (addr, recorded) = spawn_recording_server(StatusCode::NO_CONTENT).await;
    let channel = Webhook::new(WebhookConfig {
        url: Url::parse(&format!("http://{addr}/notify")).unwrap(),
        headers: Vec::new(),
        signing_secret: None,
    })
    .unwrap();

    let notification = Notification {
        id: "min-1".to_string(),
        time_us: 0,
        title: "Motion".to_string(),
        body: String::new(),
        link: None,
        priority: Priority::Low,
        tags: Vec::new(),
        image: None,
        event: serde_json::Value::Null,
    };

    let delivered = channel.send(&notification).await.unwrap();
    assert_eq!(delivered, Delivered { status: 204 });

    let requests = recorded.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let req = &requests[0];

    assert_eq!(req.method, Method::POST);
    assert_eq!(req.path_and_query, "/notify");
    assert_eq!(req.header("user-agent"), Some("nvr-notify/1"));
    assert_eq!(req.header("content-type"), Some("application/json"));
    assert_eq!(req.header("x-signature-256"), None);

    let expected_body = concat!(
        r#"{"id":"min-1","#,
        r#""time_us":0,"#,
        r#""title":"Motion","#,
        r#""body":"","#,
        r#""link":null,"#,
        r#""priority":"low","#,
        r#""tags":[],"#,
        r#""image":null,"#,
        r#""event":null}"#
    );
    assert_eq!(req.body, expected_body.as_bytes());
}

#[tokio::test]
async fn webhook_png_image_and_normal_priority_and_invalid_sends_nothing() {
    let (addr, recorded) = spawn_recording_server(StatusCode::OK).await;
    let channel = Webhook::new(WebhookConfig {
        url: Url::parse(&format!("http://{addr}/hook")).unwrap(),
        headers: Vec::new(),
        signing_secret: None,
    })
    .unwrap();

    let mut invalid = sample_notification();
    invalid.title = String::new();
    assert_eq!(
        channel.send(&invalid).await,
        Err(SendError::Invalid("title"))
    );
    assert!(recorded.lock().unwrap().is_empty());

    let mut png_notif = sample_notification();
    png_notif.priority = Priority::Normal;
    png_notif.image = Some(Image {
        bytes: Bytes::from_static(&[0x89, 0x50, 0x4E, 0x47]),
        media_type: ImageType::Png,
        width: 640,
        height: 480,
    });
    assert_eq!(
        channel.send(&png_notif).await,
        Ok(Delivered { status: 200 })
    );

    let requests = recorded.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let body_str = std::str::from_utf8(&requests[0].body).unwrap();
    assert!(body_str.contains(r#""priority":"normal""#));
    assert!(body_str.contains(r#""image":{"media_type":"image/png","width":640,"height":480}"#));
}

#[test]
fn webhook_config_errors() {
    let ok_url = Url::parse("http://127.0.0.1/hook").unwrap();

    assert_eq!(
        Webhook::new(WebhookConfig {
            url: Url::parse("ws://127.0.0.1/hook").unwrap(),
            headers: Vec::new(),
            signing_secret: None,
        })
        .unwrap_err(),
        ConfigError::InvalidUrlScheme { field: "url" }
    );

    assert_eq!(
        Webhook::new(WebhookConfig {
            url: Url::parse("http://user:pass@127.0.0.1/hook").unwrap(),
            headers: Vec::new(),
            signing_secret: None,
        })
        .unwrap_err(),
        ConfigError::UrlHasUserInfo { field: "url" }
    );

    assert_eq!(
        Webhook::new(WebhookConfig {
            url: ok_url.clone(),
            headers: vec![("Bad Name".to_string(), "v".to_string())],
            signing_secret: None,
        })
        .unwrap_err(),
        ConfigError::InvalidHeaderName
    );

    for forbidden in [
        "Host",
        "Content-Length",
        "Content-Type",
        "User-Agent",
        "X-Signature-256",
    ] {
        assert_eq!(
            Webhook::new(WebhookConfig {
                url: ok_url.clone(),
                headers: vec![(forbidden.to_string(), "v".to_string())],
                signing_secret: None,
            })
            .unwrap_err(),
            ConfigError::ForbiddenHeaderName
        );
    }

    assert_eq!(
        Webhook::new(WebhookConfig {
            url: ok_url.clone(),
            headers: vec![("X-Token".to_string(), "abc\ndef".to_string())],
            signing_secret: None,
        })
        .unwrap_err(),
        ConfigError::InvalidHeaderValue { field: "headers" }
    );

    assert_eq!(
        Webhook::new(WebhookConfig {
            url: ok_url,
            headers: Vec::new(),
            signing_secret: Some(String::new()),
        })
        .unwrap_err(),
        ConfigError::EmptySecret {
            field: "signing_secret"
        }
    );
}

#[tokio::test]
async fn ntfy_without_image_json_priorities_empty_body_bearer_and_prefix() {
    let (addr, recorded) = spawn_recording_server(StatusCode::OK).await;
    let channel = Ntfy::new(NtfyConfig {
        server: Url::parse(&format!("http://{addr}/ntfy/")).unwrap(),
        topic: "front_door-01".to_string(),
        token: Some("tk_secret_token".to_string()),
    })
    .unwrap();

    // Full notification without image (High -> 5)
    let mut n = sample_notification();
    n.image = None;
    n.priority = Priority::High;
    assert_eq!(channel.send(&n).await, Ok(Delivered { status: 200 }));

    // Normal -> 3, no link (click omitted), empty body -> title sent as message and title omitted
    let empty_body = Notification {
        id: "evt-002".to_string(),
        time_us: 1_700_000_000_000_000,
        title: "Motion ended".to_string(),
        body: String::new(),
        link: None,
        priority: Priority::Normal,
        tags: vec!["motion".to_string()],
        image: None,
        event: serde_json::Value::Null,
    };
    assert_eq!(
        channel.send(&empty_body).await,
        Ok(Delivered { status: 200 })
    );

    // Low -> 2, without token
    let no_token_channel = Ntfy::new(NtfyConfig {
        server: Url::parse(&format!("http://{addr}/prefix/ntfy")).unwrap(),
        topic: "alerts".to_string(),
        token: None,
    })
    .unwrap();
    let mut low = sample_notification();
    low.image = None;
    low.priority = Priority::Low;
    low.tags = Vec::new();
    low.link = None;
    assert_eq!(
        no_token_channel.send(&low).await,
        Ok(Delivered { status: 200 })
    );

    let requests = recorded.lock().unwrap();
    assert_eq!(requests.len(), 3);

    // 1. High priority with link and bearer token
    let r0 = &requests[0];
    assert_eq!(r0.method, Method::POST);
    assert_eq!(r0.path_and_query, "/ntfy/");
    assert_eq!(r0.header("user-agent"), Some("nvr-notify/1"));
    assert_eq!(r0.header("content-type"), Some("application/json"));
    assert_eq!(r0.header("authorization"), Some("Bearer tk_secret_token"));
    let j0: serde_json::Value = serde_json::from_slice(&r0.body).unwrap();
    assert_eq!(
        j0,
        serde_json::json!({
            "topic": "front_door-01",
            "title": "Person at front door",
            "message": "Detected on driveway camera",
            "priority": 5,
            "tags": ["person", "front-door"],
            "click": "https://nvr.example.invalid/events/evt-001"
        })
    );

    // 2. Empty body: title sent as message, title omitted, click omitted, Normal -> 3
    let r1 = &requests[1];
    assert_eq!(r1.method, Method::POST);
    assert_eq!(r1.path_and_query, "/ntfy/");
    let j1: serde_json::Value = serde_json::from_slice(&r1.body).unwrap();
    assert!(j1.get("title").is_none());
    assert!(j1.get("click").is_none());
    assert_eq!(
        j1,
        serde_json::json!({
            "topic": "front_door-01",
            "message": "Motion ended",
            "priority": 3,
            "tags": ["motion"]
        })
    );

    // 3. Low -> 2, no Authorization header, path prefix without trailing slash normalized to '/'
    let r2 = &requests[2];
    assert_eq!(r2.method, Method::POST);
    assert_eq!(r2.path_and_query, "/prefix/ntfy/");
    assert_eq!(r2.header("authorization"), None);
    let j2: serde_json::Value = serde_json::from_slice(&r2.body).unwrap();
    assert_eq!(j2["priority"], serde_json::json!(2));
    assert_eq!(j2["topic"], serde_json::json!("alerts"));
}

#[test]
fn ntfy_config_errors() {
    let ok_server = Url::parse("http://127.0.0.1/ntfy/").unwrap();

    assert_eq!(
        Ntfy::new(NtfyConfig {
            server: Url::parse("ftp://127.0.0.1/").unwrap(),
            topic: "alerts".to_string(),
            token: None,
        })
        .unwrap_err(),
        ConfigError::InvalidUrlScheme { field: "server" }
    );

    assert_eq!(
        Ntfy::new(NtfyConfig {
            server: Url::parse("https://user@127.0.0.1/").unwrap(),
            topic: "alerts".to_string(),
            token: None,
        })
        .unwrap_err(),
        ConfigError::UrlHasUserInfo { field: "server" }
    );

    assert_eq!(
        Ntfy::new(NtfyConfig {
            server: ok_server.clone(),
            topic: String::new(),
            token: None,
        })
        .unwrap_err(),
        ConfigError::InvalidTopic
    );

    assert_eq!(
        Ntfy::new(NtfyConfig {
            server: ok_server.clone(),
            topic: "bad/topic".to_string(),
            token: None,
        })
        .unwrap_err(),
        ConfigError::InvalidTopic
    );

    assert_eq!(
        Ntfy::new(NtfyConfig {
            server: ok_server.clone(),
            topic: "alerts".to_string(),
            token: Some(String::new()),
        })
        .unwrap_err(),
        ConfigError::EmptySecret { field: "token" }
    );

    assert_eq!(
        Ntfy::new(NtfyConfig {
            server: ok_server,
            topic: "alerts".to_string(),
            token: Some("bad\r\ntoken".to_string()),
        })
        .unwrap_err(),
        ConfigError::InvalidHeaderValue { field: "token" }
    );
}

fn decode_rfc2047_b(header: &str) -> String {
    let b64 = header
        .strip_prefix("=?UTF-8?B?")
        .and_then(|s| s.strip_suffix("?="))
        .expect("RFC 2047 UTF-8 Base64 header");
    let raw = STANDARD.decode(b64).expect("valid base64");
    String::from_utf8(raw).expect("valid utf-8")
}

#[tokio::test]
async fn ntfy_with_image_put_headers_body_rfc2047_and_prefix() {
    let (addr, recorded) = spawn_recording_server(StatusCode::OK).await;
    let channel = Ntfy::new(NtfyConfig {
        server: Url::parse(&format!("http://{addr}/ntfy/")).unwrap(),
        topic: "driveway_cam".to_string(),
        token: Some("tk_img_secret".to_string()),
    })
    .unwrap();

    // 1. ASCII JPEG with path prefix ending in '/'
    let jpeg_bytes = vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0xFF, 0xD9,
    ];
    let mut n = sample_notification();
    n.priority = Priority::High;
    n.image = Some(Image {
        bytes: Bytes::from(jpeg_bytes.clone()),
        media_type: ImageType::Jpeg,
        width: 1280,
        height: 720,
    });
    assert_eq!(channel.send(&n).await, Ok(Delivered { status: 200 }));

    // 2. Non-ASCII title + PNG + server URL prefix without trailing slash + multiline body
    let channel_no_slash = Ntfy::new(NtfyConfig {
        server: Url::parse(&format!("http://{addr}/sub/ntfy")).unwrap(),
        topic: "garden".to_string(),
        token: None,
    })
    .unwrap();
    let png_bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x01, 0x02];
    let non_ascii_title = "Caméra entrée — personne détectée 🚶";
    let mut n2 = sample_notification();
    n2.title = non_ascii_title.to_string();
    n2.body = "Line 1\nLine 2".to_string();
    n2.priority = Priority::Low;
    n2.link = None;
    n2.tags = vec!["person".to_string()];
    n2.image = Some(Image {
        bytes: Bytes::from(png_bytes.clone()),
        media_type: ImageType::Png,
        width: 800,
        height: 600,
    });
    assert_eq!(
        channel_no_slash.send(&n2).await,
        Ok(Delivered { status: 200 })
    );

    let requests = recorded.lock().unwrap();
    assert_eq!(requests.len(), 2);

    let r0 = &requests[0];
    assert_eq!(r0.method, Method::PUT);
    assert_eq!(r0.path_and_query, "/ntfy/driveway_cam");
    assert_eq!(r0.body, jpeg_bytes);
    assert_eq!(r0.header("user-agent"), Some("nvr-notify/1"));
    assert_eq!(r0.header("authorization"), Some("Bearer tk_img_secret"));
    assert_eq!(r0.header("filename"), Some("snapshot.jpg"));
    assert_eq!(r0.header("title"), Some("Person at front door"));
    assert_eq!(r0.header("message"), Some("Detected on driveway camera"));
    assert_eq!(r0.header("priority"), Some("5"));
    assert_eq!(r0.header("tags"), Some("person,front-door"));
    assert_eq!(
        r0.header("click"),
        Some("https://nvr.example.invalid/events/evt-001")
    );

    let r1 = &requests[1];
    assert_eq!(r1.method, Method::PUT);
    assert_eq!(r1.path_and_query, "/sub/ntfy/garden");
    assert_eq!(r1.body, png_bytes);
    assert_eq!(r1.header("authorization"), None);
    assert_eq!(r1.header("filename"), Some("snapshot.png"));
    assert_eq!(r1.header("priority"), Some("2"));
    assert_eq!(r1.header("tags"), Some("person"));
    assert_eq!(r1.header("click"), None);

    let encoded_title = r1.header("title").expect("Title header");
    assert!(encoded_title.starts_with("=?UTF-8?B?"));
    assert!(encoded_title.ends_with("?="));
    assert_eq!(decode_rfc2047_b(encoded_title), non_ascii_title);

    // Body with newline is also RFC 2047 encoded and decodes cleanly.
    let encoded_message = r1.header("message").expect("Message header");
    assert!(encoded_message.starts_with("=?UTF-8?B?"));
    assert_eq!(decode_rfc2047_b(encoded_message), "Line 1\nLine 2");
}

#[tokio::test]
async fn ntfy_with_image_rejects_comma_tag_and_oversized_image_without_sending() {
    let (addr, recorded) = spawn_recording_server(StatusCode::OK).await;
    let channel = Ntfy::new(NtfyConfig {
        server: Url::parse(&format!("http://{addr}/")).unwrap(),
        topic: "alerts".to_string(),
        token: None,
    })
    .unwrap();

    // Tag with a comma is Invalid("tags") and sends nothing.
    let mut bad_tag = sample_notification();
    bad_tag.tags = vec!["front,door".to_string()];
    assert_eq!(
        channel.send(&bad_tag).await,
        Err(SendError::Invalid("tags"))
    );

    // 16 MiB image is Permanent { TooLarge } and sends nothing.
    let mut huge = sample_notification();
    huge.image = Some(Image {
        bytes: Bytes::from(vec![0u8; 16 * 1024 * 1024]),
        media_type: ImageType::Jpeg,
        width: 3840,
        height: 2160,
    });
    assert_eq!(
        channel.send(&huge).await,
        Err(SendError::Permanent {
            reason: Reason::TooLarge
        })
    );

    assert!(recorded.lock().unwrap().is_empty());
}

async fn spawn_status_server(
    status: StatusCode,
    extra_header: Option<(&'static str, String)>,
    body: Vec<u8>,
) -> SocketAddr {
    let body = Arc::new(body);
    let app = Router::new().fallback(any(move || {
        let extra_header = extra_header.clone();
        let body = body.clone();
        async move {
            let mut resp = (status, body.as_ref().clone()).into_response();
            if let Some((name, value)) = extra_header {
                resp.headers_mut().insert(
                    axum::http::HeaderName::from_static(name),
                    axum::http::HeaderValue::from_str(&value).unwrap(),
                );
            }
            resp
        }
    }));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

fn make_channels(addr: SocketAddr, path: &str) -> (Webhook, Ntfy) {
    let url = Url::parse(&format!("http://{addr}{path}")).unwrap();
    let webhook = Webhook::new(WebhookConfig {
        url: url.clone(),
        headers: Vec::new(),
        signing_secret: None,
    })
    .unwrap();
    let ntfy = Ntfy::new(NtfyConfig {
        server: url,
        topic: "alerts".to_string(),
        token: None,
    })
    .unwrap();
    (webhook, ntfy)
}

#[tokio::test]
async fn outcomes_status_codes_and_retry_after_for_both_channels() {
    let mut n = sample_notification();
    n.image = None;

    // 200 and 204 -> Delivered
    for code in [StatusCode::OK, StatusCode::NO_CONTENT] {
        let addr = spawn_status_server(code, None, Vec::new()).await;
        let (webhook, ntfy) = make_channels(addr, "/");
        assert_eq!(
            webhook.send(&n).await,
            Ok(Delivered {
                status: code.as_u16()
            })
        );
        assert_eq!(
            ntfy.send(&n).await,
            Ok(Delivered {
                status: code.as_u16()
            })
        );
    }

    // 400, 401, 403, 404 -> Permanent { Status }
    for code in [
        StatusCode::BAD_REQUEST,
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::NOT_FOUND,
    ] {
        let addr = spawn_status_server(code, None, b"error body".to_vec()).await;
        let (webhook, ntfy) = make_channels(addr, "/");
        let expected = Err(SendError::Permanent {
            reason: Reason::Status(code.as_u16()),
        });
        assert_eq!(webhook.send(&n).await, expected);
        assert_eq!(ntfy.send(&n).await, expected);
    }

    // 408, 429, 500, 503 -> Retryable { Status, retry_after: None }
    for code in [
        StatusCode::REQUEST_TIMEOUT,
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::SERVICE_UNAVAILABLE,
    ] {
        let addr = spawn_status_server(code, None, Vec::new()).await;
        let (webhook, ntfy) = make_channels(addr, "/");
        let expected = Err(SendError::Retryable {
            reason: Reason::Status(code.as_u16()),
            retry_after: None,
        });
        assert_eq!(webhook.send(&n).await, expected);
        assert_eq!(ntfy.send(&n).await, expected);
    }

    // 429 with Retry-After: 30 -> Some(30)
    let addr = spawn_status_server(
        StatusCode::TOO_MANY_REQUESTS,
        Some(("retry-after", "30".to_string())),
        Vec::new(),
    )
    .await;
    let (webhook, ntfy) = make_channels(addr, "/");
    let expected = Err(SendError::Retryable {
        reason: Reason::Status(429),
        retry_after: Some(30),
    });
    assert_eq!(webhook.send(&n).await, expected);
    assert_eq!(ntfy.send(&n).await, expected);

    // 429 with a past HTTP-date Retry-After -> no wait
    let addr = spawn_status_server(
        StatusCode::TOO_MANY_REQUESTS,
        Some(("retry-after", "Wed, 21 Oct 2015 07:28:00 GMT".to_string())),
        Vec::new(),
    )
    .await;
    let (webhook, ntfy) = make_channels(addr, "/");
    let expected = Err(SendError::Retryable {
        reason: Reason::Status(429),
        retry_after: Some(0),
    });
    assert_eq!(webhook.send(&n).await, expected);
    assert_eq!(ntfy.send(&n).await, expected);

    // 429 with malformed Retry-After -> None
    let addr = spawn_status_server(
        StatusCode::TOO_MANY_REQUESTS,
        Some(("retry-after", "later".to_string())),
        Vec::new(),
    )
    .await;
    let (webhook, ntfy) = make_channels(addr, "/");
    let expected = Err(SendError::Retryable {
        reason: Reason::Status(429),
        retry_after: None,
    });
    assert_eq!(webhook.send(&n).await, expected);
    assert_eq!(ntfy.send(&n).await, expected);
}

#[tokio::test]
async fn outcomes_redirect_never_followed_for_both_channels() {
    let target_hits = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let target_url = format!("http://{addr}/target");

    let hits_clone = target_hits.clone();
    let app = Router::new()
        .route(
            "/start/",
            any(move || {
                let target_url = target_url.clone();
                async move {
                    let mut resp = StatusCode::MOVED_PERMANENTLY.into_response();
                    resp.headers_mut().insert(
                        axum::http::header::LOCATION,
                        axum::http::HeaderValue::from_str(&target_url).unwrap(),
                    );
                    resp
                }
            }),
        )
        .route(
            "/target",
            any(move || {
                let hits = hits_clone.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    StatusCode::OK
                }
            }),
        );

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (webhook, ntfy) = make_channels(addr, "/start/");
    let mut n = sample_notification();
    n.image = None;

    let expected = Err(SendError::Permanent {
        reason: Reason::Redirect,
    });
    assert_eq!(webhook.send(&n).await, expected);
    assert_eq!(ntfy.send(&n).await, expected);
    assert_eq!(target_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn outcomes_timeout_closed_port_and_tls_failure_for_both_channels() {
    let mut n = sample_notification();
    n.image = None;

    // 1. Server accepts TCP connections and never answers -> Retryable { Timeout }
    let stall_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stall_addr = stall_listener.local_addr().unwrap();
    let _stall_task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = stall_listener.accept().await {
            held.push(stream);
        }
    });

    let short = Duration::from_millis(150);
    let stall_url = Url::parse(&format!("http://{stall_addr}/")).unwrap();
    let webhook_timeout = Webhook::with_timeouts(
        WebhookConfig {
            url: stall_url.clone(),
            headers: Vec::new(),
            signing_secret: None,
        },
        short,
        short,
    )
    .unwrap();
    let ntfy_timeout = Ntfy::with_timeouts(
        NtfyConfig {
            server: stall_url,
            topic: "alerts".to_string(),
            token: None,
        },
        short,
        short,
    )
    .unwrap();

    let expected_timeout = Err(SendError::Retryable {
        reason: Reason::Timeout,
        retry_after: None,
    });
    assert_eq!(webhook_timeout.send(&n).await, expected_timeout);
    assert_eq!(ntfy_timeout.send(&n).await, expected_timeout);

    // 2. Closed loopback port -> Retryable { Connect }
    let closed_addr = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap()
    };
    let (webhook_closed, ntfy_closed) = make_channels(closed_addr, "/");
    let expected_connect = Err(SendError::Retryable {
        reason: Reason::Connect,
        retry_after: None,
    });
    assert_eq!(webhook_closed.send(&n).await, expected_connect);
    assert_eq!(ntfy_closed.send(&n).await, expected_connect);

    // 3. HTTPS client connecting to plain-HTTP loopback server -> Permanent { Tls }
    let plain_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let plain_addr = plain_listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = plain_listener.accept().await {
            tokio::spawn(async move {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let https_url = Url::parse(&format!("https://{plain_addr}/")).unwrap();
    let webhook_tls = Webhook::new(WebhookConfig {
        url: https_url.clone(),
        headers: Vec::new(),
        signing_secret: None,
    })
    .unwrap();
    let ntfy_tls = Ntfy::new(NtfyConfig {
        server: https_url,
        topic: "alerts".to_string(),
        token: None,
    })
    .unwrap();
    let expected_tls = Err(SendError::Permanent {
        reason: Reason::Tls,
    });
    assert_eq!(webhook_tls.send(&n).await, expected_tls);
    assert_eq!(ntfy_tls.send(&n).await, expected_tls);
}

#[tokio::test]
async fn response_body_read_is_capped_at_64_kib_for_1_mib_response() {
    let one_mib = vec![b'A'; 1024 * 1024];
    let addr = spawn_status_server(StatusCode::OK, None, one_mib).await;
    let (webhook, ntfy) = make_channels(addr, "/");

    let mut n = sample_notification();
    n.image = None;

    // Hyper's HTTP/1 default maximum read buffer is 408 KiB (417,792 bytes), so stopping at
    // the first chunk reaching 64 KiB reads at most 64 KiB + 408 KiB = 472 KiB, well under 1 MiB.
    const MAX_EXPECTED_READ: usize = MAX_RESPONSE_BODY_BYTES + 408 * 1024;

    let (wh_res, wh_bytes) = webhook.send_detailed(&n).await;
    assert_eq!(wh_res, Ok(Delivered { status: 200 }));
    assert!(
        wh_bytes >= MAX_RESPONSE_BODY_BYTES,
        "expected at least 64 KiB read, got {wh_bytes}"
    );
    assert!(
        wh_bytes <= MAX_EXPECTED_READ,
        "expected <= {MAX_EXPECTED_READ} bytes read, got {wh_bytes}"
    );

    let (ntfy_res, ntfy_bytes) = ntfy.send_detailed(&n).await;
    assert_eq!(ntfy_res, Ok(Delivered { status: 200 }));
    assert!(
        ntfy_bytes >= MAX_RESPONSE_BODY_BYTES,
        "expected at least 64 KiB read, got {ntfy_bytes}"
    );
    assert!(
        ntfy_bytes <= MAX_EXPECTED_READ,
        "expected <= {MAX_EXPECTED_READ} bytes read, got {ntfy_bytes}"
    );

    // A small response reports its exact byte count.
    let small_addr = spawn_status_server(StatusCode::OK, None, b"ok-response!".to_vec()).await;
    let (webhook_small, _) = make_channels(small_addr, "/");
    let (small_res, small_bytes) = webhook_small.send_detailed(&n).await;
    assert_eq!(small_res, Ok(Delivered { status: 200 }));
    assert_eq!(small_bytes, 12);
}

#[tokio::test]
async fn secrets_never_leak_in_debug_or_error_display() {
    const M_USER: &str = "MARKER_USER_91a2";
    const M_PASS: &str = "MARKER_PASS_82b3";
    const M_PATH: &str = "MARKER_PATH_14c0";
    const M_QUERY: &str = "MARKER_QUERY_73c4";
    const M_TOPIC: &str = "MARKER_TOPIC_05d1";
    const M_HDR: &str = "MARKER_HEADER_64d5";
    const M_SIGN: &str = "MARKER_SIGNING_55e6";
    const M_TOKEN: &str = "MARKER_TOKEN_46f7";
    const M_BODY: &str = "MARKER_BODY_37a8";
    const M_RESP: &str = "MARKER_RESP_28b9";
    const M_IMG: &str = "MARKER_IMG_99z0";

    let all_markers = [
        M_USER, M_PASS, M_PATH, M_QUERY, M_TOPIC, M_HDR, M_SIGN, M_TOKEN, M_BODY, M_RESP, M_IMG,
    ];
    let assert_no_leak = |label: &str, text: &str| {
        for marker in all_markers {
            assert!(
                !text.contains(marker),
                "{label} leaked secret marker {marker}: {text}"
            );
        }
    };

    // 1. Debug output on WebhookConfig with userinfo, path, query, header value, and signing secret.
    let messy_wh_cfg = WebhookConfig {
        url: Url::parse(&format!(
            "https://{M_USER}:{M_PASS}@127.0.0.1:8443/hooks/{M_PATH}?api_key={M_QUERY}"
        ))
        .unwrap(),
        headers: vec![("Authorization".to_string(), format!("Bearer {M_HDR}"))],
        signing_secret: Some(M_SIGN.to_string()),
    };
    let wh_cfg_dbg = format!("{messy_wh_cfg:?}");
    assert!(wh_cfg_dbg.contains("<redacted>"));
    assert!(!wh_cfg_dbg.contains("127.0.0.1"), "no receiver address");
    assert_no_leak("WebhookConfig Debug (messy)", &wh_cfg_dbg);

    // ConfigError from userinfo URL never leaks markers.
    let err_userinfo = Webhook::new(messy_wh_cfg).unwrap_err();
    assert_no_leak(
        "ConfigError::UrlHasUserInfo Display",
        &err_userinfo.to_string(),
    );
    assert_no_leak(
        "ConfigError::UrlHasUserInfo Debug",
        &format!("{err_userinfo:?}"),
    );

    // 2. Debug output on NtfyConfig with userinfo, path, query, topic, and token.
    let messy_ntfy_cfg = NtfyConfig {
        server: Url::parse(&format!(
            "https://{M_USER}:{M_PASS}@127.0.0.1:8443/{M_PATH}/?auth={M_QUERY}"
        ))
        .unwrap(),
        topic: M_TOPIC.to_string(),
        token: Some(M_TOKEN.to_string()),
    };
    let ntfy_cfg_dbg = format!("{messy_ntfy_cfg:?}");
    assert!(ntfy_cfg_dbg.contains("<redacted>"));
    assert!(!ntfy_cfg_dbg.contains("127.0.0.1"), "no receiver address");
    assert_no_leak("NtfyConfig Debug (messy)", &ntfy_cfg_dbg);

    // Every ConfigError variant including HttpClient, with markers embedded in offending inputs.
    let config_errors = [
        Webhook::new(WebhookConfig {
            url: Url::parse(&format!(
                "ftp://{M_USER}:{M_PASS}@127.0.0.1/{M_PATH}?q={M_QUERY}"
            ))
            .unwrap(),
            headers: vec![("X-Auth".to_string(), M_HDR.to_string())],
            signing_secret: Some(M_SIGN.to_string()),
        })
        .unwrap_err(),
        Webhook::new(WebhookConfig {
            url: Url::parse(&format!("http://127.0.0.1/{M_PATH}?q={M_QUERY}")).unwrap(),
            headers: vec![(format!("bad {M_HDR}"), M_HDR.to_string())],
            signing_secret: Some(M_SIGN.to_string()),
        })
        .unwrap_err(),
        Webhook::new(WebhookConfig {
            url: Url::parse(&format!("http://127.0.0.1/{M_PATH}?q={M_QUERY}")).unwrap(),
            headers: vec![("Content-Type".to_string(), M_HDR.to_string())],
            signing_secret: Some(M_SIGN.to_string()),
        })
        .unwrap_err(),
        Webhook::new(WebhookConfig {
            url: Url::parse(&format!("http://127.0.0.1/{M_PATH}?q={M_QUERY}")).unwrap(),
            headers: vec![("X-Auth".to_string(), format!("{M_HDR}\r\n"))],
            signing_secret: Some(M_SIGN.to_string()),
        })
        .unwrap_err(),
        Webhook::new(WebhookConfig {
            url: Url::parse(&format!("http://127.0.0.1/{M_PATH}?q={M_QUERY}")).unwrap(),
            headers: Vec::new(),
            signing_secret: Some(String::new()),
        })
        .unwrap_err(),
        Ntfy::new(NtfyConfig {
            server: Url::parse(&format!("http://127.0.0.1/{M_PATH}/?q={M_QUERY}")).unwrap(),
            topic: format!("bad/{M_TOPIC}"),
            token: Some(M_TOKEN.to_string()),
        })
        .unwrap_err(),
        Ntfy::new(NtfyConfig {
            server: Url::parse(&format!("http://127.0.0.1/{M_PATH}/?q={M_QUERY}")).unwrap(),
            topic: M_TOPIC.to_string(),
            token: Some(String::new()),
        })
        .unwrap_err(),
        Ntfy::new(NtfyConfig {
            server: Url::parse(&format!("http://127.0.0.1/{M_PATH}/?q={M_QUERY}")).unwrap(),
            topic: M_TOPIC.to_string(),
            token: Some(format!("{M_TOKEN}\n")),
        })
        .unwrap_err(),
        ConfigError::HttpClient,
    ];
    for err in &config_errors {
        assert_no_leak("ConfigError Display", &err.to_string());
        assert_no_leak("ConfigError Debug", &format!("{err:?}"));
    }

    // 3. Notification Debug redacts link path/query/userinfo and prints image metadata without bytes.
    let notif_with_img = Notification {
        id: "evt-dbg".to_string(),
        time_us: 1_700_000_000_000_000,
        title: "Debug test".to_string(),
        body: "Account mail fixture code 123456".to_string(),
        link: Some(
            Url::parse(&format!(
                "https://{M_USER}:{M_PASS}@127.0.0.1:9443/{M_PATH}?k={M_QUERY}"
            ))
            .unwrap(),
        ),
        priority: Priority::Normal,
        tags: vec!["person".to_string()],
        image: Some(Image {
            bytes: Bytes::from_static(M_IMG.as_bytes()),
            media_type: ImageType::Png,
            width: 1920,
            height: 1080,
        }),
        event: serde_json::Value::Null,
    };
    let notif_dbg = format!("{notif_with_img:?}");
    assert!(notif_dbg.contains("https://127.0.0.1:9443"));
    assert!(notif_dbg.contains("Png"));
    assert!(notif_dbg.contains("1920"));
    assert!(notif_dbg.contains("1080"));
    assert!(notif_dbg.contains(&format!("byte_len: {}", M_IMG.len())));
    assert!(!notif_dbg.contains(&format!("{:?}", M_IMG.as_bytes())));
    assert!(!notif_dbg.contains("123456"));
    assert_no_leak("Notification Debug", &notif_dbg);

    // 4. Valid channels with secrets + paths + query strings: Debug redacts everything and
    // secret header values are marked sensitive.
    let err_server = spawn_status_server(
        StatusCode::INTERNAL_SERVER_ERROR,
        None,
        format!("upstream failed: {M_RESP}").into_bytes(),
    )
    .await;
    let perm_server = spawn_status_server(
        StatusCode::UNAUTHORIZED,
        None,
        format!("unauthorized: {M_RESP}").into_bytes(),
    )
    .await;
    let redir_server = spawn_status_server(
        StatusCode::FOUND,
        Some(("location", format!("http://127.0.0.1/?leak={M_RESP}"))),
        format!("redirect: {M_RESP}").into_bytes(),
    )
    .await;
    let closed_addr = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap()
    };

    let mut notif = sample_notification();
    notif.body = format!("secret body {M_BODY}");
    notif.image = None;

    let wh_ok = Webhook::new(WebhookConfig {
        url: Url::parse(&format!("http://{err_server}/{M_PATH}?k={M_QUERY}")).unwrap(),
        headers: vec![("Authorization".to_string(), format!("Bearer {M_HDR}"))],
        signing_secret: Some(M_SIGN.to_string()),
    })
    .unwrap();
    let wh_dbg = format!("{wh_ok:?}");
    assert!(wh_dbg.contains("<redacted>"));
    assert_no_leak("Webhook Debug", &wh_dbg);
    assert!(wh_ok.extra_headers().iter().all(|(_, v)| v.is_sensitive()));
    assert!(
        crate::webhook::sign_body(M_SIGN.as_bytes(), b"{}")
            .unwrap()
            .is_sensitive()
    );

    let ntfy_ok = Ntfy::new(NtfyConfig {
        server: Url::parse(&format!("http://{err_server}/{M_PATH}/?k={M_QUERY}")).unwrap(),
        topic: M_TOPIC.to_string(),
        token: Some(M_TOKEN.to_string()),
    })
    .unwrap();
    let ntfy_dbg = format!("{ntfy_ok:?}");
    assert!(ntfy_dbg.contains("<redacted>"));
    assert_no_leak("Ntfy Debug", &ntfy_dbg);
    assert!(ntfy_ok.auth_header().unwrap().is_sensitive());

    // 5. Every SendError variant (500, 401, 302, Connect, Invalid, TooLarge, Timeout, Tls, Protocol)
    // checked for leaks in Display and Debug.
    let mut send_errors = vec![
        wh_ok.send(&notif).await.unwrap_err(),
        ntfy_ok.send(&notif).await.unwrap_err(),
        SendError::Retryable {
            reason: Reason::Timeout,
            retry_after: None,
        },
        SendError::Permanent {
            reason: Reason::Tls,
        },
        SendError::Permanent {
            reason: Reason::Protocol,
        },
        SendError::Retryable {
            reason: Reason::Protocol,
            retry_after: None,
        },
    ];

    for addr in [perm_server, redir_server, closed_addr] {
        let wh = Webhook::new(WebhookConfig {
            url: Url::parse(&format!("http://{addr}/{M_PATH}?k={M_QUERY}")).unwrap(),
            headers: vec![("Authorization".to_string(), format!("Bearer {M_HDR}"))],
            signing_secret: Some(M_SIGN.to_string()),
        })
        .unwrap();
        let nf = Ntfy::new(NtfyConfig {
            server: Url::parse(&format!("http://{addr}/{M_PATH}/?k={M_QUERY}")).unwrap(),
            topic: M_TOPIC.to_string(),
            token: Some(M_TOKEN.to_string()),
        })
        .unwrap();
        send_errors.push(wh.send(&notif).await.unwrap_err());
        send_errors.push(nf.send(&notif).await.unwrap_err());
    }

    let mut invalid = notif.clone();
    invalid.body = M_BODY.repeat(200);
    send_errors.push(wh_ok.send(&invalid).await.unwrap_err());
    send_errors.push(ntfy_ok.send(&invalid).await.unwrap_err());

    let mut too_large = notif.clone();
    too_large.image = Some(Image {
        bytes: Bytes::from(vec![0u8; 16 * 1024 * 1024]),
        media_type: ImageType::Jpeg,
        width: 100,
        height: 100,
    });
    send_errors.push(ntfy_ok.send(&too_large).await.unwrap_err());

    for err in &send_errors {
        assert_no_leak("SendError Display", &err.to_string());
        assert_no_leak("SendError Debug", &format!("{err:?}"));
    }
}

#[tokio::test]
async fn ignores_proxy_environment_variables() {
    const TARGET_ENV: &str = "SW_NOTIFY_PROXY_TEST_TARGET";

    if let Ok(target) = std::env::var(TARGET_ENV) {
        for var in [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            assert!(
                std::env::var_os(var).is_some(),
                "expected proxy variable {var} to be set in child"
            );
        }

        let target_addr: SocketAddr = target.parse().unwrap();
        let (webhook, ntfy) = make_channels(target_addr, "/hook");
        let mut n = sample_notification();
        n.image = None;
        assert_eq!(webhook.send(&n).await, Ok(Delivered { status: 200 }));
        assert_eq!(ntfy.send(&n).await, Ok(Delivered { status: 200 }));
        return;
    }

    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let hits_clone = proxy_hits.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = proxy_listener.accept().await {
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let _ = stream.shutdown().await;
        }
    });

    let (target_addr, recorded) = spawn_recording_server(StatusCode::OK).await;
    let proxy_url = format!("http://{proxy_addr}");
    let exe = std::env::current_exe().unwrap();

    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new(exe)
            .args([
                "--exact",
                "tests::ignores_proxy_environment_variables",
                "--nocapture",
            ])
            .env("HTTP_PROXY", &proxy_url)
            .env("http_proxy", &proxy_url)
            .env("HTTPS_PROXY", &proxy_url)
            .env("https_proxy", &proxy_url)
            .env("ALL_PROXY", &proxy_url)
            .env("all_proxy", &proxy_url)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .env(TARGET_ENV, target_addr.to_string())
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    assert!(
        output.status.success(),
        "child process failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 0);
    assert_eq!(recorded.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn ntfy_server_path_normalization_all_four_cases_for_both_forms() {
    let (addr, recorded) = spawn_recording_server(StatusCode::OK).await;

    let cases = [
        (format!("http://{addr}"), "/", "/cam_01"),
        (format!("http://{addr}/"), "/", "/cam_01"),
        (format!("http://{addr}/ntfy"), "/ntfy/", "/ntfy/cam_01"),
        (format!("http://{addr}/ntfy/"), "/ntfy/", "/ntfy/cam_01"),
    ];

    let mut without_image = sample_notification();
    without_image.image = None;
    let with_image = sample_notification();

    for (server_str, expected_post, expected_put) in cases {
        recorded.lock().unwrap().clear();

        let channel = Ntfy::new(NtfyConfig {
            server: Url::parse(&server_str).unwrap(),
            topic: "cam_01".to_string(),
            token: None,
        })
        .unwrap();

        assert_eq!(
            channel.send(&without_image).await,
            Ok(Delivered { status: 200 })
        );
        assert_eq!(
            channel.send(&with_image).await,
            Ok(Delivered { status: 200 })
        );

        let requests = recorded.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].method, Method::POST);
        assert_eq!(requests[0].path_and_query, expected_post);
        assert_eq!(requests[1].method, Method::PUT);
        assert_eq!(requests[1].path_and_query, expected_put);
    }
}

#[tokio::test]
async fn ntfy_with_image_empty_body_sends_title_as_message_and_omits_title() {
    let (addr, recorded) = spawn_recording_server(StatusCode::OK).await;
    let channel = Ntfy::new(NtfyConfig {
        server: Url::parse(&format!("http://{addr}/ntfy/")).unwrap(),
        topic: "doorbell".to_string(),
        token: None,
    })
    .unwrap();

    let mut ascii = sample_notification();
    ascii.title = "Doorbell pressed".to_string();
    ascii.body = String::new();
    assert_eq!(channel.send(&ascii).await, Ok(Delivered { status: 200 }));

    let mut non_ascii = sample_notification();
    non_ascii.title = "Sonnette d'entrée".to_string();
    non_ascii.body = String::new();
    assert_eq!(
        channel.send(&non_ascii).await,
        Ok(Delivered { status: 200 })
    );

    let requests = recorded.lock().unwrap();
    assert_eq!(requests.len(), 2);

    assert_eq!(requests[0].method, Method::PUT);
    assert_eq!(requests[0].path_and_query, "/ntfy/doorbell");
    assert_eq!(requests[0].header("title"), None);
    assert_eq!(requests[0].header("message"), Some("Doorbell pressed"));

    assert_eq!(requests[1].method, Method::PUT);
    assert_eq!(requests[1].header("title"), None);
    let encoded_msg = requests[1].header("message").expect("Message header");
    assert!(encoded_msg.starts_with("=?UTF-8?B?"));
    assert_eq!(decode_rfc2047_b(encoded_msg), "Sonnette d'entrée");
}

#[tokio::test]
async fn ntfy_with_image_header_encoding_special_cases_and_4000_byte_cap() {
    let (addr, recorded) = spawn_recording_server(StatusCode::OK).await;
    let channel = Ntfy::new(NtfyConfig {
        server: Url::parse(&format!("http://{addr}/ntfy/")).unwrap(),
        topic: "alerts".to_string(),
        token: None,
    })
    .unwrap();

    // 1. Literal RFC 2047-looking ASCII title (`=?...`) is encoded so ntfy displays it verbatim.
    let mut lookalike = sample_notification();
    lookalike.title = "=?UTF-8?B?SGFja2Vk?=".to_string();
    lookalike.body = "  padded body  ".to_string();
    assert_eq!(
        channel.send(&lookalike).await,
        Ok(Delivered { status: 200 })
    );

    // 2. Leading/trailing spaces on title are encoded so the receiver does not trim them.
    let mut padded = sample_notification();
    padded.title = "  padded title  ".to_string();
    padded.body = "plain".to_string();
    assert_eq!(channel.send(&padded).await, Ok(Delivered { status: 200 }));

    // 3. 2,000 three-byte characters in body: wire header <= 4,000 bytes, decodes to prefix + "…".
    let cjk_body = "中".repeat(2000);
    let mut long_body = sample_notification();
    long_body.title = "CJK body test".to_string();
    long_body.body = cjk_body.clone();
    assert_eq!(
        channel.send(&long_body).await,
        Ok(Delivered { status: 200 })
    );

    let requests = recorded.lock().unwrap();
    assert_eq!(requests.len(), 3);

    // Check 1: lookalike title + padded body
    let h_lookalike = requests[0].header("title").expect("Title header");
    assert!(h_lookalike.starts_with("=?UTF-8?B?"));
    assert_ne!(h_lookalike, "=?UTF-8?B?SGFja2Vk?=");
    assert_eq!(decode_rfc2047_b(h_lookalike), "=?UTF-8?B?SGFja2Vk?=");

    let h_padded_body = requests[0].header("message").expect("Message header");
    assert!(h_padded_body.starts_with("=?UTF-8?B?"));
    assert_eq!(decode_rfc2047_b(h_padded_body), "  padded body  ");

    // Check 2: padded title
    let h_padded_title = requests[1].header("title").expect("Title header");
    assert!(h_padded_title.starts_with("=?UTF-8?B?"));
    assert_eq!(decode_rfc2047_b(h_padded_title), "  padded title  ");
    assert_eq!(requests[1].header("message"), Some("plain"));

    // Check 3: 2,000 three-byte CJK chars capped to <= 4,000 wire bytes
    let h_long_msg = requests[2].header("message").expect("Message header");
    assert!(
        h_long_msg.len() <= 4_000,
        "header exceeded 4,000 bytes: {}",
        h_long_msg.len()
    );
    assert!(h_long_msg.starts_with("=?UTF-8?B?"));
    let decoded = decode_rfc2047_b(h_long_msg);
    let prefix = decoded
        .strip_suffix('…')
        .expect("truncated body must end with ellipsis");
    assert!(!prefix.is_empty());
    assert!(cjk_body.starts_with(prefix));
    assert!(prefix.len() < cjk_body.len());
}

#[tokio::test]
async fn outcomes_closed_garbage_and_https_handshake_close_for_both_channels() {
    let mut n = sample_notification();
    n.image = None;

    // 1. HTTP: accept then close immediately -> Retryable { Protocol }
    let accept_close_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let accept_close_addr = accept_close_listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = accept_close_listener.accept().await {
            drop(stream);
        }
    });
    let (wh_ac, ntfy_ac) = make_channels(accept_close_addr, "/");
    let expected_retry_proto = Err(SendError::Retryable {
        reason: Reason::Protocol,
        retry_after: None,
    });
    assert_eq!(wh_ac.send(&n).await, expected_retry_proto);
    assert_eq!(ntfy_ac.send(&n).await, expected_retry_proto);

    // 2. HTTP: read the full request then close without answering -> Retryable { Protocol }
    let read_close_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let read_close_addr = read_close_listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = read_close_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                // Read until HTTP headers end and any Content-Length body has arrived.
                let mut expected_total: Option<usize> = None;
                while let Ok(read) = stream.read(&mut tmp).await {
                    if read == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..read]);
                    if expected_total.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        let head = std::str::from_utf8(&buf[..pos]).unwrap_or("");
                        let content_len = head
                            .lines()
                            .find_map(|line| {
                                let (k, v) = line.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        expected_total = Some(pos + 4 + content_len);
                    }
                    if let Some(total) = expected_total
                        && buf.len() >= total
                    {
                        break;
                    }
                }
                let _ = stream.shutdown().await;
            });
        }
    });
    let (wh_rc, ntfy_rc) = make_channels(read_close_addr, "/");
    assert_eq!(wh_rc.send(&n).await, expected_retry_proto);
    assert_eq!(ntfy_rc.send(&n).await, expected_retry_proto);

    // 3. HTTP: answer with unparseable garbage -> Permanent { Protocol }
    // Asserts the exact Permanent variant so a future reqwest/hyper major mismatch fails here
    // rather than silently taking the Retryable { Protocol } fall-through.
    let garbage_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let garbage_addr = garbage_listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = garbage_listener.accept().await {
            tokio::spawn(async move {
                let mut tmp = [0u8; 1024];
                let _ = stream.read(&mut tmp).await;
                let _ = stream.write_all(b"NOT VALID HTTP GARBAGE\r\n\r\n").await;
                let _ = stream.shutdown().await;
            });
        }
    });
    let (wh_garbage, ntfy_garbage) = make_channels(garbage_addr, "/");
    let expected_perm_proto = Err(SendError::Permanent {
        reason: Reason::Protocol,
    });
    assert_eq!(wh_garbage.send(&n).await, expected_perm_proto);
    assert_eq!(ntfy_garbage.send(&n).await, expected_perm_proto);

    // 4. HTTPS: listener accepts and closes at once during TLS handshake -> Retryable { Connect }
    let https_close_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let https_close_addr = https_close_listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = https_close_listener.accept().await {
            drop(stream);
        }
    });
    let https_url = Url::parse(&format!("https://{https_close_addr}/")).unwrap();
    let wh_https_close = Webhook::new(WebhookConfig {
        url: https_url.clone(),
        headers: Vec::new(),
        signing_secret: None,
    })
    .unwrap();
    let ntfy_https_close = Ntfy::new(NtfyConfig {
        server: https_url,
        topic: "alerts".to_string(),
        token: None,
    })
    .unwrap();
    let expected_connect = Err(SendError::Retryable {
        reason: Reason::Connect,
        retry_after: None,
    });
    assert_eq!(wh_https_close.send(&n).await, expected_connect);
    assert_eq!(ntfy_https_close.send(&n).await, expected_connect);
}

/// A WebP picture (the server's snapshots) goes as an attachment to ntfy and as metadata in the webhook body.
#[tokio::test]
async fn a_webp_picture_reaches_ntfy_as_an_attachment_and_the_webhook_as_metadata() {
    let (addr, recorded) = spawn_recording_server(StatusCode::OK).await;
    let webp = b"RIFF\x0c\x00\x00\x00WEBPVP8 ".to_vec();
    let mut n = sample_notification();
    n.image = Some(Image {
        bytes: Bytes::from(webp.clone()),
        media_type: ImageType::Webp,
        width: 320,
        height: 180,
    });
    let ntfy = Ntfy::new(NtfyConfig {
        server: Url::parse(&format!("http://{addr}/")).unwrap(),
        topic: "driveway".to_string(),
        token: None,
    })
    .unwrap();
    assert_eq!(ntfy.send(&n).await, Ok(Delivered { status: 200 }));
    let webhook = Webhook::new(WebhookConfig {
        url: Url::parse(&format!("http://{addr}/hook")).unwrap(),
        headers: Vec::new(),
        signing_secret: None,
    })
    .unwrap();
    assert_eq!(webhook.send(&n).await, Ok(Delivered { status: 200 }));

    let requests = recorded.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, Method::PUT);
    assert_eq!(requests[0].path_and_query, "/driveway");
    assert_eq!(requests[0].header("filename"), Some("snapshot.webp"));
    assert_eq!(requests[0].body, webp);
    let body: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(
        body["image"],
        serde_json::json!({"media_type":"image/webp","width":320,"height":180})
    );
}

/// `Debug` on the webhook and ntfy configurations and senders prints nothing of the receiver: no scheme, host, port,
/// path or query, and no header names.
#[test]
fn sender_debug_prints_nothing_of_the_receiver() {
    let host = "receiver-label-j10.internal";
    let url = Url::parse(&format!("https://{host}:8443/hook/path?q=1")).unwrap();
    let webhook_config = WebhookConfig {
        url: url.clone(),
        headers: vec![("X-Private-Name".to_string(), "value".to_string())],
        signing_secret: Some("sign".to_string()),
    };
    let ntfy_config = NtfyConfig {
        server: Url::parse(&format!("https://{host}:8443/ntfy/base?q=1")).unwrap(),
        topic: "topic".to_string(),
        token: Some("token".to_string()),
    };
    let printed = [
        format!("{webhook_config:?}"),
        format!("{ntfy_config:?}"),
        format!("{:?}", Webhook::new(webhook_config).unwrap()),
        format!("{:?}", Ntfy::new(ntfy_config).unwrap()),
    ];
    for text in printed {
        for part in [
            host,
            "8443",
            "https",
            "/hook",
            "/ntfy",
            "q=1",
            "X-Private-Name",
        ] {
            assert!(!text.contains(part), "{part} in {text}");
        }
        assert!(text.contains("<redacted>"), "{text}");
    }
}

/// A transport failure none of the known causes explains is permanent: retrying is not the safe side when nothing says
/// the receiver might answer next time.
#[test]
fn an_unclassified_transport_error_is_permanent() {
    // A request that cannot even be built: no timeout, connect, redirect, hyper or io cause. Nothing is sent.
    let err = reqwest::Client::new().get("http://").build().unwrap_err();
    assert_eq!(
        crate::http::classify_reqwest_error(&err, false),
        SendError::Permanent {
            reason: Reason::Protocol
        }
    );
}
