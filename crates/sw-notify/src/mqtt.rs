use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};

use crate::http::{DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT};
use crate::tls::{
    TlsState, build_tls_connector, classify_post_handshake_io_error, classify_tcp_connect_error,
    classify_tls_handshake_error, parse_host,
};
use crate::types::{
    Channel, ConfigError, Delivered, Notification, REDACTED, Reason, SendError,
    validate_notification,
};
use crate::webhook::notification_json_bytes;

const MAX_CLIENT_ID_LEN: usize = 64;
const MAX_CREDENTIAL_BYTES: usize = 256;
const MAX_MQTT_TOPIC_BYTES: usize = 255;
const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum MQTT 3.1.1 Remaining Length value (section 2.2.3): 268,435,455 bytes.
pub(crate) const MAX_REMAINING_LENGTH: usize = 268_435_455;
const PROTOCOL_NAME_MQTT: &[u8] = b"MQTT";
const PROTOCOL_LEVEL_3_1_1: u8 = 4;
const CONNECT_FLAG_CLEAN_SESSION: u8 = 0x02;
const CONNECT_FLAG_PASSWORD: u8 = 0x40;
const CONNECT_FLAG_USERNAME: u8 = 0x80;
const DEFAULT_KEEP_ALIVE_SECS: u16 = 30;

const PACKET_CONNECT: u8 = 0x10;
pub(crate) const PACKET_CONNACK: u8 = 0x20;
const PACKET_PUBLISH_QOS1: u8 = 0x32;
const PACKET_PUBLISH_QOS1_RETAIN: u8 = 0x33;
pub(crate) const PACKET_PUBACK: u8 = 0x40;
pub(crate) const DISCONNECT_PACKET: [u8; 2] = [0xE0, 0x00];

/// Settings for the [`Mqtt`] channel.
#[derive(Clone, PartialEq, Eq)]
pub struct MqttConfig {
    /// Broker host: a DNS name or an IP address. 1..=253 ASCII characters, no white space or control characters.
    pub host: String,
    /// Broker port. Not 0.
    pub port: u16,
    /// Connect with TLS, checking the broker's certificate against the platform's trusted roots and `host`.
    pub tls: bool,
    /// MQTT client identifier. 1..=64 of ASCII letters, digits, '-' and '_'.
    pub client_id: String,
    /// 1..=256 bytes, no control characters.
    pub username: Option<String>,
    /// A secret. 1..=256 bytes. Refused without a username. Without `tls` it is only ever sent to an address of the home
    /// network (see [`Mqtt`]): brokers at home rarely have a certificate, and their login is still wanted.
    pub password: Option<String>,
    /// Topic the JSON payload is published to.
    pub topic: String,
    /// Topic the picture's bytes are published to when a notification has a picture. Must differ from `topic`.
    ///
    /// A picture can be up to 4 MiB; the broker's maximum packet size must allow at least that much
    /// (plus the PUBLISH header), or every send with a picture fails.
    pub image_topic: Option<String>,
    /// Publish the picture with the retain flag, so the broker keeps the last one for a reader that connects later. The
    /// JSON never is: a home automation server that reconnects would take a kept event for a new one.
    pub retain_image: bool,
}

impl fmt::Debug for MqttConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MqttConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("tls", &self.tls)
            .field("client_id", &REDACTED)
            .field("username", &self.username.as_ref().map(|_| REDACTED))
            .field("password", &self.password.as_ref().map(|_| REDACTED))
            .field("topic", &REDACTED)
            .field("image_topic", &self.image_topic.as_ref().map(|_| REDACTED))
            .field("retain_image", &self.retain_image)
            .finish()
    }
}

struct MqttInner {
    host: String,
    port: u16,
    tls: Option<TlsState>,
    client_id: String,
    username: Option<String>,
    password: Option<String>,
    topic: String,
    image_topic: Option<String>,
    retain_image: bool,
    /// Connect limit covering name lookup, TCP connect, and, when `tls` is enabled, the whole TLS handshake together (5 s by default).
    connect_timeout: Duration,
    /// Whole-send limit from connect through close (15 s by default).
    request_timeout: Duration,
}

/// Publish-only MQTT 3.1.1 channel.
///
/// Each call to [`Channel::send`] opens one connection, publishes with QoS 1, sends `DISCONNECT`,
/// and closes the connection. The 5 s connect limit covers name lookup, TCP connect, and, when
/// `tls` is enabled, the whole TLS handshake together; the whole send from connect to close takes
/// at most 15 s.
///
/// With a password and no `tls`, only the host's private addresses are connected to: loopback, the private and
/// link-local ranges, and 100.64.0.0/10, which private networks such as Tailscale use. A host with none fails as
/// [`Reason::NotEncrypted`], before anything is sent.
#[derive(Clone)]
pub struct Mqtt {
    inner: Arc<MqttInner>,
}

impl fmt::Debug for Mqtt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mqtt")
            .field("host", &self.inner.host)
            .field("port", &self.inner.port)
            .field("tls", &self.inner.tls.is_some())
            .field("client_id", &REDACTED)
            .field("username", &self.inner.username.as_ref().map(|_| REDACTED))
            .field("password", &self.inner.password.as_ref().map(|_| REDACTED))
            .field("topic", &REDACTED)
            .field(
                "image_topic",
                &self.inner.image_topic.as_ref().map(|_| REDACTED),
            )
            .field("retain_image", &self.inner.retain_image)
            .finish()
    }
}

impl MqttConfig {
    /// Checks the configuration as [`Mqtt::new`] does, without loading any certificate: a stored configuration that
    /// passes is one the sender accepts.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.checked().map(drop)
    }

    /// Checks the configuration and returns the host as a TLS peer name.
    fn checked(&self) -> Result<ServerName<'static>, ConfigError> {
        let server_name = parse_host(&self.host)?;
        if self.port == 0 {
            return Err(ConfigError::InvalidPort);
        }
        validate_client_id(&self.client_id)?;
        if let Some(ref username) = self.username {
            validate_username(username)?;
        }
        if let Some(ref password) = self.password {
            if self.username.is_none() {
                return Err(ConfigError::PasswordWithoutUsername);
            }
            // A name is looked up at each send, and its addresses are checked then.
            if !self.tls && self.host.parse().is_ok_and(|ip| !is_private(ip)) {
                return Err(ConfigError::PasswordWithoutTls);
            }
            validate_password(password)?;
        }
        validate_mqtt_topic(&self.topic, "topic")?;
        if let Some(ref image_topic) = self.image_topic {
            validate_mqtt_topic(image_topic, "image_topic")?;
            if image_topic == &self.topic {
                return Err(ConfigError::DuplicateImageTopic);
            }
        }
        Ok(server_name)
    }
}

/// Whether `ip` is on this machine, a private or link-local network, or the shared range private networks such as
/// Tailscale use.
pub(crate) fn is_private(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

impl Mqtt {
    /// Creates a new MQTT 3.1.1 channel after validating `config` and, when `tls` is enabled,
    /// loading the platform's trusted root certificates.
    pub fn new(config: MqttConfig) -> Result<Self, ConfigError> {
        Self::with_options(
            config,
            DEFAULT_CONNECT_TIMEOUT,
            DEFAULT_REQUEST_TIMEOUT,
            &[],
        )
    }

    /// Creates an MQTT channel with explicit timeouts and optional extra TLS root certificates
    /// (for crate-internal tests).
    pub(crate) fn with_options(
        config: MqttConfig,
        connect_timeout: Duration,
        request_timeout: Duration,
        extra_roots: &[CertificateDer<'static>],
    ) -> Result<Self, ConfigError> {
        let server_name = config.checked()?;
        let tls = if config.tls {
            let connector = build_tls_connector(extra_roots)?;
            Some(TlsState {
                connector,
                server_name,
            })
        } else {
            None
        };

        Ok(Self {
            inner: Arc::new(MqttInner {
                host: config.host,
                port: config.port,
                tls,
                client_id: config.client_id,
                username: config.username,
                password: config.password,
                topic: config.topic,
                image_topic: config.image_topic,
                retain_image: config.retain_image,
                connect_timeout,
                request_timeout,
            }),
        })
    }
}

#[async_trait::async_trait]
impl Channel for Mqtt {
    async fn send(&self, notification: &Notification) -> Result<Delivered, SendError> {
        validate_notification(notification)?;

        let image_publish = match (&self.inner.image_topic, &notification.image) {
            (Some(image_topic), Some(image)) => {
                if image.bytes.len() > MAX_IMAGE_BYTES {
                    return Err(SendError::Permanent {
                        reason: Reason::TooLarge,
                    });
                }
                Some(encode_publish(
                    image_topic,
                    1,
                    &image.bytes,
                    self.inner.retain_image,
                )?)
            }
            _ => None,
        };

        let json_payload = notification_json_bytes(notification)?;
        let connect_packet = encode_connect(
            &self.inner.client_id,
            self.inner.username.as_deref(),
            self.inner.password.as_deref(),
            DEFAULT_KEEP_ALIVE_SECS,
        )?;

        let mut publishes = Vec::with_capacity(2);
        let json_packet_id = if let Some(img_packet) = image_publish {
            publishes.push((1u16, img_packet));
            2u16
        } else {
            1u16
        };
        let json_publish = encode_publish(&self.inner.topic, json_packet_id, &json_payload, false)?;
        publishes.push((json_packet_id, json_publish));

        let deadline = tokio::time::Instant::now() + self.inner.request_timeout;
        self.execute_send(deadline, &connect_packet, &publishes)
            .await
    }
}

impl Mqtt {
    /// Connects to the broker: any of its addresses, or only its private ones when a password would go unencrypted.
    async fn connect(&self) -> Result<TcpStream, SendError> {
        let address = (self.inner.host.as_str(), self.inner.port);
        if self.inner.tls.is_some() || self.inner.password.is_none() {
            return TcpStream::connect(address)
                .await
                .map_err(|err| classify_tcp_connect_error(&err));
        }
        let found: Vec<SocketAddr> = tokio::net::lookup_host(address)
            .await
            .map_err(|err| classify_tcp_connect_error(&err))?
            .collect();
        let private: Vec<SocketAddr> = found
            .iter()
            .copied()
            .filter(|address| is_private(address.ip()))
            .collect();
        if private.is_empty() && !found.is_empty() {
            return Err(SendError::Permanent {
                reason: Reason::NotEncrypted,
            });
        }
        TcpStream::connect(&private[..])
            .await
            .map_err(|err| classify_tcp_connect_error(&err))
    }

    async fn execute_send(
        &self,
        deadline: tokio::time::Instant,
        connect_packet: &[u8],
        publishes: &[(u16, Vec<u8>)],
    ) -> Result<Delivered, SendError> {
        let connect_deadline = std::cmp::min(
            deadline,
            tokio::time::Instant::now() + self.inner.connect_timeout,
        );

        if let Some(ref tls) = self.inner.tls {
            let mut tls_stream = match tokio::time::timeout_at(connect_deadline, async {
                let tcp = self.connect().await?;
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
            exchange_with_deadline(&mut tls_stream, true, deadline, connect_packet, publishes).await
        } else {
            let mut plain = match tokio::time::timeout_at(connect_deadline, self.connect()).await {
                Ok(Ok(stream)) => stream,
                Ok(Err(err)) => return Err(err),
                Err(_) => {
                    return Err(SendError::Retryable {
                        reason: Reason::Timeout,
                        retry_after: None,
                    });
                }
            };
            exchange_with_deadline(&mut plain, false, deadline, connect_packet, publishes).await
        }
    }
}

pub(crate) async fn exchange_with_deadline<S>(
    stream: &mut S,
    is_tls: bool,
    deadline: tokio::time::Instant,
    connect_packet: &[u8],
    publishes: &[(u16, Vec<u8>)],
) -> Result<Delivered, SendError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let publish_result = tokio::time::timeout_at(deadline, async {
        write_packet(stream, connect_packet, is_tls).await?;
        let connack_body = read_reply(stream, PACKET_CONNACK, is_tls).await?;
        parse_connack_variable_header(connack_body)?;

        for (packet_id, packet) in publishes {
            write_packet(stream, packet, is_tls).await?;
            let puback_body = read_reply(stream, PACKET_PUBACK, is_tls).await?;
            parse_puback_variable_header(puback_body, *packet_id)?;
        }

        Ok(())
    })
    .await;

    match publish_result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => return Err(err),
        Err(_) => {
            return Err(SendError::Retryable {
                reason: Reason::Timeout,
                retry_after: None,
            });
        }
    }

    // The final PUBACK has been accepted: close cleanly within whatever remains of `deadline`,
    // without letting a close error or close timeout turn an acknowledged delivery into a failure.
    let _ = tokio::time::timeout_at(deadline, async {
        let _ = stream.write_all(&DISCONNECT_PACKET).await;
        let _ = stream.flush().await;
        let _ = stream.shutdown().await;
    })
    .await;

    Ok(Delivered { status: 0 })
}

async fn write_packet<S>(stream: &mut S, bytes: &[u8], is_tls: bool) -> Result<(), SendError>
where
    S: AsyncWrite + Unpin,
{
    stream
        .write_all(bytes)
        .await
        .map_err(|err| classify_post_handshake_io_error(&err, is_tls))?;
    stream
        .flush()
        .await
        .map_err(|err| classify_post_handshake_io_error(&err, is_tls))
}

async fn read_reply<S>(
    stream: &mut S,
    expected_packet: u8,
    is_tls: bool,
) -> Result<[u8; 2], SendError>
where
    S: AsyncRead + Unpin,
{
    let mut fixed = [0u8; 2];
    stream
        .read_exact(&mut fixed)
        .await
        .map_err(|err| classify_post_handshake_io_error(&err, is_tls))?;
    validate_reply_fixed_header(fixed, expected_packet)?;

    let mut body = [0u8; 2];
    stream
        .read_exact(&mut body)
        .await
        .map_err(|err| classify_post_handshake_io_error(&err, is_tls))?;
    Ok(body)
}

fn validate_client_id(client_id: &str) -> Result<(), ConfigError> {
    if client_id.is_empty()
        || client_id.len() > MAX_CLIENT_ID_LEN
        || !client_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ConfigError::InvalidClientId);
    }
    Ok(())
}

/// Returns true for Unicode non-characters (MQTT 3.1.1 section 1.5.3):
/// U+FDD0..=U+FDEF and any code point whose low 16 bits are 0xFFFE or 0xFFFF.
fn is_unicode_noncharacter(c: char) -> bool {
    let cp = c as u32;
    (0xFDD0..=0xFDEF).contains(&cp) || matches!(cp & 0xFFFF, 0xFFFE | 0xFFFF)
}

fn validate_username(username: &str) -> Result<(), ConfigError> {
    if username.is_empty()
        || username.len() > MAX_CREDENTIAL_BYTES
        || username
            .chars()
            .any(|c| c.is_control() || is_unicode_noncharacter(c))
    {
        return Err(ConfigError::InvalidUsername);
    }
    Ok(())
}

fn validate_password(password: &str) -> Result<(), ConfigError> {
    if password.is_empty() || password.len() > MAX_CREDENTIAL_BYTES {
        return Err(ConfigError::InvalidPassword);
    }
    Ok(())
}

fn validate_mqtt_topic(topic: &str, field: &'static str) -> Result<(), ConfigError> {
    if topic.is_empty()
        || topic.len() > MAX_MQTT_TOPIC_BYTES
        || topic.starts_with('$')
        || topic.starts_with('/')
        || topic.ends_with('/')
        || topic.contains("//")
        || topic.chars().any(|c| {
            c == '#' || c == '+' || c == '\0' || c.is_control() || is_unicode_noncharacter(c)
        })
    {
        return Err(ConfigError::InvalidMqttTopic { field });
    }
    Ok(())
}

/// Encodes an MQTT 3.1.1 Remaining Length (section 2.2.3) into `out`.
pub(crate) fn encode_remaining_length(len: usize, out: &mut Vec<u8>) -> Result<(), SendError> {
    if len > MAX_REMAINING_LENGTH {
        return Err(SendError::Permanent {
            reason: Reason::TooLarge,
        });
    }
    let mut x = len;
    loop {
        let mut encoded = (x % 128) as u8;
        x /= 128;
        if x > 0 {
            encoded |= 0x80;
        }
        out.push(encoded);
        if x == 0 {
            break;
        }
    }
    Ok(())
}

fn write_length_prefixed(bytes: &[u8], out: &mut Vec<u8>) -> Result<(), SendError> {
    let len = u16::try_from(bytes.len()).map_err(|_| SendError::Permanent {
        reason: Reason::TooLarge,
    })?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

/// Encodes an MQTT 3.1.1 `CONNECT` packet with Clean Session set.
pub(crate) fn encode_connect(
    client_id: &str,
    username: Option<&str>,
    password: Option<&str>,
    keep_alive: u16,
) -> Result<Vec<u8>, SendError> {
    let mut flags = CONNECT_FLAG_CLEAN_SESSION;
    if username.is_some() {
        flags |= CONNECT_FLAG_USERNAME;
    }
    if password.is_some() {
        flags |= CONNECT_FLAG_PASSWORD;
    }

    // Variable header is 10 bytes: protocol name (6), level (1), flags (1), keep alive (2).
    let mut remaining_len: usize = 10;
    remaining_len = remaining_len
        .checked_add(2 + client_id.len())
        .ok_or(SendError::Permanent {
            reason: Reason::TooLarge,
        })?;
    if let Some(user) = username {
        remaining_len = remaining_len
            .checked_add(2 + user.len())
            .ok_or(SendError::Permanent {
                reason: Reason::TooLarge,
            })?;
    }
    if let Some(pass) = password {
        remaining_len = remaining_len
            .checked_add(2 + pass.len())
            .ok_or(SendError::Permanent {
                reason: Reason::TooLarge,
            })?;
    }

    let mut out = Vec::with_capacity(1 + 4 + remaining_len);
    out.push(PACKET_CONNECT);
    encode_remaining_length(remaining_len, &mut out)?;
    write_length_prefixed(PROTOCOL_NAME_MQTT, &mut out)?;
    out.push(PROTOCOL_LEVEL_3_1_1);
    out.push(flags);
    out.extend_from_slice(&keep_alive.to_be_bytes());
    write_length_prefixed(client_id.as_bytes(), &mut out)?;
    if let Some(user) = username {
        write_length_prefixed(user.as_bytes(), &mut out)?;
    }
    if let Some(pass) = password {
        write_length_prefixed(pass.as_bytes(), &mut out)?;
    }
    Ok(out)
}

/// Encodes an MQTT 3.1.1 `PUBLISH` packet with QoS 1 and DUP=0.
pub(crate) fn encode_publish(
    topic: &str,
    packet_id: u16,
    payload: &[u8],
    retain: bool,
) -> Result<Vec<u8>, SendError> {
    let remaining_len = 2usize
        .checked_add(topic.len())
        .and_then(|n| n.checked_add(2))
        .and_then(|n| n.checked_add(payload.len()))
        .ok_or(SendError::Permanent {
            reason: Reason::TooLarge,
        })?;

    let mut out = Vec::with_capacity(1 + 4 + remaining_len);
    out.push(if retain {
        PACKET_PUBLISH_QOS1_RETAIN
    } else {
        PACKET_PUBLISH_QOS1
    });
    encode_remaining_length(remaining_len, &mut out)?;
    write_length_prefixed(topic.as_bytes(), &mut out)?;
    out.extend_from_slice(&packet_id.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Checks the 2-byte fixed header of an expected `CONNACK` or `PUBACK` reply.
///
/// Both packets have exact remaining length 2 (single byte `0x02`). Any other packet type,
/// fixed-header flag, or remaining length byte (including multi-byte continuation forms) is
/// rejected immediately as `Permanent { Protocol }` without reading further bytes.
pub(crate) fn validate_reply_fixed_header(
    fixed: [u8; 2],
    expected_packet: u8,
) -> Result<(), SendError> {
    if fixed[0] != expected_packet || fixed[1] != 0x02 {
        return Err(SendError::Permanent {
            reason: Reason::Protocol,
        });
    }
    Ok(())
}

/// Validates and maps the 2-byte variable header of a `CONNACK` packet (section 3.2.2).
pub(crate) fn parse_connack_variable_header(body: [u8; 2]) -> Result<(), SendError> {
    let [flags, return_code] = body;
    // Bits 7..=1 are reserved and must be 0 (section 3.2.2.1).
    if (flags & 0xFE) != 0 {
        return Err(SendError::Permanent {
            reason: Reason::Protocol,
        });
    }
    match return_code {
        0 => Ok(()),
        1 | 2 => Err(SendError::Permanent {
            reason: Reason::Status(u16::from(return_code)),
        }),
        3 => Err(SendError::Retryable {
            reason: Reason::Status(3),
            retry_after: None,
        }),
        4 | 5 => Err(SendError::Permanent {
            reason: Reason::Auth,
        }),
        _ => Err(SendError::Permanent {
            reason: Reason::Protocol,
        }),
    }
}

/// Validates the 2-byte variable header of a `PUBACK` packet (section 3.4.2).
pub(crate) fn parse_puback_variable_header(
    body: [u8; 2],
    expected_packet_id: u16,
) -> Result<(), SendError> {
    if u16::from_be_bytes(body) != expected_packet_id {
        return Err(SendError::Permanent {
            reason: Reason::Protocol,
        });
    }
    Ok(())
}
