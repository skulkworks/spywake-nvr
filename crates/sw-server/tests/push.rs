//! The push test command uses only the fixture relay and reports every outcome.
use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::post};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    process::Command,
};
use tokio::net::TcpListener;

fn write_private(dir: &Path, name: &str, value: Value) {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join(name))
        .unwrap();
    serde_json::to_writer(file, &value).unwrap();
}

#[tokio::test]
async fn push_test_command_prints_each_outcome() {
    let temp = tempfile::tempdir().unwrap();
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    assert_ne!(address.port(), 8765);
    write_private(
        temp.path(),
        "remote-access.json",
        json!({
            "id": "abcdefghij",
            "name_service_url": format!("http://{address}/"),
        }),
    );
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
    write_private(
        temp.path(),
        "names-install-key.json",
        json!(key.serialize_pem()),
    );
    let app = Router::new().route(
        "/v1/push",
        post(|Json(body): Json<Value>| async move {
            assert_eq!(body["environment"], "development");
            assert_eq!(body["topic"], "com.spywake.app");
            assert_eq!(body["payload"]["alert"], "Spywake test notification");
            let token = body["token"].as_str().unwrap();
            let (status, reply) = match &token[..2] {
                "00" => (StatusCode::OK, json!({"outcome":"accepted"})),
                "01" => (StatusCode::OK, json!({"outcome":"invalid_token"})),
                "02" => (
                    StatusCode::OK,
                    json!({"outcome":"invalid_token","invalidated_at_ms":123}),
                ),
                "03" => (
                    StatusCode::TOO_MANY_REQUESTS,
                    json!({"outcome":"rate_limited"}),
                ),
                "04" => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({"outcome":"transient_failure"}),
                ),
                "05" => (
                    StatusCode::BAD_GATEWAY,
                    json!({"outcome":"configuration_failure"}),
                ),
                _ => panic!("unexpected fixture token"),
            };
            (status, [("Retry-After", "45")], Json(reply)).into_response()
        }),
    );
    let relay = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    tokio::task::spawn_blocking(move || {
        for (index, expected) in [
            "accepted\n",
            "invalid_token\n",
            "invalid_token (invalidated_at_ms=123)\n",
            "rate_limited (retry_after=45s)\n",
            "transient_failure\n",
            "configuration_failure\n",
        ]
        .into_iter()
        .enumerate()
        {
            let token = format!("{index:02x}").repeat(32);
            let output = Command::new(env!("CARGO_BIN_EXE_spywake"))
                .arg("--data-dir")
                .arg(temp.path())
                .args([
                    "push",
                    "test",
                    "--environment",
                    "development",
                    "--token",
                    &token,
                ])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{:?}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(output.stdout, expected.as_bytes());
        }
    })
    .await
    .unwrap();
    relay.abort();
}
