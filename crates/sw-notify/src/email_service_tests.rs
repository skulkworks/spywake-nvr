use super::*;
use crate::{Image, ImageType, Priority};
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::routing::post;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::Mutex;

type Requests = Arc<Mutex<Vec<(String, HeaderMap, Bytes)>>>;

async fn receive(
    State(requests): State<Requests>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, [(&'static str, &'static str); 1]) {
    let mut requests = requests.lock().await;
    requests.push((uri.to_string(), headers, body));
    let status = match requests.len() {
        1 => StatusCode::OK,
        2 => StatusCode::UNAUTHORIZED,
        3 => StatusCode::TOO_MANY_REQUESTS,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    (status, [("Retry-After", "12")])
}

fn notification() -> Notification {
    Notification {
        id: "fixture".into(),
        time_us: 1_700_000_000_000_000,
        title: "Person · Driveway".into(),
        body: String::new(),
        link: Some(
            "https://example.invalid/events?camera=driveway&incident=42"
                .parse()
                .unwrap(),
        ),
        image: Some(Image {
            bytes: Bytes::from_static(b"RIFF-test-WEBP"),
            media_type: ImageType::Webp,
            width: 16,
            height: 16,
        }),
        priority: Priority::Normal,
        tags: vec![],
        event: serde_json::json!({"camera_name": "Driveway", "zone_names": ["<Gate>"]}),
    }
}

#[tokio::test]
async fn sending_services_deliver_inline_webp_and_classify_responses() {
    for (provider, path, auth_header, auth_value) in [
        (
            EmailProvider::Resend,
            "/emails",
            "authorization",
            "Bearer fixture-key",
        ),
        (
            EmailProvider::Postmark,
            "/email",
            "x-postmark-server-token",
            "fixture-key",
        ),
        (
            EmailProvider::Mailgun {
                domain: "mg.example.invalid".into(),
                region: MailgunRegion::Eu,
            },
            "/v3/mg.example.invalid/messages",
            "authorization",
            "Basic YXBpOmZpeHR1cmUta2V5",
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let requests = Requests::default();
        let app = Router::new()
            .fallback(post(receive))
            .with_state(requests.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let channel = EmailService::build(
            EmailServiceConfig {
                provider,
                api_key: "fixture-key".into(),
                from: "alerts@example.invalid".into(),
                to: "owner@example.invalid".into(),
            },
            base,
        )
        .unwrap();
        let mut notice = notification();
        assert_eq!(channel.send(&notice).await, Ok(Delivered { status: 200 }));
        notice.image = None;
        assert_eq!(
            channel.send(&notice).await,
            Err(SendError::Permanent {
                reason: Reason::Status(401)
            })
        );
        assert_eq!(
            channel.send(&notice).await,
            Err(SendError::Retryable {
                reason: Reason::Status(429),
                retry_after: Some(12)
            })
        );
        assert_eq!(
            channel.send(&notice).await,
            Err(SendError::Permanent {
                reason: Reason::Status(422)
            })
        );
        server.abort();

        let requests = requests.lock().await;
        let (received_path, headers, body) = &requests[0];
        assert_eq!(received_path, path);
        assert_eq!(headers[auth_header], auth_value);
        assert_eq!(headers["user-agent"], "nvr-notify/1");
        let raw = String::from_utf8_lossy(body);
        assert!(raw.contains("Person · Driveway"));
        assert!(raw.contains("Camera: Driveway"));
        assert!(raw.contains("Zone: <Gate>"));
        assert!(raw.contains("&lt;Gate&gt;"));
        assert!(raw.contains("14 Nov 2023 at 22:13:20 UTC"));
        assert!(raw.contains("incident=42"));
        assert!(raw.contains("cid:snapshot.webp"));
        assert!(raw.contains("image/webp"));
        assert!(raw.contains("owner@example.invalid"));
        assert!(raw.contains("Spywake <alerts@example.invalid>"));
        assert!(raw.contains("cid:spywake.png"));
        assert!(!raw.contains("fixture-key"));
        if path.ends_with("/messages") {
            assert!(
                headers["content-type"]
                    .to_str()
                    .unwrap()
                    .starts_with("multipart/form-data; boundary=")
            );
            assert!(raw.contains(r#"name="inline"; filename="snapshot.webp""#));
            assert!(raw.contains(r#"name="inline"; filename="spywake.png""#));
            assert!(raw.contains("RIFF-test-WEBP"));
            for tracking in ["opens", "clicks"] {
                assert!(raw.contains(&format!("name=\"o:tracking-{tracking}\"\r\n\r\nno\r\n")));
            }
        } else {
            assert_eq!(headers["content-type"], "application/json");
            let value: serde_json::Value = serde_json::from_slice(body).unwrap();
            if path == "/emails" {
                assert_eq!(value["attachments"][0]["content_id"], "spywake.png");
                assert_eq!(value["attachments"][1]["content_id"], "snapshot.webp");
                assert_eq!(value["attachments"][1]["content"], "UklGRi10ZXN0LVdFQlA=");
            } else {
                assert_eq!(value["Attachments"][0]["ContentID"], "cid:spywake.png");
                assert_eq!(value["Attachments"][1]["ContentID"], "cid:snapshot.webp");
                assert_eq!(value["Attachments"][1]["Content"], "UklGRi10ZXN0LVdFQlA=");
                assert_eq!(value["TrackOpens"], false);
                assert_eq!(value["TrackLinks"], "None");
            }
        }
        assert!(!String::from_utf8_lossy(&requests[1].2).contains("snapshot.webp"));
    }
}

#[tokio::test]
async fn a_sending_service_writes_the_time_in_the_zone_it_was_given() {
    // 2023-11-14 22:13:20 UTC is 15:13:20 on the 14th in Boise, on standard time.
    for (twelve, wanted) in [
        (false, "14 Nov 2023 at 15:13:20 MST"),
        (true, "14 Nov 2023 at 3:13:20 PM MST"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let requests = Requests::default();
        let app = Router::new()
            .fallback(post(receive))
            .with_state(requests.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let channel = EmailService::build(
            EmailServiceConfig {
                provider: EmailProvider::Resend,
                api_key: "fixture-key".into(),
                from: "alerts@example.invalid".into(),
                to: "owner@example.invalid".into(),
            },
            base,
        )
        .unwrap()
        .with_time_zone(jiff::tz::TimeZone::get("America/Boise").unwrap())
        .with_twelve_hour_time(twelve);
        assert_eq!(
            channel.send(&notification()).await,
            Ok(Delivered { status: 200 })
        );
        server.abort();
        let requests = requests.lock().await;
        let body: serde_json::Value = serde_json::from_slice(&requests[0].2).unwrap();
        for part in ["text", "html"] {
            let text = body[part].as_str().unwrap();
            assert!(text.contains(wanted), "{part}: {text}");
        }
    }
}
