use super::*;
use crate::remote::{private_save, tests::verify_name_request};
use axum::{
    Json, Router,
    body::{Bytes, to_bytes},
    extract::Request,
    response::{IntoResponse, Response},
    routing::post,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

const ID: &str = "abcdefghij";

struct Fixture {
    dir: tempfile::TempDir,
    requests: Arc<Mutex<Vec<(Instant, Bytes)>>>,
    task: JoinHandle<()>,
}

impl Fixture {
    async fn new(replies: Vec<Response>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        assert_ne!(address.port(), 8765);
        let base = url::Url::parse(&format!("http://{address}")).unwrap();
        let settings = Settings {
            id: Some(ID.into()),
            name_service_url: Some(base.clone()),
            ..Settings::default()
        };
        private_save(&dir.path().join("remote-access.json"), &settings).unwrap();
        let client = name_client().unwrap();
        let key = URL_SAFE_NO_PAD
            .decode(
                Names::open(&client, &base, dir.path(), false)
                    .unwrap()
                    .public_key,
            )
            .unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let observed = requests.clone();
        let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
        let app = Router::new().route(
            "/v1/push",
            post(move |request: Request| {
                let (key, observed, replies) = (key.clone(), observed.clone(), replies.clone());
                async move {
                    let (parts, body) = request.into_parts();
                    let body = to_bytes(body, 2048).await.unwrap();
                    assert!(verify_name_request(&parts, &body, &key));
                    observed.lock().unwrap().push((Instant::now(), body));
                    replies
                        .lock()
                        .unwrap()
                        .pop_front()
                        .expect("unexpected retry")
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            dir,
            requests,
            task,
        }
    }

    fn delivery(&self) -> PushDelivery<'static> {
        PushDelivery {
            id: Uuid::new_v4(),
            expires_at: time::OffsetDateTime::now_utc().unix_timestamp() + 60,
            environment: PushEnvironment::Development,
            topic: "com.spywake.app",
            token: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            blob: b"fixture",
            test: true,
        }
    }

    async fn deliver(&self) -> PushOutcome {
        send_push(self.dir.path(), &self.delivery()).await.unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn response(status: StatusCode, body: Value, retry: Option<u64>) -> Response {
    let mut response = (status, Json(body)).into_response();
    if let Some(retry) = retry {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, retry.to_string().parse().unwrap());
    }
    response
}

#[tokio::test]
async fn signs_exact_body_with_registered_key_even_with_outside_viewing_off() {
    let fixture = Fixture::new(vec![response(
        StatusCode::OK,
        json!({"outcome":"accepted"}),
        None,
    )])
    .await;
    let delivery = fixture.delivery();
    assert_eq!(
        send_push(fixture.dir.path(), &delivery).await.unwrap(),
        PushOutcome::Accepted
    );
    let requests = fixture.requests.lock().unwrap();
    let body: Value = serde_json::from_slice(&requests[0].1).unwrap();
    assert_eq!(
        body,
        json!({
            "installation_id": ID, "delivery_id": delivery.id.to_string(), "collapse_id": delivery.id.to_string(),
            "expires_at": delivery.expires_at, "environment": "development", "topic": delivery.topic,
            "token": delivery.token, "payload": {"alert": "Spywake test notification", "blob": "Zml4dHVyZQ=="}
        })
    );
}

#[tokio::test]
async fn maps_token_invalidation_and_configuration_independently() {
    let fixture = Fixture::new(vec![
        response(
            StatusCode::OK,
            json!({"outcome":"invalid_token","invalidated_at_ms":1234567}),
            None,
        ),
        response(StatusCode::OK, json!({"outcome":"invalid_token"}), None),
        response(
            StatusCode::BAD_GATEWAY,
            json!({"outcome":"configuration_failure"}),
            None,
        ),
        response(
            StatusCode::UNAUTHORIZED,
            json!({"outcome":"invalid_token"}),
            None,
        ),
    ])
    .await;
    assert_eq!(
        fixture.deliver().await,
        PushOutcome::InvalidToken {
            invalidated_at_ms: Some(1234567)
        }
    );
    assert_eq!(
        fixture.deliver().await,
        PushOutcome::InvalidToken {
            invalidated_at_ms: None
        }
    );
    assert_eq!(fixture.deliver().await, PushOutcome::ConfigurationFailure);
    assert_eq!(fixture.deliver().await, PushOutcome::ConfigurationFailure);
}

#[tokio::test]
async fn honors_retry_after_and_preserves_delivery_identity() {
    let fixture = Fixture::new(vec![
        response(
            StatusCode::TOO_MANY_REQUESTS,
            json!({"outcome":"rate_limited"}),
            Some(2),
        ),
        response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"outcome":"transient_failure"}),
            Some(1),
        ),
        response(StatusCode::OK, json!({"outcome":"accepted"}), None),
    ])
    .await;
    assert_eq!(fixture.deliver().await, PushOutcome::Accepted);
    let requests = fixture.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests[1].0 - requests[0].0 >= Duration::from_secs(2));
    assert!(requests[2].0 - requests[1].0 >= Duration::from_secs(1));
    assert_eq!(requests[0].1, requests[1].1);
    assert_eq!(requests[0].1, requests[2].1);
}

#[tokio::test]
async fn retries_truncated_success_and_recovers_the_same_delivery() {
    let fixture = Fixture::new(vec![
        (StatusCode::OK, r#"{"outcome":"acce"#).into_response(),
        response(StatusCode::OK, json!({"outcome":"accepted"}), None),
    ])
    .await;
    assert_eq!(fixture.deliver().await, PushOutcome::Accepted);
    let requests = fixture.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].1, requests[1].1);
}

#[tokio::test]
async fn bounds_attempts_and_never_waits_past_alert_expiry() {
    let fixture = Fixture::new(vec![
        response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"outcome":"transient_failure"}),
            Some(1),
        ),
        response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"outcome":"transient_failure"}),
            Some(1),
        ),
        response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"outcome":"transient_failure"}),
            Some(1),
        ),
        response(
            StatusCode::TOO_MANY_REQUESTS,
            json!({"outcome":"rate_limited"}),
            Some(10),
        ),
    ])
    .await;
    assert_eq!(
        fixture.deliver().await,
        PushOutcome::TransientFailure {
            retry_after: Some(1)
        }
    );
    assert_eq!(fixture.requests.lock().unwrap().len(), 3);
    let mut delivery = fixture.delivery();
    delivery.expires_at -= 55;
    assert_eq!(
        send_push(fixture.dir.path(), &delivery).await.unwrap(),
        PushOutcome::RateLimited { retry_after: 10 }
    );
    assert_eq!(fixture.requests.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn one_attempt_preserves_transient_retry_after() {
    let fixture = Fixture::new(vec![response(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"outcome":"transient_failure"}),
        Some(23),
    )])
    .await;
    let relay = PushRelay::open(fixture.dir.path()).unwrap();
    assert_eq!(
        relay.send(&fixture.delivery()).await.unwrap(),
        PushOutcome::TransientFailure {
            retry_after: Some(23)
        }
    );
    assert_eq!(fixture.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn readiness_requires_a_registered_name_and_its_signer_without_contacting_the_relay() {
    let fixture = Fixture::new(vec![]).await;
    assert!(PushRelay::open(fixture.dir.path()).is_ok());
    std::fs::remove_file(fixture.dir.path().join("names-install-key.json")).unwrap();
    assert!(matches!(
        PushRelay::open(fixture.dir.path()),
        Err(PushError::Registration)
    ));
    assert!(fixture.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_server_without_plus_is_told_once_and_not_as_a_fault() {
    let refused = StatusCode::PAYMENT_REQUIRED.into_response();
    let fixture = Fixture::new(vec![refused]).await;
    assert_eq!(fixture.deliver().await, PushOutcome::NeedsPlus);
    assert_eq!(fixture.requests.lock().unwrap().len(), 1);
}
