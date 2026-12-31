// Loopback guard: every network test server in this file binds 127.0.0.1 on port 0 inside the
// test, and in-memory tests use tokio::io::duplex. No test resolves a host name, and nothing
// connects anywhere other than 127.0.0.1.

use std::sync::Arc;
use std::time::{Duration, Instant as StdInstant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::time::Instant;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

use crate::smtp::{
    SmtpCredentials, SmtpRequest, SmtpSecurity, encode_smtp_data, send_on_stream, send_over_tcp,
    validate_smtp_message,
};
use crate::tls::{TlsState, build_tls_connector, parse_host};
use crate::types::{Delivered, Reason, SendError};

const SIMPLE_MESSAGE: &[u8] =
    b"From: nvr@example.net\r\nTo: alice@example.net\r\nSubject: Hi\r\n\r\nBody";

fn simple_req(creds: Option<&SmtpCredentials>) -> SmtpRequest<'_> {
    SmtpRequest {
        ehlo_domain: "example.net",
        from: "nvr@example.net",
        to: &[],
        credentials: creds,
        message: SIMPLE_MESSAGE,
    }
}

fn generate_loopback_tls() -> (TlsAcceptor, TlsState) {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
    let cert_der: CertificateDer<'static> = cert.der().clone();
    let key_der = PrivateKeyDer::try_from(signing_key.serialize_der()).unwrap();

    #[allow(deprecated)]
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let server_config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], key_der)
        .unwrap();

    let connector = build_tls_connector(&[cert_der]).unwrap();
    let server_name = parse_host("127.0.0.1").unwrap();
    (
        TlsAcceptor::from(Arc::new(server_config)),
        TlsState {
            connector,
            server_name,
        },
    )
}

async fn read_crlf_line<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Option<String> {
    let mut line = String::new();
    let n = reader.read_line(&mut line).await.ok()?;
    if n == 0 {
        return None;
    }
    Some(line)
}

async fn read_data_block<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Vec<u8> {
    let mut raw = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line).await.unwrap();
        assert!(n > 0, "unexpected EOF inside DATA");
        raw.extend_from_slice(&line);
        if line == b".\r\n" {
            return raw;
        }
    }
}

fn unstuff_data_block(wire: &[u8]) -> Vec<u8> {
    assert!(
        wire.ends_with(b"\r\n.\r\n"),
        "DATA block must end with CRLF.CRLF"
    );
    let body = &wire[..wire.len() - 5];
    let mut out = Vec::new();
    for (idx, chunk) in body.split(|&b| b == b'\n').enumerate() {
        if idx > 0 {
            out.push(b'\n');
        }
        if let Some(stripped) = chunk.strip_prefix(b"..") {
            out.push(b'.');
            out.extend_from_slice(stripped);
        } else {
            out.extend_from_slice(chunk);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Transcripts: None, StartTls, Tls; with/without creds; PLAIN and LOGIN
// ---------------------------------------------------------------------------

#[tokio::test]
async fn transcripts_none_starttls_and_tls_with_plain_and_login_auth() {
    let recipients = vec![
        "alice@example.net".to_string(),
        "bob@example.org".to_string(),
    ];

    // 1. Plain (None), no credentials, RCPT TO returns 250 and 251.
    {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let server = tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            let mut lines = Vec::new();
            r.get_mut()
                .write_all(b"220 loopback.test ESMTP\r\n")
                .await
                .unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut()
                .write_all(b"250 loopback.test\r\n")
                .await
                .unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"250 First OK\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut()
                .write_all(b"251 User not local; will forward\r\n")
                .await
                .unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"354 Go ahead\r\n").await.unwrap();
            let wire_data = read_data_block(&mut r).await;
            r.get_mut().write_all(b"250 Queued\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"221 Bye\r\n").await.unwrap();
            (lines, wire_data)
        });

        let mut req = simple_req(None);
        req.to = &recipients;
        let res = send_on_stream(
            client_io,
            false,
            Instant::now() + Duration::from_secs(5),
            &req,
        )
        .await;
        assert_eq!(res, Ok(Delivered { status: 250 }));

        let (lines, wire_data) = server.await.unwrap();
        assert_eq!(
            lines,
            vec![
                "EHLO example.net\r\n",
                "MAIL FROM:<nvr@example.net>\r\n",
                "RCPT TO:<alice@example.net>\r\n",
                "RCPT TO:<bob@example.org>\r\n",
                "DATA\r\n",
                "QUIT\r\n",
            ]
        );
        assert_eq!(unstuff_data_block(&wire_data), SIMPLE_MESSAGE);
    }

    // 2. Implicit TLS with AUTH PLAIN (verifies nothing written before handshake).
    {
        let (acceptor, tls_state) = generate_loopback_tls();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            // Peek/accept TLS directly: if client sent plaintext SMTP before TLS ClientHello,
            // `acceptor.accept` fails immediately.
            let tls_stream = acceptor.accept(tcp).await.unwrap();
            let mut r = BufReader::new(tls_stream);
            let mut lines = Vec::new();
            r.get_mut()
                .write_all(b"220 tls.test ESMTP\r\n")
                .await
                .unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut()
                .write_all(b"250-tls.test\r\n250 AUTH PLAIN LOGIN\r\n")
                .await
                .unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"235 Auth OK\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"354 Go\r\n").await.unwrap();
            let _ = read_data_block(&mut r).await;
            r.get_mut().write_all(b"250 Accepted\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"221 Bye\r\n").await.unwrap();
            lines
        });

        let creds = SmtpCredentials {
            username: "cam-user".to_string(),
            password: "cam-password".to_string(),
        };
        let to = vec!["alice@example.net".to_string()];
        let mut req = simple_req(Some(&creds));
        req.to = &to;

        let res = send_over_tcp(
            "127.0.0.1",
            addr.port(),
            SmtpSecurity::Tls(&tls_state),
            Duration::from_secs(2),
            Duration::from_secs(5),
            &req,
        )
        .await;
        assert_eq!(res, Ok(Delivered { status: 250 }));

        let lines = server.await.unwrap();
        assert_eq!(lines[0], "EHLO example.net\r\n");
        let auth_b64 = lines[1]
            .strip_prefix("AUTH PLAIN ")
            .unwrap()
            .strip_suffix("\r\n")
            .unwrap();
        let decoded = STANDARD.decode(auth_b64.as_bytes()).unwrap();
        assert_eq!(decoded, b"\0cam-user\0cam-password");
        assert_eq!(
            &lines[2..],
            &[
                "MAIL FROM:<nvr@example.net>\r\n",
                "RCPT TO:<alice@example.net>\r\n",
                "DATA\r\n",
                "QUIT\r\n",
            ]
        );
    }

    // 3. STARTTLS with AUTH LOGIN (verifies nothing sensitive before upgrade, and unusual 334 prompts accepted).
    {
        let (acceptor, tls_state) = generate_loopback_tls();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut r = BufReader::new(tcp);
            let mut pre_tls = Vec::new();
            r.get_mut()
                .write_all(b"220 starttls.test ESMTP\r\n")
                .await
                .unwrap();
            pre_tls.push(read_crlf_line(&mut r).await.unwrap());
            // Advertise AUTH PLAIN before upgrade; after upgrade only LOGIN is offered.
            // Only the second EHLO's keywords must count.
            r.get_mut()
                .write_all(b"250-starttls.test\r\n250-AUTH PLAIN\r\n250 STARTTLS\r\n")
                .await
                .unwrap();
            pre_tls.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"220 Ready\r\n").await.unwrap();
            r.get_mut().flush().await.unwrap();

            let tls_stream = acceptor.accept(r.into_inner()).await.unwrap();
            let mut tr = BufReader::new(tls_stream);
            let mut post_tls = Vec::new();
            post_tls.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut()
                .write_all(b"250-starttls.test\r\n250 AUTH LOGIN\r\n")
                .await
                .unwrap();
            post_tls.push(read_crlf_line(&mut tr).await.unwrap());
            // Arbitrary non-standard base64 prompt text; client must not inspect it.
            tr.get_mut()
                .write_all(b"334 Q3VzdG9tMQ==\r\n")
                .await
                .unwrap();
            post_tls.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut()
                .write_all(b"334 Q3VzdG9tMg==\r\n")
                .await
                .unwrap();
            post_tls.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut().write_all(b"235 OK\r\n").await.unwrap();
            post_tls.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            post_tls.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            post_tls.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut().write_all(b"354 Go\r\n").await.unwrap();
            let _ = read_data_block(&mut tr).await;
            tr.get_mut().write_all(b"250 Delivered\r\n").await.unwrap();
            post_tls.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut().write_all(b"221 Bye\r\n").await.unwrap();
            (pre_tls, post_tls)
        });

        let creds = SmtpCredentials {
            username: "login-u".to_string(),
            password: "login-p".to_string(),
        };
        let to = vec!["alice@example.net".to_string()];
        let mut req = simple_req(Some(&creds));
        req.to = &to;

        let res = send_over_tcp(
            "127.0.0.1",
            addr.port(),
            SmtpSecurity::StartTls(&tls_state),
            Duration::from_secs(2),
            Duration::from_secs(5),
            &req,
        )
        .await;
        assert_eq!(res, Ok(Delivered { status: 250 }));

        let (pre_tls, post_tls) = server.await.unwrap();
        assert_eq!(pre_tls, vec!["EHLO example.net\r\n", "STARTTLS\r\n"]);
        assert_eq!(post_tls[0], "EHLO example.net\r\n");
        assert_eq!(post_tls[1], "AUTH LOGIN\r\n");
        assert_eq!(
            STANDARD.decode(post_tls[2].trim_end().as_bytes()).unwrap(),
            b"login-u"
        );
        assert_eq!(
            STANDARD.decode(post_tls[3].trim_end().as_bytes()).unwrap(),
            b"login-p"
        );
        assert_eq!(
            &post_tls[4..],
            &[
                "MAIL FROM:<nvr@example.net>\r\n",
                "RCPT TO:<alice@example.net>\r\n",
                "DATA\r\n",
                "QUIT\r\n",
            ]
        );
    }
}

// ---------------------------------------------------------------------------
// STARTTLS reply injection (same write, and 200 ms delayed)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn starttls_injection_same_write_refused_with_nothing_more_written() {
    let (_acceptor, tls_state) = generate_loopback_tls();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut r = BufReader::new(tcp);
        r.get_mut().write_all(b"220 inj.test\r\n").await.unwrap();
        assert_eq!(
            read_crlf_line(&mut r).await.unwrap(),
            "EHLO example.net\r\n"
        );
        r.get_mut()
            .write_all(b"250-inj.test\r\n250 STARTTLS\r\n")
            .await
            .unwrap();
        assert_eq!(read_crlf_line(&mut r).await.unwrap(), "STARTTLS\r\n");

        // Send 220 plus fake plain-text SMTP responses in one single write.
        r.get_mut()
            .write_all(b"220 go\r\n250 fake\r\n250 ok\r\n250 ok\r\n354 go\r\n250 queued\r\n")
            .await
            .unwrap();
        r.get_mut().flush().await.unwrap();

        // Client must close immediately without writing anything more (not even QUIT or ClientHello).
        let mut leftover = Vec::new();
        let _ = r.read_to_end(&mut leftover).await;
        leftover
    });

    let to = vec!["alice@example.net".to_string()];
    let mut req = simple_req(None);
    req.to = &to;

    let res = send_over_tcp(
        "127.0.0.1",
        addr.port(),
        SmtpSecurity::StartTls(&tls_state),
        Duration::from_secs(2),
        Duration::from_secs(5),
        &req,
    )
    .await;
    assert_eq!(
        res,
        Err(SendError::Permanent {
            reason: Reason::Tls
        })
    );

    let leftover = server.await.unwrap();
    assert!(
        leftover.is_empty(),
        "expected nothing written after STARTTLS injection, got {} bytes: {:?}",
        leftover.len(),
        String::from_utf8_lossy(&leftover)
    );
}

#[tokio::test]
async fn starttls_delayed_injection_fails_tls_handshake_and_never_delivers() {
    let (_acceptor, tls_state) = generate_loopback_tls();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut r = BufReader::new(tcp);
        r.get_mut().write_all(b"220 inj.test\r\n").await.unwrap();
        let _ = read_crlf_line(&mut r).await;
        r.get_mut()
            .write_all(b"250-inj.test\r\n250 STARTTLS\r\n")
            .await
            .unwrap();
        let _ = read_crlf_line(&mut r).await;
        r.get_mut().write_all(b"220 go\r\n").await.unwrap();
        r.get_mut().flush().await.unwrap();

        // Wait 200 ms so the client has already entered the TLS handshake, then inject plain text.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = r
            .get_mut()
            .write_all(b"250 fake\r\n250 ok\r\n250 ok\r\n354 go\r\n250 queued\r\n")
            .await;
        let _ = r.get_mut().flush().await;
    });

    let to = vec!["alice@example.net".to_string()];
    let mut req = simple_req(None);
    req.to = &to;

    let res = send_over_tcp(
        "127.0.0.1",
        addr.port(),
        SmtpSecurity::StartTls(&tls_state),
        Duration::from_secs(2),
        Duration::from_secs(5),
        &req,
    )
    .await;
    // rustls reads the plain-text bytes as a malformed TLS record and returns
    // `rustls::Error::InvalidMessage(...)`, which `classify_tls_handshake_error` maps to Permanent { Tls }.
    assert_eq!(
        res,
        Err(SendError::Permanent {
            reason: Reason::Tls
        })
    );
    server.await.unwrap();
}

// ---------------------------------------------------------------------------
// STARTTLS refused (454, 502) and not offered -> server receives only QUIT
// ---------------------------------------------------------------------------

#[tokio::test]
async fn starttls_refused_454_502_and_missing_send_only_quit() {
    let (_acceptor, tls_state) = generate_loopback_tls();
    let to = vec!["alice@example.net".to_string()];

    for (reply, expected) in [
        (
            "454 TLS not available due to temporary reason\r\n",
            SendError::Retryable {
                reason: Reason::Status(454),
                retry_after: None,
            },
        ),
        (
            "502 Command not implemented\r\n",
            SendError::Permanent {
                reason: Reason::Status(502),
            },
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut r = BufReader::new(tcp);
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut()
                .write_all(b"250-test\r\n250 STARTTLS\r\n")
                .await
                .unwrap();
            assert_eq!(read_crlf_line(&mut r).await.unwrap(), "STARTTLS\r\n");
            r.get_mut().write_all(reply.as_bytes()).await.unwrap();

            let mut after = Vec::new();
            while let Some(line) = read_crlf_line(&mut r).await {
                after.push(line.clone());
                if line.eq_ignore_ascii_case("QUIT\r\n") {
                    let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
                    break;
                }
            }
            after
        });

        let mut req = simple_req(None);
        req.to = &to;
        let res = send_over_tcp(
            "127.0.0.1",
            addr.port(),
            SmtpSecurity::StartTls(&tls_state),
            Duration::from_secs(2),
            Duration::from_secs(5),
            &req,
        )
        .await;
        assert_eq!(res, Err(expected));
        assert_eq!(server.await.unwrap(), vec!["QUIT\r\n"]);
    }
}

// ---------------------------------------------------------------------------
// Clean TLS close (close_notify + FIN) after handshake -> Retryable { Protocol }
// ---------------------------------------------------------------------------

#[tokio::test]
async fn clean_tls_close_after_handshake_is_retryable_protocol() {
    let (acceptor, tls_state) = generate_loopback_tls();
    let to = vec!["alice@example.net".to_string()];

    // 1. Implicit TLS: complete handshake, then send close_notify and FIN.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let acc = acceptor.clone();

        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut tls_stream = acc.accept(tcp).await.unwrap();
            let _ = tls_stream.shutdown().await;
        });

        let mut req = simple_req(None);
        req.to = &to;
        let res = send_over_tcp(
            "127.0.0.1",
            addr.port(),
            SmtpSecurity::Tls(&tls_state),
            Duration::from_secs(2),
            Duration::from_secs(5),
            &req,
        )
        .await;
        assert_eq!(
            res,
            Err(SendError::Retryable {
                reason: Reason::Protocol,
                retry_after: None
            })
        );
    }

    // 2. STARTTLS: upgrade, read second EHLO, then send close_notify and FIN.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut r = BufReader::new(tcp);
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut()
                .write_all(b"250-test\r\n250 STARTTLS\r\n")
                .await
                .unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"220 Ready\r\n").await.unwrap();
            r.get_mut().flush().await.unwrap();

            let mut tls_stream = acceptor.accept(r.into_inner()).await.unwrap();
            let mut tr = BufReader::new(&mut tls_stream);
            let _ = read_crlf_line(&mut tr).await;
            let _ = tls_stream.shutdown().await;
        });

        let mut req = simple_req(None);
        req.to = &to;
        let res = send_over_tcp(
            "127.0.0.1",
            addr.port(),
            SmtpSecurity::StartTls(&tls_state),
            Duration::from_secs(2),
            Duration::from_secs(5),
            &req,
        )
        .await;
        assert_eq!(
            res,
            Err(SendError::Retryable {
                reason: Reason::Protocol,
                retry_after: None
            })
        );
    }
}

// ---------------------------------------------------------------------------
// Stalled QUIT never changes a settled outcome (250 or 550)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stalled_quit_preserves_delivered_250_and_rcpt_550() {
    let to = vec!["alice@example.net".to_string()];

    // 1. 250 at end of message, then server sits silent on QUIT.
    {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"354 Go\r\n").await.unwrap();
            let _ = read_data_block(&mut r).await;
            r.get_mut().write_all(b"250 Queued\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await; // QUIT
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let mut req = simple_req(None);
        req.to = &to;
        let start = StdInstant::now();
        let res = send_on_stream(
            client_io,
            false,
            Instant::now() + Duration::from_secs(10),
            &req,
        )
        .await;
        let elapsed = start.elapsed();
        assert_eq!(res, Ok(Delivered { status: 250 }));
        assert!(
            elapsed < Duration::from_secs(4),
            "QUIT stall must be capped at 2 s well inside the 10 s deadline; took {elapsed:?}"
        );
    }

    // 2. 550 to RCPT TO, then server sits silent on QUIT.
    {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut()
                .write_all(b"550 No such user\r\n")
                .await
                .unwrap();
            let _ = read_crlf_line(&mut r).await; // QUIT
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let mut req = simple_req(None);
        req.to = &to;
        let start = StdInstant::now();
        let res = send_on_stream(
            client_io,
            false,
            Instant::now() + Duration::from_secs(5),
            &req,
        )
        .await;
        let elapsed = start.elapsed();
        assert_eq!(
            res,
            Err(SendError::Permanent {
                reason: Reason::Status(550)
            })
        );
        assert!(
            elapsed < Duration::from_secs(4),
            "550-then-silent-QUIT must finish within the 2 s QUIT cap; took {elapsed:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Bounded reads (endless line, 65 lines, 1,001-byte line, 70 KiB total)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bounded_reads_reject_endless_line_line_limit_line_count_and_total_cap() {
    let to = vec!["alice@example.net".to_string()];

    // 1. Endless line on loopback TCP: Permanent { Protocol } within 2 s, server writes < 2 MiB.
    {
        // Linux lets a loopback socket's send buffer grow to 4 MB, which would count as written though the client never
        // read it. An accepted socket takes over the listener's fixed size.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_send_buffer_size(128 * 1024).unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = socket.listen(1).unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let mut written = 0usize;
            if tcp.write_all(b"220 ").await.is_ok() {
                written += 4;
                let chunk = vec![b'A'; 64 * 1024];
                for _ in 0..256 {
                    match tcp.write(&chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => written += n,
                    }
                }
            }
            written
        });

        let mut req = simple_req(None);
        req.to = &to;
        let start = StdInstant::now();
        let res = send_over_tcp(
            "127.0.0.1",
            addr.port(),
            SmtpSecurity::None,
            Duration::from_secs(2),
            Duration::from_secs(10),
            &req,
        )
        .await;
        let elapsed = start.elapsed();
        assert_eq!(
            res,
            Err(SendError::Permanent {
                reason: Reason::Protocol
            })
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "endless line must fail within 2 s; took {elapsed:?}"
        );
        let written = server.await.unwrap();
        assert!(
            written < 2 * 1024 * 1024,
            "server wrote {written} bytes before failure; expected < 2 MiB"
        );
    }

    // 2. 65 reply lines -> Permanent { Protocol } (while 64 lines passes).
    {
        let (client_io, mut server_io) = tokio::io::duplex(16 * 1024);
        tokio::spawn(async move {
            for _ in 0..64 {
                let _ = server_io.write_all(b"220-line\r\n").await;
            }
            let _ = server_io.write_all(b"220 last\r\n").await;
        });

        let mut req = simple_req(None);
        req.to = &to;
        let res = send_on_stream(
            client_io,
            false,
            Instant::now() + Duration::from_secs(2),
            &req,
        )
        .await;
        assert_eq!(
            res,
            Err(SendError::Permanent {
                reason: Reason::Protocol
            })
        );
    }

    // 3. Exact 64 reply lines passes.
    {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            for _ in 0..63 {
                r.get_mut().write_all(b"220-line\r\n").await.unwrap();
            }
            r.get_mut().write_all(b"220 last\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 ok\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 ok\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 ok\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"354 go\r\n").await.unwrap();
            let _ = read_data_block(&mut r).await;
            r.get_mut().write_all(b"250 queued\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            let _ = r.get_mut().write_all(b"221 bye\r\n").await;
        });

        let mut req = simple_req(None);
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Ok(Delivered { status: 250 })
        );
    }

    // 4. 1,001-byte line (999 + CRLF) -> Permanent { Protocol }, while 1,000-byte line passes.
    {
        let (client_io, mut server_io) = tokio::io::duplex(16 * 1024);
        tokio::spawn(async move {
            let mut line = b"220 ".to_vec();
            line.extend(std::iter::repeat_n(b'x', 995)); // 4 + 995 + 2 = 1001 bytes
            line.extend_from_slice(b"\r\n");
            assert_eq!(line.len(), 1001);
            let _ = server_io.write_all(&line).await;
        });
        let mut req = simple_req(None);
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Err(SendError::Permanent {
                reason: Reason::Protocol
            })
        );
    }
    {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            let mut line = b"220 ".to_vec();
            line.extend(std::iter::repeat_n(b'x', 994)); // 4 + 994 + 2 = 1000 bytes
            line.extend_from_slice(b"\r\n");
            assert_eq!(line.len(), 1000);
            r.get_mut().write_all(&line).await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 ok\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 ok\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 ok\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"354 go\r\n").await.unwrap();
            let _ = read_data_block(&mut r).await;
            r.get_mut().write_all(b"250 ok\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            let _ = r.get_mut().write_all(b"221 bye\r\n").await;
        });
        let mut req = simple_req(None);
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Ok(Delivered { status: 250 })
        );
    }

    // 5. 70 KiB spread over valid 900-byte lines -> Permanent { Protocol }.
    {
        let (client_io, server_io) = tokio::io::duplex(128 * 1024);
        tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            let pad = "x".repeat(894);
            // 50 lines * 900 bytes = 45,000 bytes in greeting.
            for _ in 0..49 {
                let _ = r
                    .get_mut()
                    .write_all(format!("220-{pad}\r\n").as_bytes())
                    .await;
            }
            let _ = r
                .get_mut()
                .write_all(format!("220 {pad}\r\n").as_bytes())
                .await;
            let _ = read_crlf_line(&mut r).await;
            // 30 lines * 900 bytes = 27,000 bytes in EHLO (total 72,000 > 65,536).
            for _ in 0..29 {
                if r.get_mut()
                    .write_all(format!("250-{pad}\r\n").as_bytes())
                    .await
                    .is_err()
                {
                    return;
                }
            }
            let _ = r
                .get_mut()
                .write_all(format!("250 {pad}\r\n").as_bytes())
                .await;
        });

        let mut req = simple_req(None);
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Err(SendError::Permanent {
                reason: Reason::Protocol
            })
        );
    }
}

// ---------------------------------------------------------------------------
// Reply parsing edge cases
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reply_parsing_non_utf8_mismatched_codes_bad_codes_cut_line_and_mixed_case_ehlo() {
    let to = vec!["alice@example.net".to_string()];

    // Non-UTF-8 greeting with None -> Permanent { Protocol } (never Tls).
    for bad_reply in [
        b"\xff\xfe\xfd garbage\r\n".as_slice(),
        b"220-first\r\n221 mismatched\r\n".as_slice(),
        b"199 too low\r\n".as_slice(),
        b"25 short\r\n".as_slice(),
        b"2200 four digits\r\n".as_slice(),
    ] {
        let (client_io, mut server_io) = tokio::io::duplex(1024);
        let bytes = bad_reply.to_vec();
        tokio::spawn(async move {
            let _ = server_io.write_all(&bytes).await;
        });
        let mut req = simple_req(None);
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Err(SendError::Permanent {
                reason: Reason::Protocol
            }),
            "expected Permanent{{Protocol}} for reply {:?}",
            bad_reply
        );
    }

    // Cut line (EOF mid-line without LF) -> Retryable { Protocol }.
    for cut in [b"220 partial".as_slice(), b"NOT-SMTP".as_slice()] {
        let (client_io, mut server_io) = tokio::io::duplex(1024);
        let bytes = cut.to_vec();
        tokio::spawn(async move {
            let _ = server_io.write_all(&bytes).await;
            let _ = server_io.shutdown().await;
        });
        let mut req = simple_req(None);
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Err(SendError::Retryable {
                reason: Reason::Protocol,
                retry_after: None
            })
        );
    }

    // Valid code followed by non-UTF-8 text + multi-line EHLO with mixed-case keywords + bare 3-digit reply.
    {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            r.get_mut()
                .write_all(b"220 \xff\xfe non-utf8-banner\r\n")
                .await
                .unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut()
                .write_all(b"250-loopback.test\r\n250-8bItMiMe\r\n250 aUtH pLaIn LoGiN\r\n")
                .await
                .unwrap();
            let auth_line = read_crlf_line(&mut r).await.unwrap();
            assert!(auth_line.starts_with("AUTH PLAIN "));
            r.get_mut().write_all(b"235\r\n").await.unwrap(); // bare 3-digit code with no space
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250\n").await.unwrap(); // LF without CR
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"354\r\n").await.unwrap();
            let _ = read_data_block(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            let _ = r.get_mut().write_all(b"221\r\n").await;
        });

        let creds = SmtpCredentials {
            username: "u".to_string(),
            password: "p".to_string(),
        };
        let mut req = simple_req(Some(&creds));
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Ok(Delivered { status: 250 })
        );
    }
}

// ---------------------------------------------------------------------------
// AUTH edge cases
// ---------------------------------------------------------------------------

#[tokio::test]
async fn auth_edge_cases_535_454_unexpected_334_and_no_password_without_auth() {
    let to = vec!["alice@example.net".to_string()];
    let creds = SmtpCredentials {
        username: "auth-user".to_string(),
        password: "SUPER_SECRET_PASSWORD".to_string(),
    };

    // 1. 535 to AUTH PLAIN -> Permanent { Auth }.
    // 2. 454 to AUTH PLAIN -> Retryable { Status(454) }.
    // 3. 334 answering AUTH PLAIN -> Permanent { Auth }.
    for (auth_reply, expected) in [
        (
            "535 Invalid credentials\r\n",
            SendError::Permanent {
                reason: Reason::Auth,
            },
        ),
        (
            "454 Temporary authentication failure\r\n",
            SendError::Retryable {
                reason: Reason::Status(454),
                retry_after: None,
            },
        ),
        (
            "334 unexpected challenge\r\n",
            SendError::Permanent {
                reason: Reason::Auth,
            },
        ),
    ] {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut()
                .write_all(b"250-test\r\n250 AUTH PLAIN\r\n")
                .await
                .unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(auth_reply.as_bytes()).await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
        });

        let mut req = simple_req(Some(&creds));
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Err(expected)
        );
    }

    // 4. Third 334 in AUTH LOGIN -> Permanent { Auth }.
    {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut()
                .write_all(b"250-test\r\n250 AUTH LOGIN\r\n")
                .await
                .unwrap();
            let _ = read_crlf_line(&mut r).await; // AUTH LOGIN
            r.get_mut()
                .write_all(b"334 VXNlcm5hbWU6\r\n")
                .await
                .unwrap();
            let _ = read_crlf_line(&mut r).await; // user
            r.get_mut()
                .write_all(b"334 UGFzc3dvcmQ6\r\n")
                .await
                .unwrap();
            let _ = read_crlf_line(&mut r).await; // pass
            r.get_mut().write_all(b"334 extra\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await; // QUIT
            let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
        });

        let mut req = simple_req(Some(&creds));
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Err(SendError::Permanent {
                reason: Reason::Auth
            })
        );
    }

    // 5. No AUTH offered -> Permanent { Auth } and password is never written.
    {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let server = tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            let mut transcript = Vec::new();
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            transcript.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut()
                .write_all(b"250-test\r\n250 SIZE 10485760\r\n")
                .await
                .unwrap();
            while let Some(line) = read_crlf_line(&mut r).await {
                transcript.push(line.clone());
                if line.eq_ignore_ascii_case("QUIT\r\n") {
                    let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
                    break;
                }
            }
            transcript
        });

        let mut req = simple_req(Some(&creds));
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Err(SendError::Permanent {
                reason: Reason::Auth
            })
        );

        let transcript = server.await.unwrap();
        assert_eq!(transcript, vec!["EHLO example.net\r\n", "QUIT\r\n"]);
        let joined = transcript.concat();
        assert!(!joined.contains(&creds.password));
        assert!(!joined.contains(&STANDARD.encode(creds.password.as_bytes())));
    }
}

// ---------------------------------------------------------------------------
// Dot lines, 7-bit / 998-byte message validation, and CR/LF command guard
// ---------------------------------------------------------------------------

#[tokio::test]
async fn dot_lines_stuffing_and_message_prechecks() {
    let dot_msg = b"From: nvr@example.net\r\nTo: alice@example.net\r\n\r\n.\r\n..\r\n.x";
    let encoded = encode_smtp_data(dot_msg);
    assert!(encoded.ends_with(b"\r\n.\r\n"));
    assert_eq!(
        encoded,
        b"From: nvr@example.net\r\nTo: alice@example.net\r\n\r\n..\r\n...\r\n..x\r\n.\r\n"
    );
    assert_eq!(unstuff_data_block(&encoded), dot_msg);

    // Messages already ending in CRLF get `.\r\n` with no extra empty line; others get `\r\n.\r\n`.
    assert_eq!(encode_smtp_data(b"a\r\nb\r\n"), b"a\r\nb\r\n.\r\n");
    assert_eq!(encode_smtp_data(b"a\r\nb"), b"a\r\nb\r\n.\r\n");
    assert_eq!(encode_smtp_data(b""), b"\r\n.\r\n");

    // A message with a picture (whose lettre formatted() ends in CRLF) arrives byte-equal
    // to formatted() after removing dot-stuffing and the `.\r\n` terminator.
    {
        let cfg = crate::EmailConfig {
            host: "127.0.0.1".to_string(),
            port: 2525,
            security: crate::EmailSecurity::None,
            username: None,
            password: None,
            from: "nvr@example.net".to_string(),
            to: vec!["alice@example.net".to_string()],
        };
        let email = crate::Email::new(cfg).unwrap();
        let notif = crate::Notification {
            id: "pic-crlf-1".to_string(),
            time_us: 1_700_000_000_000_000,
            title: "Picture test".to_string(),
            body: "Line 1\n.dot-line".to_string(),
            link: None,
            priority: crate::Priority::Normal,
            tags: Vec::new(),
            image: Some(crate::Image {
                bytes: bytes::Bytes::from_static(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9]),
                media_type: crate::ImageType::Jpeg,
                width: 320,
                height: 240,
            }),
            event: serde_json::Value::Null,
        };
        let formatted = email.build_message(&notif).unwrap().formatted();
        assert!(formatted.ends_with(b"\r\n"));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut r = BufReader::new(tcp);
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"354 Go\r\n").await.unwrap();
            let mut received = Vec::new();
            let mut line = Vec::new();
            loop {
                line.clear();
                let n = r.read_until(b'\n', &mut line).await.unwrap();
                assert!(n > 0);
                if line == b".\r\n" {
                    break;
                }
                if let Some(unstuffed) = line.strip_prefix(b"..") {
                    received.push(b'.');
                    received.extend_from_slice(unstuffed);
                } else {
                    received.extend_from_slice(&line);
                }
            }
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
            received
        });

        let to = vec!["alice@example.net".to_string()];
        let req = SmtpRequest {
            ehlo_domain: "example.net",
            from: "nvr@example.net",
            to: &to,
            credentials: None,
            message: &formatted,
        };
        assert_eq!(
            send_over_tcp(
                "127.0.0.1",
                addr.port(),
                SmtpSecurity::None,
                Duration::from_secs(2),
                Duration::from_secs(2),
                &req,
            )
            .await,
            Ok(Delivered { status: 250 })
        );
        let received = server.await.unwrap();
        assert_eq!(received, formatted);
    }

    // Send dot_msg through the full client and verify byte-equal arrival after unstuffing.
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let server = tokio::spawn(async move {
        let mut r = BufReader::new(server_io);
        r.get_mut().write_all(b"220 test\r\n").await.unwrap();
        let _ = read_crlf_line(&mut r).await;
        r.get_mut().write_all(b"250 test\r\n").await.unwrap();
        let _ = read_crlf_line(&mut r).await;
        r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
        let _ = read_crlf_line(&mut r).await;
        r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
        let _ = read_crlf_line(&mut r).await;
        r.get_mut().write_all(b"354 Go\r\n").await.unwrap();
        let wire = read_data_block(&mut r).await;
        r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
        let _ = read_crlf_line(&mut r).await;
        let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
        wire
    });

    let to = vec!["alice@example.net".to_string()];
    let req = SmtpRequest {
        ehlo_domain: "example.net",
        from: "nvr@example.net",
        to: &to,
        credentials: None,
        message: dot_msg,
    };
    assert_eq!(
        send_on_stream(
            client_io,
            false,
            Instant::now() + Duration::from_secs(2),
            &req,
        )
        .await,
        Ok(Delivered { status: 250 })
    );
    let wire = server.await.unwrap();
    assert!(wire.ends_with(b"\r\n.\r\n"));
    assert_eq!(unstuff_data_block(&wire), dot_msg);

    // 8-bit message, NUL byte, and 999-byte line are Invalid("message") before any connection.
    assert_eq!(
        validate_smtp_message(b"From: a@b\r\n\r\n\x80"),
        Err(SendError::Invalid("message"))
    );
    assert_eq!(
        validate_smtp_message(b"From: a@b\r\n\r\n\x00"),
        Err(SendError::Invalid("message"))
    );
    let line_998 = vec![b'a'; 998];
    assert_eq!(validate_smtp_message(&line_998), Ok(()));
    let line_999 = vec![b'a'; 999];
    assert_eq!(
        validate_smtp_message(&line_999),
        Err(SendError::Invalid("message"))
    );

    // Verify send_over_tcp fails Invalid("message") or Invalid("from") without opening a connection.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bad_msg_req = SmtpRequest {
        ehlo_domain: "example.net",
        from: "nvr@example.net",
        to: &to,
        credentials: None,
        message: &line_999,
    };
    assert_eq!(
        send_over_tcp(
            "127.0.0.1",
            addr.port(),
            SmtpSecurity::None,
            Duration::from_secs(2),
            Duration::from_secs(2),
            &bad_msg_req,
        )
        .await,
        Err(SendError::Invalid("message"))
    );

    let crlf_from_req = SmtpRequest {
        ehlo_domain: "example.net",
        from: "nvr@example.net\r\nRSET",
        to: &to,
        credentials: None,
        message: SIMPLE_MESSAGE,
    };
    assert_eq!(
        send_over_tcp(
            "127.0.0.1",
            addr.port(),
            SmtpSecurity::None,
            Duration::from_secs(2),
            Duration::from_secs(2),
            &crlf_from_req,
        )
        .await,
        Err(SendError::Invalid("from"))
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err(),
        "server must receive no connection on pre-check failure"
    );
}

// ---------------------------------------------------------------------------
// Remaining Group 5 cases: 421, 451, 550 (no DATA), 552, timeout, close, closed port, TLS handshake timeout
// ---------------------------------------------------------------------------

#[tokio::test]
async fn remaining_group5_outcomes_and_connect_timeout() {
    let to = vec![
        "alice@example.net".to_string(),
        "bob@example.org".to_string(),
    ];

    // 421 greeting.
    {
        let (client_io, mut server_io) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            let _ = server_io.write_all(b"421 Busy\r\n").await;
        });
        let mut req = simple_req(None);
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Err(SendError::Retryable {
                reason: Reason::Status(421),
                retry_after: None
            })
        );
    }

    // 451 MAIL FROM.
    {
        let (client_io, server_io) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"451 Temp fail\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
        });
        let mut req = simple_req(None);
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Err(SendError::Retryable {
                reason: Reason::Status(451),
                retry_after: None
            })
        );
    }

    // 550 second RCPT TO -> Permanent { Status(550) }, no DATA.
    {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            let mut cmds = Vec::new();
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            cmds.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"250 test\r\n").await.unwrap();
            cmds.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            cmds.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"250 First OK\r\n").await.unwrap();
            cmds.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"550 Unknown\r\n").await.unwrap();
            while let Some(line) = read_crlf_line(&mut r).await {
                cmds.push(line.clone());
                if line.eq_ignore_ascii_case("QUIT\r\n") {
                    let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
                    break;
                }
            }
            cmds
        });
        let mut req = simple_req(None);
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Err(SendError::Permanent {
                reason: Reason::Status(550)
            })
        );
        let cmds = server.await.unwrap();
        assert!(!cmds.iter().any(|c| c.eq_ignore_ascii_case("DATA\r\n")));
    }

    // 552 at end of message.
    {
        let (client_io, server_io) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"354 Go\r\n").await.unwrap();
            let _ = read_data_block(&mut r).await;
            r.get_mut().write_all(b"552 Over quota\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
        });
        let mut req = simple_req(None);
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Err(SendError::Permanent {
                reason: Reason::Status(552)
            })
        );
    }

    // Closed port -> Retryable { Connect }.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut req = simple_req(None);
        req.to = &to;
        assert_eq!(
            send_over_tcp(
                "127.0.0.1",
                closed_port,
                SmtpSecurity::None,
                Duration::from_secs(2),
                Duration::from_secs(2),
                &req,
            )
            .await,
            Err(SendError::Retryable {
                reason: Reason::Connect,
                retry_after: None
            })
        );
    }

    // Implicit TLS handshake stall is bounded by the connect timeout.
    {
        let (_acceptor, tls_state) = generate_loopback_tls();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (_tcp, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let mut req = simple_req(None);
        req.to = &to;
        let start = StdInstant::now();
        let res = send_over_tcp(
            "127.0.0.1",
            addr.port(),
            SmtpSecurity::Tls(&tls_state),
            Duration::from_millis(200),
            Duration::from_secs(10),
            &req,
        )
        .await;
        assert_eq!(
            res,
            Err(SendError::Retryable {
                reason: Reason::Timeout,
                retry_after: None
            })
        );
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}

#[tokio::test]
async fn unsolicited_reply_ends_the_exchange() {
    let to = vec!["alice@example.net".to_string()];
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);

    let server = tokio::spawn(async move {
        let mut r = BufReader::new(server_io);
        let mut received = Vec::new();
        r.get_mut().write_all(b"220 test\r\n").await.unwrap();

        if let Some(ehlo) = read_crlf_line(&mut r).await {
            received.push(ehlo);
        }
        // Send EHLO reply plus an unsolicited extra reply in one write.
        r.get_mut()
            .write_all(b"250 x\r\n250 early\r\n")
            .await
            .unwrap();
        r.get_mut().flush().await.unwrap();

        // If the client continued anyway, answer MAIL with 250 and RCPT with 550.
        while let Some(line) = read_crlf_line(&mut r).await {
            let upper = line.to_ascii_uppercase();
            received.push(line);
            if upper.starts_with("MAIL FROM:") {
                let _ = r.get_mut().write_all(b"250 OK\r\n").await;
            } else if upper.starts_with("RCPT TO:") {
                let _ = r.get_mut().write_all(b"550 No such user\r\n").await;
            } else if upper == "QUIT\r\n" {
                let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
                break;
            }
        }
        received
    });

    let mut req = simple_req(None);
    req.to = &to;
    let res = send_on_stream(
        client_io,
        false,
        Instant::now() + Duration::from_secs(2),
        &req,
    )
    .await;
    assert_eq!(
        res,
        Err(SendError::Retryable {
            reason: Reason::Protocol,
            retry_after: None
        })
    );

    let received = server.await.unwrap();
    assert_eq!(received, vec!["EHLO example.net\r\n"]);
    assert!(!received.iter().any(|c| c.eq_ignore_ascii_case("DATA\r\n")));
    assert!(!received.iter().any(|c| c.eq_ignore_ascii_case("QUIT\r\n")));
}

#[tokio::test]
async fn unexpected_code_still_sends_quit() {
    let to = vec!["alice@example.net".to_string()];
    let (client_io, server_io) = tokio::io::duplex(4096);

    let server = tokio::spawn(async move {
        let mut r = BufReader::new(server_io);
        let mut received = Vec::new();
        r.get_mut().write_all(b"220 test\r\n").await.unwrap();
        received.push(read_crlf_line(&mut r).await.unwrap());
        r.get_mut().write_all(b"250 test\r\n").await.unwrap();
        received.push(read_crlf_line(&mut r).await.unwrap()); // MAIL FROM
        r.get_mut().write_all(b"354 odd\r\n").await.unwrap();
        while let Some(line) = read_crlf_line(&mut r).await {
            received.push(line.clone());
            if line.eq_ignore_ascii_case("QUIT\r\n") {
                let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
                break;
            }
        }
        received
    });

    let mut req = simple_req(None);
    req.to = &to;
    let res = send_on_stream(
        client_io,
        false,
        Instant::now() + Duration::from_secs(2),
        &req,
    )
    .await;
    assert_eq!(
        res,
        Err(SendError::Permanent {
            reason: Reason::Protocol
        })
    );

    let received = server.await.unwrap();
    assert_eq!(
        received,
        vec![
            "EHLO example.net\r\n",
            "MAIL FROM:<nvr@example.net>\r\n",
            "QUIT\r\n",
        ]
    );
}

#[tokio::test]
async fn exact_64_kib_total_read_boundary() {
    let to = vec!["alice@example.net".to_string()];

    for (extra_byte, expect_ok) in [(0usize, true), (1usize, false)] {
        let (client_io, server_io) = tokio::io::duplex(128 * 1024);
        tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            let mut sent = 0usize;

            // 64 lines of exactly 1,000 bytes = 64,000 bytes.
            let pad_1000 = "x".repeat(994);
            for i in 0..64 {
                let sep = if i == 63 { ' ' } else { '-' };
                let line = format!("220{sep}{pad_1000}\r\n");
                assert_eq!(line.len(), 1_000);
                sent += line.len();
                r.get_mut().write_all(line.as_bytes()).await.unwrap();
            }
            let _ = read_crlf_line(&mut r).await;

            // EHLO: 1 line of 1,000 bytes -> 65,000 bytes.
            let ehlo = format!("250 {pad_1000}\r\n");
            assert_eq!(ehlo.len(), 1_000);
            sent += ehlo.len();
            r.get_mut().write_all(ehlo.as_bytes()).await.unwrap();
            let _ = read_crlf_line(&mut r).await;

            // MAIL, RCPT, DATA: 3 replies of 106 bytes each -> 65,318 bytes.
            let pad_100 = "y".repeat(100);
            for code in ["250", "250", "354"] {
                let line = format!("{code} {pad_100}\r\n");
                assert_eq!(line.len(), 106);
                sent += line.len();
                r.get_mut().write_all(line.as_bytes()).await.unwrap();
                if code == "354" {
                    let _ = read_data_block(&mut r).await;
                } else {
                    let _ = read_crlf_line(&mut r).await;
                }
            }

            // Final reply brings total to 65,536 + extra_byte.
            let target_len = (65_536 - sent) + extra_byte;
            let final_pad = "z".repeat(target_len - 6);
            let final_line = format!("250 {final_pad}\r\n");
            sent += final_line.len();
            assert_eq!(sent, 65_536 + extra_byte);
            let _ = r.get_mut().write_all(final_line.as_bytes()).await;
            let _ = read_crlf_line(&mut r).await;
        });

        let mut req = simple_req(None);
        req.to = &to;
        let res = send_on_stream(
            client_io,
            false,
            Instant::now() + Duration::from_secs(5),
            &req,
        )
        .await;
        if expect_ok {
            assert_eq!(res, Ok(Delivered { status: 250 }));
        } else {
            assert_eq!(
                res,
                Err(SendError::Permanent {
                    reason: Reason::Protocol
                })
            );
        }
    }
}

#[tokio::test]
async fn ehlo_capabilities_auth_equals_and_prefix_keywords() {
    let to = vec!["alice@example.net".to_string()];
    let creds = SmtpCredentials {
        username: "cap-user".to_string(),
        password: "cap-password".to_string(),
    };

    // 1. `250-AUTH=PLAIN LOGIN` offers PLAIN (preferred) and LOGIN.
    {
        let (client_io, server_io) = tokio::io::duplex(8 * 1024);
        let server = tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut()
                .write_all(b"250-test\r\n250-AUTH=PLAIN LOGIN\r\n250 SIZE 10485760\r\n")
                .await
                .unwrap();
            let auth_line = read_crlf_line(&mut r).await.unwrap();
            r.get_mut().write_all(b"235 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"354 Go\r\n").await.unwrap();
            let _ = read_data_block(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
            auth_line
        });

        let mut req = simple_req(Some(&creds));
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Ok(Delivered { status: 250 })
        );
        let auth_line = server.await.unwrap();
        let b64 = auth_line
            .strip_prefix("AUTH PLAIN ")
            .unwrap()
            .strip_suffix("\r\n")
            .unwrap();
        assert_eq!(
            STANDARD.decode(b64.as_bytes()).unwrap(),
            b"\0cap-user\0cap-password"
        );
    }

    // 2. `250-AUTH=OTHER LOGIN` also parses LOGIN from `AUTH=...`.
    {
        let (client_io, server_io) = tokio::io::duplex(8 * 1024);
        let server = tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut()
                .write_all(b"250-test\r\n250-AUTH=CRAM-MD5 LOGIN\r\n250 SIZE 10485760\r\n")
                .await
                .unwrap();
            let cmd = read_crlf_line(&mut r).await.unwrap();
            r.get_mut()
                .write_all(b"334 VXNlcm5hbWU6\r\n")
                .await
                .unwrap();
            let u = read_crlf_line(&mut r).await.unwrap();
            r.get_mut()
                .write_all(b"334 UGFzc3dvcmQ6\r\n")
                .await
                .unwrap();
            let p = read_crlf_line(&mut r).await.unwrap();
            r.get_mut().write_all(b"235 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            r.get_mut().write_all(b"354 Go\r\n").await.unwrap();
            let _ = read_data_block(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            let _ = read_crlf_line(&mut r).await;
            let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
            (cmd, u, p)
        });

        let mut req = simple_req(Some(&creds));
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Ok(Delivered { status: 250 })
        );
        let (cmd, u, p) = server.await.unwrap();
        assert_eq!(cmd, "AUTH LOGIN\r\n");
        assert_eq!(
            STANDARD.decode(u.trim_end().as_bytes()).unwrap(),
            b"cap-user"
        );
        assert_eq!(
            STANDARD.decode(p.trim_end().as_bytes()).unwrap(),
            b"cap-password"
        );
    }

    // 3. Prefix/suffix lookalikes (`AUTHPLAIN`, `PLAINX`, `STARTTLSX`, `X-STARTTLS`) offer nothing.
    let decoy_ehlo =
        b"250-test\r\n250-AUTHPLAIN\r\n250-AUTH PLAINX LOGINX\r\n250-STARTTLSX\r\n250 X-STARTTLS\r\n";

    // AUTH refuses without writing password.
    {
        let (client_io, server_io) = tokio::io::duplex(8 * 1024);
        let server = tokio::spawn(async move {
            let mut r = BufReader::new(server_io);
            let mut cmds = Vec::new();
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            cmds.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(decoy_ehlo).await.unwrap();
            while let Some(line) = read_crlf_line(&mut r).await {
                cmds.push(line.clone());
                if line.eq_ignore_ascii_case("QUIT\r\n") {
                    let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
                    break;
                }
            }
            cmds
        });

        let mut req = simple_req(Some(&creds));
        req.to = &to;
        assert_eq!(
            send_on_stream(
                client_io,
                false,
                Instant::now() + Duration::from_secs(2),
                &req,
            )
            .await,
            Err(SendError::Permanent {
                reason: Reason::Auth
            })
        );
        assert_eq!(
            server.await.unwrap(),
            vec!["EHLO example.net\r\n", "QUIT\r\n"]
        );
    }

    // STARTTLS refuses with Permanent { Tls } and sends only QUIT.
    {
        let (_acceptor, tls_state) = generate_loopback_tls();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut r = BufReader::new(tcp);
            let mut cmds = Vec::new();
            r.get_mut().write_all(b"220 test\r\n").await.unwrap();
            cmds.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(decoy_ehlo).await.unwrap();
            while let Some(line) = read_crlf_line(&mut r).await {
                cmds.push(line.clone());
                if line.eq_ignore_ascii_case("QUIT\r\n") {
                    let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
                    break;
                }
            }
            cmds
        });

        let mut req = simple_req(None);
        req.to = &to;
        assert_eq!(
            send_over_tcp(
                "127.0.0.1",
                addr.port(),
                SmtpSecurity::StartTls(&tls_state),
                Duration::from_secs(2),
                Duration::from_secs(2),
                &req,
            )
            .await,
            Err(SendError::Permanent {
                reason: Reason::Tls
            })
        );
        assert_eq!(
            server.await.unwrap(),
            vec!["EHLO example.net\r\n", "QUIT\r\n"]
        );
    }
}

#[tokio::test]
async fn starttls_multiline_220_with_injection_refused() {
    let (_acceptor, tls_state) = generate_loopback_tls();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut r = BufReader::new(tcp);
        r.get_mut().write_all(b"220 test\r\n").await.unwrap();
        assert_eq!(
            read_crlf_line(&mut r).await.unwrap(),
            "EHLO example.net\r\n"
        );
        r.get_mut()
            .write_all(b"250-test\r\n250 STARTTLS\r\n")
            .await
            .unwrap();
        assert_eq!(read_crlf_line(&mut r).await.unwrap(), "STARTTLS\r\n");

        // Multi-line 220- reply followed by injected plain-text bytes in the same write.
        r.get_mut()
            .write_all(b"220-Ready soon\r\n220 Ready now\r\n250 injected\r\n")
            .await
            .unwrap();
        r.get_mut().flush().await.unwrap();

        let mut leftover = Vec::new();
        let _ = r.read_to_end(&mut leftover).await;
        leftover
    });

    let to = vec!["alice@example.net".to_string()];
    let mut req = simple_req(None);
    req.to = &to;
    assert_eq!(
        send_over_tcp(
            "127.0.0.1",
            addr.port(),
            SmtpSecurity::StartTls(&tls_state),
            Duration::from_secs(2),
            Duration::from_secs(2),
            &req,
        )
        .await,
        Err(SendError::Permanent {
            reason: Reason::Tls
        })
    );
    assert!(server.await.unwrap().is_empty());
}

#[tokio::test]
async fn transcripts_remaining_four_combinations() {
    let to = vec!["alice@example.net".to_string()];
    let creds = SmtpCredentials {
        username: "combo-user".to_string(),
        password: "combo-password".to_string(),
    };
    let (acceptor, tls_state) = generate_loopback_tls();

    // 1. Tls without credentials.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let acc = acceptor.clone();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let tls_stream = acc.accept(tcp).await.unwrap();
            let mut r = BufReader::new(tls_stream);
            let mut lines = Vec::new();
            r.get_mut().write_all(b"220 tls\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"250 tls\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"354 Go\r\n").await.unwrap();
            let _ = read_data_block(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
            lines
        });

        let mut req = simple_req(None);
        req.to = &to;
        assert_eq!(
            send_over_tcp(
                "127.0.0.1",
                addr.port(),
                SmtpSecurity::Tls(&tls_state),
                Duration::from_secs(2),
                Duration::from_secs(5),
                &req,
            )
            .await,
            Ok(Delivered { status: 250 })
        );
        assert_eq!(
            server.await.unwrap(),
            vec![
                "EHLO example.net\r\n",
                "MAIL FROM:<nvr@example.net>\r\n",
                "RCPT TO:<alice@example.net>\r\n",
                "DATA\r\n",
                "QUIT\r\n",
            ]
        );
    }

    // 2. StartTls without credentials.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let acc = acceptor.clone();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut r = BufReader::new(tcp);
            let mut pre = Vec::new();
            r.get_mut().write_all(b"220 stls\r\n").await.unwrap();
            pre.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut()
                .write_all(b"250-stls\r\n250 STARTTLS\r\n")
                .await
                .unwrap();
            pre.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"220 Go\r\n").await.unwrap();
            r.get_mut().flush().await.unwrap();

            let tls_stream = acc.accept(r.into_inner()).await.unwrap();
            let mut tr = BufReader::new(tls_stream);
            let mut post = Vec::new();
            post.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut().write_all(b"250 stls\r\n").await.unwrap();
            post.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            post.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            post.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut().write_all(b"354 Go\r\n").await.unwrap();
            let _ = read_data_block(&mut tr).await;
            tr.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            post.push(read_crlf_line(&mut tr).await.unwrap());
            let _ = tr.get_mut().write_all(b"221 Bye\r\n").await;
            (pre, post)
        });

        let mut req = simple_req(None);
        req.to = &to;
        assert_eq!(
            send_over_tcp(
                "127.0.0.1",
                addr.port(),
                SmtpSecurity::StartTls(&tls_state),
                Duration::from_secs(2),
                Duration::from_secs(5),
                &req,
            )
            .await,
            Ok(Delivered { status: 250 })
        );
        let (pre, post) = server.await.unwrap();
        assert_eq!(pre, vec!["EHLO example.net\r\n", "STARTTLS\r\n"]);
        assert_eq!(
            post,
            vec![
                "EHLO example.net\r\n",
                "MAIL FROM:<nvr@example.net>\r\n",
                "RCPT TO:<alice@example.net>\r\n",
                "DATA\r\n",
                "QUIT\r\n",
            ]
        );
    }

    // 3. StartTls with PLAIN.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let acc = acceptor.clone();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut r = BufReader::new(tcp);
            let mut pre = Vec::new();
            r.get_mut().write_all(b"220 stls\r\n").await.unwrap();
            pre.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut()
                .write_all(b"250-stls\r\n250 STARTTLS\r\n")
                .await
                .unwrap();
            pre.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"220 Go\r\n").await.unwrap();
            r.get_mut().flush().await.unwrap();

            let tls_stream = acc.accept(r.into_inner()).await.unwrap();
            let mut tr = BufReader::new(tls_stream);
            let mut post = Vec::new();
            post.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut()
                .write_all(b"250-stls\r\n250 AUTH PLAIN\r\n")
                .await
                .unwrap();
            post.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut().write_all(b"235 OK\r\n").await.unwrap();
            post.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            post.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            post.push(read_crlf_line(&mut tr).await.unwrap());
            tr.get_mut().write_all(b"354 Go\r\n").await.unwrap();
            let _ = read_data_block(&mut tr).await;
            tr.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            post.push(read_crlf_line(&mut tr).await.unwrap());
            let _ = tr.get_mut().write_all(b"221 Bye\r\n").await;
            (pre, post)
        });

        let mut req = simple_req(Some(&creds));
        req.to = &to;
        assert_eq!(
            send_over_tcp(
                "127.0.0.1",
                addr.port(),
                SmtpSecurity::StartTls(&tls_state),
                Duration::from_secs(2),
                Duration::from_secs(5),
                &req,
            )
            .await,
            Ok(Delivered { status: 250 })
        );
        let (pre, post) = server.await.unwrap();
        assert_eq!(pre, vec!["EHLO example.net\r\n", "STARTTLS\r\n"]);
        assert_eq!(post[0], "EHLO example.net\r\n");
        let b64 = post[1]
            .strip_prefix("AUTH PLAIN ")
            .unwrap()
            .strip_suffix("\r\n")
            .unwrap();
        assert_eq!(
            STANDARD.decode(b64.as_bytes()).unwrap(),
            b"\0combo-user\0combo-password"
        );
        assert_eq!(
            &post[2..],
            &[
                "MAIL FROM:<nvr@example.net>\r\n",
                "RCPT TO:<alice@example.net>\r\n",
                "DATA\r\n",
                "QUIT\r\n",
            ]
        );
    }

    // 4. Tls with LOGIN.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let tls_stream = acceptor.accept(tcp).await.unwrap();
            let mut r = BufReader::new(tls_stream);
            let mut lines = Vec::new();
            r.get_mut().write_all(b"220 tls\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut()
                .write_all(b"250-tls\r\n250 AUTH LOGIN\r\n")
                .await
                .unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut()
                .write_all(b"334 VXNlcm5hbWU6\r\n")
                .await
                .unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut()
                .write_all(b"334 UGFzc3dvcmQ6\r\n")
                .await
                .unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"235 OK\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            r.get_mut().write_all(b"354 Go\r\n").await.unwrap();
            let _ = read_data_block(&mut r).await;
            r.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            lines.push(read_crlf_line(&mut r).await.unwrap());
            let _ = r.get_mut().write_all(b"221 Bye\r\n").await;
            lines
        });

        let mut req = simple_req(Some(&creds));
        req.to = &to;
        assert_eq!(
            send_over_tcp(
                "127.0.0.1",
                addr.port(),
                SmtpSecurity::Tls(&tls_state),
                Duration::from_secs(2),
                Duration::from_secs(5),
                &req,
            )
            .await,
            Ok(Delivered { status: 250 })
        );
        let lines = server.await.unwrap();
        assert_eq!(lines[0], "EHLO example.net\r\n");
        assert_eq!(lines[1], "AUTH LOGIN\r\n");
        assert_eq!(
            STANDARD.decode(lines[2].trim_end().as_bytes()).unwrap(),
            b"combo-user"
        );
        assert_eq!(
            STANDARD.decode(lines[3].trim_end().as_bytes()).unwrap(),
            b"combo-password"
        );
        assert_eq!(
            &lines[4..],
            &[
                "MAIL FROM:<nvr@example.net>\r\n",
                "RCPT TO:<alice@example.net>\r\n",
                "DATA\r\n",
                "QUIT\r\n",
            ]
        );
    }
}
