// Loopback guard: every test server in this file binds 127.0.0.1 on port 0 inside the test.
// No test resolves a host name, and nothing connects anywhere other than 127.0.0.1.

use std::collections::HashMap;
use std::fmt::Debug;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::PrivateKeyDer;
use url::Url;

use crate::{
    Channel, ConfigError, Delivered, Email, EmailConfig, EmailSecurity, Image, ImageType,
    Notification, Priority, Reason, SendError,
};

fn assert_channel_traits<T: Channel + Clone + Send + Sync + Debug>() {}

fn valid_config() -> EmailConfig {
    EmailConfig {
        host: "127.0.0.1".to_string(),
        port: 2525,
        security: EmailSecurity::None,
        username: None,
        password: None,
        from: "Front door <nvr@example.net>".to_string(),
        to: vec!["alice@example.net".to_string()],
    }
}

fn sample_notification() -> Notification {
    Notification {
        id: "evt-door-42".to_string(),
        time_us: 1_700_000_000_000_000,
        title: "Person at Front Door".to_string(),
        body: "Detected a person walking up the driveway.".to_string(),
        link: Some(Url::parse("https://nvr.example.invalid/events/evt-door-42").unwrap()),
        priority: Priority::High,
        tags: vec!["person".to_string(), "front_door".to_string()],
        image: None,
        event: serde_json::json!({"camera": "front_door", "label": "person"}),
    }
}

struct ParsedMessage {
    headers: HashMap<String, String>,
    body: String,
}

fn parse_headers_and_body(raw: &str) -> ParsedMessage {
    let (head, body) = raw
        .split_once("\r\n\r\n")
        .expect("message must have CRLFCRLF header/body separator");

    let mut unfolded: Vec<String> = Vec::new();
    for line in head.split("\r\n") {
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(last) = unfolded.last_mut() {
                last.push_str(line);
            }
        } else if !line.is_empty() {
            unfolded.push(line.to_string());
        }
    }

    let mut headers = HashMap::new();
    for line in unfolded {
        let (name, value) = line
            .split_once(':')
            .expect("header line must contain colon");
        headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
    }

    ParsedMessage {
        headers,
        body: body.to_string(),
    }
}

/// Small independent RFC 2047 decoder (does not use `lettre`).
fn decode_rfc2047(input: &str) -> String {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut prev_was_encoded = false;

    while i < bytes.len() {
        // Check for whitespace separating two adjacent encoded words.
        if prev_was_encoded && (bytes[i] == b' ' || bytes[i] == b'\t') {
            let ws_start = i;
            while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
                i += 1;
            }
            if input[i..].starts_with("=?") {
                // RFC 2047 section 6.2: linear whitespace between adjacent encoded words is ignored.
                continue;
            } else {
                out.extend_from_slice(&bytes[ws_start..i]);
                prev_was_encoded = false;
                continue;
            }
        }

        if input[i..].starts_with("=?")
            && let Some((decoded, next_idx)) = try_decode_encoded_word(input, i)
        {
            out.extend_from_slice(&decoded);
            i = next_idx;
            prev_was_encoded = true;
            continue;
        }

        out.push(bytes[i]);
        i += 1;
        prev_was_encoded = false;
    }

    String::from_utf8(out).expect("decoded header must be valid UTF-8")
}

fn try_decode_encoded_word(input: &str, start: usize) -> Option<(Vec<u8>, usize)> {
    let rest = &input[start + 2..];
    let q1 = rest.find('?')?;
    let charset = &rest[..q1];
    assert!(
        charset.eq_ignore_ascii_case("utf-8"),
        "unexpected charset: {charset}"
    );
    let after_q1 = &rest[q1 + 1..];
    let q2 = after_q1.find('?')?;
    let encoding = &after_q1[..q2];
    let after_q2 = &after_q1[q2 + 1..];
    let end = after_q2.find("?=")?;
    let encoded_text = &after_q2[..end];

    let decoded = if encoding.eq_ignore_ascii_case("b") {
        STANDARD
            .decode(encoded_text.as_bytes())
            .expect("valid base64 in RFC 2047 word")
    } else if encoding.eq_ignore_ascii_case("q") {
        let mut buf = Vec::new();
        let eb = encoded_text.as_bytes();
        let mut j = 0;
        while j < eb.len() {
            if eb[j] == b'_' {
                buf.push(b' ');
                j += 1;
            } else if eb[j] == b'=' && j + 2 < eb.len() {
                let hex = std::str::from_utf8(&eb[j + 1..j + 3]).unwrap();
                buf.push(u8::from_str_radix(hex, 16).unwrap());
                j += 3;
            } else {
                buf.push(eb[j]);
                j += 1;
            }
        }
        buf
    } else {
        panic!("unexpected RFC 2047 encoding: {encoding}");
    };

    let next_idx = start + 2 + q1 + 1 + q2 + 1 + end + 2;
    Some((decoded, next_idx))
}

fn decode_transfer_encoding(encoding: Option<&str>, body: &str) -> Vec<u8> {
    match encoding.map(str::to_ascii_lowercase).as_deref() {
        None | Some("7bit") | Some("8bit") => body.as_bytes().to_vec(),
        Some("base64") => {
            let compact: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
            STANDARD.decode(compact.as_bytes()).expect("valid base64")
        }
        Some("quoted-printable") => decode_quoted_printable(body.as_bytes()),
        Some(other) => panic!("unexpected Content-Transfer-Encoding: {other}"),
    }
}

fn decode_quoted_printable(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' {
            if i + 2 < bytes.len() && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                i += 3;
                continue;
            }
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
                continue;
            }
            assert!(i + 2 < bytes.len(), "truncated quoted-printable escape");
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
            out.push(u8::from_str_radix(hex, 16).unwrap());
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn extract_multipart_boundary(content_type: &str) -> String {
    let lower = content_type.to_ascii_lowercase();
    assert!(
        lower.starts_with("multipart/"),
        "expected multipart, got {content_type}"
    );
    let idx = lower.find("boundary=").expect("boundary parameter missing");
    let rest = content_type[idx + "boundary=".len()..].trim();
    if let Some(quoted) = rest.strip_prefix('"') {
        let end = quoted.find('"').expect("closing quote for boundary");
        quoted[..end].to_string()
    } else {
        rest.split(';').next().unwrap().trim().to_string()
    }
}

fn split_multipart_parts(body: &str, boundary: &str) -> Vec<ParsedMessage> {
    let delim = format!("--{boundary}");
    let end_delim = format!("--{boundary}--");
    let mut parts = Vec::new();
    let mut rest = body;

    let first_pos = rest.find(&delim).expect("opening boundary not found");
    rest = &rest[first_pos + delim.len()..];

    loop {
        if rest.starts_with("--") {
            break;
        }
        rest = rest.strip_prefix("\r\n").expect("CRLF after boundary");
        let next_delim_crlf = format!("\r\n{delim}");
        if let Some(pos) = rest.find(&next_delim_crlf) {
            let part_raw = &rest[..pos];
            parts.push(parse_headers_and_body(part_raw));
            rest = &rest[pos + next_delim_crlf.len()..];
            if rest.starts_with("--") || rest.starts_with(&end_delim) {
                break;
            }
        } else {
            panic!("closing boundary not found");
        }
    }

    parts
}

#[test]
fn email_channel_traits_and_valid_boundaries() {
    assert_channel_traits::<Email>();

    // Bare sender address, IPv4 and IPv6 hosts, TLS and StartTls.
    let mut cfg = valid_config();
    cfg.from = "nvr@example.net".to_string();
    assert!(Email::new(cfg.clone()).is_ok());

    cfg.host = "::1".to_string();
    assert!(Email::new(cfg.clone()).is_ok());

    // Exact 253-character DNS name (63 + 1 + 63 + 1 + 63 + 1 + 61 = 253).
    let host_253 = format!(
        "{}.{}.{}.{}",
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(61)
    );
    assert_eq!(host_253.len(), 253);
    cfg.host = host_253;
    assert!(Email::new(cfg.clone()).is_ok());

    // Exact 100-character display name (including multi-byte Unicode).
    let name_100 = "é".repeat(100);
    assert_eq!(name_100.chars().count(), 100);
    cfg.from = format!("{name_100} <nvr@example.net>");
    assert!(Email::new(cfg.clone()).is_ok());

    // Exact 16 recipients.
    cfg.to = (0..16).map(|i| format!("user{i}@example.net")).collect();
    assert_eq!(cfg.to.len(), 16);
    assert!(Email::new(cfg.clone()).is_ok());

    // Exact 256-byte username and password with Tls and StartTls.
    cfg.host = "smtp.example.net".to_string();
    cfg.security = EmailSecurity::Tls;
    cfg.username = Some("u".repeat(256));
    cfg.password = Some("p".repeat(256));
    assert!(Email::new(cfg.clone()).is_ok());

    cfg.security = EmailSecurity::StartTls;
    assert!(Email::new(cfg).is_ok());
}

#[test]
fn email_config_refusals() {
    // Host refusals: empty, >253, whitespace, control, non-ASCII, invalid syntax.
    for bad_host in [
        "".to_string(),
        format!(
            "{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(62)
        ), // 254 bytes
        "smtp host".to_string(),
        "smtp\thost".to_string(),
        "smtp\nhost".to_string(),
        "smtp\x00host".to_string(),
        "sm\u{00e9}tp.example.net".to_string(),
        "smtp..example.net".to_string(),
        "smtp.example.net:587".to_string(),
    ] {
        let mut cfg = valid_config();
        cfg.host = bad_host;
        assert_eq!(Email::new(cfg).unwrap_err(), ConfigError::InvalidHost);
    }

    // Port 0.
    let mut cfg = valid_config();
    cfg.port = 0;
    assert_eq!(Email::new(cfg).unwrap_err(), ConfigError::InvalidPort);

    // Credentials: only username or only password.
    let mut cfg = valid_config();
    cfg.security = EmailSecurity::Tls;
    cfg.username = Some("user".to_string());
    cfg.password = None;
    assert_eq!(
        Email::new(cfg).unwrap_err(),
        ConfigError::IncompleteCredentials
    );

    let mut cfg = valid_config();
    cfg.security = EmailSecurity::Tls;
    cfg.username = None;
    cfg.password = Some("pass".to_string());
    assert_eq!(
        Email::new(cfg).unwrap_err(),
        ConfigError::IncompleteCredentials
    );

    // Credentials with EmailSecurity::None.
    let mut cfg = valid_config();
    cfg.security = EmailSecurity::None;
    cfg.username = Some("user".to_string());
    cfg.password = Some("pass".to_string());
    assert_eq!(
        Email::new(cfg).unwrap_err(),
        ConfigError::CredentialsWithoutTls
    );

    // Username: empty, >256 bytes, control char.
    for bad_user in [
        "".to_string(),
        "u".repeat(257),
        "bad\nuser".to_string(),
        "bad\x00user".to_string(),
        "bad\x7fuser".to_string(),
    ] {
        let mut cfg = valid_config();
        cfg.security = EmailSecurity::Tls;
        cfg.username = Some(bad_user);
        cfg.password = Some("pass".to_string());
        assert_eq!(Email::new(cfg).unwrap_err(), ConfigError::InvalidUsername);
    }

    // Password: empty, >256 bytes.
    for bad_pass in ["".to_string(), "p".repeat(257)] {
        let mut cfg = valid_config();
        cfg.security = EmailSecurity::Tls;
        cfg.username = Some("user".to_string());
        cfg.password = Some(bad_pass);
        assert_eq!(Email::new(cfg).unwrap_err(), ConfigError::InvalidPassword);
    }

    // From address refusals: unparseable, control char, non-ASCII address.
    for bad_from in [
        "",
        "not-an-address",
        "Front door <not-an-address>",
        "nvr\n@example.net",
        "Front door <nvr\x07@example.net>",
        "üser@example.net",
        "nvr@exämple.net",
        "Front door <üser@example.net>",
    ] {
        let mut cfg = valid_config();
        cfg.from = bad_from.to_string();
        assert_eq!(
            Email::new(cfg).unwrap_err(),
            ConfigError::InvalidEmailAddress { field: "from" },
            "expected InvalidEmailAddress for from={bad_from:?}"
        );
    }

    // Display name refusals: >100 chars, control character.
    let name_101 = "a".repeat(101);
    for bad_from in [
        format!("{name_101} <nvr@example.net>"),
        "Front\ndoor <nvr@example.net>".to_string(),
        "\"Front\x07door\" <nvr@example.net>".to_string(),
    ] {
        let mut cfg = valid_config();
        cfg.from = bad_from.clone();
        assert_eq!(
            Email::new(cfg).unwrap_err(),
            ConfigError::InvalidDisplayName,
            "expected InvalidDisplayName for from={bad_from:?}"
        );
    }

    // Recipient count: 0 and 17.
    let mut cfg = valid_config();
    cfg.to = vec![];
    assert_eq!(Email::new(cfg).unwrap_err(), ConfigError::InvalidRecipients);

    let mut cfg = valid_config();
    cfg.to = (0..17).map(|i| format!("user{i}@example.net")).collect();
    assert_eq!(Email::new(cfg).unwrap_err(), ConfigError::InvalidRecipients);

    // Recipient address refusals: unparseable, not bare, control, non-ASCII.
    for bad_to in [
        "",
        "not-an-address",
        "Alice <alice@example.net>",
        "<alice@example.net>",
        " alice@example.net",
        "alice@example.net ",
        "alice\n@example.net",
        "älice@example.net",
        "alice@exämple.net",
    ] {
        let mut cfg = valid_config();
        cfg.to = vec![bad_to.to_string()];
        assert_eq!(
            Email::new(cfg).unwrap_err(),
            ConfigError::InvalidEmailAddress { field: "to" },
            "expected InvalidEmailAddress for to={bad_to:?}"
        );
    }

    // Duplicate recipient (case-insensitive).
    let mut cfg = valid_config();
    cfg.to = vec![
        "Alice@Example.net".to_string(),
        "alice@example.NET".to_string(),
    ];
    assert_eq!(
        Email::new(cfg).unwrap_err(),
        ConfigError::DuplicateRecipient
    );
}

#[test]
fn email_config_refuses_unreadable_or_empty_platform_roots() {
    const CHILD_ENV: &str = "SW_NOTIFY_TEST_ROOTS_CHILD";
    if let Ok(mode) = std::env::var(CHILD_ENV) {
        let _ = mode;
        let mut tls_cfg = valid_config();
        tls_cfg.security = EmailSecurity::Tls;
        assert_eq!(Email::new(tls_cfg).unwrap_err(), ConfigError::TlsRoots);

        let mut starttls_cfg = valid_config();
        starttls_cfg.security = EmailSecurity::StartTls;
        assert_eq!(Email::new(starttls_cfg).unwrap_err(), ConfigError::TlsRoots);

        // EmailSecurity::None does not require platform roots.
        assert!(Email::new(valid_config()).is_ok());
        return;
    }

    let exe = std::env::current_exe().unwrap();
    for (mode, cert_file) in [
        ("unreadable", "/nonexistent/sw-notify/no-such-ca-bundle.pem"),
        ("empty", "/dev/null"),
    ] {
        let output = std::process::Command::new(&exe)
            .args([
                "--exact",
                "email_tests::email_config_refuses_unreadable_or_empty_platform_roots",
                "--nocapture",
            ])
            .env(CHILD_ENV, mode)
            .env("SSL_CERT_FILE", cert_file)
            .env_remove("SSL_CERT_DIR")
            .output()
            .unwrap();

        assert!(
            output.status.success(),
            "child ({mode}) failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn message_headers_dates_message_id_and_priorities() {
    let mut cfg = valid_config();
    cfg.to = vec![
        "alice@example.net".to_string(),
        "bob@example.org".to_string(),
    ];
    let channel = Email::new(cfg).unwrap();

    let mut notif = sample_notification();
    notif.title = "Caméra entrée — alerte 日本語 🚪".to_string();
    let msg = channel.build_message(&notif).unwrap();

    // Envelope addresses.
    assert_eq!(
        msg.envelope().from().map(AsRef::<str>::as_ref),
        Some("nvr@example.net")
    );
    let rcpts: Vec<&str> = msg.envelope().to().iter().map(AsRef::as_ref).collect();
    assert_eq!(rcpts, vec!["alice@example.net", "bob@example.org"]);

    let raw = String::from_utf8(msg.formatted()).unwrap();
    let parsed = parse_headers_and_body(&raw);

    assert_eq!(
        parsed.headers.get("from").map(String::as_str),
        Some("\"Front door\" <nvr@example.net>")
    );
    assert_eq!(
        parsed.headers.get("to").map(String::as_str),
        Some("alice@example.net, bob@example.org")
    );
    assert_eq!(
        decode_rfc2047(parsed.headers.get("subject").unwrap()),
        notif.title
    );
    assert_eq!(
        parsed.headers.get("date").map(String::as_str),
        Some("Tue, 14 Nov 2023 22:13:20 +0000")
    );
    // SHA-256("evt-door-42") = df38d40fb4dd73b1cc2a52915fe78fcec811eb1992aee05dc1783033f029c36a
    assert_eq!(
        parsed.headers.get("message-id").map(String::as_str),
        Some("<df38d40fb4dd73b1cc2a52915fe78fce@example.net>")
    );
    assert_eq!(
        parsed.headers.get("auto-submitted").map(String::as_str),
        Some("auto-generated")
    );
    assert_eq!(
        parsed.headers.get("x-priority").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        parsed.headers.get("importance").map(String::as_str),
        Some("high")
    );
    assert!(!parsed.headers.contains_key("user-agent"));
    assert!(!parsed.headers.contains_key("x-mailer"));
    // Tags and event must not be sent.
    assert!(!raw.contains("front_door"));
    assert!(!raw.contains("\"camera\""));

    // Repeat of same id produces equal Message-ID; different id differs; second time_us changes Date.
    let msg_repeat = channel.build_message(&notif).unwrap();
    let parsed_repeat = parse_headers_and_body(&String::from_utf8(msg_repeat.formatted()).unwrap());
    assert_eq!(
        parsed_repeat.headers.get("message-id"),
        parsed.headers.get("message-id")
    );

    let mut other = notif.clone();
    other.id = "evt-door-43".to_string();
    other.time_us = 1_765_000_000_500_000;
    other.priority = Priority::Low;
    let parsed_low = parse_headers_and_body(
        &String::from_utf8(channel.build_message(&other).unwrap().formatted()).unwrap(),
    );
    assert_ne!(
        parsed_low.headers.get("message-id"),
        parsed.headers.get("message-id")
    );
    assert_eq!(
        parsed_low.headers.get("date").map(String::as_str),
        Some("Sat, 06 Dec 2025 05:46:40 +0000")
    );
    assert_eq!(
        parsed_low.headers.get("x-priority").map(String::as_str),
        Some("5")
    );
    assert_eq!(
        parsed_low.headers.get("importance").map(String::as_str),
        Some("low")
    );

    let mut normal = notif;
    normal.priority = Priority::Normal;
    let parsed_normal = parse_headers_and_body(
        &String::from_utf8(channel.build_message(&normal).unwrap().formatted()).unwrap(),
    );
    assert!(!parsed_normal.headers.contains_key("x-priority"));
    assert!(!parsed_normal.headers.contains_key("importance"));
}

#[test]
fn message_text_combinations_and_long_non_ascii_body() {
    let channel = Email::new(valid_config()).unwrap();

    let cases = [
        (
            "Hello body",
            Some("https://nvr.example.invalid/e/1"),
            "Hello body\r\n\r\nhttps://nvr.example.invalid/e/1",
        ),
        ("Only body", None, "Only body"),
        (
            "",
            Some("https://nvr.example.invalid/e/2"),
            "https://nvr.example.invalid/e/2",
        ),
        ("", None, ""),
    ];

    for (body, link, expected) in cases {
        let mut notif = sample_notification();
        notif.body = body.to_string();
        notif.link = link.map(|s| Url::parse(s).unwrap());
        let raw = String::from_utf8(channel.build_message(&notif).unwrap().formatted()).unwrap();
        let parsed = parse_headers_and_body(&raw);
        assert_eq!(
            parsed.headers.get("content-type").map(String::as_str),
            Some("text/plain; charset=utf-8")
        );
        let decoded = decode_transfer_encoding(
            parsed
                .headers
                .get("content-transfer-encoding")
                .map(String::as_str),
            &parsed.body,
        );
        assert_eq!(String::from_utf8(decoded).unwrap(), expected);
    }

    // 2,000-character body with non-ASCII characters and long unbroken lines.
    let long_body: String = "Caméra=entrée—日本語—1234567890"
        .chars()
        .cycle()
        .take(2000)
        .collect();
    assert_eq!(long_body.chars().count(), 2000);
    let mut notif = sample_notification();
    notif.body = long_body.clone();
    notif.link = None;
    let raw = String::from_utf8(channel.build_message(&notif).unwrap().formatted()).unwrap();
    let parsed = parse_headers_and_body(&raw);
    let decoded = decode_transfer_encoding(
        parsed
            .headers
            .get("content-transfer-encoding")
            .map(String::as_str),
        &parsed.body,
    );
    assert_eq!(String::from_utf8(decoded).unwrap(), long_body);
}

#[test]
fn message_picture_attachment_and_size_limit() {
    let channel = Email::new(valid_config()).unwrap();

    for (media_type, expected_ct, expected_name, payload) in [
        (
            ImageType::Jpeg,
            "image/jpeg",
            "snapshot.jpg",
            vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0xFF, 0xD9],
        ),
        (
            ImageType::Png,
            "image/png",
            "snapshot.png",
            vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x01],
        ),
    ] {
        let mut notif = sample_notification();
        notif.image = Some(Image {
            bytes: Bytes::from(payload.clone()),
            media_type,
            width: 640,
            height: 480,
        });

        let raw = String::from_utf8(channel.build_message(&notif).unwrap().formatted()).unwrap();
        let parsed = parse_headers_and_body(&raw);
        let boundary = extract_multipart_boundary(parsed.headers.get("content-type").unwrap());
        let parts = split_multipart_parts(&parsed.body, &boundary);
        assert_eq!(parts.len(), 2);

        // First part: text/plain.
        assert_eq!(
            parts[0].headers.get("content-type").map(String::as_str),
            Some("text/plain; charset=utf-8")
        );
        let text_bytes = decode_transfer_encoding(
            parts[0]
                .headers
                .get("content-transfer-encoding")
                .map(String::as_str),
            &parts[0].body,
        );
        assert_eq!(
            String::from_utf8(text_bytes).unwrap(),
            "Detected a person walking up the driveway.\r\n\r\nhttps://nvr.example.invalid/events/evt-door-42"
        );

        // Second part: base64 attachment with expected media type and filename.
        assert_eq!(
            parts[1].headers.get("content-type").map(String::as_str),
            Some(expected_ct)
        );
        assert_eq!(
            parts[1]
                .headers
                .get("content-transfer-encoding")
                .map(String::as_str),
            Some("base64")
        );
        assert_eq!(
            parts[1]
                .headers
                .get("content-disposition")
                .map(String::as_str),
            Some(format!("attachment; filename=\"{expected_name}\"").as_str())
        );
        let attachment_bytes = decode_transfer_encoding(Some("base64"), &parts[1].body);
        assert_eq!(attachment_bytes, payload);
    }

    // 10 MiB + 1 byte is TooLarge.
    let mut oversized = sample_notification();
    oversized.image = Some(Image {
        bytes: Bytes::from(vec![0u8; 10 * 1024 * 1024 + 1]),
        media_type: ImageType::Jpeg,
        width: 1920,
        height: 1080,
    });
    assert_eq!(
        channel.build_message(&oversized).unwrap_err(),
        SendError::Permanent {
            reason: Reason::TooLarge
        }
    );
}

// ---------------------------------------------------------------------------
// Scriptable loopback SMTP test server
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum GreetingMode {
    Line(String),
    CloseOnAccept,
    Hang,
    Raw(String),
}

#[derive(Clone)]
enum ServerTlsMode {
    Plain,
    Implicit(TlsAcceptor),
    StartTls(TlsAcceptor),
}

#[derive(Clone)]
struct SmtpScript {
    greeting: GreetingMode,
    capabilities: Vec<String>,
    post_tls_capabilities: Option<Vec<String>>,
    tls_mode: ServerTlsMode,
    auth_reply: String,
    mail_from_reply: String,
    rcpt_to_replies: Vec<String>,
    data_reply: String,
    end_data_reply: String,
    starttls_reply: String,
}

impl Default for SmtpScript {
    fn default() -> Self {
        Self {
            greeting: GreetingMode::Line("220 loopback.test ESMTP".to_string()),
            capabilities: Vec::new(),
            post_tls_capabilities: None,
            tls_mode: ServerTlsMode::Plain,
            auth_reply: "235 2.7.0 Authentication successful".to_string(),
            mail_from_reply: "250 2.1.0 OK".to_string(),
            rcpt_to_replies: Vec::new(),
            data_reply: "354 End data with <CR><LF>.<CR><LF>".to_string(),
            end_data_reply: "250 2.0.0 Queued".to_string(),
            starttls_reply: "220 2.0.0 Ready to start TLS".to_string(),
        }
    }
}

#[derive(Default, Debug, Clone)]
struct RecordedSmtp {
    connections: usize,
    commands: Vec<String>,
    commands_before_tls: Vec<String>,
    ehlo_args: Vec<String>,
    mail_from: Vec<String>,
    rcpt_to: Vec<String>,
    auth_plain: Vec<(String, String)>,
    auth_login: Vec<(String, String)>,
    messages: Vec<String>,
}

fn generate_loopback_cert() -> (TlsAcceptor, Vec<u8>) {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
    let cert_der = cert.der().to_vec();
    let key_der = PrivateKeyDer::try_from(signing_key.serialize_der()).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let server_config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key_der)
        .unwrap();
    (TlsAcceptor::from(Arc::new(server_config)), cert_der)
}

async fn spawn_smtp_server(script: SmtpScript) -> (SocketAddr, Arc<Mutex<RecordedSmtp>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded = Arc::new(Mutex::new(RecordedSmtp::default()));
    let rec_clone = Arc::clone(&recorded);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            rec_clone.lock().unwrap().connections += 1;
            let script = script.clone();
            let rec = Arc::clone(&rec_clone);
            tokio::spawn(async move {
                handle_smtp_connection(stream, script, rec).await;
            });
        }
    });

    (addr, recorded)
}

async fn handle_smtp_connection(
    stream: tokio::net::TcpStream,
    script: SmtpScript,
    rec: Arc<Mutex<RecordedSmtp>>,
) {
    if matches!(script.greeting, GreetingMode::CloseOnAccept) {
        drop(stream);
        return;
    }

    match script.tls_mode.clone() {
        ServerTlsMode::Implicit(acceptor) => {
            let Ok(tls_stream) = acceptor.accept(stream).await else {
                return;
            };
            run_smtp_session(tls_stream, &script, &rec, true, false).await;
        }
        ServerTlsMode::Plain => {
            run_smtp_session(stream, &script, &rec, false, false).await;
        }
        ServerTlsMode::StartTls(acceptor) => {
            let upgraded = run_smtp_session_starttls(stream, &script, &rec).await;
            if let Some(plain_stream) = upgraded
                && let Ok(tls_stream) = acceptor.accept(plain_stream).await
            {
                run_smtp_session(tls_stream, &script, &rec, true, true).await;
            }
        }
    }
}

async fn run_smtp_session_starttls(
    stream: tokio::net::TcpStream,
    script: &SmtpScript,
    rec: &Arc<Mutex<RecordedSmtp>>,
) -> Option<tokio::net::TcpStream> {
    let mut reader = BufReader::new(stream);
    if !send_greeting(reader.get_mut(), &script.greeting).await {
        return None;
    }

    let mut line = String::new();
    loop {
        line.clear();
        let Ok(n) = reader.read_line(&mut line).await else {
            return None;
        };
        if n == 0 {
            return None;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
        {
            let mut guard = rec.lock().unwrap();
            guard.commands.push(trimmed.clone());
            guard.commands_before_tls.push(trimmed.clone());
        }

        let upper = trimmed.to_ascii_uppercase();
        if upper.starts_with("EHLO ") || upper == "EHLO" {
            let arg = trimmed.get(5..).unwrap_or("").to_string();
            rec.lock().unwrap().ehlo_args.push(arg);
            if !write_ehlo_response(reader.get_mut(), &script.capabilities).await {
                return None;
            }
        } else if upper == "STARTTLS" {
            let reply = format!("{}\r\n", script.starttls_reply);
            if reader.get_mut().write_all(reply.as_bytes()).await.is_err() {
                return None;
            }
            let _ = reader.get_mut().flush().await;
            if script.starttls_reply.starts_with("220") {
                return Some(reader.into_inner());
            }
        } else if upper == "QUIT" {
            let _ = reader.get_mut().write_all(b"221 Bye\r\n").await;
            let _ = reader.get_mut().flush().await;
            return None;
        } else {
            let _ = reader
                .get_mut()
                .write_all(b"530 Must issue STARTTLS first\r\n")
                .await;
            let _ = reader.get_mut().flush().await;
        }
    }
}

async fn run_smtp_session<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    script: &SmtpScript,
    rec: &Arc<Mutex<RecordedSmtp>>,
    is_tls: bool,
    skip_greeting: bool,
) {
    let mut reader = BufReader::new(stream);
    if !skip_greeting && !send_greeting(reader.get_mut(), &script.greeting).await {
        return;
    }

    let caps = if is_tls {
        script
            .post_tls_capabilities
            .as_deref()
            .unwrap_or(&script.capabilities)
    } else {
        &script.capabilities
    };

    let mut rcpt_index = 0usize;
    let mut line = String::new();

    loop {
        line.clear();
        let Ok(n) = reader.read_line(&mut line).await else {
            return;
        };
        if n == 0 {
            return;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
        rec.lock().unwrap().commands.push(trimmed.clone());

        let upper = trimmed.to_ascii_uppercase();
        if upper.starts_with("EHLO ") || upper == "EHLO" {
            let arg = trimmed.get(5..).unwrap_or("").to_string();
            rec.lock().unwrap().ehlo_args.push(arg);
            if !write_ehlo_response(reader.get_mut(), caps).await {
                return;
            }
        } else if upper.starts_with("AUTH PLAIN ") {
            let b64 = trimmed[11..].trim();
            if let Ok(decoded) = STANDARD.decode(b64.as_bytes()) {
                let parts: Vec<&[u8]> = decoded.split(|&b| b == 0).collect();
                if parts.len() == 3 {
                    let user = String::from_utf8_lossy(parts[1]).into_owned();
                    let pass = String::from_utf8_lossy(parts[2]).into_owned();
                    rec.lock().unwrap().auth_plain.push((user, pass));
                }
            }
            if !write_line(reader.get_mut(), &script.auth_reply).await {
                return;
            }
        } else if upper == "AUTH LOGIN" {
            // "Username:" in base64 = VXNlcm5hbWU6
            if !write_line(reader.get_mut(), "334 VXNlcm5hbWU6").await {
                return;
            }
            let mut user_line = String::new();
            if reader.read_line(&mut user_line).await.unwrap_or(0) == 0 {
                return;
            }
            let user_b64 = user_line.trim();
            let user = STANDARD
                .decode(user_b64.as_bytes())
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();

            // "Password:" in base64 = UGFzc3dvcmQ6
            if !write_line(reader.get_mut(), "334 UGFzc3dvcmQ6").await {
                return;
            }
            let mut pass_line = String::new();
            if reader.read_line(&mut pass_line).await.unwrap_or(0) == 0 {
                return;
            }
            let pass_b64 = pass_line.trim();
            let pass = STANDARD
                .decode(pass_b64.as_bytes())
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();

            rec.lock().unwrap().auth_login.push((user, pass));
            if !write_line(reader.get_mut(), &script.auth_reply).await {
                return;
            }
        } else if upper.starts_with("MAIL FROM:") {
            let addr = trimmed[10..].trim().to_string();
            rec.lock().unwrap().mail_from.push(addr);
            if !write_line(reader.get_mut(), &script.mail_from_reply).await {
                return;
            }
        } else if upper.starts_with("RCPT TO:") {
            let addr = trimmed[8..].trim().to_string();
            rec.lock().unwrap().rcpt_to.push(addr);
            let reply = script
                .rcpt_to_replies
                .get(rcpt_index)
                .map(String::as_str)
                .unwrap_or("250 2.1.5 OK");
            rcpt_index += 1;
            if !write_line(reader.get_mut(), reply).await {
                return;
            }
        } else if upper == "DATA" {
            if !write_line(reader.get_mut(), &script.data_reply).await {
                return;
            }
            if !script.data_reply.starts_with("354") {
                continue;
            }
            let mut raw = String::new();
            let mut data_line = String::new();
            loop {
                data_line.clear();
                let Ok(n) = reader.read_line(&mut data_line).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                if data_line == ".\r\n" {
                    break;
                }
                // RFC 5321 section 4.5.2 dot-unstuffing.
                if let Some(unstuffed) = data_line.strip_prefix("..") {
                    raw.push('.');
                    raw.push_str(unstuffed);
                } else {
                    raw.push_str(&data_line);
                }
            }
            // RFC 5321 section 4.1.1.4: lines before `.\r\n` are the message as received.
            rec.lock().unwrap().messages.push(raw);
            if !write_line(reader.get_mut(), &script.end_data_reply).await {
                return;
            }
        } else if upper == "QUIT" {
            let _ = write_line(reader.get_mut(), "221 Bye").await;
            return;
        } else if !write_line(reader.get_mut(), "500 Unrecognized command").await {
            return;
        }
    }
}

async fn send_greeting<W: AsyncWrite + Unpin>(writer: &mut W, mode: &GreetingMode) -> bool {
    match mode {
        GreetingMode::Line(line) => write_line(writer, line).await,
        GreetingMode::CloseOnAccept => false,
        GreetingMode::Hang => {
            tokio::time::sleep(Duration::from_secs(30)).await;
            false
        }
        GreetingMode::Raw(raw) => {
            if writer.write_all(raw.as_bytes()).await.is_err() {
                return false;
            }
            writer.flush().await.is_ok()
        }
    }
}

async fn write_ehlo_response<W: AsyncWrite + Unpin>(writer: &mut W, caps: &[String]) -> bool {
    if caps.is_empty() {
        return write_line(writer, "250 loopback.test").await;
    }
    if !write_line(writer, "250-loopback.test").await {
        return false;
    }
    for (idx, cap) in caps.iter().enumerate() {
        let sep = if idx + 1 == caps.len() { ' ' } else { '-' };
        let line = format!("250{sep}{cap}");
        if !write_line(writer, &line).await {
            return false;
        }
    }
    true
}

async fn write_line<W: AsyncWrite + Unpin>(writer: &mut W, line: &str) -> bool {
    let data = format!("{line}\r\n");
    if writer.write_all(data.as_bytes()).await.is_err() {
        return false;
    }
    writer.flush().await.is_ok()
}

// ---------------------------------------------------------------------------
// Group 1: Envelope and headers (over loopback SMTP)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wire_envelope_headers_dates_message_id_and_priorities() {
    let (addr, rec) = spawn_smtp_server(SmtpScript::default()).await;

    let mut cfg = valid_config();
    cfg.port = addr.port();
    cfg.to = vec![
        "alice@example.net".to_string(),
        "bob@example.org".to_string(),
    ];
    let channel = Email::new(cfg).unwrap();

    let mut notif = sample_notification();
    notif.title = "Caméra entrée — alerte 日本語 🚪".to_string();
    assert_eq!(channel.send(&notif).await, Ok(Delivered { status: 250 }));

    // Send a second time with the same id, then with a different id + time_us + Low, then Normal.
    assert_eq!(channel.send(&notif).await, Ok(Delivered { status: 250 }));

    let mut notif_low = notif.clone();
    notif_low.id = "evt-door-99".to_string();
    notif_low.time_us = 1_765_000_000_500_000;
    notif_low.priority = Priority::Low;
    assert_eq!(
        channel.send(&notif_low).await,
        Ok(Delivered { status: 250 })
    );

    let mut notif_normal = notif.clone();
    notif_normal.priority = Priority::Normal;
    assert_eq!(
        channel.send(&notif_normal).await,
        Ok(Delivered { status: 250 })
    );

    let snap = rec.lock().unwrap().clone();
    assert_eq!(snap.connections, 4);
    assert_eq!(snap.mail_from[0], "<nvr@example.net>");
    assert_eq!(
        &snap.rcpt_to[0..2],
        &["<alice@example.net>", "<bob@example.org>"]
    );

    let m0 = parse_headers_and_body(&snap.messages[0]);
    let m1 = parse_headers_and_body(&snap.messages[1]);
    let m2 = parse_headers_and_body(&snap.messages[2]);
    let m3 = parse_headers_and_body(&snap.messages[3]);

    assert_eq!(
        m0.headers.get("from").map(String::as_str),
        Some("\"Front door\" <nvr@example.net>")
    );
    assert_eq!(
        m0.headers.get("to").map(String::as_str),
        Some("alice@example.net, bob@example.org")
    );
    assert_eq!(
        decode_rfc2047(m0.headers.get("subject").unwrap()),
        notif.title
    );
    assert_eq!(
        m0.headers.get("date").map(String::as_str),
        Some("Tue, 14 Nov 2023 22:13:20 +0000")
    );
    assert_eq!(
        m2.headers.get("date").map(String::as_str),
        Some("Sat, 06 Dec 2025 05:46:40 +0000")
    );
    assert_eq!(
        m0.headers.get("message-id").map(String::as_str),
        Some("<df38d40fb4dd73b1cc2a52915fe78fce@example.net>")
    );
    assert_eq!(m0.headers.get("message-id"), m1.headers.get("message-id"));
    assert_ne!(m0.headers.get("message-id"), m2.headers.get("message-id"));
    assert_eq!(
        m0.headers.get("auto-submitted").map(String::as_str),
        Some("auto-generated")
    );
    assert_eq!(m0.headers.get("x-priority").map(String::as_str), Some("1"));
    assert_eq!(
        m0.headers.get("importance").map(String::as_str),
        Some("high")
    );
    assert_eq!(m2.headers.get("x-priority").map(String::as_str), Some("5"));
    assert_eq!(
        m2.headers.get("importance").map(String::as_str),
        Some("low")
    );
    assert!(!m3.headers.contains_key("x-priority"));
    assert!(!m3.headers.contains_key("importance"));
    assert!(!m0.headers.contains_key("user-agent"));
    assert!(!m0.headers.contains_key("x-mailer"));
    assert!(!snap.messages[0].contains("front_door"));
    assert!(!snap.messages[0].contains("\"camera\""));
}

// ---------------------------------------------------------------------------
// Group 2: Text combinations and 2,000-char non-ASCII long lines (over wire)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wire_text_combinations_and_long_non_ascii_body() {
    let (addr, rec) = spawn_smtp_server(SmtpScript::default()).await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    let channel = Email::new(cfg).unwrap();

    let long_body: String = "Caméra=entrée—日本語—1234567890"
        .chars()
        .cycle()
        .take(2000)
        .collect();
    assert_eq!(long_body.chars().count(), 2000);

    let cases = [
        (
            "Body text",
            Some("https://nvr.example.invalid/e/1"),
            "Body text\r\n\r\nhttps://nvr.example.invalid/e/1",
        ),
        ("Body only", None, "Body only"),
        (
            "",
            Some("https://nvr.example.invalid/e/2"),
            "https://nvr.example.invalid/e/2",
        ),
        ("", None, ""),
        (long_body.as_str(), None, long_body.as_str()),
    ];

    for (idx, (body, link, expected)) in cases.iter().enumerate() {
        let mut notif = sample_notification();
        notif.body = (*body).to_string();
        notif.link = link.map(|s| Url::parse(s).unwrap());
        assert_eq!(channel.send(&notif).await, Ok(Delivered { status: 250 }));

        let msg_raw = rec.lock().unwrap().messages[idx].clone();
        let parsed = parse_headers_and_body(&msg_raw);
        assert_eq!(
            parsed.headers.get("content-type").map(String::as_str),
            Some("text/plain; charset=utf-8")
        );
        let cte = parsed
            .headers
            .get("content-transfer-encoding")
            .map(String::as_str);
        let decoded = decode_transfer_encoding(cte, &parsed.body);
        let decoded_str = String::from_utf8(decoded).unwrap();
        let expected_wire = if expected.is_empty() || cte == Some("base64") {
            (*expected).to_string()
        } else {
            format!("{expected}\r\n")
        };
        assert_eq!(decoded_str, expected_wire);
    }
}

// ---------------------------------------------------------------------------
// Group 3: Picture attachment and 10 MiB + 1 TooLarge with zero connections
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wire_picture_attachments_and_too_large_makes_no_connection() {
    let (addr, rec) = spawn_smtp_server(SmtpScript::default()).await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    let channel = Email::new(cfg).unwrap();

    // First verify 10 MiB + 1 byte makes zero connections.
    let mut oversized = sample_notification();
    oversized.image = Some(Image {
        bytes: Bytes::from(vec![0xAB; 10 * 1024 * 1024 + 1]),
        media_type: ImageType::Jpeg,
        width: 1920,
        height: 1080,
    });
    assert_eq!(
        channel.send(&oversized).await,
        Err(SendError::Permanent {
            reason: Reason::TooLarge
        })
    );
    assert_eq!(rec.lock().unwrap().connections, 0);

    // JPEG and PNG attachments arrive in multipart/mixed with text first.
    let jpeg_bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0xFF, 0xD9];
    let png_bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x01];

    for (idx, (media_type, expected_ct, expected_name, payload)) in [
        (ImageType::Jpeg, "image/jpeg", "snapshot.jpg", jpeg_bytes),
        (ImageType::Png, "image/png", "snapshot.png", png_bytes),
    ]
    .into_iter()
    .enumerate()
    {
        let mut notif = sample_notification();
        notif.image = Some(Image {
            bytes: Bytes::from(payload.clone()),
            media_type,
            width: 640,
            height: 480,
        });
        assert_eq!(channel.send(&notif).await, Ok(Delivered { status: 250 }));

        let msg_raw = rec.lock().unwrap().messages[idx].clone();
        let parsed = parse_headers_and_body(&msg_raw);
        let boundary = extract_multipart_boundary(parsed.headers.get("content-type").unwrap());
        let parts = split_multipart_parts(&parsed.body, &boundary);
        assert_eq!(parts.len(), 2);
        assert_eq!(
            parts[0].headers.get("content-type").map(String::as_str),
            Some("text/plain; charset=utf-8")
        );
        assert_eq!(
            parts[1].headers.get("content-type").map(String::as_str),
            Some(expected_ct)
        );
        assert_eq!(
            parts[1]
                .headers
                .get("content-transfer-encoding")
                .map(String::as_str),
            Some("base64")
        );
        assert_eq!(
            parts[1]
                .headers
                .get("content-disposition")
                .map(String::as_str),
            Some(format!("attachment; filename=\"{expected_name}\"").as_str())
        );
        let decoded = decode_transfer_encoding(Some("base64"), &parts[1].body);
        assert_eq!(decoded, payload);
    }
}

// ---------------------------------------------------------------------------
// Group 4: EHLO domain equals domain of `from`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wire_ehlo_argument_matches_from_domain() {
    let (addr, rec) = spawn_smtp_server(SmtpScript::default()).await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    cfg.from = "Driveway <alerts@cameras.example.org>".to_string();
    let channel = Email::new(cfg).unwrap();

    assert_eq!(
        channel.send(&sample_notification()).await,
        Ok(Delivered { status: 250 })
    );
    assert_eq!(
        rec.lock().unwrap().ehlo_args,
        vec!["cameras.example.org".to_string()]
    );
}

// ---------------------------------------------------------------------------
// Group 5: Outcomes
// ---------------------------------------------------------------------------

#[tokio::test]
async fn outcomes_smtp_replies_auth_and_transport_failures() {
    // 1. Accepted with 250.
    let (addr, _) = spawn_smtp_server(SmtpScript::default()).await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    let ch = Email::new(cfg).unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Ok(Delivered { status: 250 })
    );

    // 2. 421 greeting -> Retryable { Status(421) }.
    let (addr, _) = spawn_smtp_server(SmtpScript {
        greeting: GreetingMode::Line("421 Service not available".to_string()),
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    let ch = Email::new(cfg).unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Err(SendError::Retryable {
            reason: Reason::Status(421),
            retry_after: None
        })
    );

    // 3. 451 to MAIL FROM -> Retryable { Status(451) }.
    let (addr, _) = spawn_smtp_server(SmtpScript {
        mail_from_reply: "451 Requested action aborted".to_string(),
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    let ch = Email::new(cfg).unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Err(SendError::Retryable {
            reason: Reason::Status(451),
            retry_after: None
        })
    );

    // 4. 550 to second of two recipients -> Permanent { Status(550) } and no DATA received.
    let (addr, rec) = spawn_smtp_server(SmtpScript {
        rcpt_to_replies: vec![
            "250 2.1.5 First OK".to_string(),
            "550 5.1.1 Unknown user".to_string(),
        ],
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    cfg.to = vec![
        "alice@example.net".to_string(),
        "bob@example.net".to_string(),
    ];
    let ch = Email::new(cfg).unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Err(SendError::Permanent {
            reason: Reason::Status(550)
        })
    );
    let snap = rec.lock().unwrap().clone();
    assert_eq!(snap.rcpt_to.len(), 2);
    assert!(
        !snap.commands.iter().any(|c| c.eq_ignore_ascii_case("DATA")),
        "DATA must not be sent after RCPT TO refusal: {:?}",
        snap.commands
    );
    assert!(snap.messages.is_empty());

    // 5. 552 at the end of the message -> Permanent { Status(552) }.
    let (addr, _) = spawn_smtp_server(SmtpScript {
        end_data_reply: "552 5.3.4 Message size exceeds fixed limit".to_string(),
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    let ch = Email::new(cfg).unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Err(SendError::Permanent {
            reason: Reason::Status(552)
        })
    );

    // 6. 535 to AUTH -> Permanent { Auth }.
    let (acceptor, cert_der) = generate_loopback_cert();
    let (addr, _) = spawn_smtp_server(SmtpScript {
        capabilities: vec!["AUTH PLAIN LOGIN".to_string()],
        tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
        auth_reply: "535 5.7.8 Authentication credentials invalid".to_string(),
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    cfg.security = EmailSecurity::Tls;
    cfg.username = Some("nvr-user".to_string());
    cfg.password = Some("wrong-pass".to_string());
    let ch = Email::new_with_options(
        cfg,
        Duration::from_secs(2),
        Duration::from_secs(5),
        vec![cert_der.clone()],
    )
    .unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Err(SendError::Permanent {
            reason: Reason::Auth
        })
    );

    // 7. Credentials configured and no AUTH offered -> Permanent { Auth }.
    let (addr, _) = spawn_smtp_server(SmtpScript {
        capabilities: vec!["8BITMIME".to_string()],
        tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    cfg.security = EmailSecurity::Tls;
    cfg.username = Some("nvr-user".to_string());
    cfg.password = Some("nvr-pass".to_string());
    let ch = Email::new_with_options(
        cfg,
        Duration::from_secs(2),
        Duration::from_secs(5),
        vec![cert_der.clone()],
    )
    .unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Err(SendError::Permanent {
            reason: Reason::Auth
        })
    );

    // 8. Only LOGIN offered and the password arrives -> Delivered { 250 }.
    let (addr, rec) = spawn_smtp_server(SmtpScript {
        capabilities: vec!["AUTH LOGIN".to_string()],
        tls_mode: ServerTlsMode::Implicit(acceptor),
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    cfg.security = EmailSecurity::Tls;
    cfg.username = Some("login-user".to_string());
    cfg.password = Some("login-secret-pw".to_string());
    let ch = Email::new_with_options(
        cfg,
        Duration::from_secs(2),
        Duration::from_secs(5),
        vec![cert_der],
    )
    .unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Ok(Delivered { status: 250 })
    );
    assert_eq!(
        rec.lock().unwrap().auth_login,
        vec![("login-user".to_string(), "login-secret-pw".to_string())]
    );

    // 9. Server that never greets -> Retryable { Timeout }.
    let (addr, _) = spawn_smtp_server(SmtpScript {
        greeting: GreetingMode::Hang,
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    let ch = Email::new_with_options(
        cfg,
        Duration::from_millis(200),
        Duration::from_millis(200),
        Vec::new(),
    )
    .unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Err(SendError::Retryable {
            reason: Reason::Timeout,
            retry_after: None
        })
    );

    // 10. Server that closes on accept -> Retryable { Protocol }.
    let (addr, _) = spawn_smtp_server(SmtpScript {
        greeting: GreetingMode::CloseOnAccept,
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    let ch = Email::new(cfg).unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Err(SendError::Retryable {
            reason: Reason::Protocol,
            retry_after: None
        })
    );

    // 11. Server that greets with garbage -> Permanent { Protocol }.
    let (addr, _) = spawn_smtp_server(SmtpScript {
        greeting: GreetingMode::Raw("THIS IS NOT SMTP\r\n".to_string()),
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    let ch = Email::new(cfg).unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Err(SendError::Permanent {
            reason: Reason::Protocol
        })
    );

    // 12. Closed port -> Retryable { Connect }.
    let tmp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = tmp_listener.local_addr().unwrap().port();
    drop(tmp_listener);
    let mut cfg = valid_config();
    cfg.port = closed_port;
    let ch = Email::new(cfg).unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Err(SendError::Retryable {
            reason: Reason::Connect,
            retry_after: None
        })
    );
}

// ---------------------------------------------------------------------------
// Group 6: TLS and STARTTLS
// ---------------------------------------------------------------------------

#[tokio::test]
async fn tls_implicit_starttls_downgrade_untrusted_and_close_on_accept() {
    let (acceptor, cert_der) = generate_loopback_cert();

    // 1. Implicit TLS: delivered and authenticated.
    let (addr, rec) = spawn_smtp_server(SmtpScript {
        capabilities: vec!["AUTH PLAIN LOGIN".to_string()],
        tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    cfg.security = EmailSecurity::Tls;
    cfg.username = Some("tls-user".to_string());
    cfg.password = Some("tls-pass".to_string());
    let ch = Email::new_with_options(
        cfg,
        Duration::from_secs(2),
        Duration::from_secs(5),
        vec![cert_der.clone()],
    )
    .unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Ok(Delivered { status: 250 })
    );
    let snap = rec.lock().unwrap().clone();
    assert_eq!(
        snap.auth_plain,
        vec![("tls-user".to_string(), "tls-pass".to_string())]
    );
    assert_eq!(snap.messages.len(), 1);

    // 2. STARTTLS: delivered, authenticated, and nothing sensitive sent before upgrade.
    let (addr, rec) = spawn_smtp_server(SmtpScript {
        capabilities: vec!["STARTTLS".to_string()],
        post_tls_capabilities: Some(vec!["AUTH PLAIN".to_string()]),
        tls_mode: ServerTlsMode::StartTls(acceptor.clone()),
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    cfg.security = EmailSecurity::StartTls;
    cfg.username = Some("starttls-user".to_string());
    cfg.password = Some("starttls-pass".to_string());
    let ch = Email::new_with_options(
        cfg,
        Duration::from_secs(2),
        Duration::from_secs(5),
        vec![cert_der.clone()],
    )
    .unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Ok(Delivered { status: 250 })
    );
    let snap = rec.lock().unwrap().clone();
    assert_eq!(
        snap.auth_plain,
        vec![("starttls-user".to_string(), "starttls-pass".to_string())]
    );
    assert_eq!(snap.messages.len(), 1);
    assert!(
        snap.commands_before_tls.iter().all(|cmd| {
            let up = cmd.to_ascii_uppercase();
            !up.starts_with("AUTH")
                && !up.starts_with("MAIL")
                && !up.starts_with("RCPT")
                && up != "DATA"
        }),
        "sensitive command sent before STARTTLS upgrade: {:?}",
        snap.commands_before_tls
    );
    assert!(
        snap.commands_before_tls
            .iter()
            .any(|c| c.eq_ignore_ascii_case("STARTTLS"))
    );

    // 3. STARTTLS to a server that does not offer it -> Permanent { Tls } and nothing after EHLO except QUIT or close.
    let (addr, rec) = spawn_smtp_server(SmtpScript {
        capabilities: vec!["AUTH PLAIN".to_string()],
        tls_mode: ServerTlsMode::Plain,
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    cfg.security = EmailSecurity::StartTls;
    cfg.username = Some("no-downgrade-user".to_string());
    cfg.password = Some("no-downgrade-pass".to_string());
    let ch = Email::new_with_options(
        cfg,
        Duration::from_secs(2),
        Duration::from_secs(5),
        vec![cert_der],
    )
    .unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Err(SendError::Permanent {
            reason: Reason::Tls
        })
    );
    let snap = rec.lock().unwrap().clone();
    assert!(snap.auth_plain.is_empty());
    assert!(snap.mail_from.is_empty());
    assert!(snap.rcpt_to.is_empty());
    assert!(snap.messages.is_empty());
    assert!(
        snap.commands.iter().all(|cmd| {
            let up = cmd.to_ascii_uppercase();
            up.starts_with("EHLO ") || up == "QUIT"
        }),
        "unexpected commands when STARTTLS not offered: {:?}",
        snap.commands
    );

    // 4. Without the extra root -> Permanent { Tls } (for both Tls and StartTls).
    let (addr, _) = spawn_smtp_server(SmtpScript {
        capabilities: vec!["AUTH PLAIN".to_string()],
        tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    cfg.security = EmailSecurity::Tls;
    let ch = Email::new(cfg).unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Err(SendError::Permanent {
            reason: Reason::Tls
        })
    );

    let (addr, _) = spawn_smtp_server(SmtpScript {
        capabilities: vec!["STARTTLS".to_string()],
        tls_mode: ServerTlsMode::StartTls(acceptor),
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    cfg.security = EmailSecurity::StartTls;
    let ch = Email::new(cfg).unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Err(SendError::Permanent {
            reason: Reason::Tls
        })
    );

    // 5. Listener that closes on accept, with Tls -> Retryable { Connect }.
    let (addr, _) = spawn_smtp_server(SmtpScript {
        greeting: GreetingMode::CloseOnAccept,
        ..Default::default()
    })
    .await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    cfg.security = EmailSecurity::Tls;
    let ch = Email::new(cfg).unwrap();
    assert_eq!(
        ch.send(&sample_notification()).await,
        Err(SendError::Retryable {
            reason: Reason::Connect,
            retry_after: None
        })
    );
}

// ---------------------------------------------------------------------------
// Group 8: Secrets never leak in Debug or error Display
// ---------------------------------------------------------------------------

#[tokio::test]
async fn secrets_never_leak_in_debug_or_error_display() {
    const USER_MARKER: &str = "MARKER_USER_SECRET_1101";
    const PASS_MARKER: &str = "MARKER_PASS_SECRET_2202";
    const FROM_MARKER: &str = "MARKER_FROM_SECRET_3303";
    const RCPT_MARKER: &str = "MARKER_RCPT_SECRET_4404";
    const TITLE_MARKER: &str = "MARKER_TITLE_TEXT_5505";
    const BODY_MARKER: &str = "MARKER_BODY_TEXT_6606";
    const REPLY_MARKER: &str = "MARKER_SERVER_REPLY_7707";

    let all_markers = [
        USER_MARKER,
        PASS_MARKER,
        FROM_MARKER,
        RCPT_MARKER,
        TITLE_MARKER,
        BODY_MARKER,
        REPLY_MARKER,
    ];

    let assert_clean = |text: &str, label: &str| {
        for marker in all_markers {
            assert!(!text.contains(marker), "{label} leaked {marker}: {text}");
        }
    };

    let (acceptor, cert_der) = generate_loopback_cert();

    let secret_cfg = EmailConfig {
        host: "127.0.0.1".to_string(),
        port: 4650,
        security: EmailSecurity::Tls,
        username: Some(format!("user_{USER_MARKER}")),
        password: Some(format!("pass_{PASS_MARKER}")),
        from: format!("Cam {FROM_MARKER} <from_{FROM_MARKER}@example.net>"),
        to: vec![
            format!("rcpt1_{RCPT_MARKER}@example.net"),
            format!("rcpt2_{RCPT_MARKER}@example.org"),
        ],
    };

    let cfg_dbg = format!("{secret_cfg:?}");
    assert!(cfg_dbg.contains("127.0.0.1"));
    assert!(cfg_dbg.contains("4650"));
    assert!(cfg_dbg.contains("Tls"));
    assert!(cfg_dbg.contains("to_count: 2"));
    assert!(cfg_dbg.contains("<redacted>"));
    assert_clean(&cfg_dbg, "EmailConfig Debug");

    let channel = Email::new_with_options(
        secret_cfg.clone(),
        Duration::from_secs(2),
        Duration::from_secs(5),
        vec![cert_der.clone()],
    )
    .unwrap();
    let ch_dbg = format!("{channel:?}");
    assert!(ch_dbg.contains("127.0.0.1"));
    assert!(ch_dbg.contains("4650"));
    assert!(ch_dbg.contains("Tls"));
    assert!(ch_dbg.contains("to_count: 2"));
    assert!(ch_dbg.contains("<redacted>"));
    assert_clean(&ch_dbg, "Email Debug");

    let creds_dbg = format!(
        "{:?}",
        crate::smtp::SmtpCredentials {
            username: format!("user_{USER_MARKER}"),
            password: format!("pass_{PASS_MARKER}"),
        }
    );
    assert!(creds_dbg.contains("<redacted>"));
    assert_clean(&creds_dbg, "SmtpCredentials Debug");

    // ConfigError Display and Debug never contain any marker.
    let bad_configs = [
        EmailConfig {
            security: EmailSecurity::None,
            ..secret_cfg.clone()
        },
        EmailConfig {
            password: None,
            ..secret_cfg.clone()
        },
        EmailConfig {
            username: Some(format!("bad\n{USER_MARKER}")),
            ..secret_cfg.clone()
        },
        EmailConfig {
            password: Some(format!("{PASS_MARKER}{}", "p".repeat(256))),
            ..secret_cfg.clone()
        },
        EmailConfig {
            from: format!("not-valid-{FROM_MARKER}"),
            ..secret_cfg.clone()
        },
        EmailConfig {
            from: format!("{FROM_MARKER}{} <a@example.net>", "x".repeat(100)),
            ..secret_cfg.clone()
        },
        EmailConfig {
            to: vec![format!("not-valid-{RCPT_MARKER}")],
            ..secret_cfg.clone()
        },
        EmailConfig {
            to: vec![
                format!("dup_{RCPT_MARKER}@example.net"),
                format!("DUP_{RCPT_MARKER}@example.net"),
            ],
            ..secret_cfg.clone()
        },
    ];
    for bad in bad_configs {
        let err = Email::new(bad).unwrap_err();
        assert_clean(&err.to_string(), "ConfigError Display");
        assert_clean(&format!("{err:?}"), "ConfigError Debug");
    }

    let mut notif = sample_notification();
    notif.id = format!("id-{TITLE_MARKER}");
    notif.title = format!("Title {TITLE_MARKER}");
    notif.body = format!("Body {BODY_MARKER}");

    let check_send_err = |err: SendError, label: &str| {
        assert_clean(&err.to_string(), &format!("{label} Display"));
        assert_clean(&format!("{err:?}"), &format!("{label} Debug"));
    };

    // Every failure in group 5 plus AUTH edge cases, with the server echoing markers in reply text.
    let tls_scripts: Vec<(&str, SmtpScript)> = vec![
        (
            "421 greeting",
            SmtpScript {
                greeting: GreetingMode::Line(format!("421 Busy {REPLY_MARKER} {USER_MARKER}")),
                tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
                ..Default::default()
            },
        ),
        (
            "451 MAIL FROM",
            SmtpScript {
                capabilities: vec!["AUTH PLAIN".to_string()],
                tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
                mail_from_reply: format!("451 Temp fail {REPLY_MARKER} {FROM_MARKER}"),
                ..Default::default()
            },
        ),
        (
            "550 second RCPT TO",
            SmtpScript {
                capabilities: vec!["AUTH PLAIN".to_string()],
                tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
                rcpt_to_replies: vec![
                    "250 OK".to_string(),
                    format!("550 Unknown {REPLY_MARKER} {RCPT_MARKER}"),
                ],
                ..Default::default()
            },
        ),
        (
            "552 end of message",
            SmtpScript {
                capabilities: vec!["AUTH PLAIN".to_string()],
                tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
                end_data_reply: format!("552 Too big {REPLY_MARKER} {TITLE_MARKER} {BODY_MARKER}"),
                ..Default::default()
            },
        ),
        (
            "535 AUTH",
            SmtpScript {
                capabilities: vec!["AUTH PLAIN".to_string()],
                tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
                auth_reply: format!("535 Bad password {REPLY_MARKER} {PASS_MARKER}"),
                ..Default::default()
            },
        ),
        (
            "454 AUTH",
            SmtpScript {
                capabilities: vec!["AUTH PLAIN".to_string()],
                tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
                auth_reply: format!("454 Temp auth fail {REPLY_MARKER} {PASS_MARKER}"),
                ..Default::default()
            },
        ),
        (
            "334 answering AUTH PLAIN",
            SmtpScript {
                capabilities: vec!["AUTH PLAIN".to_string()],
                tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
                auth_reply: format!("334 Unexpected {REPLY_MARKER} {PASS_MARKER}"),
                ..Default::default()
            },
        ),
        (
            "third 334 in AUTH LOGIN",
            SmtpScript {
                capabilities: vec!["AUTH LOGIN".to_string()],
                tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
                auth_reply: format!("334 Extra challenge {REPLY_MARKER} {PASS_MARKER}"),
                ..Default::default()
            },
        ),
        (
            "no AUTH offered",
            SmtpScript {
                capabilities: vec![],
                tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
                ..Default::default()
            },
        ),
        (
            "timeout",
            SmtpScript {
                greeting: GreetingMode::Hang,
                tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
                ..Default::default()
            },
        ),
        (
            "close on accept (tls)",
            SmtpScript {
                greeting: GreetingMode::CloseOnAccept,
                ..Default::default()
            },
        ),
        (
            "garbage greeting",
            SmtpScript {
                greeting: GreetingMode::Raw(format!("GARBAGE {REPLY_MARKER} {PASS_MARKER}\r\n")),
                tls_mode: ServerTlsMode::Implicit(acceptor.clone()),
                ..Default::default()
            },
        ),
    ];

    for (label, script) in tls_scripts {
        let (addr, _) = spawn_smtp_server(script).await;
        let mut cfg = secret_cfg.clone();
        cfg.port = addr.port();
        let ch = Email::new_with_options(
            cfg,
            Duration::from_millis(200),
            Duration::from_millis(200),
            vec![cert_der.clone()],
        )
        .unwrap();
        let err = ch.send(&notif).await.unwrap_err();
        check_send_err(err, label);
    }

    // STARTTLS refused (454, 502) and not offered.
    for (label, script) in [
        (
            "STARTTLS 454",
            SmtpScript {
                capabilities: vec!["STARTTLS".to_string()],
                tls_mode: ServerTlsMode::StartTls(acceptor.clone()),
                starttls_reply: format!("454 Unavailable {REPLY_MARKER}"),
                ..Default::default()
            },
        ),
        (
            "STARTTLS 502",
            SmtpScript {
                capabilities: vec!["STARTTLS".to_string()],
                tls_mode: ServerTlsMode::StartTls(acceptor.clone()),
                starttls_reply: format!("502 Not implemented {REPLY_MARKER}"),
                ..Default::default()
            },
        ),
        (
            "STARTTLS not offered",
            SmtpScript {
                capabilities: vec!["AUTH PLAIN".to_string()],
                tls_mode: ServerTlsMode::Plain,
                ..Default::default()
            },
        ),
    ] {
        let (addr, _) = spawn_smtp_server(script).await;
        let mut cfg = secret_cfg.clone();
        cfg.port = addr.port();
        cfg.security = EmailSecurity::StartTls;
        let ch = Email::new_with_options(
            cfg,
            Duration::from_secs(2),
            Duration::from_secs(2),
            vec![cert_der.clone()],
        )
        .unwrap();
        check_send_err(ch.send(&notif).await.unwrap_err(), label);
    }

    // Raw TCP edge-case failures: STARTTLS injection (same-write & delayed), clean TLS close,
    // endless line, 65 lines, 1,001-byte line, 70 KiB total, non-UTF-8, mismatched codes, 199, 25, cut line.
    let spawn_raw_server = |payload: Vec<u8>| async move {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut tcp, _)) = listener.accept().await {
                let _ = tcp.write_all(&payload).await;
                let _ = tcp.flush().await;
            }
        });
        addr
    };

    let mut non_utf8 = vec![0xFF, 0xFE, 0xFD, b' '];
    non_utf8.extend_from_slice(REPLY_MARKER.as_bytes());
    non_utf8.extend_from_slice(b"\r\n");

    let mut line_1001 = format!("220 {REPLY_MARKER} ").into_bytes();
    line_1001.resize(999, b'x');
    line_1001.extend_from_slice(b"\r\n");

    let mut lines_65 = Vec::new();
    for _ in 0..64 {
        lines_65.extend_from_slice(format!("220-{REPLY_MARKER}\r\n").as_bytes());
    }
    lines_65.extend_from_slice(format!("220 {REPLY_MARKER}\r\n").as_bytes());

    let mut endless = format!("220 {REPLY_MARKER}").into_bytes();
    endless.resize(16 * 1024, b'A');

    for (label, payload) in [
        ("non-UTF-8 greeting", non_utf8),
        ("1,001-byte line", line_1001),
        ("65 reply lines", lines_65),
        ("endless line", endless),
        (
            "mismatched codes",
            format!("220-{REPLY_MARKER}\r\n221 {REPLY_MARKER}\r\n").into_bytes(),
        ),
        ("code 199", format!("199 {REPLY_MARKER}\r\n").into_bytes()),
        ("code 25", format!("25 {REPLY_MARKER}\r\n").into_bytes()),
        ("cut line", format!("220 {REPLY_MARKER}").into_bytes()),
        ("plain close on accept", Vec::new()),
    ] {
        let addr = spawn_raw_server(payload).await;
        let plain_cfg = EmailConfig {
            host: "127.0.0.1".to_string(),
            port: addr.port(),
            security: EmailSecurity::None,
            username: None,
            password: None,
            from: secret_cfg.from.clone(),
            to: secret_cfg.to.clone(),
        };
        let ch = Email::new(plain_cfg).unwrap();
        check_send_err(ch.send(&notif).await.unwrap_err(), label);
    }

    // STARTTLS injection (same-write and delayed) via Email channel.
    for (label, delayed) in [
        ("STARTTLS same-write injection", false),
        ("STARTTLS delayed injection", true),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut r = BufReader::new(tcp);
            let _ = r.get_mut().write_all(b"220 test\r\n").await;
            let mut line = String::new();
            let _ = r.read_line(&mut line).await;
            let _ = r.get_mut().write_all(b"250-test\r\n250 STARTTLS\r\n").await;
            line.clear();
            let _ = r.read_line(&mut line).await;
            let injected = format!("250 {REPLY_MARKER} {PASS_MARKER}\r\n");
            if delayed {
                let _ = r.get_mut().write_all(b"220 go\r\n").await;
                let _ = r.get_mut().flush().await;
                tokio::time::sleep(Duration::from_millis(200)).await;
                let _ = r.get_mut().write_all(injected.as_bytes()).await;
            } else {
                let combined = format!("220 go\r\n{injected}");
                let _ = r.get_mut().write_all(combined.as_bytes()).await;
            }
            let _ = r.get_mut().flush().await;
        });

        let mut cfg = secret_cfg.clone();
        cfg.port = addr.port();
        cfg.security = EmailSecurity::StartTls;
        let ch = Email::new_with_options(
            cfg,
            Duration::from_secs(2),
            Duration::from_secs(2),
            vec![cert_der.clone()],
        )
        .unwrap();
        check_send_err(ch.send(&notif).await.unwrap_err(), label);
    }

    // Clean TLS close_notify after handshake.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let acc = acceptor.clone();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            if let Ok(mut tls) = acc.accept(tcp).await {
                let _ = tls.shutdown().await;
            }
        });
        let mut cfg = secret_cfg.clone();
        cfg.port = addr.port();
        let ch = Email::new_with_options(
            cfg,
            Duration::from_secs(2),
            Duration::from_secs(2),
            vec![cert_der.clone()],
        )
        .unwrap();
        check_send_err(
            ch.send(&notif).await.unwrap_err(),
            "clean TLS close after handshake",
        );
    }

    // Closed port.
    let tmp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = tmp_listener.local_addr().unwrap().port();
    drop(tmp_listener);
    let mut cfg = secret_cfg.clone();
    cfg.port = closed_port;
    let ch = Email::new_with_options(
        cfg,
        Duration::from_secs(2),
        Duration::from_secs(5),
        vec![cert_der.clone()],
    )
    .unwrap();
    check_send_err(ch.send(&notif).await.unwrap_err(), "closed port");

    // Untrusted TLS certificate.
    let (addr, _) = spawn_smtp_server(SmtpScript {
        tls_mode: ServerTlsMode::Implicit(acceptor),
        ..Default::default()
    })
    .await;
    let mut cfg = secret_cfg.clone();
    cfg.port = addr.port();
    let ch = Email::new(cfg).unwrap();
    check_send_err(ch.send(&notif).await.unwrap_err(), "untrusted tls");

    // TooLarge and Invalid notification errors.
    let mut oversized = notif.clone();
    oversized.image = Some(Image {
        bytes: Bytes::from(vec![0u8; 10 * 1024 * 1024 + 1]),
        media_type: ImageType::Jpeg,
        width: 100,
        height: 100,
    });
    check_send_err(ch.send(&oversized).await.unwrap_err(), "too large");

    let mut invalid_notif = notif;
    invalid_notif.title = format!("{TITLE_MARKER}{}", "x".repeat(200));
    check_send_err(ch.send(&invalid_notif).await.unwrap_err(), "invalid title");
}

#[tokio::test]
async fn long_recipient_list_is_delivered() {
    let recipients: Vec<String> = (0..16)
        .map(|i| {
            // 18-char local part + '@' + 43-char domain = 62 chars each.
            let addr =
                format!("recipients-user-{i:02}@notifications-mail-relay-server.example.net");
            assert_eq!(addr.len(), 62);
            addr
        })
        .collect();

    let (addr, rec) = spawn_smtp_server(SmtpScript::default()).await;
    let mut cfg = valid_config();
    cfg.port = addr.port();
    cfg.to = recipients.clone();
    let ch = Email::new(cfg).unwrap();

    assert_eq!(
        ch.send(&sample_notification()).await,
        Ok(Delivered { status: 250 })
    );

    let snap = rec.lock().unwrap().clone();
    assert_eq!(snap.rcpt_to.len(), 16);
    let expected_rcpts: Vec<String> = recipients.iter().map(|r| format!("<{r}>")).collect();
    assert_eq!(snap.rcpt_to, expected_rcpts);

    let parsed = parse_headers_and_body(&snap.messages[0]);
    let to_header = parsed.headers.get("to").expect("To header present");
    let got_addrs: Vec<&str> = to_header.split(',').map(str::trim).collect();
    let expected_refs: Vec<&str> = recipients.iter().map(String::as_str).collect();
    assert_eq!(got_addrs, expected_refs);
}

#[test]
fn recipient_header_lines_stay_short() {
    let long_domain = format!(
        "{}.{}.{}.net",
        "a".repeat(60),
        "b".repeat(60),
        "c".repeat(60)
    );
    let recipients: Vec<String> = (0..16)
        .map(|i| {
            let addr = format!("u{i:02}{}@{long_domain}", "x".repeat(55));
            assert!(addr.len() >= 200, "address length was {}", addr.len());
            addr
        })
        .collect();

    let mut cfg = valid_config();
    cfg.to = recipients;
    let ch = Email::new(cfg).unwrap();

    let formatted = ch
        .build_message(&sample_notification())
        .unwrap()
        .formatted();
    let text = String::from_utf8(formatted.clone()).unwrap();
    for line in text.split("\r\n") {
        assert!(
            line.len() <= 998,
            "line exceeded 998 bytes ({}): {line}",
            line.len()
        );
    }
    assert_eq!(crate::smtp::validate_smtp_message(&formatted), Ok(()));
}

#[test]
fn email_new_refuses_nul_in_username_and_password() {
    let bad_user = "secret-nul-user-marker\0tail";
    let mut cfg = valid_config();
    cfg.security = EmailSecurity::Tls;
    cfg.username = Some(bad_user.to_string());
    cfg.password = Some("valid-password".to_string());
    let err = Email::new(cfg).unwrap_err();
    assert_eq!(err, ConfigError::InvalidUsername);
    let display = err.to_string();
    let debug = format!("{err:?}");
    for needle in ["secret-nul-user-marker", "tail", "valid-password"] {
        assert!(!display.contains(needle), "Display leaked {needle}");
        assert!(!debug.contains(needle), "Debug leaked {needle}");
    }

    let bad_pass = "secret-nul-pass-marker\0tail";
    let mut cfg = valid_config();
    cfg.security = EmailSecurity::Tls;
    cfg.username = Some("valid-user".to_string());
    cfg.password = Some(bad_pass.to_string());
    let err = Email::new(cfg).unwrap_err();
    assert_eq!(err, ConfigError::InvalidPassword);
    let display = err.to_string();
    let debug = format!("{err:?}");
    for needle in ["secret-nul-pass-marker", "tail", "valid-user"] {
        assert!(!display.contains(needle), "Display leaked {needle}");
        assert!(!debug.contains(needle), "Debug leaked {needle}");
    }
}

#[tokio::test]
async fn wire_inline_email_contains_text_html_and_webp() {
    let (addr, recorded) = spawn_smtp_server(SmtpScript::default()).await;
    let mut config = valid_config();
    config.port = addr.port();
    let mut notification = sample_notification();
    notification.title = "person on Driveway".into();
    notification.event = serde_json::json!({"camera_name": "Driveway", "zone_names": ["<Gate>"]});
    let bytes = b"RIFF-test-WEBP";
    notification.image = Some(Image {
        bytes: Bytes::from_static(bytes),
        media_type: ImageType::Webp,
        width: 640,
        height: 480,
    });

    let channel = Email::new(config).unwrap().with_inline_image();
    assert_eq!(
        channel.send(&notification).await,
        Ok(Delivered { status: 250 })
    );
    let raw = &recorded.lock().unwrap().messages[0];
    let message = parse_headers_and_body(raw);
    assert_eq!(
        decode_rfc2047(&message.headers["subject"]),
        "Person · Driveway"
    );
    assert!(message.headers["content-type"].starts_with("multipart/alternative"));
    let parts = split_multipart_parts(
        &message.body,
        &extract_multipart_boundary(&message.headers["content-type"]),
    );
    let text = decode_transfer_encoding(
        parts[0]
            .headers
            .get("content-transfer-encoding")
            .map(String::as_str),
        &parts[0].body,
    );
    let text = String::from_utf8(text).unwrap();
    assert!(text.contains("Time: 14 Nov 2023 at 22:13:20 UTC"));
    assert!(text.contains("Camera: Driveway"));
    assert!(text.contains("Zone: <Gate>"));
    assert!(text.contains("https://nvr.example.invalid/events/evt-door-42"));
    assert!(parts[1].headers["content-type"].starts_with("multipart/related"));
    let related = split_multipart_parts(
        &parts[1].body,
        &extract_multipart_boundary(&parts[1].headers["content-type"]),
    );
    let html = decode_transfer_encoding(
        related[0]
            .headers
            .get("content-transfer-encoding")
            .map(String::as_str),
        &related[0].body,
    );
    let html = String::from_utf8(html).unwrap();
    assert!(html.contains("&lt;Gate&gt;"));
    assert!(html.contains("cid:snapshot.webp"));
    // The ship, then the event's picture, both shown in the message rather than attached.
    for (part, id, media_type) in [
        (&related[1], "<spywake.png>", "image/png"),
        (&related[2], "<snapshot.webp>", "image/webp"),
    ] {
        assert_eq!(part.headers["content-id"], id);
        assert_eq!(part.headers["content-type"], media_type);
        assert!(part.headers["content-disposition"].starts_with("inline"));
    }
    assert_eq!(
        decode_transfer_encoding(Some("base64"), &related[2].body),
        bytes
    );
}

#[tokio::test]
async fn the_time_in_the_text_is_in_the_zone_it_was_given_while_the_date_header_stays_utc() {
    // 2023-11-14 22:13:20 UTC is 15:13:20 on the 14th in Boise, on standard time.
    for (twelve, wanted) in [
        (false, "14 Nov 2023 at 15:13:20 MST"),
        (true, "14 Nov 2023 at 3:13:20 PM MST"),
    ] {
        let (addr, recorded) = spawn_smtp_server(SmtpScript::default()).await;
        let mut config = valid_config();
        config.port = addr.port();
        let mut notification = sample_notification();
        notification.image = Some(Image {
            bytes: Bytes::from_static(b"RIFF-test-WEBP"),
            media_type: ImageType::Webp,
            width: 640,
            height: 480,
        });
        let channel = Email::new(config)
            .unwrap()
            .with_inline_image()
            .with_time_zone(jiff::tz::TimeZone::get("America/Boise").unwrap())
            .with_twelve_hour_time(twelve);
        assert_eq!(
            channel.send(&notification).await,
            Ok(Delivered { status: 250 })
        );
        let raw = &recorded.lock().unwrap().messages[0];
        let message = parse_headers_and_body(raw);
        assert_eq!(
            message.headers["date"], "Tue, 14 Nov 2023 22:13:20 +0000",
            "the header stays UTC"
        );
        let parts = split_multipart_parts(
            &message.body,
            &extract_multipart_boundary(&message.headers["content-type"]),
        );
        let decode = |part: &ParsedMessage| {
            String::from_utf8(decode_transfer_encoding(
                part.headers
                    .get("content-transfer-encoding")
                    .map(String::as_str),
                &part.body,
            ))
            .unwrap()
        };
        let text = decode(&parts[0]);
        assert!(text.contains(wanted), "{text}");
        let related = split_multipart_parts(
            &parts[1].body,
            &extract_multipart_boundary(&parts[1].headers["content-type"]),
        );
        let html = decode(&related[0]);
        assert!(html.contains(wanted), "{html}");
    }
}

#[test]
fn a_sender_without_a_name_of_its_own_shows_as_spywake() {
    for (from, shown) in [
        ("nvr@example.net", "Spywake <nvr@example.net>"),
        (
            "Front door <nvr@example.net>",
            "\"Front door\" <nvr@example.net>",
        ),
    ] {
        let mut config = valid_config();
        config.from = from.into();
        let channel = Email::new(config).unwrap().with_inline_image();
        let message = channel.build_message(&sample_notification()).unwrap();
        let raw = String::from_utf8(message.formatted()).unwrap();
        assert_eq!(parse_headers_and_body(&raw).headers["from"], shown);
    }
}
