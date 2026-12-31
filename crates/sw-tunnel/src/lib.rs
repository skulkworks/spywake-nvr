//! The tunnel between a server and its owner's devices when they are away from home: iroh, set up so that it talks to
//! our relays and to nobody else.
//!
//! What goes through it is up to the caller. Each side opens streams that behave like TCP connections ([`Stream`]); the
//! server hands them to its HTTPS listener. The device's half ([`Tunnel::connect`], [`Link::open`]) is here too: the
//! server's own test uses it, and the apps' library is built on it.
//!
//! **Nothing of iroh's public services.** No discovery service is set, no public relay, no port mapping and no metrics.
//! Names are looked up with the system's resolver ([`dns`]), because iroh's own asks public ones when the system's fails.
//!
//! **Logging.** iroh's log lines can hold addresses and keys. They go to `tracing`, which nothing in the server listens
//! to. The errors here say what failed and never quote iroh's.
#![deny(missing_docs)]

mod dns;
mod link;
#[cfg(feature = "test-relay")]
pub mod testing;
#[cfg(test)]
mod tests;

use iroh::{
    Endpoint, EndpointAddr, EndpointId, NetReportConfig, RelayConfig, RelayMap, RelayMode,
    RelayUrl, SecretKey, TransportAddr, Watcher,
    endpoint::{IncomingAddr, PortmapperConfig, QuicTransportConfig, VarInt, presets},
};
use iroh_relay::{RelayQuicConfig, tls::CaTlsConfig};
pub use link::{Link, Stream};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Semaphore, mpsc},
    task::JoinSet,
    time::timeout,
};

/// The public half of a tunnel key. Written as base64url without padding wherever it is text.
pub type Key = [u8; 32];

/// The version of what goes through the tunnel, in the first message of every connection. Neutral on purpose: whoever
/// watches the network can read it.
const PROTOCOL: &[u8] = b"tunnel/1";

/// Streams one device may have open at once, as many connections as one address may hold on the listener.
pub const STREAMS: u32 = 64;
/// Connections whose key isn't known yet: they came straight to our UDP port. Beyond this they get no answer.
const STRANGERS: usize = 16;
/// Unfinished connections of one known device on the relay.
const UNFINISHED_PER_KEY: usize = 4;
const HANDSHAKE: Duration = Duration::from_secs(5);
/// A silent path is given up after this long. iroh waits 15 s, which froze the picture when a phone left the Wi-Fi.
const PATH_SILENT: Duration = Duration::from_secs(4);
/// What one connection may have waiting to be sent: room for a 4K key picture and a second of video. iroh allows 10 MB,
/// which is ten seconds of old pictures on a relay at 8 Mb/s.
const WAITING_BYTES: u64 = 4 * 1024 * 1024;

/// Why a tunnel could not be used. Never holds an address or a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Fault {
    /// Not a tunnel key.
    #[error("that is not a tunnel key")]
    Key,
    /// A relay's address can't be used.
    #[error("a relay's address can't be used")]
    Relay,
    /// The tunnel could not be started on this computer.
    #[error("the tunnel could not be started")]
    Start,
    /// The other side didn't answer or turned us away.
    #[error("no connection through the tunnel")]
    Connect,
}

/// One of our relays, as the names service lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relay {
    /// `https://…`
    pub url: String,
    /// The UDP port that tells a caller its own address.
    pub discovery_port: u16,
}

/// Who vouches for a relay's certificate.
#[derive(Debug, Clone, Default)]
pub enum Trust {
    /// The authorities browsers trust, from the list built into the program.
    #[default]
    Authorities,
    /// This certificate alone (DER), for a relay on this computer.
    Only(Vec<u8>),
}

/// What a tunnel's end is started with.
pub struct Setup<'a> {
    /// This end's private key.
    pub secret: &'a [u8; 32],
    /// Every relay to use. Without one, nobody can find this end.
    pub relays: &'a [Relay],
    /// The relay pass for this end's key. iroh keeps it for the life of the tunnel: a renewed one needs a new tunnel.
    pub pass: &'a str,
    /// Who vouches for the relays.
    pub trust: Trust,
    /// Never look for a direct path. For the test through the relay.
    pub relay_only: bool,
}

/// Why this side closed a connection. The number is what the other side is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Closed {
    /// The key isn't one of this server's devices, or no longer.
    Unknown = 1,
    /// Watching from away was turned off.
    Off = 2,
    /// The tunnel starts again: connect again at once.
    Restarting = 3,
    /// The device opened too many connections; this was its oldest.
    TooMany = 4,
}

/// How this end stands with its relay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayState {
    /// Not there yet, with nothing gone wrong so far.
    Connecting,
    /// Other ends can find this one.
    Connected,
    /// The relay turned the pass away, with its reason. iroh keeps trying with the same one.
    Refused(String),
    /// The relay didn't answer. iroh keeps trying.
    Unreachable,
}

/// One end of the tunnel.
pub struct Tunnel {
    endpoint: Endpoint,
    relays: Vec<RelayUrl>,
}

/// A new private key.
pub fn generate() -> [u8; 32] {
    SecretKey::generate().to_bytes()
}

/// The public half of a private key.
pub fn public(secret: &[u8; 32]) -> Key {
    *SecretKey::from_bytes(secret).public().as_bytes()
}

/// Whether these bytes can be a public key at all.
pub fn valid(key: &Key) -> bool {
    EndpointId::from_bytes(key).is_ok()
}

fn transport() -> QuicTransportConfig {
    QuicTransportConfig::builder()
        .max_concurrent_bidi_streams(VarInt::from_u32(STREAMS))
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .datagram_receive_buffer_size(None)
        .default_path_max_idle_timeout(PATH_SILENT)
        .default_path_keep_alive_interval(PATH_SILENT / 4)
        .send_window(WAITING_BYTES)
        .build()
}

impl Tunnel {
    /// Start this end. It returns as soon as the sockets are open and never waits for a relay.
    pub async fn open(setup: Setup<'_>) -> Result<Self, Fault> {
        let mut relays = Vec::new();
        let mut map = Vec::new();
        for relay in setup.relays {
            let url: RelayUrl = relay.url.parse().map_err(|_| Fault::Relay)?;
            if url.scheme() != "https" {
                return Err(Fault::Relay);
            }
            let quic = RelayQuicConfig::new(relay.discovery_port);
            map.push(RelayConfig::new(url.clone(), Some(quic)).with_auth_token(setup.pass));
            relays.push(url);
        }
        // The check for a hotel's sign-in page asks the relay over plain HTTP. It helps nobody here.
        let mut report = NetReportConfig::default();
        report.captive_portal_check = false;
        let mut builder = Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(setup.secret))
            .alpns(vec![PROTOCOL.to_vec()])
            .dns_resolver(dns::system())
            .portmapper_config(PortmapperConfig::Disabled)
            .net_report_config(report)
            .relay_mode(if map.is_empty() {
                RelayMode::Disabled
            } else {
                RelayMode::Custom(RelayMap::from_iter(map))
            })
            .ca_tls_config(match setup.trust {
                Trust::Authorities => CaTlsConfig::embedded(),
                Trust::Only(der) => CaTlsConfig::custom_roots([der.into()]),
            })
            .transport_config(transport());
        if setup.relay_only {
            builder = builder.clear_ip_transports();
        }
        let endpoint = builder.bind().await.map_err(|_| Fault::Start)?;
        Ok(Self { endpoint, relays })
    }

    /// Tell `state` how things stand with the relay, now and at every change, until the tunnel is closed.
    pub async fn watch_relay(&self, mut state: impl FnMut(RelayState)) {
        let mut watcher = self.endpoint.home_relay_status();
        let mut relays = watcher.get();
        loop {
            state(if relays.iter().any(|r| r.is_connected()) {
                RelayState::Connected
            } else if let Some(reason) = relays.iter().find_map(|r| r.auth_denied_reason()) {
                RelayState::Refused(reason.to_owned())
            } else if relays.iter().any(|r| r.last_error().is_some()) {
                RelayState::Unreachable
            } else {
                RelayState::Connecting
            });
            tokio::select! {
                next = watcher.updated() => match next {
                    Ok(next) => relays = next,
                    Err(_) => return,
                },
                () = self.endpoint.closed() => return,
            }
        }
    }

    /// Take connections from devices whose key is `known`, and give them to `links`, until the tunnel is closed.
    ///
    /// The relay has already proved a caller's key, so a stranger there is turned away before anything else happens. One
    /// that comes straight to our UDP port proves its key first and is then cut off. No stream of a stranger is read.
    pub async fn serve(
        &self,
        known: impl Fn(&Key) -> bool + Clone + Send + Sync + 'static,
        links: mpsc::Sender<Link>,
    ) {
        let strangers = Arc::new(Semaphore::new(STRANGERS));
        let unfinished = Unfinished::default();
        let mut greeting = JoinSet::new();
        loop {
            let incoming = tokio::select! {
                incoming = self.endpoint.accept() => match incoming {
                    Some(incoming) => incoming,
                    None => return,
                },
                Some(_) = greeting.join_next() => continue,
            };
            let (slot, claim) =
                if let IncomingAddr::Relay { endpoint_id, .. } = incoming.remote_addr() {
                    let key = endpoint_id.as_bytes();
                    let claim = known(key).then(|| unfinished.claim(key)).flatten();
                    if claim.is_none() {
                        incoming.refuse();
                        continue;
                    }
                    (None, claim)
                } else {
                    // A device that was here before sends its first message both ways at once, so one dropped in a flood
                    // still arrives over the relay.
                    let Ok(slot) = strangers.clone().try_acquire_owned() else {
                        incoming.ignore();
                        continue;
                    };
                    (Some(slot), None)
                };
            let (known, links) = (known.clone(), links.clone());
            greeting.spawn(async move {
                let _held = (slot, claim);
                let Ok(Ok(connection)) = timeout(HANDSHAKE, async { incoming.await }).await else {
                    return;
                };
                let link = Link::new(connection);
                if known(link.key()) {
                    let _ = links.send(link).await;
                } else {
                    link.close(Closed::Unknown);
                }
            });
        }
    }

    /// Connect to a server by its key, through any of the relays this end was started with.
    pub async fn connect(&self, server: &Key) -> Result<Link, Fault> {
        let server = EndpointId::from_bytes(server).map_err(|_| Fault::Key)?;
        let relays = self.relays.iter().cloned().map(TransportAddr::Relay);
        self.connect_to(EndpointAddr::from_parts(server, relays))
            .await
    }

    async fn connect_to(&self, server: EndpointAddr) -> Result<Link, Fault> {
        let connection = self.endpoint.connect(server, PROTOCOL).await;
        connection.map(Link::new).map_err(|_| Fault::Connect)
    }

    /// Say that this device moved to another network. iroh looks at its addresses and its relay again; connections go on.
    pub async fn network_changed(&self) {
        self.endpoint.network_change().await;
    }

    /// Leave the relay and close every connection. Waits up to `patience` for the other ends to have heard of it.
    pub async fn close(&self, patience: Duration) {
        let _ = timeout(patience, self.endpoint.close()).await;
    }
}

/// Handshakes under way for each known device on the relay.
#[derive(Clone, Default)]
struct Unfinished(Arc<Mutex<HashMap<Key, usize>>>);

struct Claim(Unfinished, Key);

impl Unfinished {
    fn claim(&self, key: &Key) -> Option<Claim> {
        let mut counts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let count = counts.entry(*key).or_default();
        if *count >= UNFINISHED_PER_KEY {
            return None;
        }
        *count += 1;
        Some(Claim(self.clone(), *key))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut counts = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = counts.get_mut(&self.1) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.1);
            }
        }
    }
}
