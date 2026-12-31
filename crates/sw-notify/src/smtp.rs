use std::fmt;
use std::future::Future;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant;

use crate::tls::{
    TlsState, classify_post_handshake_io_error, classify_tcp_connect_error,
    classify_tls_handshake_error,
};
use crate::types::{Delivered, REDACTED, Reason, SendError};

/// Maximum length of a single SMTP reply line, including its LF/CRLF ending.
pub(crate) const MAX_REPLY_LINE_BYTES: usize = 1_000;
/// Maximum number of lines in a single SMTP reply.
pub(crate) const MAX_REPLY_LINES: usize = 64;
/// Maximum total bytes read from the peer across one send.
pub(crate) const MAX_TOTAL_READ_BYTES: usize = 64 * 1024;
/// Maximum line length (excluding CRLF) allowed in an outgoing 7-bit SMTP message (RFC 5321).
pub(crate) const MAX_MESSAGE_LINE_BYTES: usize = 998;
/// Maximum time spent waiting for a best-effort `QUIT` exchange after the outcome is settled.
const MAX_QUIT_TIMEOUT: Duration = Duration::from_secs(2);
/// Read chunk size used when filling the reader buffer.
const READ_CHUNK_BYTES: usize = 4_096;

/// Credentials for SMTP `AUTH` (`PLAIN` or `LOGIN`).
#[derive(Clone)]
pub(crate) struct SmtpCredentials {
    pub(crate) username: String,
    pub(crate) password: String,
}

impl fmt::Debug for SmtpCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmtpCredentials")
            .field("username", &REDACTED)
            .field("password", &REDACTED)
            .finish()
    }
}

/// Transport security mode passed to the SMTP client.
pub(crate) enum SmtpSecurity<'a> {
    None,
    Tls(&'a TlsState),
    StartTls(&'a TlsState),
}

/// Parameters for a single SMTP delivery.
pub(crate) struct SmtpRequest<'a> {
    pub(crate) ehlo_domain: &'a str,
    pub(crate) from: &'a str,
    pub(crate) to: &'a [String],
    pub(crate) credentials: Option<&'a SmtpCredentials>,
    pub(crate) message: &'a [u8],
}

/// Validates that `message` is 7-bit ASCII (no NUL or bytes > 0x7F) and has no line over 998 bytes.
pub(crate) fn validate_smtp_message(message: &[u8]) -> Result<(), SendError> {
    let mut line_len = 0usize;
    let mut idx = 0usize;
    while let Some(&b) = message.get(idx) {
        if b == 0 || !b.is_ascii() {
            return Err(SendError::Invalid("message"));
        }
        if b == b'\r' {
            if message.get(idx + 1) == Some(&b'\n') {
                idx += 2;
            } else {
                idx += 1;
            }
            line_len = 0;
            continue;
        }
        if b == b'\n' {
            line_len = 0;
            idx += 1;
            continue;
        }
        line_len += 1;
        if line_len > MAX_MESSAGE_LINE_BYTES {
            return Err(SendError::Invalid("message"));
        }
        idx += 1;
    }
    Ok(())
}

/// Encodes `message` for SMTP `DATA`: normalizes every line ending to CRLF, dot-stuffs lines
/// starting with `.`, and terminates with `\r\n.\r\n`.
pub(crate) fn encode_smtp_data(message: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(message.len() + 16);
    let mut at_line_start = true;
    let mut idx = 0usize;

    while let Some(&b) = message.get(idx) {
        if b == b'\r' {
            out.push(b'\r');
            out.push(b'\n');
            if message.get(idx + 1) == Some(&b'\n') {
                idx += 2;
            } else {
                idx += 1;
            }
            at_line_start = true;
            continue;
        }
        if b == b'\n' {
            out.push(b'\r');
            out.push(b'\n');
            at_line_start = true;
            idx += 1;
            continue;
        }
        if at_line_start && b == b'.' {
            out.push(b'.');
        }
        out.push(b);
        at_line_start = false;
        idx += 1;
    }

    if out.ends_with(b"\r\n") {
        out.extend_from_slice(b".\r\n");
    } else {
        out.extend_from_slice(b"\r\n.\r\n");
    }
    out
}

/// Connects to `(host, port)` over TCP (and TLS when `SmtpSecurity::Tls` is selected) and
/// delivers one email message within `connect_timeout` and `send_timeout`.
pub(crate) async fn send_over_tcp(
    host: &str,
    port: u16,
    security: SmtpSecurity<'_>,
    connect_timeout: Duration,
    send_timeout: Duration,
    req: &SmtpRequest<'_>,
) -> Result<Delivered, SendError> {
    validate_request_inputs(req)?;

    let now = Instant::now();
    let deadline = now + send_timeout;
    let connect_deadline = std::cmp::min(deadline, now + connect_timeout);

    match security {
        SmtpSecurity::None => {
            let tcp = connect_tcp_with_deadline(host, port, connect_deadline).await?;
            send_on_stream_validated(tcp, false, deadline, req).await
        }
        SmtpSecurity::Tls(tls) => {
            let tls_stream = match tokio::time::timeout_at(connect_deadline, async {
                let tcp = TcpStream::connect((host, port))
                    .await
                    .map_err(|err| classify_tcp_connect_error(&err))?;
                tls.connector
                    .connect(tls.server_name.clone(), tcp)
                    .await
                    .map_err(|err| classify_tls_handshake_error(&err))
            })
            .await
            {
                Ok(Ok(stream)) => stream,
                Ok(Err(err)) => return Err(err),
                Err(_) => {
                    return Err(SendError::Retryable {
                        reason: Reason::Timeout,
                        retry_after: None,
                    });
                }
            };
            send_on_stream_validated(tls_stream, true, deadline, req).await
        }
        SmtpSecurity::StartTls(tls) => {
            let tcp = connect_tcp_with_deadline(host, port, connect_deadline).await?;
            send_on_stream_with_starttls_validated(tcp, deadline, req, move |plain| async move {
                tls.connector
                    .connect(tls.server_name.clone(), plain)
                    .await
                    .map_err(|err| classify_tls_handshake_error(&err))
            })
            .await
        }
    }
}

async fn connect_tcp_with_deadline(
    host: &str,
    port: u16,
    connect_deadline: Instant,
) -> Result<TcpStream, SendError> {
    match tokio::time::timeout_at(connect_deadline, TcpStream::connect((host, port))).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(err)) => Err(classify_tcp_connect_error(&err)),
        Err(_) => Err(SendError::Retryable {
            reason: Reason::Timeout,
            retry_after: None,
        }),
    }
}

/// Runs a complete plain or already-TLS-wrapped SMTP delivery on `stream` within `deadline`.
#[cfg(test)]
pub(crate) async fn send_on_stream<S>(
    stream: S,
    is_tls: bool,
    deadline: Instant,
    req: &SmtpRequest<'_>,
) -> Result<Delivered, SendError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    validate_request_inputs(req)?;
    send_on_stream_validated(stream, is_tls, deadline, req).await
}

async fn send_on_stream_validated<S>(
    stream: S,
    is_tls: bool,
    deadline: Instant,
    req: &SmtpRequest<'_>,
) -> Result<Delivered, SendError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut reader = SmtpReader::new(stream, is_tls, 0);

    let end = match tokio::time::timeout_at(deadline, async {
        match expect_greeting(&mut reader).await {
            Step::Continue(()) => {}
            Step::End(end) => return end,
        }
        let caps = match send_ehlo(&mut reader, req.ehlo_domain).await {
            Step::Continue(caps) => caps,
            Step::End(end) => return end,
        };
        finish_authenticated_delivery(&mut reader, &caps, req).await
    })
    .await
    {
        Ok(end) => end,
        Err(_) => {
            return Err(SendError::Retryable {
                reason: Reason::Timeout,
                retry_after: None,
            });
        }
    };

    finalize_exchange(&mut reader, deadline, end).await
}

/// Runs a `STARTTLS` SMTP delivery on `stream` for a pre-validated request, invoking `upgrade`
/// after `STARTTLS` succeeds and verifying that no plain-text bytes were buffered behind `220`.
async fn send_on_stream_with_starttls_validated<S, U, Fut, T>(
    stream: S,
    deadline: Instant,
    req: &SmtpRequest<'_>,
    upgrade: U,
) -> Result<Delivered, SendError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    T: AsyncRead + AsyncWrite + Unpin,
    U: FnOnce(S) -> Fut,
    Fut: Future<Output = Result<T, SendError>>,
{
    let mut plain_reader = SmtpReader::new(stream, false, 0);

    let pre_upgrade = match tokio::time::timeout_at(deadline, async {
        match expect_greeting(&mut plain_reader).await {
            Step::Continue(()) => {}
            Step::End(end) => return PreUpgrade::Done(end),
        }
        let caps = match send_ehlo(&mut plain_reader, req.ehlo_domain).await {
            Step::Continue(caps) => caps,
            Step::End(end) => return PreUpgrade::Done(end),
        };
        if !caps.starttls {
            return PreUpgrade::Done(ExchangeEnd::SendQuit(Err(SendError::Permanent {
                reason: Reason::Tls,
            })));
        }
        if let Err(err) = plain_reader.write_command(b"STARTTLS").await {
            return PreUpgrade::Done(ExchangeEnd::CloseNow(err));
        }
        let reply = match plain_reader.read_reply(false).await {
            Ok(reply) => reply,
            Err(err) => return PreUpgrade::Done(ExchangeEnd::CloseNow(err)),
        };
        match reply.code {
            220 => {
                // Any byte already buffered after the 220 line is injected plain text.
                // Refuse immediately and write nothing more, not even QUIT.
                if plain_reader.has_buffered_bytes() {
                    return PreUpgrade::Done(ExchangeEnd::CloseNow(SendError::Permanent {
                        reason: Reason::Tls,
                    }));
                }
                PreUpgrade::Upgrade
            }
            400..=499 => PreUpgrade::Done(ExchangeEnd::SendQuit(Err(SendError::Retryable {
                reason: Reason::Status(reply.code),
                retry_after: None,
            }))),
            500..=599 => PreUpgrade::Done(ExchangeEnd::SendQuit(Err(SendError::Permanent {
                reason: Reason::Status(reply.code),
            }))),
            _ => PreUpgrade::Done(ExchangeEnd::SendQuit(Err(SendError::Permanent {
                reason: Reason::Protocol,
            }))),
        }
    })
    .await
    {
        Ok(res) => res,
        Err(_) => {
            return Err(SendError::Retryable {
                reason: Reason::Timeout,
                retry_after: None,
            });
        }
    };

    match pre_upgrade {
        PreUpgrade::Done(end) => return finalize_exchange(&mut plain_reader, deadline, end).await,
        PreUpgrade::Upgrade => {}
    }

    let (plain_stream, total_read) = plain_reader.into_parts();
    let tls_stream = match tokio::time::timeout_at(deadline, upgrade(plain_stream)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => return Err(err),
        Err(_) => {
            return Err(SendError::Retryable {
                reason: Reason::Timeout,
                retry_after: None,
            });
        }
    };

    let mut tls_reader = SmtpReader::new(tls_stream, true, total_read);
    let end = match tokio::time::timeout_at(deadline, async {
        // Send EHLO again over TLS; only this second reply's keywords count.
        let caps = match send_ehlo(&mut tls_reader, req.ehlo_domain).await {
            Step::Continue(caps) => caps,
            Step::End(end) => return end,
        };
        finish_authenticated_delivery(&mut tls_reader, &caps, req).await
    })
    .await
    {
        Ok(end) => end,
        Err(_) => {
            return Err(SendError::Retryable {
                reason: Reason::Timeout,
                retry_after: None,
            });
        }
    };

    finalize_exchange(&mut tls_reader, deadline, end).await
}

fn validate_request_inputs(req: &SmtpRequest<'_>) -> Result<(), SendError> {
    if req.ehlo_domain.is_empty() || req.ehlo_domain.contains(['\r', '\n']) {
        return Err(SendError::Invalid("from"));
    }
    if req.from.is_empty() || req.from.contains(['\r', '\n']) {
        return Err(SendError::Invalid("from"));
    }
    if req.to.is_empty() {
        return Err(SendError::Invalid("to"));
    }
    for recipient in req.to {
        if recipient.is_empty() || recipient.contains(['\r', '\n']) {
            return Err(SendError::Invalid("to"));
        }
    }
    if let Some(creds) = req.credentials {
        if creds.username.contains(['\r', '\n', '\0']) {
            return Err(SendError::Invalid("username"));
        }
        if creds.password.contains('\0') {
            return Err(SendError::Invalid("password"));
        }
    }
    validate_smtp_message(req.message)?;
    Ok(())
}

enum PreUpgrade {
    Upgrade,
    Done(ExchangeEnd),
}

enum Step<T> {
    Continue(T),
    End(ExchangeEnd),
}

enum ExchangeEnd {
    /// Outcome is settled and the connection is still in sync; send best-effort QUIT.
    SendQuit(Result<Delivered, SendError>),
    /// Outcome is settled and the connection must be closed immediately without writing QUIT.
    CloseNow(SendError),
}

async fn finalize_exchange<S>(
    reader: &mut SmtpReader<S>,
    deadline: Instant,
    end: ExchangeEnd,
) -> Result<Delivered, SendError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match end {
        ExchangeEnd::SendQuit(outcome) => {
            let quit_deadline = std::cmp::min(deadline, Instant::now() + MAX_QUIT_TIMEOUT);
            let _ = tokio::time::timeout_at(quit_deadline, async {
                if reader.write_quit_unchecked().await.is_ok() {
                    let _ = reader.read_reply(false).await;
                }
                let _ = reader.shutdown().await;
            })
            .await;
            outcome
        }
        ExchangeEnd::CloseNow(err) => Err(err),
    }
}

async fn expect_greeting<S>(reader: &mut SmtpReader<S>) -> Step<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let reply = match reader.read_reply(false).await {
        Ok(reply) => reply,
        Err(err) => return Step::End(ExchangeEnd::CloseNow(err)),
    };
    match reply.code {
        220 => Step::Continue(()),
        400..=499 => Step::End(ExchangeEnd::SendQuit(Err(SendError::Retryable {
            reason: Reason::Status(reply.code),
            retry_after: None,
        }))),
        500..=599 => Step::End(ExchangeEnd::SendQuit(Err(SendError::Permanent {
            reason: Reason::Status(reply.code),
        }))),
        _ => Step::End(ExchangeEnd::SendQuit(Err(SendError::Permanent {
            reason: Reason::Protocol,
        }))),
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
struct EhloCapabilities {
    starttls: bool,
    auth_plain: bool,
    auth_login: bool,
}

impl EhloCapabilities {
    fn from_lines(lines: &[Vec<u8>]) -> Self {
        let mut caps = Self::default();
        for line in lines {
            let mut tokens = split_ascii_ws(line);
            let Some(keyword) = tokens.next() else {
                continue;
            };
            if keyword.eq_ignore_ascii_case(b"STARTTLS") {
                caps.starttls = true;
            } else if keyword.eq_ignore_ascii_case(b"AUTH") {
                for mech in tokens {
                    if mech.eq_ignore_ascii_case(b"PLAIN") {
                        caps.auth_plain = true;
                    } else if mech.eq_ignore_ascii_case(b"LOGIN") {
                        caps.auth_login = true;
                    }
                }
            } else if let Some((prefix, first_mech)) = keyword.split_at_checked(5)
                && prefix.eq_ignore_ascii_case(b"AUTH=")
                && !first_mech.is_empty()
            {
                // Some legacy servers emit `AUTH=PLAIN LOGIN`.
                for mech in std::iter::once(first_mech).chain(tokens) {
                    if mech.eq_ignore_ascii_case(b"PLAIN") {
                        caps.auth_plain = true;
                    } else if mech.eq_ignore_ascii_case(b"LOGIN") {
                        caps.auth_login = true;
                    }
                }
            }
        }
        caps
    }
}

fn split_ascii_ws(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|&b| b == b' ' || b == b'\t')
        .filter(|tok| !tok.is_empty())
}

async fn send_ehlo<S>(reader: &mut SmtpReader<S>, domain: &str) -> Step<EhloCapabilities>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let cmd = format!("EHLO {domain}");
    if let Err(err) = reader.write_command(cmd.as_bytes()).await {
        return Step::End(ExchangeEnd::CloseNow(err));
    }
    let reply = match reader.read_reply(true).await {
        Ok(reply) => reply,
        Err(err) => return Step::End(ExchangeEnd::CloseNow(err)),
    };
    match reply.code {
        250 => Step::Continue(EhloCapabilities::from_lines(&reply.ehlo_lines)),
        400..=499 => Step::End(ExchangeEnd::SendQuit(Err(SendError::Retryable {
            reason: Reason::Status(reply.code),
            retry_after: None,
        }))),
        500..=599 => Step::End(ExchangeEnd::SendQuit(Err(SendError::Permanent {
            reason: Reason::Status(reply.code),
        }))),
        _ => Step::End(ExchangeEnd::SendQuit(Err(SendError::Permanent {
            reason: Reason::Protocol,
        }))),
    }
}

async fn finish_authenticated_delivery<S>(
    reader: &mut SmtpReader<S>,
    caps: &EhloCapabilities,
    req: &SmtpRequest<'_>,
) -> ExchangeEnd
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if let Some(creds) = req.credentials {
        match authenticate(reader, caps, creds).await {
            Step::Continue(()) => {}
            Step::End(end) => return end,
        }
    }

    // MAIL FROM:<address> with no parameters; expect 250.
    let mail_cmd = format!("MAIL FROM:<{}>", req.from);
    if let Err(err) = reader.write_command(mail_cmd.as_bytes()).await {
        return ExchangeEnd::CloseNow(err);
    }
    let mail_reply = match reader.read_reply(false).await {
        Ok(reply) => reply,
        Err(err) => return ExchangeEnd::CloseNow(err),
    };
    match mail_reply.code {
        250 => {}
        400..=499 => {
            return ExchangeEnd::SendQuit(Err(SendError::Retryable {
                reason: Reason::Status(mail_reply.code),
                retry_after: None,
            }));
        }
        500..=599 => {
            return ExchangeEnd::SendQuit(Err(SendError::Permanent {
                reason: Reason::Status(mail_reply.code),
            }));
        }
        _ => {
            return ExchangeEnd::SendQuit(Err(SendError::Permanent {
                reason: Reason::Protocol,
            }));
        }
    }

    // RCPT TO:<address> for each recipient in order; expect 250 or 251.
    for recipient in req.to {
        let rcpt_cmd = format!("RCPT TO:<{recipient}>");
        if let Err(err) = reader.write_command(rcpt_cmd.as_bytes()).await {
            return ExchangeEnd::CloseNow(err);
        }
        let rcpt_reply = match reader.read_reply(false).await {
            Ok(reply) => reply,
            Err(err) => return ExchangeEnd::CloseNow(err),
        };
        match rcpt_reply.code {
            250 | 251 => {}
            400..=499 => {
                return ExchangeEnd::SendQuit(Err(SendError::Retryable {
                    reason: Reason::Status(rcpt_reply.code),
                    retry_after: None,
                }));
            }
            500..=599 => {
                return ExchangeEnd::SendQuit(Err(SendError::Permanent {
                    reason: Reason::Status(rcpt_reply.code),
                }));
            }
            _ => {
                return ExchangeEnd::SendQuit(Err(SendError::Permanent {
                    reason: Reason::Protocol,
                }));
            }
        }
    }

    // DATA; expect 354.
    if let Err(err) = reader.write_command(b"DATA").await {
        return ExchangeEnd::CloseNow(err);
    }
    let data_reply = match reader.read_reply(false).await {
        Ok(reply) => reply,
        Err(err) => return ExchangeEnd::CloseNow(err),
    };
    match data_reply.code {
        354 => {}
        400..=499 => {
            return ExchangeEnd::SendQuit(Err(SendError::Retryable {
                reason: Reason::Status(data_reply.code),
                retry_after: None,
            }));
        }
        500..=599 => {
            return ExchangeEnd::SendQuit(Err(SendError::Permanent {
                reason: Reason::Status(data_reply.code),
            }));
        }
        _ => {
            return ExchangeEnd::SendQuit(Err(SendError::Permanent {
                reason: Reason::Protocol,
            }));
        }
    }

    // Write dot-stuffed message terminated by CRLF . CRLF.
    let data_bytes = encode_smtp_data(req.message);
    if let Err(err) = reader.write_raw(&data_bytes).await {
        return ExchangeEnd::CloseNow(err);
    }

    // End-of-message reply settles delivery.
    let end_reply = match reader.read_reply(false).await {
        Ok(reply) => reply,
        Err(err) => return ExchangeEnd::CloseNow(err),
    };
    match end_reply.code {
        200..=299 => ExchangeEnd::SendQuit(Ok(Delivered {
            status: end_reply.code,
        })),
        400..=499 => ExchangeEnd::SendQuit(Err(SendError::Retryable {
            reason: Reason::Status(end_reply.code),
            retry_after: None,
        })),
        500..=599 => ExchangeEnd::SendQuit(Err(SendError::Permanent {
            reason: Reason::Status(end_reply.code),
        })),
        _ => ExchangeEnd::SendQuit(Err(SendError::Permanent {
            reason: Reason::Protocol,
        })),
    }
}

async fn authenticate<S>(
    reader: &mut SmtpReader<S>,
    caps: &EhloCapabilities,
    creds: &SmtpCredentials,
) -> Step<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if caps.auth_plain {
        // Scope all credential-derived buffers to the write so none survive into `read_reply`.
        let write_res = {
            let mut raw = Vec::with_capacity(2 + creds.username.len() + creds.password.len());
            raw.push(0);
            raw.extend_from_slice(creds.username.as_bytes());
            raw.push(0);
            raw.extend_from_slice(creds.password.as_bytes());
            let encoded = STANDARD.encode(&raw);
            drop(raw);
            let cmd = format!("AUTH PLAIN {encoded}");
            drop(encoded);
            reader.write_command(cmd.as_bytes()).await
        };
        if let Err(err) = write_res {
            return Step::End(ExchangeEnd::CloseNow(err));
        }
        let reply = match reader.read_reply(false).await {
            Ok(reply) => reply,
            Err(err) => return Step::End(ExchangeEnd::CloseNow(err)),
        };
        return classify_auth_final_reply(reply.code);
    }

    if caps.auth_login {
        if let Err(err) = reader.write_command(b"AUTH LOGIN").await {
            return Step::End(ExchangeEnd::CloseNow(err));
        }
        let user_prompt = match reader.read_reply(false).await {
            Ok(reply) => reply,
            Err(err) => return Step::End(ExchangeEnd::CloseNow(err)),
        };
        if let Some(end) = classify_auth_challenge_reply(user_prompt.code) {
            return Step::End(end);
        }

        let user_write = {
            let user_b64 = STANDARD.encode(creds.username.as_bytes());
            reader.write_command(user_b64.as_bytes()).await
        };
        if let Err(err) = user_write {
            return Step::End(ExchangeEnd::CloseNow(err));
        }
        let pass_prompt = match reader.read_reply(false).await {
            Ok(reply) => reply,
            Err(err) => return Step::End(ExchangeEnd::CloseNow(err)),
        };
        if let Some(end) = classify_auth_challenge_reply(pass_prompt.code) {
            return Step::End(end);
        }

        let pass_write = {
            let pass_b64 = STANDARD.encode(creds.password.as_bytes());
            reader.write_command(pass_b64.as_bytes()).await
        };
        if let Err(err) = pass_write {
            return Step::End(ExchangeEnd::CloseNow(err));
        }
        let final_reply = match reader.read_reply(false).await {
            Ok(reply) => reply,
            Err(err) => return Step::End(ExchangeEnd::CloseNow(err)),
        };
        return classify_auth_final_reply(final_reply.code);
    }

    Step::End(ExchangeEnd::SendQuit(Err(SendError::Permanent {
        reason: Reason::Auth,
    })))
}

fn classify_auth_challenge_reply(code: u16) -> Option<ExchangeEnd> {
    match code {
        334 => None,
        400..=499 => Some(ExchangeEnd::SendQuit(Err(SendError::Retryable {
            reason: Reason::Status(code),
            retry_after: None,
        }))),
        _ => Some(ExchangeEnd::SendQuit(Err(SendError::Permanent {
            reason: Reason::Auth,
        }))),
    }
}

fn classify_auth_final_reply(code: u16) -> Step<()> {
    match code {
        235 => Step::Continue(()),
        400..=499 => Step::End(ExchangeEnd::SendQuit(Err(SendError::Retryable {
            reason: Reason::Status(code),
            retry_after: None,
        }))),
        _ => Step::End(ExchangeEnd::SendQuit(Err(SendError::Permanent {
            reason: Reason::Auth,
        }))),
    }
}

struct SmtpReply {
    code: u16,
    ehlo_lines: Vec<Vec<u8>>,
}

struct SmtpReader<S> {
    stream: S,
    is_tls: bool,
    buf: Vec<u8>,
    pos: usize,
    total_read: usize,
}

impl<S> SmtpReader<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    fn new(stream: S, is_tls: bool, total_read: usize) -> Self {
        Self {
            stream,
            is_tls,
            buf: Vec::new(),
            pos: 0,
            total_read,
        }
    }

    fn has_buffered_bytes(&self) -> bool {
        self.pos < self.buf.len()
    }

    fn into_parts(self) -> (S, usize) {
        (self.stream, self.total_read)
    }

    async fn write_command(&mut self, line: &[u8]) -> Result<(), SendError> {
        if self.has_buffered_bytes() {
            return Err(SendError::Retryable {
                reason: Reason::Protocol,
                retry_after: None,
            });
        }
        if line.contains(&b'\r') || line.contains(&b'\n') {
            return Err(SendError::Invalid("command"));
        }
        let mut framed = Vec::with_capacity(line.len() + 2);
        framed.extend_from_slice(line);
        framed.extend_from_slice(b"\r\n");
        self.write_bytes(&framed).await
    }

    async fn write_quit_unchecked(&mut self) -> Result<(), SendError> {
        self.write_bytes(b"QUIT\r\n").await
    }

    async fn write_raw(&mut self, bytes: &[u8]) -> Result<(), SendError> {
        if self.has_buffered_bytes() {
            return Err(SendError::Retryable {
                reason: Reason::Protocol,
                retry_after: None,
            });
        }
        self.write_bytes(bytes).await
    }

    async fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), SendError> {
        self.stream
            .write_all(bytes)
            .await
            .map_err(|err| classify_post_handshake_io_error(&err, self.is_tls))?;
        self.stream
            .flush()
            .await
            .map_err(|err| classify_post_handshake_io_error(&err, self.is_tls))
    }

    async fn shutdown(&mut self) -> Result<(), SendError> {
        self.stream
            .shutdown()
            .await
            .map_err(|err| classify_post_handshake_io_error(&err, self.is_tls))
    }

    async fn read_line(&mut self) -> Result<Vec<u8>, SendError> {
        let mut scratch = [0u8; READ_CHUNK_BYTES];

        loop {
            let unread = self.buf.get(self.pos..).unwrap_or(&[]);
            let scan_limit = std::cmp::min(unread.len(), MAX_REPLY_LINE_BYTES);
            let scan_slice = unread.get(..scan_limit).unwrap_or(unread);
            if let Some(lf_off) = scan_slice.iter().position(|&b| b == b'\n') {
                let mut line = scan_slice.get(..lf_off).unwrap_or(&[]).to_vec();
                self.pos = self.pos.saturating_add(lf_off).saturating_add(1);
                if self.pos >= self.buf.len() {
                    self.buf.clear();
                    self.pos = 0;
                }
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(line);
            }

            if unread.len() >= MAX_REPLY_LINE_BYTES {
                return Err(SendError::Permanent {
                    reason: Reason::Protocol,
                });
            }

            if self.pos > 0 {
                let drain_end = std::cmp::min(self.pos, self.buf.len());
                self.buf.drain(..drain_end);
                self.pos = 0;
            }

            let remaining = MAX_TOTAL_READ_BYTES.saturating_sub(self.total_read);
            // Allow reading one byte past the 64 KiB cap so EOF vs overflow can be distinguished.
            let max_read = std::cmp::min(scratch.len(), remaining.saturating_add(1));
            let Some(target) = scratch.get_mut(..max_read) else {
                return Err(SendError::Permanent {
                    reason: Reason::Protocol,
                });
            };
            let n = self
                .stream
                .read(target)
                .await
                .map_err(|err| classify_post_handshake_io_error(&err, self.is_tls))?;

            if n == 0 {
                return Err(SendError::Retryable {
                    reason: Reason::Protocol,
                    retry_after: None,
                });
            }

            self.total_read = self.total_read.saturating_add(n);
            if self.total_read > MAX_TOTAL_READ_BYTES {
                return Err(SendError::Permanent {
                    reason: Reason::Protocol,
                });
            }

            if let Some(chunk) = scratch.get(..n) {
                self.buf.extend_from_slice(chunk);
            }
        }
    }

    async fn read_reply(&mut self, collect_ehlo: bool) -> Result<SmtpReply, SendError> {
        let mut expected_code: Option<u16> = None;
        let mut line_count = 0usize;
        let mut ehlo_lines = Vec::new();

        loop {
            if line_count >= MAX_REPLY_LINES {
                return Err(SendError::Permanent {
                    reason: Reason::Protocol,
                });
            }

            let line = self.read_line().await?;
            let (code, more, text) = parse_reply_line(&line)?;

            match expected_code {
                None => expected_code = Some(code),
                Some(prev) if prev != code => {
                    return Err(SendError::Permanent {
                        reason: Reason::Protocol,
                    });
                }
                Some(_) => {}
            }

            if collect_ehlo && line_count > 0 {
                ehlo_lines.push(text.to_vec());
            }

            line_count += 1;
            if !more {
                return Ok(SmtpReply { code, ehlo_lines });
            }
        }
    }
}

fn parse_reply_line(line: &[u8]) -> Result<(u16, bool, &[u8]), SendError> {
    let [d0, d1, d2, rest @ ..] = line else {
        return Err(SendError::Permanent {
            reason: Reason::Protocol,
        });
    };

    if !(b'2'..=b'5').contains(d0) || !d1.is_ascii_digit() || !d2.is_ascii_digit() {
        return Err(SendError::Permanent {
            reason: Reason::Protocol,
        });
    }

    let code = u16::from(d0 - b'0') * 100 + u16::from(d1 - b'0') * 10 + u16::from(d2 - b'0');

    match rest.split_first() {
        None => Ok((code, false, &[])),
        Some((&b' ', tail)) => Ok((code, false, tail)),
        Some((&b'-', tail)) => Ok((code, true, tail)),
        Some(_) => Err(SendError::Permanent {
            reason: Reason::Protocol,
        }),
    }
}
