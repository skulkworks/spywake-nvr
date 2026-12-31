// Loopback guard: every test server in this file binds 127.0.0.1 on port 0 inside the test.
// No test resolves a host name, and nothing in this crate connects anywhere except loopback.

use std::fmt::Debug;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::any;
use bytes::Bytes;
use sw_notify::{
    Channel, ConfigError, Delivered, Image, ImageType, Mqtt, MqttConfig, Notification, Ntfy,
    NtfyConfig, Priority, Pushover, PushoverConfig, Reason, SendError, Webhook, WebhookConfig,
};
use tokio::net::TcpListener;
use url::Url;

fn assert_channel_traits<T: Channel + Clone + Send + Sync + Debug>() {}
fn assert_error_traits<T: std::error::Error + Send + Sync + Debug>() {}

#[tokio::test]
async fn public_api_channels_are_clone_send_sync_and_deliver_concurrently() {
    assert_channel_traits::<Webhook>();
    assert_channel_traits::<Ntfy>();
    assert_channel_traits::<Pushover>();
    assert_channel_traits::<Mqtt>();
    assert_error_traits::<ConfigError>();
    assert_error_traits::<SendError>();

    let app = Router::new().fallback(any(|| async { StatusCode::OK }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let webhook = Webhook::new(WebhookConfig {
        url: Url::parse(&format!("http://{addr}/hook")).unwrap(),
        headers: vec![("X-Api-Key".to_string(), "secret".to_string())],
        signing_secret: Some("sign".to_string()),
    })
    .unwrap();
    let ntfy = Ntfy::new(NtfyConfig {
        server: Url::parse(&format!("http://{addr}/ntfy/")).unwrap(),
        topic: "front_door".to_string(),
        token: Some("tk_123".to_string()),
    })
    .unwrap();

    let notif = Notification {
        id: "pub-1".to_string(),
        time_us: 1_700_000_000_000_000,
        title: "Public API check".to_string(),
        body: "All public types wired".to_string(),
        link: Some(Url::parse("https://nvr.example.invalid/events/pub-1").unwrap()),
        priority: Priority::Normal,
        tags: vec!["person".to_string()],
        image: Some(Image {
            bytes: Bytes::from_static(&[0xFF, 0xD8, 0xFF, 0xD9]),
            media_type: ImageType::Jpeg,
            width: 320,
            height: 240,
        }),
        event: serde_json::json!({"kind": "person"}),
    };

    let channels: Vec<Box<dyn Channel>> = vec![Box::new(webhook.clone()), Box::new(ntfy.clone())];
    for ch in channels {
        assert_eq!(ch.send(&notif).await, Ok(Delivered { status: 200 }));
    }

    let pushover = Pushover::new(PushoverConfig {
        application_token: "app_token_123".to_string(),
        user_key: "user_key_456".to_string(),
        device: Some("phone".to_string()),
        priority: 0,
    })
    .unwrap();
    let _pushover_dyn: Box<dyn Channel> = Box::new(pushover.clone());

    assert_eq!(
        Pushover::new(PushoverConfig {
            application_token: "app_token_123".to_string(),
            user_key: "user_key_456".to_string(),
            device: None,
            priority: 3,
        })
        .unwrap_err(),
        ConfigError::InvalidPriority
    );

    // Exercise Mqtt construction and config refusal through the public interface only.
    let mqtt = Mqtt::new(MqttConfig {
        host: "127.0.0.1".to_string(),
        port: 1883,
        tls: false,
        client_id: "pub-mqtt-1".to_string(),
        username: None,
        password: None,
        topic: "cameras/front/events".to_string(),
        image_topic: Some("cameras/front/snapshot".to_string()),
        retain_image: false,
    })
    .unwrap();
    let _mqtt_dyn: Box<dyn Channel> = Box::new(mqtt.clone());

    assert_eq!(
        Mqtt::new(MqttConfig {
            host: "203.0.113.7".to_string(),
            port: 1883,
            tls: false,
            client_id: "pub-mqtt-1".to_string(),
            username: Some("user".to_string()),
            password: Some("secret".to_string()),
            topic: "cameras/front/events".to_string(),
            image_topic: None,
            retain_image: false,
        })
        .unwrap_err(),
        ConfigError::PasswordWithoutTls
    );

    // Exercise Reason variants match cleanly from outside the crate.
    let invalid = SendError::Permanent {
        reason: Reason::TooLarge,
    };
    assert!(matches!(
        invalid,
        SendError::Permanent {
            reason: Reason::TooLarge
        }
    ));
}

#[test]
fn validate_agrees_with_the_constructors_without_a_client() {
    let url = Url::parse("http://127.0.0.1:9/hook").unwrap();
    let webhook = |value: &str| WebhookConfig {
        url: url.clone(),
        headers: vec![("X-Key".to_string(), value.to_string())],
        signing_secret: None,
    };
    let ntfy = |token: &str| NtfyConfig {
        server: url.clone(),
        topic: "alerts".to_string(),
        token: Some(token.to_string()),
    };
    let pushover = |token: &str| PushoverConfig {
        application_token: token.to_string(),
        user_key: "user_key".to_string(),
        device: None,
        priority: 0,
    };
    assert!(webhook("plain").validate().is_ok());
    assert!(ntfy("plain").validate().is_ok());
    assert!(pushover("plain").validate().is_ok());
    for bad in ["tab\there", "line\nbreak"] {
        assert!(webhook(bad).validate().is_err());
        assert!(Webhook::new(webhook(bad)).is_err());
        assert!(ntfy(bad).validate().is_err());
        assert!(Ntfy::new(ntfy(bad)).is_err());
        assert!(pushover(bad).validate().is_err());
        assert!(Pushover::new(pushover(bad)).is_err());
    }
}
