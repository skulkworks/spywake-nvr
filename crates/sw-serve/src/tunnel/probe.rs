//! The test on the settings page: this server connects to itself the way a phone would, through the relay and only
//! through it, and checks that the listener answers with this server's own certificate.
use super::{Tunnel, live, off};
use crate::{
    Shared,
    remote::{Fault, Remote},
};
use std::{sync::Arc, time::Duration};
use sw_api::{PeerTestResult, SpkiSha256};
use sw_control::{Error, tunnel_keys::Key};
use sw_tunnel::{Closed, RelayState, Setup};
use tokio::{sync::watch, time::timeout};
use tokio_rustls::{
    TlsConnector,
    rustls::{
        self, ClientConfig, DigitallySignedStruct, SignatureScheme,
        client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
        pki_types::{CertificateDer, ServerName, UnixTime},
    },
};

const PATIENCE: Duration = Duration::from_secs(8);

/// The test's own key, let in like a device's until this is dropped. It has no sign-in to use.
struct Guest<'a>(&'a Tunnel, Key);

impl<'a> Guest<'a> {
    /// `None` when the switch was turned off meanwhile.
    fn let_in(tunnel: &'a Tunnel, key: Key) -> Option<Self> {
        let mut state = tunnel.state();
        state.settings.enabled.then(|| {
            state.allowed.insert(key, None);
            Self(tunnel, key)
        })
    }
}

impl Drop for Guest<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.allowed.remove(&self.1);
        state.links.retain(|(link, _)| {
            let other = *link.key() != self.1;
            if !other {
                link.close(Closed::Unknown);
            }
            other
        });
    }
}

impl Tunnel {
    pub async fn test(&self, shared: &Shared) -> sw_control::Result<PeerTestResult> {
        let _one = self.testing.lock().await;
        if !self.enabled() {
            return Err(off());
        }
        let spki = {
            let identity = shared.identity.read().unwrap_or_else(|e| e.into_inner());
            identity.spki.clone()
        };
        let secret = sw_tunnel::generate();
        let key = sw_tunnel::public(&secret);
        let result = match self.test_pass(&shared.remote, &super::text(&key)).await {
            Ok(passes) => {
                let mut changed = self.changed.subscribe();
                let _guest = Guest::let_in(self, key).ok_or_else(off)?;
                let turned_off =
                    async { while self.enabled() && changed.changed().await.is_ok() {} };
                tokio::select! {
                    result = self.go_round(&secret, &passes, spki) => result,
                    () = turned_off => return Err(off()),
                }
            }
            Err(Fault::RateLimited(seconds)) => return Err(Error::Throttled(seconds)),
            Err(Fault::NeedsPlus) => {
                shared.plus.refused();
                return Err(crate::plus::needed());
            }
            Err(_) => PeerTestResult::NameService,
        };
        Ok(result)
    }

    async fn test_pass(
        &self,
        remote: &Remote,
        key: &str,
    ) -> Result<(String, crate::remote::Passes), Fault> {
        let secret = self.state().settings.secret().ok_or(Fault::State)?;
        let server = super::text(&sw_tunnel::public(&secret));
        let (names, id) = remote.tunnel_registration().await?;
        let mut passes = names.passes(&id, &server, &[key.to_owned()], false).await?;
        let pass = passes.devices.remove(key).ok_or(Fault::Names)?;
        Ok((pass, passes))
    }

    async fn go_round(
        &self,
        secret: &[u8; 32],
        (pass, passes): &(String, crate::remote::Passes),
        spki: SpkiSha256,
    ) -> PeerTestResult {
        let Some(server) = self
            .state()
            .settings
            .secret()
            .map(|s| sw_tunnel::public(&s))
        else {
            return PeerTestResult::NoAnswer;
        };
        let phone = sw_tunnel::Tunnel::open(Setup {
            secret,
            relays: &live::relays(passes),
            pass,
            trust: live::trust(self),
            relay_only: true,
        })
        .await;
        let Ok(phone) = phone else {
            return PeerTestResult::Relay;
        };
        let (tell, mut relay) = watch::channel(RelayState::Connecting);
        let there = async {
            tokio::select! {
                () = phone.watch_relay(|state| { tell.send_replace(state); }) => false,
                state = relay.wait_for(|s| *s == RelayState::Connected) => state.is_ok(),
            }
        };
        let result = if timeout(PATIENCE, there).await != Ok(true) {
            PeerTestResult::Relay
        } else {
            let answer = async {
                let link = phone.connect(&server).await.ok()?;
                let stream = link.open().await.ok()?;
                let host = ServerName::try_from("localhost").ok()?;
                TlsConnector::from(Arc::new(client(spki)?))
                    .connect(host, stream)
                    .await
                    .ok()
            };
            match timeout(PATIENCE, answer).await {
                Ok(Some(_)) => PeerTestResult::Ok,
                _ => PeerTestResult::NoAnswer,
            }
        };
        phone.close(Duration::from_millis(300)).await;
        result
    }
}

/// A TLS client for this server alone.
pub(super) fn client(spki: SpkiSha256) -> Option<ClientConfig> {
    let config = ClientConfig::builder_with_provider(Arc::new(crate::tls::provider()))
        .with_safe_default_protocol_versions()
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(OwnCertificate(spki)))
        .with_no_client_auth();
    Some(config)
}

/// Accepts the certificate with this server's key and no other.
#[derive(Debug)]
struct OwnCertificate(SpkiSha256);

fn algorithms() -> CryptoProvider {
    crate::tls::provider()
}

impl ServerCertVerifier for OwnCertificate {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let spki = crate::tls::certificate_spki(certificate);
        if spki.as_ref() == Some(&self.0) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let known = algorithms().signature_verification_algorithms;
        verify_tls12_signature(message, certificate, signature, &known)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let known = algorithms().signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, &known)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        algorithms()
            .signature_verification_algorithms
            .supported_schemes()
    }
}
