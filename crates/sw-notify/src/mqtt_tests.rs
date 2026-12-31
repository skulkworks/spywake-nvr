// Loopback guard: every test broker in this file binds 127.0.0.1 on port 0 inside the test.
// Nothing connects anywhere else; no test resolves a host name other than through a closed loopback port.

use std::collections::VecDeque;
use std::fmt::Debug;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes as AxumBytes;
use axum::http::StatusCode;
use axum::routing::post;
use bytes::Bytes;
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::{self, ServerConfig};
use url::Url;

use crate::mqtt::{
    DISCONNECT_PACKET, MAX_REMAINING_LENGTH, PACKET_CONNACK, PACKET_PUBACK, encode_connect,
    encode_publish, encode_remaining_length, exchange_with_deadline, parse_connack_variable_header,
    parse_puback_variable_header, validate_reply_fixed_header,
};
use crate::{
    Channel, ConfigError, Delivered, Image, ImageType, Mqtt, MqttConfig, Notification, Priority,
    Reason, SendError, Webhook, WebhookConfig,
};

fn assert_channel_traits<T: Channel + Clone + Send + Sync + Debug>() {}

fn base_config() -> MqttConfig {
    MqttConfig {
        host: "127.0.0.1".to_string(),
        port: 1883,
        tls: false,
        client_id: "nvr-client-1".to_string(),
        username: None,
        password: None,
        topic: "cameras/front/events".to_string(),
        image_topic: None,
        retain_image: false,
    }
}

#[test]
fn mqtt_config_refusals_and_boundaries() {
    assert_channel_traits::<Mqtt>();

    // Host refusals: checked identically with tls: false and tls: true.
    let label_too_long_253 = "a".repeat(253);
    let host_too_long_254 = "a".repeat(254);
    let bad_hosts: &[&str] = &[
        "",
        "broker host",
        "broker\thost",
        "broker\nhost",
        "broker\x00host",
        "broker\x7fhost",
        "höst.example",
        "broker.example:1883",
        "[::1]",
        "mqtt://broker.example",
        &label_too_long_253,
        &host_too_long_254,
    ];

    // Host boundary: 253 ASCII characters (valid DNS name) and standard names/IPs.
    let host_253 = format!(
        "{}.{}.{}.{}",
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(61)
    );
    assert_eq!(host_253.len(), 253);
    let good_hosts: &[&str] = &[
        "broker.example",
        "broker.example.",
        "broker_example.",
        "127.0.0.1",
        "::1",
        &host_253,
    ];

    for &bad_host in bad_hosts {
        let mut plain_cfg = base_config();
        plain_cfg.host = bad_host.to_string();
        plain_cfg.tls = false;
        let plain_res = Mqtt::new(plain_cfg);

        let mut tls_cfg = base_config();
        tls_cfg.host = bad_host.to_string();
        tls_cfg.tls = true;
        let tls_res = Mqtt::new(tls_cfg);

        assert_eq!(
            plain_res.as_ref().unwrap_err(),
            &ConfigError::InvalidHost,
            "expected InvalidHost (tls: false) for {bad_host:?}"
        );
        assert_eq!(
            tls_res.as_ref().unwrap_err(),
            &ConfigError::InvalidHost,
            "expected InvalidHost (tls: true) for {bad_host:?}"
        );
        assert_eq!(plain_res.is_ok(), tls_res.is_ok());
    }

    for &good_host in good_hosts {
        let mut plain_cfg = base_config();
        plain_cfg.host = good_host.to_string();
        plain_cfg.tls = false;
        let plain_res = Mqtt::new(plain_cfg);

        let mut tls_cfg = base_config();
        tls_cfg.host = good_host.to_string();
        tls_cfg.tls = true;
        let tls_res = Mqtt::new(tls_cfg);

        assert!(
            plain_res.is_ok(),
            "expected Ok (tls: false) for {good_host:?}"
        );
        assert!(tls_res.is_ok(), "expected Ok (tls: true) for {good_host:?}");
        assert_eq!(plain_res.is_ok(), tls_res.is_ok());
    }

    // Port refusal
    let mut cfg = base_config();
    cfg.port = 0;
    assert_eq!(Mqtt::new(cfg).unwrap_err(), ConfigError::InvalidPort);

    // Client ID refusals and boundary (64 chars)
    for bad_id in ["", "bad id", "bad/id", "bad.id", "café", &"c".repeat(65)] {
        let mut cfg = base_config();
        cfg.client_id = bad_id.to_string();
        assert_eq!(
            Mqtt::new(cfg).unwrap_err(),
            ConfigError::InvalidClientId,
            "expected InvalidClientId for {bad_id:?}"
        );
    }
    let mut cfg = base_config();
    cfg.client_id = format!("AZaz09-_{}", "x".repeat(56));
    assert_eq!(cfg.client_id.len(), 64);
    assert!(Mqtt::new(cfg).is_ok());

    // Username refusals and boundary (256 bytes, allowed without password/TLS)
    for bad_user in [
        "",
        "user\nname",
        "user\0name",
        "user\u{0085}name",
        &"u".repeat(257),
    ] {
        let mut cfg = base_config();
        cfg.username = Some(bad_user.to_string());
        assert_eq!(
            Mqtt::new(cfg).unwrap_err(),
            ConfigError::InvalidUsername,
            "expected InvalidUsername for {bad_user:?}"
        );
    }
    let mut cfg = base_config();
    cfg.username = Some("u".repeat(256));
    assert!(Mqtt::new(cfg).is_ok());

    // Password refusals: without username, without TLS, empty, > 256 bytes
    let mut cfg = base_config();
    cfg.tls = true;
    cfg.password = Some("secret".to_string());
    assert_eq!(
        Mqtt::new(cfg).unwrap_err(),
        ConfigError::PasswordWithoutUsername
    );

    for (host, refused) in [
        ("203.0.113.7", true),
        ("2001:db8::7", true),
        ("192.168.1.20", false),
        ("fd00::20", false),
        ("broker.local", false),
    ] {
        let mut cfg = base_config();
        cfg.host = host.to_string();
        cfg.tls = false;
        cfg.username = Some("user".to_string());
        cfg.password = Some("secret".to_string());
        assert_eq!(
            cfg.validate().err(),
            refused.then_some(ConfigError::PasswordWithoutTls),
            "{host}"
        );
    }

    for bad_pass in ["", &"p".repeat(257)] {
        let mut cfg = base_config();
        cfg.tls = true;
        cfg.username = Some("user".to_string());
        cfg.password = Some(bad_pass.to_string());
        assert_eq!(
            Mqtt::new(cfg).unwrap_err(),
            ConfigError::InvalidPassword,
            "expected InvalidPassword for len {}",
            bad_pass.len()
        );
    }
    let mut cfg = base_config();
    cfg.tls = true;
    cfg.username = Some("user".to_string());
    cfg.password = Some("p".repeat(256));
    assert!(Mqtt::new(cfg).is_ok());

    // Topic refusals for both topic and image_topic
    let bad_topics = [
        "",
        "$SYS/broker",
        "/leading",
        "trailing/",
        "a//b",
        "a/+/b",
        "a/#",
        "a/\0/b",
        "a/\n/b",
        "a/\x7f/b",
        "a/\u{0080}/b",
        &"t".repeat(256),
    ];
    for bad in bad_topics {
        let mut cfg = base_config();
        cfg.topic = bad.to_string();
        assert_eq!(
            Mqtt::new(cfg).unwrap_err(),
            ConfigError::InvalidMqttTopic { field: "topic" },
            "expected InvalidMqttTopic(topic) for {bad:?}"
        );

        let mut cfg = base_config();
        cfg.image_topic = Some(bad.to_string());
        assert_eq!(
            Mqtt::new(cfg).unwrap_err(),
            ConfigError::InvalidMqttTopic {
                field: "image_topic"
            },
            "expected InvalidMqttTopic(image_topic) for {bad:?}"
        );
    }

    // Topic boundary: 255 bytes of UTF-8 passes (ASCII and multi-byte UTF-8).
    let mut cfg = base_config();
    cfg.topic = "t".repeat(255);
    assert!(Mqtt::new(cfg).is_ok());

    let utf8_255 = "é".repeat(127) + "a"; // 254 + 1 = 255 bytes
    assert_eq!(utf8_255.len(), 255);
    let mut cfg = base_config();
    cfg.topic = utf8_255.clone();
    assert!(Mqtt::new(cfg).is_ok());

    let utf8_256 = "é".repeat(128); // 256 bytes
    assert_eq!(utf8_256.len(), 256);
    let mut cfg = base_config();
    cfg.topic = utf8_256;
    assert_eq!(
        Mqtt::new(cfg).unwrap_err(),
        ConfigError::InvalidMqttTopic { field: "topic" }
    );

    // Duplicate image_topic refusal
    let mut cfg = base_config();
    cfg.image_topic = Some(cfg.topic.clone());
    assert_eq!(
        Mqtt::new(cfg).unwrap_err(),
        ConfigError::DuplicateImageTopic
    );

    // Unicode non-characters refused in topic, image_topic, and username; adjacent code points accepted.
    for nonchar in [
        '\u{FDD0}',
        '\u{FDEF}',
        '\u{FFFE}',
        '\u{FFFF}',
        '\u{1FFFE}',
        '\u{10FFFF}',
    ] {
        let mut cfg = base_config();
        cfg.topic = format!("cam/{nonchar}");
        assert_eq!(
            Mqtt::new(cfg).unwrap_err(),
            ConfigError::InvalidMqttTopic { field: "topic" },
            "non-character U+{:04X} should be refused in topic",
            nonchar as u32
        );

        let mut cfg = base_config();
        cfg.image_topic = Some(format!("img/{nonchar}"));
        assert_eq!(
            Mqtt::new(cfg).unwrap_err(),
            ConfigError::InvalidMqttTopic {
                field: "image_topic"
            },
            "non-character U+{:04X} should be refused in image_topic",
            nonchar as u32
        );

        let mut cfg = base_config();
        cfg.username = Some(format!("user{nonchar}"));
        assert_eq!(
            Mqtt::new(cfg).unwrap_err(),
            ConfigError::InvalidUsername,
            "non-character U+{:04X} should be refused in username",
            nonchar as u32
        );
    }

    for allowed in ['\u{FDCF}', '\u{FDF0}', '\u{FFFD}', '\u{10000}'] {
        let mut cfg = base_config();
        cfg.topic = format!("cam/{allowed}");
        cfg.image_topic = Some(format!("img/{allowed}"));
        cfg.username = Some(format!("user{allowed}"));
        assert!(
            Mqtt::new(cfg).is_ok(),
            "code point U+{:04X} should be accepted in topic, image_topic, and username",
            allowed as u32
        );
    }

    // Password is binary data to MQTT and still accepts non-characters when TLS and username are set.
    let mut cfg = base_config();
    cfg.tls = true;
    cfg.username = Some("user".to_string());
    cfg.password = Some("pass\u{FFFF}".to_string());
    assert!(Mqtt::new(cfg).is_ok());
}

#[test]
fn mqtt_tls_refuses_unreadable_or_empty_platform_root_store() {
    if std::env::var_os("SW_NOTIFY_TEST_EMPTY_ROOTS_CHILD").is_some() {
        let mut cfg = base_config();
        cfg.tls = true;
        assert_eq!(Mqtt::new(cfg).unwrap_err(), ConfigError::TlsRoots);
        return;
    }

    let exe = std::env::current_exe().unwrap();

    // Unreadable root store (missing file)
    let missing = std::process::Command::new(&exe)
        .args([
            "--exact",
            "mqtt_tests::mqtt_tls_refuses_unreadable_or_empty_platform_root_store",
            "--nocapture",
        ])
        .env("SW_NOTIFY_TEST_EMPTY_ROOTS_CHILD", "1")
        .env(
            "SSL_CERT_FILE",
            "/nonexistent/path/to/sw-notify-test-ca-bundle.pem",
        )
        .env_remove("SSL_CERT_DIR")
        .output()
        .unwrap();
    assert!(
        missing.status.success(),
        "unreadable root store child failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&missing.stdout),
        String::from_utf8_lossy(&missing.stderr),
    );

    // Empty root store (/dev/null)
    let empty = std::process::Command::new(&exe)
        .args([
            "--exact",
            "mqtt_tests::mqtt_tls_refuses_unreadable_or_empty_platform_root_store",
            "--nocapture",
        ])
        .env("SW_NOTIFY_TEST_EMPTY_ROOTS_CHILD", "1")
        .env("SSL_CERT_FILE", "/dev/null")
        .env_remove("SSL_CERT_DIR")
        .output()
        .unwrap();
    assert!(
        empty.status.success(),
        "empty root store child failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&empty.stdout),
        String::from_utf8_lossy(&empty.stderr),
    );
}

#[test]
fn remaining_length_encoding_matches_spec_boundaries() {
    // Hand-worked constants from OASIS MQTT 3.1.1 section 2.2.3 (Table 2.4).
    let cases: &[(usize, &[u8])] = &[
        (0, &[0x00]),
        (127, &[0x7F]),
        (128, &[0x80, 0x01]),
        (16_383, &[0xFF, 0x7F]),
        (16_384, &[0x80, 0x80, 0x01]),
        (2_097_151, &[0xFF, 0xFF, 0x7F]),
        (2_097_152, &[0x80, 0x80, 0x80, 0x01]),
        (MAX_REMAINING_LENGTH, &[0xFF, 0xFF, 0xFF, 0x7F]),
    ];

    for &(value, expected) in cases {
        let mut buf = Vec::new();
        encode_remaining_length(value, &mut buf).unwrap();
        assert_eq!(buf, expected, "remaining length encoding for {value}");
    }

    let mut overflow = Vec::new();
    assert_eq!(
        encode_remaining_length(MAX_REMAINING_LENGTH + 1, &mut overflow),
        Err(SendError::Permanent {
            reason: Reason::TooLarge
        })
    );
}

#[test]
fn pure_connect_publish_and_reply_parsers() {
    // CONNECT without credentials (OASIS MQTT 3.1.1 section 3.1).
    const EXPECTED_CONNECT_NO_CREDS: &[u8] = &[
        0x10, // Fixed header: CONNECT (type 1, flags 0)
        0x11, // Remaining length: 10 (variable header) + 7 (client id) = 17
        0x00, 0x04, b'M', b'Q', b'T', b'T', // Protocol Name: "MQTT"
        0x04, // Protocol Level: 4 (MQTT 3.1.1)
        0x02, // Connect Flags: Clean Session (bit 1)
        0x00, 0x1E, // Keep Alive: 30 seconds
        0x00, 0x05, b'n', b'v', b'r', b'-', b'1', // Client Identifier: "nvr-1"
    ];
    let encoded = encode_connect("nvr-1", None, None, 30).unwrap();
    assert_eq!(encoded, EXPECTED_CONNECT_NO_CREDS);

    // CONNECT with username and password (OASIS MQTT 3.1.1 section 3.1).
    const EXPECTED_CONNECT_WITH_CREDS: &[u8] = &[
        0x10, // Fixed header: CONNECT (type 1, flags 0)
        0x20, // Remaining length: 10 + 7 (client id) + 7 (username) + 8 (password) = 32
        0x00, 0x04, b'M', b'Q', b'T', b'T', // Protocol Name: "MQTT"
        0x04, // Protocol Level: 4 (MQTT 3.1.1)
        0xC2, // Connect Flags: User Name (0x80) | Password (0x40) | Clean Session (0x02)
        0x00, 0x1E, // Keep Alive: 30 seconds
        0x00, 0x05, b'n', b'v', b'r', b'-', b'1', // Client Identifier: "nvr-1"
        0x00, 0x05, b'a', b'l', b'i', b'c', b'e', // User Name: "alice"
        0x00, 0x06, b's', b'3', b'c', b'r', b'3', b't', // Password: "s3cr3t"
    ];
    let encoded = encode_connect("nvr-1", Some("alice"), Some("s3cr3t"), 30).unwrap();
    assert_eq!(encoded, EXPECTED_CONNECT_WITH_CREDS);

    // PUBLISH QoS 1 without retain (0x32) and with retain (0x33).
    let pub_no_retain = encode_publish("a/b", 1, b"hi", false).unwrap();
    assert_eq!(
        pub_no_retain,
        &[
            0x32, // PUBLISH, DUP=0, QoS=1, RETAIN=0
            0x09, // Remaining length: 2 + 3 (topic) + 2 (packet id) + 2 (payload)
            0x00, 0x03, b'a', b'/', b'b', // Topic: "a/b"
            0x00, 0x01, // Packet Identifier: 1
            b'h', b'i', // Payload: "hi"
        ]
    );
    let pub_retain = encode_publish("a/b", 2, b"hi", true).unwrap();
    assert_eq!(pub_retain[0], 0x33);
    assert_eq!(&pub_retain[7..9], &[0x00, 0x02]);

    // DISCONNECT bytes.
    assert_eq!(DISCONNECT_PACKET, [0xE0, 0x00]);

    // Fixed header validation: exact type+flags and single-byte remaining length 2.
    assert_eq!(
        validate_reply_fixed_header([0x20, 0x02], PACKET_CONNACK),
        Ok(())
    );
    assert_eq!(
        validate_reply_fixed_header([0x40, 0x02], PACKET_PUBACK),
        Ok(())
    );
    for bad in [
        [0x21, 0x02], // reserved fixed header flag set on CONNACK
        [0x30, 0x02], // PUBLISH instead of CONNACK
        [0x20, 0x03], // remaining length 3
        [0x20, 0x80], // multi-byte remaining length start
        [0x20, 0x82], // non-minimal remaining length
    ] {
        assert_eq!(
            validate_reply_fixed_header(bad, PACKET_CONNACK),
            Err(SendError::Permanent {
                reason: Reason::Protocol
            })
        );
    }

    // CONNACK variable header parsing.
    assert_eq!(parse_connack_variable_header([0x00, 0x00]), Ok(()));
    assert_eq!(parse_connack_variable_header([0x01, 0x00]), Ok(()));
    assert_eq!(
        parse_connack_variable_header([0x02, 0x00]),
        Err(SendError::Permanent {
            reason: Reason::Protocol
        })
    );
    assert_eq!(
        parse_connack_variable_header([0x80, 0x00]),
        Err(SendError::Permanent {
            reason: Reason::Protocol
        })
    );
    assert_eq!(
        parse_connack_variable_header([0x00, 1]),
        Err(SendError::Permanent {
            reason: Reason::Status(1)
        })
    );
    assert_eq!(
        parse_connack_variable_header([0x00, 2]),
        Err(SendError::Permanent {
            reason: Reason::Status(2)
        })
    );
    assert_eq!(
        parse_connack_variable_header([0x00, 3]),
        Err(SendError::Retryable {
            reason: Reason::Status(3),
            retry_after: None
        })
    );
    assert_eq!(
        parse_connack_variable_header([0x00, 4]),
        Err(SendError::Permanent {
            reason: Reason::Auth
        })
    );
    assert_eq!(
        parse_connack_variable_header([0x00, 5]),
        Err(SendError::Permanent {
            reason: Reason::Auth
        })
    );
    assert_eq!(
        parse_connack_variable_header([0x00, 6]),
        Err(SendError::Permanent {
            reason: Reason::Protocol
        })
    );

    // PUBACK variable header parsing.
    assert_eq!(parse_puback_variable_header([0x00, 0x01], 1), Ok(()));
    assert_eq!(
        parse_puback_variable_header([0x00, 0x02], 1),
        Err(SendError::Permanent {
            reason: Reason::Protocol
        })
    );
}

#[derive(Debug, Clone)]
struct CapturedPublish {
    flags: u8,
    topic: String,
    packet_id: u16,
    payload: Vec<u8>,
}

#[derive(Debug, Clone)]
struct CapturedSession {
    connect_bytes: Vec<u8>,
    publishes: Vec<CapturedPublish>,
    disconnect_bytes: Vec<u8>,
    eof_after_disconnect: bool,
}

fn sample_notification(image: Option<Image>) -> Notification {
    Notification {
        id: "evt-mqtt-1".to_string(),
        time_us: 1_700_000_000_123_456,
        title: "Person at front door".to_string(),
        body: "Detected on driveway camera".to_string(),
        link: Some(Url::parse("https://nvr.example.invalid/events/evt-mqtt-1").unwrap()),
        priority: Priority::High,
        tags: vec!["person".to_string(), "front_door".to_string()],
        image,
        event: serde_json::json!({"camera": "front", "score": 97}),
    }
}

// TLS test helpers: these tests rely on the platform root store (loaded by `Mqtt::with_options`
// before adding the test root) and fail with `ConfigError::TlsRoots` on a machine that has none.
fn make_loopback_tls() -> (TlsAcceptor, CertificateDer<'static>) {
    let ca_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let ca_der = ca_cert.der().clone();
    let issuer = Issuer::new(ca_params, ca_key);

    let leaf_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let mut leaf_params = CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    let leaf_cert = leaf_params.signed_by(&leaf_key, &issuer).unwrap();

    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server_config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf_cert.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
        )
        .unwrap();

    (TlsAcceptor::from(Arc::new(server_config)), ca_der)
}

async fn read_mqtt_packet<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> io::Result<Option<(u8, Vec<u8>, Vec<u8>)>> {
    let mut first = [0u8; 1];
    match stream.read(&mut first).await? {
        0 => return Ok(None),
        1 => {}
        _ => unreachable!(),
    }
    let mut raw = vec![first[0]];
    let mut multiplier: usize = 1;
    let mut remaining_len: usize = 0;
    loop {
        let mut byte = [0u8; 1];
        stream.read_exact(&mut byte).await?;
        raw.push(byte[0]);
        remaining_len += usize::from(byte[0] & 0x7F) * multiplier;
        if (byte[0] & 0x80) == 0 {
            break;
        }
        multiplier *= 128;
    }
    let mut body = vec![0u8; remaining_len];
    stream.read_exact(&mut body).await?;
    raw.extend_from_slice(&body);
    Ok(Some((first[0], raw, body)))
}

fn parse_publish_body(flags: u8, body: &[u8]) -> CapturedPublish {
    let topic_len = usize::from(u16::from_be_bytes([body[0], body[1]]));
    let topic = String::from_utf8(body[2..2 + topic_len].to_vec()).unwrap();
    let id_offset = 2 + topic_len;
    let packet_id = u16::from_be_bytes([body[id_offset], body[id_offset + 1]]);
    let payload = body[id_offset + 2..].to_vec();
    CapturedPublish {
        flags,
        topic,
        packet_id,
        payload,
    }
}

async fn run_happy_session<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    expected_publishes: usize,
) -> CapturedSession {
    let (first, connect_bytes, _) = read_mqtt_packet(stream).await.unwrap().unwrap();
    assert_eq!(first, 0x10, "first packet must be CONNECT");
    stream.write_all(&[0x20, 0x02, 0x00, 0x00]).await.unwrap();
    stream.flush().await.unwrap();

    let mut publishes = Vec::with_capacity(expected_publishes);
    for _ in 0..expected_publishes {
        let (flags, _, body) = read_mqtt_packet(stream).await.unwrap().unwrap();
        assert_eq!(flags & 0xF0, 0x30, "expected PUBLISH packet");
        let parsed = parse_publish_body(flags, &body);
        let id = parsed.packet_id.to_be_bytes();
        publishes.push(parsed);
        stream.write_all(&[0x40, 0x02, id[0], id[1]]).await.unwrap();
        stream.flush().await.unwrap();
    }

    let mut trailing = Vec::new();
    stream.read_to_end(&mut trailing).await.unwrap();
    let eof_after_disconnect = trailing == DISCONNECT_PACKET;
    CapturedSession {
        connect_bytes,
        publishes,
        disconnect_bytes: trailing,
        eof_after_disconnect,
    }
}

async fn spawn_happy_broker(
    expected_publishes: usize,
    tls: Option<TlsAcceptor>,
) -> (u16, oneshot::Receiver<CapturedSession>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = oneshot::channel();

    tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.unwrap();
        let session = if let Some(acceptor) = tls {
            let mut tls_stream = acceptor.accept(tcp).await.unwrap();
            run_happy_session(&mut tls_stream, expected_publishes).await
        } else {
            run_happy_session(&mut tcp, expected_publishes).await
        };
        let _ = tx.send(session);
    });

    (port, rx)
}

#[tokio::test]
async fn connect_bytes_match_hand_worked_constants_without_and_with_credentials() {
    // 1a. Without credentials (plaintext loopback).
    const EXPECTED_NO_CREDS: &[u8] = &[
        0x10, // Fixed header: CONNECT (type 1, flags 0)
        0x11, // Remaining length: 10 (variable header) + 7 (client id) = 17
        0x00, 0x04, b'M', b'Q', b'T', b'T', // Protocol Name: "MQTT"
        0x04, // Protocol Level: 4 (MQTT 3.1.1)
        0x02, // Connect Flags: Clean Session (bit 1)
        0x00, 0x1E, // Keep Alive: 30 seconds
        0x00, 0x05, b'n', b'v', b'r', b'-', b'1', // Client Identifier: "nvr-1"
    ];
    let (port, rx) = spawn_happy_broker(1, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    cfg.client_id = "nvr-1".to_string();
    let channel = Mqtt::new(cfg).unwrap();
    assert_eq!(
        channel.send(&sample_notification(None)).await,
        Ok(Delivered { status: 0 })
    );
    let session = rx.await.unwrap();
    assert_eq!(session.connect_bytes, EXPECTED_NO_CREDS);

    // 1b. With username and password (loopback TLS, since password requires TLS).
    const EXPECTED_WITH_CREDS: &[u8] = &[
        0x10, // Fixed header: CONNECT (type 1, flags 0)
        0x20, // Remaining length: 10 + 7 (client id) + 7 (username) + 8 (password) = 32
        0x00, 0x04, b'M', b'Q', b'T', b'T', // Protocol Name: "MQTT"
        0x04, // Protocol Level: 4 (MQTT 3.1.1)
        0xC2, // Connect Flags: User Name (0x80) | Password (0x40) | Clean Session (0x02)
        0x00, 0x1E, // Keep Alive: 30 seconds
        0x00, 0x05, b'n', b'v', b'r', b'-', b'1', // Client Identifier: "nvr-1"
        0x00, 0x05, b'a', b'l', b'i', b'c', b'e', // User Name: "alice"
        0x00, 0x06, b's', b'3', b'c', b'r', b'3', b't', // Password: "s3cr3t"
    ];
    let (acceptor, ca_der) = make_loopback_tls();
    let (port, rx) = spawn_happy_broker(1, Some(acceptor)).await;
    let mut cfg = base_config();
    cfg.port = port;
    cfg.tls = true;
    cfg.client_id = "nvr-1".to_string();
    cfg.username = Some("alice".to_string());
    cfg.password = Some("s3cr3t".to_string());
    let channel = Mqtt::with_options(
        cfg,
        Duration::from_secs(5),
        Duration::from_secs(15),
        &[ca_der],
    )
    .unwrap();
    assert_eq!(
        channel.send(&sample_notification(None)).await,
        Ok(Delivered { status: 0 })
    );
    let session = rx.await.unwrap();
    assert_eq!(session.connect_bytes, EXPECTED_WITH_CREDS);
}

#[tokio::test]
async fn publish_flags_topic_packet_id_disconnect_and_webhook_payload_parity() {
    let notif = sample_notification(Some(Image {
        bytes: Bytes::from_static(&[0xFF, 0xD8, 0xFF, 0xD9]),
        media_type: ImageType::Jpeg,
        width: 1280,
        height: 720,
    }));

    // Capture exact bytes sent by the webhook channel on a loopback HTTP server.
    let captured_webhook_body: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let capture_slot = Arc::clone(&captured_webhook_body);
    let app = Router::new().route(
        "/hook",
        post(move |body: AxumBytes| {
            let capture_slot = Arc::clone(&capture_slot);
            async move {
                *capture_slot.lock().unwrap() = Some(body.to_vec());
                StatusCode::OK
            }
        }),
    );
    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(http_listener, app).await;
    });

    let webhook = Webhook::new(WebhookConfig {
        url: Url::parse(&format!("http://{http_addr}/hook")).unwrap(),
        headers: Vec::new(),
        signing_secret: None,
    })
    .unwrap();
    assert_eq!(webhook.send(&notif).await, Ok(Delivered { status: 200 }));
    let webhook_bytes = captured_webhook_body.lock().unwrap().take().unwrap();

    // Non-retained PUBLISH (flags 0x32) + DISCONNECT (0xE0 0x00) + EOF.
    let (port, rx) = spawn_happy_broker(1, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    cfg.retain_image = false;
    let mqtt = Mqtt::new(cfg).unwrap();
    assert_eq!(mqtt.send(&notif).await, Ok(Delivered { status: 0 }));

    let session = rx.await.unwrap();
    assert_eq!(session.publishes.len(), 1);
    let p = &session.publishes[0];
    assert_eq!(p.flags, 0x32);
    assert_eq!(p.topic, "cameras/front/events");
    assert_eq!(p.packet_id, 1);
    assert_eq!(p.payload, webhook_bytes);
    assert_eq!(session.disconnect_bytes, [0xE0, 0x00]);
    assert!(session.eof_after_disconnect);

    // The JSON is not retained even when the picture is: a reader that reconnects must not take it for a new event.
    let (port, rx) = spawn_happy_broker(1, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    cfg.retain_image = true;
    let mqtt = Mqtt::new(cfg).unwrap();
    assert_eq!(mqtt.send(&notif).await, Ok(Delivered { status: 0 }));

    let session = rx.await.unwrap();
    assert_eq!(session.publishes.len(), 1);
    let p = &session.publishes[0];
    assert_eq!(p.flags, 0x32);
    assert_eq!(p.topic, "cameras/front/events");
    assert_eq!(p.packet_id, 1);
    assert_eq!(p.payload, webhook_bytes);
    assert_eq!(session.disconnect_bytes, [0xE0, 0x00]);
    assert!(session.eof_after_disconnect);
}

#[tokio::test]
async fn picture_publish_order_large_payload_and_size_limit() {
    // 1. Picture (200 KiB, multi-byte Remaining Length) + image_topic -> two publishes:
    //    picture first (id 1) arriving whole and retained, then JSON (id 2), never retained.
    let big_picture: Vec<u8> = (0..(200 * 1024)).map(|i| (i % 251) as u8).collect();
    let notif_with_big_pic = sample_notification(Some(Image {
        bytes: Bytes::from(big_picture.clone()),
        media_type: ImageType::Jpeg,
        width: 1920,
        height: 1080,
    }));

    let (port, rx) = spawn_happy_broker(2, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    cfg.image_topic = Some("cameras/front/snapshot".to_string());
    cfg.retain_image = true;
    let mqtt = Mqtt::new(cfg).unwrap();
    assert_eq!(
        mqtt.send(&notif_with_big_pic).await,
        Ok(Delivered { status: 0 })
    );

    let session = rx.await.unwrap();
    assert_eq!(session.publishes.len(), 2);
    assert_eq!(session.publishes[0].topic, "cameras/front/snapshot");
    assert_eq!(session.publishes[0].flags, 0x33);
    assert_eq!(session.publishes[0].packet_id, 1);
    assert_eq!(session.publishes[0].payload, big_picture);

    assert_eq!(session.publishes[1].topic, "cameras/front/events");
    assert_eq!(session.publishes[1].flags, 0x32);
    assert_eq!(session.publishes[1].packet_id, 2);
    let json_val: serde_json::Value =
        serde_json::from_slice(&session.publishes[1].payload).unwrap();
    assert_eq!(json_val["id"], "evt-mqtt-1");
    assert_eq!(json_val["image"]["width"], 1920);
    assert_eq!(session.disconnect_bytes, [0xE0, 0x00]);
    assert!(session.eof_after_disconnect);

    // 2. Picture with no image_topic -> one publish (JSON only, id 1).
    let (port, rx) = spawn_happy_broker(1, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    cfg.image_topic = None;
    let mqtt = Mqtt::new(cfg).unwrap();
    assert_eq!(
        mqtt.send(&notif_with_big_pic).await,
        Ok(Delivered { status: 0 })
    );
    let session = rx.await.unwrap();
    assert_eq!(session.publishes.len(), 1);
    assert_eq!(session.publishes[0].topic, "cameras/front/events");
    assert_eq!(session.publishes[0].packet_id, 1);

    // 3. image_topic with no picture -> one publish (JSON only, id 1).
    let (port, rx) = spawn_happy_broker(1, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    cfg.image_topic = Some("cameras/front/snapshot".to_string());
    let mqtt = Mqtt::new(cfg).unwrap();
    assert_eq!(
        mqtt.send(&sample_notification(None)).await,
        Ok(Delivered { status: 0 })
    );
    let session = rx.await.unwrap();
    assert_eq!(session.publishes.len(), 1);
    assert_eq!(session.publishes[0].topic, "cameras/front/events");
    assert_eq!(session.publishes[0].packet_id, 1);

    // 4. Exact 4 MiB boundary picture with image_topic -> delivered whole and byte-equal.
    let exact_4_mib: Vec<u8> = (0..(4 * 1024 * 1024)).map(|i| (i % 251) as u8).collect();
    let notif_exact_4_mib = sample_notification(Some(Image {
        bytes: Bytes::from(exact_4_mib.clone()),
        media_type: ImageType::Png,
        width: 1920,
        height: 1080,
    }));
    let (port, rx) = spawn_happy_broker(2, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    cfg.image_topic = Some("cameras/front/snapshot".to_string());
    let mqtt = Mqtt::new(cfg).unwrap();
    assert_eq!(
        mqtt.send(&notif_exact_4_mib).await,
        Ok(Delivered { status: 0 })
    );
    let session = rx.await.unwrap();
    assert_eq!(session.publishes.len(), 2);
    assert_eq!(session.publishes[0].topic, "cameras/front/snapshot");
    assert_eq!(session.publishes[0].packet_id, 1);
    assert_eq!(session.publishes[0].payload, exact_4_mib);
    assert_eq!(session.publishes[1].topic, "cameras/front/events");
    assert_eq!(session.publishes[1].packet_id, 2);

    // 5. Picture of 4 MiB + 1 byte with image_topic -> Permanent { TooLarge } and 0 connections.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let conn_counter = Arc::clone(&connections);
    let accept_task = tokio::spawn(async move {
        if listener.accept().await.is_ok() {
            conn_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });

    let mut cfg = base_config();
    cfg.port = port;
    cfg.image_topic = Some("cameras/front/snapshot".to_string());
    let mqtt = Mqtt::new(cfg).unwrap();
    let too_large = sample_notification(Some(Image {
        bytes: Bytes::from(vec![0xABu8; 4 * 1024 * 1024 + 1]),
        media_type: ImageType::Png,
        width: 1920,
        height: 1080,
    }));
    assert_eq!(
        mqtt.send(&too_large).await,
        Err(SendError::Permanent {
            reason: Reason::TooLarge
        })
    );
    tokio::time::sleep(Duration::from_millis(20)).await;
    accept_task.abort();
    assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[derive(Clone, Copy, Debug)]
enum BrokerBehavior {
    ConnackRaw([u8; 4]),
    CloseOnAccept,
    CloseAfterConnect,
    HangAfterConnect,
    HangAfterPublish,
    WrongPubackId(u16),
    PublishInsteadOfPuback,
    HeaderRemainingLen3OnConnack,
    HeaderFourByteRemainingLenOnPuback,
}

async fn run_scripted_session<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    behavior: BrokerBehavior,
) {
    match behavior {
        BrokerBehavior::CloseOnAccept => {}
        BrokerBehavior::CloseAfterConnect => {
            let _ = read_mqtt_packet(stream).await;
        }
        BrokerBehavior::HangAfterConnect => {
            let _ = read_mqtt_packet(stream).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        BrokerBehavior::ConnackRaw(bytes) => {
            if read_mqtt_packet(stream).await.ok().flatten().is_none() {
                return;
            }
            let _ = stream.write_all(&bytes).await;
            let _ = stream.flush().await;
            if bytes == [0x20, 0x02, 0x00, 0x00] {
                while let Ok(Some((flags, _, body))) = read_mqtt_packet(stream).await {
                    if (flags & 0xF0) == 0x30 {
                        let parsed = parse_publish_body(flags, &body);
                        let id = parsed.packet_id.to_be_bytes();
                        let _ = stream.write_all(&[0x40, 0x02, id[0], id[1]]).await;
                        let _ = stream.flush().await;
                    } else {
                        break;
                    }
                }
            }
        }
        BrokerBehavior::HangAfterPublish => {
            let _ = read_mqtt_packet(stream).await;
            let _ = stream.write_all(&[0x20, 0x02, 0x00, 0x00]).await;
            let _ = stream.flush().await;
            let _ = read_mqtt_packet(stream).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        BrokerBehavior::WrongPubackId(bad_id) => {
            let _ = read_mqtt_packet(stream).await;
            let _ = stream.write_all(&[0x20, 0x02, 0x00, 0x00]).await;
            let _ = stream.flush().await;
            let _ = read_mqtt_packet(stream).await;
            let id = bad_id.to_be_bytes();
            let _ = stream.write_all(&[0x40, 0x02, id[0], id[1]]).await;
            let _ = stream.flush().await;
        }
        BrokerBehavior::PublishInsteadOfPuback => {
            let _ = read_mqtt_packet(stream).await;
            let _ = stream.write_all(&[0x20, 0x02, 0x00, 0x00]).await;
            let _ = stream.flush().await;
            let _ = read_mqtt_packet(stream).await;
            // QoS 0 PUBLISH packet sent by broker to client on topic "x" with payload "hi".
            let _ = stream
                .write_all(&[0x30, 0x05, 0x00, 0x01, b'x', b'h', b'i'])
                .await;
            let _ = stream.flush().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        BrokerBehavior::HeaderRemainingLen3OnConnack => {
            let _ = read_mqtt_packet(stream).await;
            // Send only the 2-byte fixed header with remaining length 3 and never send the rest,
            // proving the client rejects from the fixed header without reading the rest.
            let _ = stream.write_all(&[0x20, 0x03]).await;
            let _ = stream.flush().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        BrokerBehavior::HeaderFourByteRemainingLenOnPuback => {
            let _ = read_mqtt_packet(stream).await;
            let _ = stream.write_all(&[0x20, 0x02, 0x00, 0x00]).await;
            let _ = stream.flush().await;
            let _ = read_mqtt_packet(stream).await;
            // Send fixed header with 4-byte remaining length (2,097,152) and no body bytes,
            // proving the client rejects immediately from the fixed header.
            let _ = stream.write_all(&[0x40, 0x80, 0x80, 0x80, 0x01]).await;
            let _ = stream.flush().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
}

async fn spawn_scripted_broker(behavior: BrokerBehavior, tls: Option<TlsAcceptor>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((mut tcp, _)) = listener.accept().await {
            if matches!(behavior, BrokerBehavior::CloseOnAccept) {
                drop(tcp);
                return;
            }
            if let Some(acceptor) = tls {
                if let Ok(mut tls_stream) = acceptor.accept(tcp).await {
                    run_scripted_session(&mut tls_stream, behavior).await;
                }
            } else {
                run_scripted_session(&mut tcp, behavior).await;
            }
        }
    });
    port
}

async fn closed_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

#[tokio::test]
async fn outcomes_connack_codes_protocol_errors_timeouts_and_closed_port() {
    let notif = sample_notification(None);
    let short_timeout = Duration::from_millis(150);

    // Invalid notification rejected before any network use.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut cfg = base_config();
    cfg.port = port;
    let mqtt = Mqtt::new(cfg).unwrap();
    let mut bad_notif = notif.clone();
    bad_notif.id = String::new();
    assert_eq!(mqtt.send(&bad_notif).await, Err(SendError::Invalid("id")));
    drop(listener);

    // CONNACK return codes 0..=6.
    let connack_cases: &[(u8, Result<Delivered, SendError>)] = &[
        (0, Ok(Delivered { status: 0 })),
        (
            1,
            Err(SendError::Permanent {
                reason: Reason::Status(1),
            }),
        ),
        (
            2,
            Err(SendError::Permanent {
                reason: Reason::Status(2),
            }),
        ),
        (
            3,
            Err(SendError::Retryable {
                reason: Reason::Status(3),
                retry_after: None,
            }),
        ),
        (
            4,
            Err(SendError::Permanent {
                reason: Reason::Auth,
            }),
        ),
        (
            5,
            Err(SendError::Permanent {
                reason: Reason::Auth,
            }),
        ),
        (
            6,
            Err(SendError::Permanent {
                reason: Reason::Protocol,
            }),
        ),
    ];
    for &(code, ref expected) in connack_cases {
        let port =
            spawn_scripted_broker(BrokerBehavior::ConnackRaw([0x20, 0x02, 0x00, code]), None).await;
        let mut cfg = base_config();
        cfg.port = port;
        let mqtt = Mqtt::with_options(cfg, short_timeout, Duration::from_secs(2), &[]).unwrap();
        assert_eq!(
            mqtt.send(&notif).await,
            *expected,
            "CONNACK return code {code}"
        );
    }

    // Reserved CONNACK flag bit set (bit 1 = 0x02, bit 7 = 0x80).
    for flags in [0x02u8, 0x80u8] {
        let port =
            spawn_scripted_broker(BrokerBehavior::ConnackRaw([0x20, 0x02, flags, 0x00]), None)
                .await;
        let mut cfg = base_config();
        cfg.port = port;
        let mqtt = Mqtt::with_options(cfg, short_timeout, Duration::from_secs(2), &[]).unwrap();
        assert_eq!(
            mqtt.send(&notif).await,
            Err(SendError::Permanent {
                reason: Reason::Protocol
            }),
            "reserved CONNACK flags {flags:#04x}"
        );
    }

    // Broker closes on accept (plaintext) -> Retryable { Protocol }.
    let port = spawn_scripted_broker(BrokerBehavior::CloseOnAccept, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    let mqtt = Mqtt::with_options(cfg, short_timeout, Duration::from_secs(2), &[]).unwrap();
    assert_eq!(
        mqtt.send(&notif).await,
        Err(SendError::Retryable {
            reason: Reason::Protocol,
            retry_after: None
        })
    );

    // Broker closes after CONNECT -> Retryable { Protocol }.
    let port = spawn_scripted_broker(BrokerBehavior::CloseAfterConnect, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    let mqtt = Mqtt::with_options(cfg, short_timeout, Duration::from_secs(2), &[]).unwrap();
    assert_eq!(
        mqtt.send(&notif).await,
        Err(SendError::Retryable {
            reason: Reason::Protocol,
            retry_after: None
        })
    );

    // Broker never sends CONNACK -> Retryable { Timeout }.
    let port = spawn_scripted_broker(BrokerBehavior::HangAfterConnect, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    let mqtt = Mqtt::with_options(cfg, short_timeout, short_timeout, &[]).unwrap();
    assert_eq!(
        mqtt.send(&notif).await,
        Err(SendError::Retryable {
            reason: Reason::Timeout,
            retry_after: None
        })
    );

    // Broker never sends PUBACK -> Retryable { Timeout }.
    let port = spawn_scripted_broker(BrokerBehavior::HangAfterPublish, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    let mqtt = Mqtt::with_options(cfg, short_timeout, short_timeout, &[]).unwrap();
    assert_eq!(
        mqtt.send(&notif).await,
        Err(SendError::Retryable {
            reason: Reason::Timeout,
            retry_after: None
        })
    );

    // PUBACK with wrong packet identifier -> Permanent { Protocol }.
    let port = spawn_scripted_broker(BrokerBehavior::WrongPubackId(99), None).await;
    let mut cfg = base_config();
    cfg.port = port;
    let mqtt = Mqtt::with_options(cfg, short_timeout, Duration::from_secs(2), &[]).unwrap();
    assert_eq!(
        mqtt.send(&notif).await,
        Err(SendError::Permanent {
            reason: Reason::Protocol
        })
    );

    // PUBLISH sent to client instead of PUBACK -> Permanent { Protocol }.
    let port = spawn_scripted_broker(BrokerBehavior::PublishInsteadOfPuback, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    let mqtt = Mqtt::with_options(cfg, short_timeout, Duration::from_secs(2), &[]).unwrap();
    assert_eq!(
        mqtt.send(&notif).await,
        Err(SendError::Permanent {
            reason: Reason::Protocol
        })
    );

    // Incoming fixed header with remaining length 3 (without body bytes) -> Permanent { Protocol }.
    let port = spawn_scripted_broker(BrokerBehavior::HeaderRemainingLen3OnConnack, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    let mqtt = Mqtt::with_options(cfg, short_timeout, Duration::from_secs(2), &[]).unwrap();
    assert_eq!(
        mqtt.send(&notif).await,
        Err(SendError::Permanent {
            reason: Reason::Protocol
        })
    );

    // Incoming fixed header with four-byte remaining length (without body bytes) -> Permanent { Protocol }.
    let port =
        spawn_scripted_broker(BrokerBehavior::HeaderFourByteRemainingLenOnPuback, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    let mqtt = Mqtt::with_options(cfg, short_timeout, Duration::from_secs(2), &[]).unwrap();
    assert_eq!(
        mqtt.send(&notif).await,
        Err(SendError::Permanent {
            reason: Reason::Protocol
        })
    );

    // Closed loopback port -> Retryable { Connect }.
    let port = closed_loopback_port().await;
    let mut cfg = base_config();
    cfg.port = port;
    let mqtt = Mqtt::with_options(cfg, short_timeout, Duration::from_secs(2), &[]).unwrap();
    assert_eq!(
        mqtt.send(&notif).await,
        Err(SendError::Retryable {
            reason: Reason::Connect,
            retry_after: None
        })
    );
}

#[derive(Clone, Copy)]
enum CloseStallMode {
    StallOnDisconnectWrite,
    StallOnShutdown,
}

/// In-memory stream that serves a valid CONNACK and PUBACK 1, then stalls during the close
/// phase so DISCONNECT/shutdown cannot finish before `request_timeout`.
struct StallingCloseStream {
    mode: CloseStallMode,
    read_queue: VecDeque<u8>,
    stage: u8,
    disconnect_attempted: bool,
    disconnect_bytes: Vec<u8>,
}

impl StallingCloseStream {
    fn new(mode: CloseStallMode) -> Self {
        Self {
            mode,
            read_queue: VecDeque::new(),
            stage: 0,
            disconnect_attempted: false,
            disconnect_bytes: Vec::new(),
        }
    }
}

impl AsyncRead for StallingCloseStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.read_queue.is_empty() {
            return Poll::Pending;
        }
        while buf.remaining() > 0 {
            match self.read_queue.pop_front() {
                Some(byte) => buf.put_slice(&[byte]),
                None => break,
            }
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for StallingCloseStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.stage {
            // Stage 0: accept CONNECT and enqueue CONNACK.
            0 => {
                self.stage = 1;
                self.read_queue.extend([0x20, 0x02, 0x00, 0x00]);
                Poll::Ready(Ok(buf.len()))
            }
            // Stage 1: accept PUBLISH and enqueue PUBACK for packet identifier 1.
            1 => {
                self.stage = 2;
                self.read_queue.extend([0x40, 0x02, 0x00, 0x01]);
                Poll::Ready(Ok(buf.len()))
            }
            // Stage 2: DISCONNECT write.
            _ => {
                self.disconnect_attempted = true;
                match self.mode {
                    CloseStallMode::StallOnDisconnectWrite => Poll::Pending,
                    CloseStallMode::StallOnShutdown => {
                        self.disconnect_bytes.extend_from_slice(buf);
                        Poll::Ready(Ok(buf.len()))
                    }
                }
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.mode {
            CloseStallMode::StallOnDisconnectWrite => Poll::Ready(Ok(())),
            CloseStallMode::StallOnShutdown => Poll::Pending,
        }
    }
}

#[tokio::test]
async fn acknowledged_delivery_returns_ok_when_close_stalls_until_request_timeout() {
    let connect_packet = encode_connect("nvr-1", None, None, 30).unwrap();
    let publish_packet = encode_publish("cameras/front/events", 1, b"{}", false).unwrap();
    let publishes = [(1u16, publish_packet)];
    let limit = Duration::from_millis(150);

    // 1. Stall while writing DISCONNECT (simulates full send buffer after final PUBACK).
    let mut write_stall = StallingCloseStream::new(CloseStallMode::StallOnDisconnectWrite);
    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + limit;
    let res = exchange_with_deadline(
        &mut write_stall,
        false,
        deadline,
        &connect_packet,
        &publishes,
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(res, Ok(Delivered { status: 0 }));
    assert!(write_stall.disconnect_attempted);
    assert!(
        elapsed >= Duration::from_millis(130) && elapsed < Duration::from_millis(500),
        "close should wait out the remaining budget and stop at request_timeout, took {elapsed:?}"
    );

    // 2. DISCONNECT writes cleanly, then shutdown stalls until the deadline expires.
    let mut shutdown_stall = StallingCloseStream::new(CloseStallMode::StallOnShutdown);
    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + limit;
    let res = exchange_with_deadline(
        &mut shutdown_stall,
        false,
        deadline,
        &connect_packet,
        &publishes,
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(res, Ok(Delivered { status: 0 }));
    assert_eq!(shutdown_stall.disconnect_bytes, DISCONNECT_PACKET);
    assert!(
        elapsed >= Duration::from_millis(130) && elapsed < Duration::from_millis(500),
        "shutdown stall should stop at request_timeout, took {elapsed:?}"
    );
}

#[tokio::test]
async fn tls_delivery_untrusted_cert_plaintext_peer_and_handshake_close() {
    let notif = sample_notification(None);
    let (acceptor, ca_der) = make_loopback_tls();

    // 1. Loopback TLS broker trusted through the crate-internal constructor: delivered and password arrives.
    let (port, rx) = spawn_happy_broker(1, Some(acceptor.clone())).await;
    let mut cfg = base_config();
    cfg.port = port;
    cfg.tls = true;
    cfg.username = Some("broker-user".to_string());
    cfg.password = Some("tls-only-pass-987".to_string());
    let trusted = Mqtt::with_options(
        cfg.clone(),
        Duration::from_secs(5),
        Duration::from_secs(15),
        &[ca_der],
    )
    .unwrap();
    assert_eq!(trusted.send(&notif).await, Ok(Delivered { status: 0 }));
    let session = rx.await.unwrap();
    assert!(
        session
            .connect_bytes
            .windows(b"tls-only-pass-987".len())
            .any(|w| w == b"tls-only-pass-987"),
        "expected password bytes in decrypted CONNECT packet"
    );

    // 2. Same TLS broker without the extra root -> Permanent { Tls }.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let untrusted_port = listener.local_addr().unwrap().port();
    let accept_tls = acceptor.clone();
    tokio::spawn(async move {
        if let Ok((tcp, _)) = listener.accept().await {
            let _ = accept_tls.accept(tcp).await;
        }
    });
    let mut untrusted_cfg = cfg.clone();
    untrusted_cfg.port = untrusted_port;
    let untrusted = Mqtt::new(untrusted_cfg).unwrap();
    assert_eq!(
        untrusted.send(&notif).await,
        Err(SendError::Permanent {
            reason: Reason::Tls
        })
    );

    // 3. Plain-text broker answering a TLS client -> Permanent { Tls }.
    let plain_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let plain_port = plain_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((mut tcp, _)) = plain_listener.accept().await {
            let mut buf = [0u8; 256];
            let _ = tcp.read(&mut buf).await;
            let _ = tcp.write_all(&[0x20, 0x02, 0x00, 0x00]).await;
            let _ = tcp.flush().await;
        }
    });
    let mut plain_cfg = cfg.clone();
    plain_cfg.port = plain_port;
    let tls_to_plain = Mqtt::new(plain_cfg).unwrap();
    assert_eq!(
        tls_to_plain.send(&notif).await,
        Err(SendError::Permanent {
            reason: Reason::Tls
        })
    );

    // 4. Listener that closes immediately on accept with tls: true -> Retryable { Connect }.
    let close_port = spawn_scripted_broker(BrokerBehavior::CloseOnAccept, None).await;
    let mut close_cfg = cfg.clone();
    close_cfg.port = close_port;
    let tls_close = Mqtt::new(close_cfg).unwrap();
    assert_eq!(
        tls_close.send(&notif).await,
        Err(SendError::Retryable {
            reason: Reason::Connect,
            retry_after: None
        })
    );

    // 5. Listener that accepts TCP and stalls during TLS handshake -> Retryable { Timeout }.
    let stall_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stall_port = stall_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((_tcp, _)) = stall_listener.accept().await {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
    let mut stall_cfg = cfg;
    stall_cfg.port = stall_port;
    let tls_stall = Mqtt::with_options(
        stall_cfg,
        Duration::from_millis(150),
        Duration::from_secs(2),
        &[],
    )
    .unwrap();
    assert_eq!(
        tls_stall.send(&notif).await,
        Err(SendError::Retryable {
            reason: Reason::Timeout,
            retry_after: None
        })
    );
}

#[tokio::test]
async fn secrets_never_appear_in_debug_or_error_display_for_any_failure() {
    const MARKER: &str = "SECRET_MARKER_MQTT_98765";

    let (acceptor, ca_der) = make_loopback_tls();
    let short_timeout = Duration::from_millis(150);

    let secret_cfg = |port: u16| MqttConfig {
        host: "127.0.0.1".to_string(),
        port,
        tls: true,
        client_id: format!("cid-{MARKER}"),
        username: Some(format!("user-{MARKER}")),
        password: Some(format!("pass-{MARKER}")),
        topic: format!("cam/{MARKER}/events"),
        image_topic: Some(format!("cam/{MARKER}/image")),
        retain_image: false,
    };

    // Debug on MqttConfig and Mqtt shows host, port, tls, and <redacted> for all five secret fields.
    let cfg = secret_cfg(8883);
    let mqtt = Mqtt::with_options(
        cfg.clone(),
        short_timeout,
        Duration::from_secs(2),
        std::slice::from_ref(&ca_der),
    )
    .unwrap();
    for dbg in [format!("{cfg:?}"), format!("{mqtt:?}")] {
        assert!(!dbg.contains(MARKER), "secret leaked in Debug: {dbg}");
        assert!(dbg.contains("127.0.0.1"), "host missing from Debug: {dbg}");
        assert!(dbg.contains("8883"), "port missing from Debug: {dbg}");
        assert!(dbg.contains("tls: true"), "tls missing from Debug: {dbg}");
        assert_eq!(
            dbg.matches("<redacted>").count(),
            5,
            "expected 5 redacted fields in Debug: {dbg}"
        );
    }

    // Debug with optional secrets absent still redacts client_id and topic.
    let minimal_cfg = MqttConfig {
        host: "127.0.0.1".to_string(),
        port: 1883,
        tls: false,
        client_id: format!("cid-{MARKER}"),
        username: None,
        password: None,
        topic: format!("cam/{MARKER}/events"),
        image_topic: None,
        retain_image: false,
    };
    let minimal_mqtt = Mqtt::new(minimal_cfg.clone()).unwrap();
    for dbg in [format!("{minimal_cfg:?}"), format!("{minimal_mqtt:?}")] {
        assert!(!dbg.contains(MARKER), "secret leaked in Debug: {dbg}");
        assert!(dbg.contains("tls: false"));
        assert_eq!(dbg.matches("<redacted>").count(), 2);
    }

    // ConfigError Display and Debug never leak any marker value.
    let mut bad_cfgs = Vec::new();
    let mut c = secret_cfg(8883);
    c.client_id = format!("bad {MARKER}");
    bad_cfgs.push(c);
    let mut c = secret_cfg(8883);
    c.username = Some(format!("bad\n{MARKER}"));
    bad_cfgs.push(c);
    let mut c = secret_cfg(8883);
    c.password = Some(format!("{MARKER}{}", "p".repeat(256)));
    bad_cfgs.push(c);
    let mut c = secret_cfg(8883);
    c.username = None;
    bad_cfgs.push(c);
    let mut c = secret_cfg(8883);
    c.tls = false;
    c.host = "203.0.113.7".to_string();
    bad_cfgs.push(c);
    let mut c = secret_cfg(8883);
    c.topic = format!("$SYS/{MARKER}");
    bad_cfgs.push(c);
    let mut c = secret_cfg(8883);
    c.image_topic = Some(format!("cam/+/{MARKER}"));
    bad_cfgs.push(c);
    let mut c = secret_cfg(8883);
    c.image_topic = Some(c.topic.clone());
    bad_cfgs.push(c);
    for bad in bad_cfgs {
        let err = Mqtt::new(bad).unwrap_err();
        let display = format!("{err}");
        let debug = format!("{err:?}");
        assert!(
            !display.contains(MARKER),
            "leaked in ConfigError Display: {display}"
        );
        assert!(
            !debug.contains(MARKER),
            "leaked in ConfigError Debug: {debug}"
        );
    }

    // Every failure in group 5 with the marker in client_id, username, password, topic, image_topic.
    // Non-timeout cases use generous limits so load cannot turn them into Timeout; timeout cases
    // keep a short limit. Each case asserts the exact expected error variant.
    let notif = sample_notification(None);
    let long_timeout = Duration::from_secs(5);
    let cases: &[(BrokerBehavior, Duration, SendError)] = &[
        (
            BrokerBehavior::ConnackRaw([0x20, 0x02, 0x00, 1]),
            long_timeout,
            SendError::Permanent {
                reason: Reason::Status(1),
            },
        ),
        (
            BrokerBehavior::ConnackRaw([0x20, 0x02, 0x00, 2]),
            long_timeout,
            SendError::Permanent {
                reason: Reason::Status(2),
            },
        ),
        (
            BrokerBehavior::ConnackRaw([0x20, 0x02, 0x00, 3]),
            long_timeout,
            SendError::Retryable {
                reason: Reason::Status(3),
                retry_after: None,
            },
        ),
        (
            BrokerBehavior::ConnackRaw([0x20, 0x02, 0x00, 4]),
            long_timeout,
            SendError::Permanent {
                reason: Reason::Auth,
            },
        ),
        (
            BrokerBehavior::ConnackRaw([0x20, 0x02, 0x00, 5]),
            long_timeout,
            SendError::Permanent {
                reason: Reason::Auth,
            },
        ),
        (
            BrokerBehavior::ConnackRaw([0x20, 0x02, 0x00, 6]),
            long_timeout,
            SendError::Permanent {
                reason: Reason::Protocol,
            },
        ),
        (
            BrokerBehavior::ConnackRaw([0x20, 0x02, 0x02, 0x00]),
            long_timeout,
            SendError::Permanent {
                reason: Reason::Protocol,
            },
        ),
        (
            BrokerBehavior::CloseOnAccept,
            long_timeout,
            SendError::Retryable {
                reason: Reason::Connect,
                retry_after: None,
            },
        ),
        (
            BrokerBehavior::CloseAfterConnect,
            long_timeout,
            SendError::Retryable {
                reason: Reason::Protocol,
                retry_after: None,
            },
        ),
        (
            BrokerBehavior::HangAfterConnect,
            short_timeout,
            SendError::Retryable {
                reason: Reason::Timeout,
                retry_after: None,
            },
        ),
        (
            BrokerBehavior::HangAfterPublish,
            short_timeout,
            SendError::Retryable {
                reason: Reason::Timeout,
                retry_after: None,
            },
        ),
        (
            BrokerBehavior::WrongPubackId(77),
            long_timeout,
            SendError::Permanent {
                reason: Reason::Protocol,
            },
        ),
        (
            BrokerBehavior::PublishInsteadOfPuback,
            long_timeout,
            SendError::Permanent {
                reason: Reason::Protocol,
            },
        ),
        (
            BrokerBehavior::HeaderRemainingLen3OnConnack,
            long_timeout,
            SendError::Permanent {
                reason: Reason::Protocol,
            },
        ),
        (
            BrokerBehavior::HeaderFourByteRemainingLenOnPuback,
            long_timeout,
            SendError::Permanent {
                reason: Reason::Protocol,
            },
        ),
    ];

    let mut errors: Vec<SendError> = Vec::new();
    for &(behavior, limit, ref expected) in cases {
        let port = spawn_scripted_broker(behavior, Some(acceptor.clone())).await;
        let mqtt = Mqtt::with_options(
            secret_cfg(port),
            long_timeout,
            limit,
            std::slice::from_ref(&ca_der),
        )
        .unwrap();
        let err = mqtt.send(&notif).await.unwrap_err();
        assert_eq!(err, *expected, "unexpected error for {behavior:?}");
        errors.push(err);
    }

    // Closed port failure.
    let closed_port = closed_loopback_port().await;
    let mqtt_closed = Mqtt::with_options(
        secret_cfg(closed_port),
        long_timeout,
        long_timeout,
        std::slice::from_ref(&ca_der),
    )
    .unwrap();
    let err = mqtt_closed.send(&notif).await.unwrap_err();
    assert_eq!(
        err,
        SendError::Retryable {
            reason: Reason::Connect,
            retry_after: None
        }
    );
    errors.push(err);

    // Untrusted TLS certificate failure.
    let tls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tls_port = tls_listener.local_addr().unwrap().port();
    let accept_tls = acceptor.clone();
    tokio::spawn(async move {
        if let Ok((tcp, _)) = tls_listener.accept().await {
            let _ = accept_tls.accept(tcp).await;
        }
    });
    let mqtt_untrusted = Mqtt::new(secret_cfg(tls_port)).unwrap();
    let err = mqtt_untrusted.send(&notif).await.unwrap_err();
    assert_eq!(
        err,
        SendError::Permanent {
            reason: Reason::Tls
        }
    );
    errors.push(err);

    // Plaintext broker close-on-accept (Retryable { Protocol }) with marker in non-password fields.
    let plain_close_port = spawn_scripted_broker(BrokerBehavior::CloseOnAccept, None).await;
    let mut plain_cfg = minimal_cfg;
    plain_cfg.port = plain_close_port;
    let mqtt_plain_close = Mqtt::new(plain_cfg).unwrap();
    let err = mqtt_plain_close.send(&notif).await.unwrap_err();
    assert_eq!(
        err,
        SendError::Retryable {
            reason: Reason::Protocol,
            retry_after: None
        }
    );
    errors.push(err);

    // TooLarge and Invalid failures.
    let too_large = sample_notification(Some(Image {
        bytes: Bytes::from(vec![0u8; 4 * 1024 * 1024 + 1]),
        media_type: ImageType::Jpeg,
        width: 100,
        height: 100,
    }));
    let err = mqtt.send(&too_large).await.unwrap_err();
    assert_eq!(
        err,
        SendError::Permanent {
            reason: Reason::TooLarge
        }
    );
    errors.push(err);
    let mut invalid = notif.clone();
    invalid.title = String::new();
    let err = mqtt.send(&invalid).await.unwrap_err();
    assert_eq!(err, SendError::Invalid("title"));
    errors.push(err);

    for err in &errors {
        let display = format!("{err}");
        let debug = format!("{err:?}");
        assert!(
            !display.contains(MARKER),
            "secret leaked in SendError Display: {display}"
        );
        assert!(
            !debug.contains(MARKER),
            "secret leaked in SendError Debug: {debug}"
        );
    }
}

/// A login without TLS works at home, where brokers rarely have a certificate, and its password never leaves home.
#[tokio::test]
async fn password_without_tls_stays_on_the_private_network() {
    let (port, rx) = spawn_happy_broker(1, None).await;
    let mut cfg = base_config();
    cfg.port = port;
    cfg.username = Some("user".to_string());
    cfg.password = Some("secret".to_string());
    let mqtt = Mqtt::new(cfg).unwrap();
    assert_eq!(
        mqtt.send(&sample_notification(None)).await,
        Ok(Delivered { status: 0 })
    );
    assert_eq!(rx.await.unwrap().publishes.len(), 1);

    use crate::mqtt::is_private;
    for ip in [
        "127.0.0.1",
        "10.0.0.2",
        "172.20.0.2",
        "192.168.1.20",
        "169.254.3.4",
        "100.101.2.3",
        "::1",
        "fd00::20",
        "fe80::1",
        "::ffff:192.168.1.20",
    ] {
        assert!(is_private(ip.parse().unwrap()), "{ip}");
    }
    for ip in [
        "203.0.113.7",
        "172.32.0.1",
        "100.128.0.1",
        "2001:db8::7",
        "::ffff:203.0.113.7",
    ] {
        assert!(!is_private(ip.parse().unwrap()), "{ip}");
    }
}
