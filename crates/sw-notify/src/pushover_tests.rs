// Loopback guard: every test server in this file binds 127.0.0.1 on port 0 inside the test.
// No test resolves a host name, and nothing in this crate connects anywhere except loopback.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes as AxumBytes;
use axum::extract::State;
use axum::http::{HeaderMap as AxumHeaderMap, Method, StatusCode, Uri};
use axum::response::IntoResponse;
use axum::routing::any;
use bytes::Bytes;
use tokio::net::TcpListener;
use url::Url;

use crate::pushover::{
    DEFAULT_BASE_URL, MAX_PUSHOVER_IMAGE_BYTES, Pushover, PushoverConfig, endpoint_url,
};
use crate::{
    Channel, ConfigError, Delivered, Image, ImageType, Notification, Priority, Reason, SendError,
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
}

#[derive(Debug, PartialEq, Eq)]
struct MultipartPart {
    name: String,
    filename: Option<String>,
    content_type: Option<String>,
    body: Vec<u8>,
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_multipart(content_type: &str, body: &[u8]) -> Vec<MultipartPart> {
    let boundary = content_type
        .strip_prefix("multipart/form-data; boundary=")
        .expect("multipart/form-data content type with boundary");
    let delimiter = format!("--{boundary}").into_bytes();
    let mut parts = Vec::new();
    let mut pos = 0;

    let first = find_subslice(&body[pos..], &delimiter).expect("opening boundary");
    pos += first + delimiter.len();

    loop {
        if body[pos..].starts_with(b"--") {
            break;
        }
        assert!(body[pos..].starts_with(b"\r\n"), "CRLF after boundary");
        pos += 2;

        let next = find_subslice(&body[pos..], &delimiter).expect("next boundary");
        let part_raw = &body[pos..pos + next];
        let part_raw = part_raw
            .strip_suffix(b"\r\n")
            .expect("CRLF before boundary");
        pos += next + delimiter.len();

        let header_end = find_subslice(part_raw, b"\r\n\r\n").expect("header/body separator");
        let header_str = std::str::from_utf8(&part_raw[..header_end]).expect("utf-8 part headers");
        let part_body = part_raw[header_end + 4..].to_vec();

        let mut name = None;
        let mut filename = None;
        let mut part_content_type = None;
        for line in header_str.split("\r\n") {
            let (k, v) = line.split_once(':').expect("header colon");
            let v = v.trim();
            if k.eq_ignore_ascii_case("content-disposition") {
                for param in v.split(';').map(str::trim) {
                    if let Some(val) = param.strip_prefix("name=\"") {
                        name = val.strip_suffix('"').map(str::to_owned);
                    } else if let Some(val) = param.strip_prefix("filename=\"") {
                        filename = val.strip_suffix('"').map(str::to_owned);
                    }
                }
            } else if k.eq_ignore_ascii_case("content-type") {
                part_content_type = Some(v.to_owned());
            }
        }

        parts.push(MultipartPart {
            name: name.expect("part name"),
            filename,
            content_type: part_content_type,
            body: part_body,
        });
    }

    parts
}

fn text_fields(parts: &[MultipartPart]) -> HashMap<&str, &str> {
    parts
        .iter()
        .filter(|p| p.filename.is_none())
        .map(|p| (p.name.as_str(), std::str::from_utf8(&p.body).unwrap()))
        .collect()
}

type MockServerState = (
    Arc<Mutex<Vec<RecordedRequest>>>,
    StatusCode,
    Vec<(&'static str, &'static str)>,
    &'static str,
);

async fn spawn_mock_server(
    status: StatusCode,
    extra_headers: Vec<(&'static str, &'static str)>,
    body: &'static str,
) -> (SocketAddr, Arc<Mutex<Vec<RecordedRequest>>>) {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let state: MockServerState = (recorded.clone(), status, extra_headers, body);
    let app = Router::new()
        .fallback(any(
            |State((log, status, extra_headers, resp_body)): State<MockServerState>,
             method: Method,
             uri: Uri,
             headers: AxumHeaderMap,
             req_body: AxumBytes| async move {
                let pairs = headers
                    .iter()
                    .map(|(n, v)| {
                        (
                            n.as_str().to_owned(),
                            String::from_utf8_lossy(v.as_bytes()).into_owned(),
                        )
                    })
                    .collect();
                log.lock().unwrap().push(RecordedRequest {
                    method,
                    path_and_query: uri
                        .path_and_query()
                        .map(|pq| pq.as_str().to_owned())
                        .unwrap_or_default(),
                    headers: pairs,
                    body: req_body.to_vec(),
                });
                let mut resp = (status, resp_body).into_response();
                for (name, value) in extra_headers {
                    resp.headers_mut().insert(
                        axum::http::HeaderName::from_static(name),
                        axum::http::HeaderValue::from_static(value),
                    );
                }
                resp
            },
        ))
        .with_state(state)
        .layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, recorded)
}

fn sample_notification() -> Notification {
    Notification {
        id: "evt-001-start".to_string(),
        time_us: 1_700_000_050_500_000,
        title: "Person on Driveway".to_string(),
        body: "Porch, Gate".to_string(),
        link: Some(Url::parse("https://nvr.example.invalid/events?incident=evt-001").unwrap()),
        priority: Priority::Normal,
        tags: vec!["person".to_string()],
        image: Some(Image {
            bytes: Bytes::from_static(b"RIFF\x04\x00\x00\x00WEBP"),
            media_type: ImageType::Webp,
            width: 320,
            height: 180,
        }),
        event: serde_json::json!({
            "incident_id": "evt-001",
            "phase": "end",
            "start_us": 1_700_000_012_900_000_i64,
            "activity_start_us": 1_700_000_013_000_000_i64,
            "end_us": 1_700_000_050_500_000_i64,
        }),
    }
}

fn config() -> PushoverConfig {
    PushoverConfig {
        application_token: "app_token_secret_123".to_string(),
        user_key: "user_key_secret_456".to_string(),
        device: Some("iphone_15".to_string()),
        priority: 1,
    }
}

fn make_channel(addr: SocketAddr, cfg: PushoverConfig, path: &str) -> Pushover {
    Pushover::with_base_url(
        cfg,
        Url::parse(&format!("http://{addr}{path}")).unwrap(),
        Duration::from_secs(5),
        Duration::from_secs(5),
    )
    .unwrap()
}

#[test]
fn pushover_endpoint_url_uses_default_and_handles_trailing_slash() {
    let default = Url::parse(DEFAULT_BASE_URL).unwrap();
    assert_eq!(
        endpoint_url(&default).unwrap().as_str(),
        "https://api.pushover.net/1/messages.json"
    );
    let with_slash = Url::parse("http://127.0.0.1:8080/").unwrap();
    assert_eq!(
        endpoint_url(&with_slash).unwrap().as_str(),
        "http://127.0.0.1:8080/1/messages.json"
    );
    let with_prefix = Url::parse("http://127.0.0.1:8080/proxy").unwrap();
    assert_eq!(
        endpoint_url(&with_prefix).unwrap().as_str(),
        "http://127.0.0.1:8080/proxy/1/messages.json"
    );
}

#[tokio::test]
async fn pushover_sends_multipart_fields_and_webp_attachment() {
    let (addr, recorded) = spawn_mock_server(StatusCode::OK, vec![], r#"{"status":1}"#).await;
    let channel = make_channel(addr, config(), "/");
    let n = sample_notification();

    assert_eq!(channel.send(&n).await, Ok(Delivered { status: 200 }));

    let reqs = recorded.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let req = &reqs[0];
    assert_eq!(req.method, Method::POST);
    assert_eq!(req.path_and_query, "/1/messages.json");
    assert_eq!(req.header("user-agent"), Some("nvr-notify/1"));

    let ct = req.header("content-type").expect("content-type");
    let parts = parse_multipart(ct, &req.body);
    let fields = text_fields(&parts);
    assert_eq!(fields.get("token"), Some(&"app_token_secret_123"));
    assert_eq!(fields.get("user"), Some(&"user_key_secret_456"));
    assert_eq!(fields.get("title"), Some(&"Person on Driveway"));
    assert_eq!(fields.get("message"), Some(&"Porch, Gate"));
    assert_eq!(fields.get("device"), Some(&"iphone_15"));
    assert_eq!(fields.get("priority"), Some(&"1"));
    // Incident start (event.start_us), not end_us/time_us, in whole seconds.
    assert_eq!(fields.get("timestamp"), Some(&"1700000012"));
    assert_eq!(
        fields.get("url"),
        Some(&"https://nvr.example.invalid/events?incident=evt-001")
    );
    assert_eq!(fields.get("url_title"), Some(&"View event"));

    let attachment = parts
        .iter()
        .find(|p| p.name == "attachment")
        .expect("attachment part");
    assert_eq!(attachment.filename.as_deref(), Some("snapshot.webp"));
    assert_eq!(attachment.content_type.as_deref(), Some("image/webp"));
    assert_eq!(attachment.body, b"RIFF\x04\x00\x00\x00WEBP");
}

#[tokio::test]
async fn pushover_handles_empty_body_optional_fields_and_time_us_fallback() {
    let (addr, recorded) = spawn_mock_server(StatusCode::OK, vec![], r#"{"status":1}"#).await;
    let cfg = PushoverConfig {
        application_token: "tok123".to_string(),
        user_key: "usr456".to_string(),
        device: None,
        priority: 0,
    };
    let channel = make_channel(addr, cfg, "");
    let n = Notification {
        id: "evt-002-start".to_string(),
        time_us: 1_700_000_099_999_999,
        title: "Motion on Patio".to_string(),
        body: String::new(),
        link: None,
        priority: Priority::Normal,
        tags: vec![],
        image: None,
        event: serde_json::json!({ "test": true }),
    };

    assert_eq!(channel.send(&n).await, Ok(Delivered { status: 200 }));

    let reqs = recorded.lock().unwrap();
    let req = &reqs[0];
    let parts = parse_multipart(req.header("content-type").unwrap(), &req.body);
    let fields = text_fields(&parts);
    assert_eq!(fields.get("token"), Some(&"tok123"));
    assert_eq!(fields.get("user"), Some(&"usr456"));
    assert!(!fields.contains_key("title"));
    assert_eq!(fields.get("message"), Some(&"Motion on Patio"));
    assert!(!fields.contains_key("device"));
    assert!(!fields.contains_key("priority"));
    assert_eq!(fields.get("timestamp"), Some(&"1700000099"));
    assert!(!fields.contains_key("url"));
    assert!(!fields.contains_key("url_title"));
    assert!(parts.iter().all(|p| p.name != "attachment"));
}

#[tokio::test]
async fn pushover_sends_negative_and_emergency_priorities() {
    let (addr, recorded) = spawn_mock_server(StatusCode::OK, vec![], r#"{"status":1}"#).await;
    for prio in [-2_i8, -1, 1, 2] {
        let mut cfg = config();
        cfg.priority = prio;
        let channel = make_channel(addr, cfg, "/");
        assert_eq!(
            channel.send(&sample_notification()).await,
            Ok(Delivered { status: 200 })
        );
    }
    let reqs = recorded.lock().unwrap();
    let sent: Vec<String> = reqs
        .iter()
        .map(|req| {
            let parts = parse_multipart(req.header("content-type").unwrap(), &req.body);
            text_fields(&parts)["priority"].to_owned()
        })
        .collect();
    assert_eq!(sent, vec!["-2", "-1", "1", "2"]);
}

#[tokio::test]
async fn pushover_skips_attachment_over_limit_and_keeps_exact_limit() {
    let (addr, recorded) = spawn_mock_server(StatusCode::OK, vec![], r#"{"status":1}"#).await;
    let channel = make_channel(addr, config(), "/");

    let mut exact = sample_notification();
    exact.image = Some(Image {
        bytes: Bytes::from(vec![b'a'; MAX_PUSHOVER_IMAGE_BYTES]),
        media_type: ImageType::Webp,
        width: 1280,
        height: 720,
    });
    assert_eq!(channel.send(&exact).await, Ok(Delivered { status: 200 }));

    let mut oversized = sample_notification();
    oversized.image = Some(Image {
        bytes: Bytes::from(vec![b'b'; MAX_PUSHOVER_IMAGE_BYTES + 1]),
        media_type: ImageType::Webp,
        width: 3840,
        height: 2160,
    });
    assert_eq!(
        channel.send(&oversized).await,
        Ok(Delivered { status: 200 })
    );

    let reqs = recorded.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let p0 = parse_multipart(reqs[0].header("content-type").unwrap(), &reqs[0].body);
    let a0 = p0.iter().find(|p| p.name == "attachment").unwrap();
    assert_eq!(a0.body.len(), MAX_PUSHOVER_IMAGE_BYTES);

    let p1 = parse_multipart(reqs[1].header("content-type").unwrap(), &reqs[1].body);
    assert!(p1.iter().all(|p| p.name != "attachment"));
    assert_eq!(text_fields(&p1).get("message"), Some(&"Porch, Gate"));
}

#[tokio::test]
async fn pushover_avoids_boundary_collision_with_attachment_bytes() {
    let (addr, recorded) = spawn_mock_server(StatusCode::OK, vec![], r#"{"status":1}"#).await;
    let channel = make_channel(addr, config(), "/");
    let mut n = sample_notification();
    let payload = b"before nvr-notify-pushover-7f4c9a2e1b8d after".to_vec();
    n.image = Some(Image {
        bytes: Bytes::from(payload.clone()),
        media_type: ImageType::Webp,
        width: 64,
        height: 64,
    });
    assert_eq!(channel.send(&n).await, Ok(Delivered { status: 200 }));
    let reqs = recorded.lock().unwrap();
    let parts = parse_multipart(reqs[0].header("content-type").unwrap(), &reqs[0].body);
    let attachment = parts.iter().find(|p| p.name == "attachment").unwrap();
    assert_eq!(attachment.body, payload);
}

#[tokio::test]
async fn pushover_truncates_long_message_on_char_boundary() {
    let (addr, recorded) = spawn_mock_server(StatusCode::OK, vec![], r#"{"status":1}"#).await;
    let channel = make_channel(addr, config(), "/");
    let mut n = sample_notification();
    n.body = "é".repeat(1500);
    assert_eq!(channel.send(&n).await, Ok(Delivered { status: 200 }));
    let reqs = recorded.lock().unwrap();
    let parts = parse_multipart(reqs[0].header("content-type").unwrap(), &reqs[0].body);
    let msg = text_fields(&parts)["message"];
    assert_eq!(msg.chars().count(), 1024);
    assert!(msg.ends_with('…'));
}

#[tokio::test]
async fn pushover_status_classification_permanent_and_retryable() {
    let (bad_addr, _) = spawn_mock_server(
        StatusCode::BAD_REQUEST,
        vec![],
        r#"{"status":0,"errors":["application token is invalid"]}"#,
    )
    .await;
    let bad = make_channel(bad_addr, config(), "/");
    assert_eq!(
        bad.send(&sample_notification()).await,
        Err(SendError::Permanent {
            reason: Reason::Status(400)
        })
    );

    let (rate_addr, _) = spawn_mock_server(
        StatusCode::TOO_MANY_REQUESTS,
        vec![("retry-after", "45")],
        r#"{"status":0,"errors":["rate limit exceeded"]}"#,
    )
    .await;
    let rate = make_channel(rate_addr, config(), "/");
    assert_eq!(
        rate.send(&sample_notification()).await,
        Err(SendError::Retryable {
            reason: Reason::Status(429),
            retry_after: Some(45),
        })
    );

    let (err_addr, _) = spawn_mock_server(StatusCode::BAD_GATEWAY, vec![], r#"{"status":0}"#).await;
    let err = make_channel(err_addr, config(), "/");
    assert_eq!(
        err.send(&sample_notification()).await,
        Err(SendError::Retryable {
            reason: Reason::Status(502),
            retry_after: None,
        })
    );
}

#[tokio::test]
async fn pushover_invalid_notification_sends_nothing() {
    let (addr, recorded) = spawn_mock_server(StatusCode::OK, vec![], r#"{"status":1}"#).await;
    let channel = make_channel(addr, config(), "/");
    let mut invalid = sample_notification();
    invalid.title = String::new();
    assert_eq!(
        channel.send(&invalid).await,
        Err(SendError::Invalid("title"))
    );
    assert!(recorded.lock().unwrap().is_empty());
}

#[test]
fn pushover_config_validation_and_debug_redaction() {
    let ok = config();
    assert_eq!(ok.validate(), Ok(()));
    let built = Pushover::new(ok.clone()).unwrap();
    for shown in [format!("{ok:?}"), format!("{built:?}")] {
        for secret in ["app_token_secret_123", "user_key_secret_456", "iphone_15"] {
            assert!(!shown.contains(secret), "{secret} leaked in {shown}");
        }
    }

    let bad_cases = [
        (
            PushoverConfig {
                application_token: String::new(),
                ..ok.clone()
            },
            ConfigError::EmptySecret {
                field: "application_token",
            },
        ),
        (
            PushoverConfig {
                application_token: "bad token".to_string(),
                ..ok.clone()
            },
            ConfigError::InvalidPushoverCredential {
                field: "application_token",
            },
        ),
        (
            PushoverConfig {
                user_key: String::new(),
                ..ok.clone()
            },
            ConfigError::EmptySecret { field: "user_key" },
        ),
        (
            PushoverConfig {
                user_key: "bad\tkey".to_string(),
                ..ok.clone()
            },
            ConfigError::InvalidPushoverCredential { field: "user_key" },
        ),
        (
            PushoverConfig {
                application_token: "a".repeat(129),
                ..ok.clone()
            },
            ConfigError::InvalidPushoverCredential {
                field: "application_token",
            },
        ),
        (
            PushoverConfig {
                device: Some(String::new()),
                ..ok.clone()
            },
            ConfigError::InvalidDevice,
        ),
        (
            PushoverConfig {
                device: Some("bad device".to_string()),
                ..ok.clone()
            },
            ConfigError::InvalidDevice,
        ),
        (
            PushoverConfig {
                device: Some("d".repeat(26)),
                ..ok.clone()
            },
            ConfigError::InvalidDevice,
        ),
        (
            PushoverConfig {
                priority: -3,
                ..ok.clone()
            },
            ConfigError::InvalidPriority,
        ),
        (
            PushoverConfig {
                priority: 3,
                ..ok.clone()
            },
            ConfigError::InvalidPriority,
        ),
    ];

    for (cfg, expected) in bad_cases {
        assert_eq!(cfg.validate(), Err(expected.clone()));
        assert_eq!(Pushover::new(cfg).unwrap_err(), expected);
    }
}
