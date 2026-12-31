use super::*;
use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU16, AtomicUsize};
use sw_api::ChannelTestResult;
use sw_control::notifications::{EmailReceiver, email_receiver};
use sw_notify::{AccountEmail, Channel, Email, EmailService};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixStream};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

struct SmtpFixture {
    port: u16,
    root: Vec<u8>,
    sign_ins: Arc<AtomicUsize>,
    recipients: Arc<Mutex<Vec<String>>>,
    /// The text of each message the fixture accepted, as it came over the wire.
    messages: Arc<Mutex<Vec<String>>>,
    task: JoinHandle<()>,
}

impl SmtpFixture {
    async fn start() -> Self {
        Self::with_refusal_gate(None).await
    }

    async fn with_refusal_gate(gate: Option<Arc<Notify>>) -> Self {
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let root = cert.der().to_vec();
        let key =
            tokio_rustls::rustls::pki_types::PrivateKeyDer::try_from(signing_key.serialize_der())
                .unwrap();
        #[allow(deprecated)]
        let provider = tokio_rustls::rustls::crypto::ring::default_provider();
        let tls = tokio_rustls::rustls::ServerConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], key)
            .unwrap();
        let tls = TlsAcceptor::from(Arc::new(tls));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let sign_ins = Arc::new(AtomicUsize::new(0));
        let counted = sign_ins.clone();
        let recipients = Arc::new(Mutex::new(Vec::new()));
        let captured = recipients.clone();
        let messages = Arc::new(Mutex::new(Vec::new()));
        let kept = messages.clone();
        let task = tokio::spawn(async move {
            let expected_auth = format!(
                "AUTH PLAIN {}",
                STANDARD.encode(b"\0sender@example.invalid\0correct")
            );
            while let Ok((stream, _)) = listener.accept().await {
                let stream = tls.accept(stream).await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                let mut data = false;
                let mut message = String::new();
                stream.write_all(b"220 fixture ESMTP\r\n").await.unwrap();
                loop {
                    line.clear();
                    if stream.read_line(&mut line).await.unwrap() == 0 {
                        break;
                    }
                    let reply: &[u8] = if data {
                        if line != ".\r\n" {
                            message.push_str(&line);
                            continue;
                        }
                        data = false;
                        kept.lock().unwrap().push(std::mem::take(&mut message));
                        b"250 queued\r\n"
                    } else if line.starts_with("EHLO ") {
                        b"250-fixture\r\n250 AUTH PLAIN\r\n"
                    } else if line.starts_with("AUTH PLAIN ") {
                        counted.fetch_add(1, Ordering::Relaxed);
                        if line.trim_end() == expected_auth {
                            b"235 signed in\r\n"
                        } else {
                            if let Some(gate) = &gate {
                                gate.notified().await;
                            }
                            b"535 sign-in refused\r\n"
                        }
                    } else if let Some(to) = line.strip_prefix("RCPT TO:") {
                        captured.lock().unwrap().push(to.trim().to_owned());
                        b"250 ok\r\n"
                    } else if line.starts_with("MAIL FROM:") {
                        b"250 ok\r\n"
                    } else if line == "DATA\r\n" {
                        data = true;
                        b"354 send data\r\n"
                    } else if line == "QUIT\r\n" {
                        stream.write_all(b"221 bye\r\n").await.unwrap();
                        break;
                    } else {
                        panic!("unexpected SMTP command");
                    };
                    stream.write_all(reply).await.unwrap();
                }
            }
        });
        Self {
            port,
            root,
            sign_ins,
            recipients,
            messages,
            task,
        }
    }

    fn settings(&self, password: &str) -> ChannelSettings {
        serde_json::from_value(serde_json::json!({
            "email": {"method":"smtp", "host":"127.0.0.1", "port":self.port, "security":"tls",
                      "account":"sender@example.invalid", "app_password": password}
        }))
        .unwrap()
    }

    fn attempts(&self) -> usize {
        self.sign_ins.load(Ordering::Relaxed)
    }
}

impl Drop for SmtpFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn loopback_email(smtp: &SmtpFixture, http: Option<url::Url>) -> Connect {
    let root = smtp.root.clone();
    Arc::new(move |kind, text, time_format| {
        let twelve_hour = time_format == sw_api::TimeFormat::H12;
        assert_eq!(kind, ChannelType::Email);
        let settings: ChannelSettings = serde_json::from_str(text).unwrap();
        let sender: Arc<dyn Channel> =
            match email_receiver(settings.email.as_ref().unwrap()).unwrap() {
                EmailReceiver::Smtp(config) => Arc::new(
                    Email::with_test_root(config, root.clone())
                        .unwrap()
                        .with_inline_image()
                        .with_server_name(Some("Attic Mac".into()))
                        .with_twelve_hour_time(twelve_hour),
                ),
                EmailReceiver::Service(config) => Arc::new(
                    EmailService::with_test_base_url(config, http.clone().unwrap())
                        .unwrap()
                        .with_server_name(Some("Attic Mac".into()))
                        .with_twelve_hour_time(twelve_hour),
                ),
            };
        Ok(Arc::new(move |message| {
            let sender = sender.clone();
            Box::pin(async move {
                match message {
                    Message::Notification(n) => sender.send(&n).await,
                    Message::Account { id, time_us, email } => {
                        sender.send_account(&id, time_us, &email).await
                    }
                }
            })
        }))
    })
}

async fn handler_test(socket: &std::path::Path, channel: &str) -> (u16, serde_json::Value) {
    channel_request(socket, "POST", &format!("{channel}/test"), "{}", "").await
}

async fn channel_request(
    socket: &std::path::Path,
    method: &str,
    path: &str,
    body: &str,
    extra_headers: &str,
) -> (u16, serde_json::Value) {
    let mut stream = UnixStream::connect(socket).await.unwrap();
    let key = uuid::Uuid::new_v4();
    stream.write_all(format!(
        "{method} /v0/notification-channels/{path} HTTP/1.1\r\nHost: localhost\r\nIdempotency-Key: {key}\r\n{extra_headers}Connection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()
    ).as_bytes()).await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();
    let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
    (
        headers.split_whitespace().nth(1).unwrap().parse().unwrap(),
        serde_json::from_str(body).unwrap(),
    )
}

#[tokio::test]
async fn smtp_refusal_stops_automatic_sign_ins_until_credential_replacement() {
    let bench = Bench::new();
    let smtp = SmtpFixture::start().await;
    let version = bench.configured_channel(ONE, ChannelType::Email, smtp.settings("wrong"));
    bench.rule(RULE_ONE, ONE, 0);
    let connect = loopback_email(&smtp, None);
    let start = || {
        Delivery::with(
            bench.dir.path(),
            "https://127.0.0.1/".parse().unwrap(),
            connect.clone(),
            bench.policy.clone(),
        )
        .unwrap()
    };
    let delivery = start();
    delivery
        .notices()
        .send(notice(NoticePhase::Start, 1, 1_000_000))
        .await
        .unwrap();
    until("first SMTP refusal", || finished(&bench, 1)).await;
    assert_eq!(bench.deliveries()[0].error.as_deref(), Some("auth"));
    assert_eq!(smtp.attempts(), 1);
    delivery.stop();
    let delivery = start();
    delivery
        .notices()
        .send(notice(NoticePhase::Start, 2, 2_000_000))
        .await
        .unwrap();
    until("second incident outcome", || finished(&bench, 2)).await;
    assert_eq!(
        smtp.attempts(),
        1,
        "the refused password should survive a delivery restart"
    );
    assert_eq!(bench.deliveries()[1].attempts, 0);
    assert_eq!(bench.deliveries()[1].error.as_deref(), Some("auth"));

    let test = delivery.test_hook()(id(ONE)).await.unwrap();
    assert!(test.attempted);
    assert_eq!(test.result.error.as_deref(), Some("auth"));
    assert_eq!(smtp.attempts(), 2, "an explicit Send Test signs in again");

    let settings = smtp.settings("correct");
    let view = channel_view(ChannelType::Email, &settings).unwrap();
    let reference = FileSecrets::open(bench.dir.path())
        .unwrap()
        .put_channel(&serde_json::to_string(&settings).unwrap())
        .unwrap();
    bench
        .control()
        .authorized(Credential::Owner, "local", |a| {
            a.put_channel(
                &id(ONE),
                Condition::Match(version),
                ChannelWrite {
                    name: "Mail",
                    channel_type: ChannelType::Email,
                    settings: Some((&reference, view)),
                    same_email_login_as: None,
                },
            )
        })
        .unwrap();
    delivery
        .notices()
        .send(notice(NoticePhase::Start, 3, 3_000_000))
        .await
        .unwrap();
    until("delivery through the new credential", || {
        finished(&bench, 3)
    })
    .await;
    assert_eq!(smtp.attempts(), 3);
    assert_eq!(bench.deliveries()[2].status, Some(250));
    delivery.stop();
}

#[tokio::test]
async fn in_flight_smtp_refusal_follows_the_login_across_receiver_edits() {
    for replace_password in [false, true] {
        let bench = Bench::new();
        let release_refusal = Arc::new(Notify::new());
        let smtp = SmtpFixture::with_refusal_gate(Some(release_refusal.clone())).await;
        bench.configured_channel(ONE, ChannelType::Email, smtp.settings("wrong"));
        bench.rule(RULE_ONE, ONE, 0);

        let path = bench.dir.path().canonicalize().unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = path.join("c.sock");
        let api = sw_serve::Server::bind(&path, &socket, ([127, 0, 0, 1], 0).into(), None)
            .await
            .unwrap();
        let delivery = Delivery::with(
            &path,
            api.origin(),
            loopback_email(&smtp, None),
            bench.policy.clone(),
        )
        .unwrap();
        let server = tokio::spawn(Arc::new(api).run(axum::Router::new()));
        delivery
            .notices()
            .send(notice(NoticePhase::Start, 1, 1_000_000))
            .await
            .unwrap();
        until("first SMTP sign-in", || smtp.attempts() == 1).await;

        let mut put =
            serde_json::json!({"name":"Mail","type":"email","settings":smtp.settings("correct")});
        let email = put["settings"]["email"].as_object_mut().unwrap();
        email.insert("to".into(), "new-recipient@example.invalid".into());
        if !replace_password {
            email.remove("app_password");
        }
        let (status, body) =
            channel_request(&socket, "PUT", ONE, &put.to_string(), "If-Match: \"1\"\r\n").await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            bench.deliveries()[0].error.as_deref(),
            Some("receiver_changed")
        );
        // Unblock every mock refusal so an unexpected second attempt finishes and can be counted.
        release_refusal.notify_one();
        delivery
            .notices()
            .send(notice(NoticePhase::Start, 2, 2_000_000))
            .await
            .unwrap();
        until("second incident has been handled", || {
            smtp.attempts() >= 2 || finished(&bench, 2)
        })
        .await;
        release_refusal.notify_one();
        until("second incident is recorded", || finished(&bench, 2)).await;

        let second = &bench.deliveries()[1];
        if replace_password {
            assert_eq!(smtp.attempts(), 2);
            assert_eq!(second.status, Some(250));
        } else {
            assert_eq!(smtp.attempts(), 1, "a To-only edit kept the refused login");
            assert_eq!(second.attempts, 0);
            assert_eq!(second.error.as_deref(), Some("auth"));
        }
        server.abort();
        delivery.stop();
    }
}

#[tokio::test]
async fn email_send_test_handler_sends_once_for_smtp_and_resend() {
    let bench = Bench::new();
    let smtp = SmtpFixture::start().await;
    bench.configured_channel(ONE, ChannelType::Email, smtp.settings("correct"));
    bench.configured_channel(
        "00000000-0000-4000-8000-0000000000e3",
        ChannelType::Email,
        smtp.settings("wrong"),
    );
    let service = serde_json::json!({
        "email": {"method": "resend", "api_key": "fixture-key", "from":"sender@example.invalid", "to":"owner@example.invalid"}
    });

    let requests = Arc::new(AtomicUsize::new(0));
    let status = Arc::new(AtomicU16::new(200));
    let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", http.local_addr().unwrap())
        .parse()
        .unwrap();
    let received = requests.clone();
    let reply = status.clone();
    let app = axum::Router::new().route(
        "/emails",
        axum::routing::post(
            move |headers: axum::http::HeaderMap,
                  axum::Json(body): axum::Json<serde_json::Value>| {
                let received = received.clone();
                let reply = reply.clone();
                async move {
                    assert!(
                        headers
                            .get("authorization")
                            .is_some_and(|h| h == "Bearer fixture-key")
                    );
                    assert_eq!(body["subject"], "Test email from Attic Mac");
                    assert_eq!(body["from"], "Spywake <updated@example.invalid>");
                    received.fetch_add(1, Ordering::Relaxed);
                    StatusCode::from_u16(reply.load(Ordering::Relaxed)).unwrap()
                }
            },
        ),
    );
    let http_task = tokio::spawn(async move { axum::serve(http, app).await.unwrap() });

    let path = bench.dir.path().canonicalize().unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = path.join("c.sock");
    let api = Arc::new(
        sw_serve::Server::bind(&path, &socket, ([127, 0, 0, 1], 0).into(), None)
            .await
            .unwrap(),
    );
    let delivery = Delivery::with(
        &path,
        api.origin(),
        loopback_email(&smtp, Some(base)),
        bench.policy.clone(),
    )
    .unwrap();
    api.set_notify_test(delivery.test_hook());
    let server = tokio::spawn(api.run(axum::Router::new()));

    let mut put = serde_json::json!({"name":"Resend", "type":"email", "settings":service});
    let (code, created) = channel_request(
        &socket,
        "PUT",
        TWO,
        &put.to_string(),
        "If-None-Match: *\r\n",
    )
    .await;
    assert_eq!(code, 201, "{created}");
    let (code, shown) = channel_request(&socket, "GET", TWO, "", "").await;
    assert_eq!(code, 200);
    assert_eq!(
        shown["value"]["email"],
        serde_json::json!({
            "method":"resend", "from":"sender@example.invalid", "to":"owner@example.invalid", "credential_set":true
        })
    );
    assert!(!created.to_string().contains("fixture-key"));
    assert!(!shown.to_string().contains("fixture-key"));

    let email = put["settings"]["email"].as_object_mut().unwrap();
    email.remove("api_key");
    email.insert("from".into(), "updated@example.invalid".into());
    let (code, edited) =
        channel_request(&socket, "PUT", TWO, &put.to_string(), "If-Match: \"1\"\r\n").await;
    assert_eq!(code, 200, "{edited}");
    assert_eq!(edited["value"]["email"]["from"], "updated@example.invalid");

    for (channel, reply) in [(ONE, 250), (TWO, 200)] {
        let (status, response) = handler_test(&socket, channel).await;
        assert_eq!(status, 200, "{response}");
        let result: ChannelTestResult = serde_json::from_value(response).unwrap();
        assert_eq!(
            result,
            ChannelTestResult {
                delivered: true,
                status: Some(reply),
                error: None
            }
        );
    }
    assert_eq!(smtp.attempts(), 1);
    assert_eq!(requests.load(Ordering::Relaxed), 1);

    status.store(401, Ordering::Relaxed);
    let (status, response) = handler_test(&socket, TWO).await;
    assert_eq!(status, 200, "{response}");
    let result: ChannelTestResult = serde_json::from_value(response).unwrap();
    assert_eq!(
        result,
        ChannelTestResult {
            delivered: false,
            status: Some(401),
            error: Some("status".into())
        }
    );
    assert_eq!(requests.load(Ordering::Relaxed), 2);
    let (status, response) = handler_test(&socket, "00000000-0000-4000-8000-0000000000e3").await;
    assert_eq!(status, 200, "{response}");
    let result: ChannelTestResult = serde_json::from_value(response).unwrap();
    assert_eq!(
        result,
        ChannelTestResult {
            delivered: false,
            status: None,
            error: Some("auth".into())
        }
    );
    assert_eq!(smtp.attempts(), 2);
    assert!(bench.deliveries().is_empty());
    server.abort();
    http_task.abort();
    delivery.stop();
}

fn signed_in(device: &str) -> AccountEmail {
    AccountEmail::SignedIn {
        device: device.into(),
        at_us: 1_700_000_000_000_000,
        home: true,
        admin: true,
        page: None,
    }
}

#[tokio::test]
async fn account_email_uses_the_smtp_account_and_delivers_only_to_the_person() {
    let bench = Bench::new();
    let smtp = SmtpFixture::start().await;
    bench.configured_channel(ONE, ChannelType::Email, smtp.settings("correct"));
    let delivery = Delivery::with(
        bench.dir.path(),
        url::Url::parse("https://127.0.0.1").unwrap(),
        loopback_email(&smtp, None),
        bench.policy.clone(),
    )
    .unwrap();
    delivery.account_mail_hook()(
        sw_control::accounts::Recipient {
            email: "person@example.invalid".into(),
            channel: ONE.to_owned().try_into().unwrap(),
        },
        signed_in("Phone"),
    )
    .await
    .unwrap();
    assert_eq!(smtp.attempts(), 1);
    assert_eq!(
        smtp.recipients.lock().unwrap().as_slice(),
        ["<person@example.invalid>"]
    );
    let sent = smtp.messages.lock().unwrap().pop().unwrap();
    assert!(
        sent.contains("Subject: New sign-in to Attic Mac\r\n"),
        "{sent}"
    );
    assert!(
        sent.contains("From: Spywake <sender@example.invalid>\r\n"),
        "{sent}"
    );
    assert!(sent.contains("Device: Phone\r\n"), "{sent}");
}

#[tokio::test]
async fn review245_failed_account_notice_records_only_a_sanitized_diagnostic() {
    let bench = Bench::new();
    let smtp = SmtpFixture::start().await;
    bench.configured_channel(ONE, ChannelType::Email, smtp.settings("wrong"));
    let delivery = Delivery::with(
        bench.dir.path(),
        url::Url::parse("https://127.0.0.1").unwrap(),
        loopback_email(&smtp, None),
        bench.policy.clone(),
    )
    .unwrap();
    let result = delivery.account_mail_hook()(
        sw_control::accounts::Recipient {
            email: "person@example.invalid".into(),
            channel: id(ONE),
        },
        signed_in("Fixture private device"),
    )
    .await;
    assert!(result.is_err());
    let message = delivery.inner.logged.lock().unwrap().clone().unwrap();
    assert_eq!(
        message,
        format!("account sign-in notice via {ONE} failed (account_email_failed)")
    );
    assert!(bench.deliveries().is_empty());
}

/// A person's event notification as the queue hands it to a channel: 2023-11-14 22:13:20 UTC.
fn notification_at_utc_22_13() -> sw_notify::Notification {
    sw_notify::Notification {
        id: "event-1".into(),
        time_us: 1_700_000_000_000_000,
        title: "person on Driveway".into(),
        body: String::new(),
        link: None,
        image: None,
        priority: sw_notify::Priority::Normal,
        tags: vec![],
        event: serde_json::json!({ "camera_name": "Driveway" }),
    }
}

#[tokio::test]
async fn a_message_writes_its_time_in_the_servers_zone_and_the_stored_time_format() {
    let smtp = SmtpFixture::start().await;
    let settings = serde_json::to_string(&smtp.settings("correct")).unwrap();
    let boise = jiff::tz::TimeZone::get("America/Boise").unwrap();
    let connect = send::connect_trusting(boise, Some("Attic Mac".into()), smtp.root.clone());
    // 22:13:20 UTC is 15:13:20 in Boise on 14 Nov 2023, on standard time. 24-hour is the format of a server that was
    // never set.
    let default = sw_api::TimeFormat::default();
    assert_eq!(default, sw_api::TimeFormat::H24);
    for (format, wanted) in [
        (default, "Time: 14 Nov 2023 at 15:13:20 MST"),
        (
            sw_api::TimeFormat::H12,
            "Time: 14 Nov 2023 at 3:13:20 PM MST",
        ),
    ] {
        let sender = connect(ChannelType::Email, &settings, format).unwrap();
        sender(notification_at_utc_22_13().into()).await.unwrap();
        let sent = smtp.messages.lock().unwrap().pop().unwrap();
        assert!(sent.contains(wanted), "{sent}");
        assert!(
            sent.contains("Date: Tue, 14 Nov 2023 22:13:20 +0000"),
            "{sent}"
        );
    }
}
