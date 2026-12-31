//! A relay on this computer for tests. It lets everybody in, unless told to refuse a pass, and remembers the passes it
//! was shown.
use crate::{Key, Relay, Trust};
use iroh_relay::server::{
    Access, AccessControl, CertConfig, ClientRequest, QuicConfig, RelayConfig, RelayUrls, Server,
    ServerConfig, TlsConfig, testing::self_signed_tls_certs_and_config,
};
use std::{
    net::{Ipv4Addr, TcpListener},
    sync::{Arc, Mutex},
};

#[derive(Debug, Default, Clone)]
struct Shown(Arc<Mutex<Vec<(Key, String)>>>, Arc<Mutex<Vec<String>>>);

impl AccessControl for Shown {
    async fn on_connect(&self, request: &ClientRequest) -> Access {
        let pass = request.auth_token().unwrap_or_default().to_string();
        let key = *request.endpoint_id().as_bytes();
        let refused = self.1.lock().expect("the list").contains(&pass);
        self.0.lock().expect("the list").push((key, pass));
        if refused {
            return Access::Deny {
                reason: Some("pass not valid".into()),
            };
        }
        Access::Allow
    }
}

/// A running relay, gone when dropped.
pub struct TestRelay {
    /// What a names service would list.
    pub relay: Relay,
    certificate: Vec<u8>,
    shown: Shown,
    server: Server,
}

impl TestRelay {
    /// Start one on ports of its own.
    pub async fn start() -> Self {
        Self::start_as("127.0.0.1").await
    }

    /// Start one known under `host`, which must lead to 127.0.0.1.
    pub async fn start_as(host: &str) -> Self {
        let (certificates, server_config) = self_signed_tls_certs_and_config();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a free port");
        let tls = TlsConfig::from_https_listener(listener, CertConfig::Manual { server_config })
            .expect("the listener's address");
        let url = format!("https://{host}:{}", tls.https_bind_addr.port());
        let mut relay = RelayConfig::new((Ipv4Addr::LOCALHOST, 0));
        relay.tls = Some(tls);
        relay.relay_urls =
            Some(RelayUrls::new([url.parse().expect("an address")]).expect("an address"));
        let shown = Shown::default();
        relay.access = Arc::new(shown.clone());
        let mut config = ServerConfig::default();
        config.relay = Some(relay);
        config.quic = Some(QuicConfig::new((Ipv4Addr::LOCALHOST, 0)));
        let server = Server::spawn(config).await.expect("a relay");
        let discovery_port = server.quic_addr().expect("discovery").port();
        Self {
            relay: Relay {
                url,
                discovery_port,
            },
            certificate: certificates[0].to_vec(),
            shown,
            server,
        }
    }

    /// Trust this relay and no other.
    pub fn trust(&self) -> Trust {
        Trust::Only(self.certificate.clone())
    }

    /// Its certificate (DER).
    pub fn certificate(&self) -> &[u8] {
        &self.certificate
    }

    /// The passes `key` came with, in order.
    pub fn shown_by(&self, key: &Key) -> Vec<String> {
        let shown = self.shown.0.lock().expect("the list");
        let mine = shown.iter().filter(|(k, _)| k == key);
        mine.map(|(_, pass)| pass.clone()).collect()
    }

    /// How many connections were asked for, by anybody.
    pub fn shown(&self) -> usize {
        self.shown.0.lock().expect("the list").len()
    }

    /// Turn this pass away from now on, as one signed with a key that was taken out.
    pub fn refuse(&self, pass: &str) {
        let mut refused = self.shown.1.lock().expect("the list");
        refused.push(pass.to_owned());
    }

    /// Stop it, as a relay that went away.
    pub async fn stop(self) {
        let _ = self.server.shutdown().await;
    }
}
