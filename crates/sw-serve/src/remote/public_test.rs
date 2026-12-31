//! Prove that the published IPv4 address leads back to this process.

use super::{Remote, State, domain, name_client_builder};
use crate::Peer;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::{
    error::Error as _,
    io,
    net::SocketAddr,
    sync::{Arc, LazyLock},
    time::Duration,
};
use sw_api::{
    LastRemoteAccessTest, RemoteAccessEcho, RemoteAccessTest, RemoteAccessTestResult as Outcome,
};
use sw_control::{Error, Result, Sha256Mac};
use tokio::{sync::watch, time::Instant};
use tokio_rustls::rustls;
use tokio_util::sync::DropGuard;

const LIMIT: Duration = Duration::from_secs(5);
const MAX_REPLY: usize = 256;
const TEST_INTERVAL: Duration = Duration::from_secs(15 * 60);

static PROOF_KEY: LazyLock<Result<Sha256Mac>> = LazyLock::new(|| Sha256Mac::new(&random::<32>()?));

pub(super) struct Probe {
    receiver: watch::Receiver<Option<Result<RemoteAccessTest>>>,
    _cancel: DropGuard,
}

fn conflict(message: &str) -> Error {
    Error::Detail {
        code: "conflict",
        message: message.into(),
        field: None,
    }
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    crate::tls::provider()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| Error::Unavailable)?;
    Ok(bytes)
}

fn proof_key() -> Result<&'static Sha256Mac> {
    PROOF_KEY.as_ref().map_err(|_| Error::Unavailable)
}

pub(crate) fn echo(remote: &Remote, peer: Peer, nonce: &str) -> Result<RemoteAccessEcho> {
    {
        let now = Instant::now();
        let mut window = remote.echo_window.lock().map_err(|_| Error::Unavailable)?;
        let (until, count) = window.get_or_insert((now + Duration::from_secs(60), 0));
        if now >= *until {
            (*until, *count) = (now + Duration::from_secs(60), 0);
        }
        if *count == 10 {
            return Err(Error::Throttled((*until - now).as_secs().max(1)));
        }
        *count += 1;
    }
    let Peer::Named { origin, .. } = peer else {
        return Err(Error::Rule("not_found"));
    };
    if !remote.is_public_origin(&origin) {
        return Err(Error::Rule("not_found"));
    }
    if nonce.len() != 32 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Rule("malformed"));
    }
    Ok(RemoteAccessEcho {
        proof: URL_SAFE_NO_PAD.encode(proof_key()?.sign(nonce.as_bytes())),
    })
}

impl Remote {
    fn is_public_origin(&self, origin: &str) -> bool {
        let state = self.state();
        state.settings.outside_enabled
            && state.settings.id.as_ref().is_some_and(|id| {
                self.named_origin(&domain(id), &state)
                    .eq_ignore_ascii_case(origin)
            })
    }

    fn public_target(state: &State) -> Option<(String, SocketAddr)> {
        let settings = &state.settings;
        let (address, _) = state.outside.published.as_ref()?;
        let port = state.outside.effective_port(settings.external_port)?;
        Some((domain(settings.id.as_ref()?), (*address, port).into()))
    }

    pub(super) fn next_public_test(&self) -> Option<Instant> {
        #[cfg(test)]
        if self.test_public_root.lock().unwrap().is_none() {
            return None;
        }
        let state = self.state();
        if !state.settings.outside_enabled || Self::public_target(&state).is_none() {
            return None;
        }
        Some(
            state
                .outside
                .checked
                .map_or_else(Instant::now, |at| at + TEST_INTERVAL),
        )
    }

    pub(crate) async fn test_public(self: &Arc<Self>) -> Result<RemoteAccessTest> {
        let mut receiver = {
            let mut state = self.state();
            if !state.settings.outside_enabled {
                return Err(conflict("Outside access is off."));
            }
            let (name, address) = Self::public_target(&state)
                .ok_or_else(|| conflict("Publishing the public address…"))?;
            if let Some(probe) = &state.outside.probe {
                probe.receiver.clone()
            } else {
                let (sender, receiver) = watch::channel(None);
                let cancel = self.outside_stop.child_token();
                state.outside.probe = Some(Probe {
                    receiver: receiver.clone(),
                    _cancel: cancel.clone().drop_guard(),
                });
                let remote = self.clone();
                tokio::spawn(async move {
                    let result = tokio::select! {
                        _ = cancel.cancelled() => Err(conflict("The public address changed.")),
                        result = remote.probe_public(&name, address) => result,
                    };
                    let mut state = remote.state();
                    if cancel.is_cancelled() {
                        sender.send_replace(Some(Err(conflict("The public address changed."))));
                        return;
                    }
                    state.outside.probe = None;
                    state.outside.checked = Some(Instant::now());
                    if let Ok(test) = &result
                        && let Some(at_us) =
                            sw_control::now_us().ok().and_then(|us| us.try_into().ok())
                    {
                        state.outside.last_test = Some(LastRemoteAccessTest {
                            result: test.result,
                            at_us,
                        });
                    }
                    sender.send_replace(Some(result));
                });
                receiver
            }
        };
        receiver
            .wait_for(Option::is_some)
            .await
            .map_err(|_| Error::Unavailable)?
            .clone()
            .ok_or(Error::Unavailable)?
    }

    async fn probe_public(&self, name: &str, address: SocketAddr) -> Result<RemoteAccessTest> {
        let nonce = format!("{:032x}", u128::from_be_bytes(random()?));
        let key = proof_key()?;
        let client = name_client_builder()
            .https_only(true)
            .timeout(LIMIT)
            .resolve(name, address);
        #[cfg(test)]
        let client = {
            assert!(address.ip().is_loopback() && address.port() != 8765);
            let root = self.test_public_root.lock().unwrap().clone();
            if let Some(root) = root {
                client
                    .tls_built_in_root_certs(false)
                    .add_root_certificate(root)
            } else {
                client
            }
        };
        let client = client.build().map_err(|_| Error::Unavailable)?;
        let url = format!(
            "https://{name}:{}/v0/remote-access/echo/{nonce}",
            address.port()
        );
        let response = client.get(url).send().await;
        if response
            .as_ref()
            .is_ok_and(|reply| reply.status() == reqwest::StatusCode::TOO_MANY_REQUESTS)
        {
            return Err(Error::Rule("rate_limited"));
        }
        let result = match fetch_proof(response).await {
            Ok(Some(proof)) if key.verify(nonce.as_bytes(), &proof) => Outcome::Ok,
            Ok(_) => Outcome::OtherServer,
            Err(error) => failure(&error),
        };
        let detail = match result {
            Outcome::Ok => "This server answered on its public address.",
            Outcome::Refused => "The connection was refused.",
            Outcome::TimedOut => "The connection timed out.",
            Outcome::Certificate => "The certificate could not be verified.",
            Outcome::OtherServer => "The public address did not return this server's proof.",
        };
        Ok(RemoteAccessTest {
            result,
            detail: detail.into(),
        })
    }
}

async fn fetch_proof(
    response: reqwest::Result<reqwest::Response>,
) -> reqwest::Result<Option<Vec<u8>>> {
    let mut response = response?;
    if response.status() != reqwest::StatusCode::OK {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > MAX_REPLY {
            return Ok(None);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice::<RemoteAccessEcho>(&bytes)
        .ok()
        .and_then(|reply| URL_SAFE_NO_PAD.decode(reply.proof).ok()))
}

fn failure(error: &reqwest::Error) -> Outcome {
    if error.is_timeout() {
        return Outcome::TimedOut;
    }
    let mut cause = error.source();
    while let Some(error) = cause {
        if let Some(io) = error.downcast_ref::<io::Error>() {
            match io.kind() {
                io::ErrorKind::ConnectionRefused
                | io::ErrorKind::HostUnreachable
                | io::ErrorKind::NetworkUnreachable => return Outcome::Refused,
                io::ErrorKind::TimedOut => return Outcome::TimedOut,
                _ => {}
            }
        }
        if matches!(
            error.downcast_ref::<rustls::Error>(),
            Some(rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented)
        ) {
            return Outcome::Certificate;
        }
        cause = error
            .downcast_ref::<io::Error>()
            .and_then(io::Error::get_ref)
            .map(|inner| inner as &dyn std::error::Error)
            .or_else(|| error.source());
    }
    Outcome::OtherServer
}
