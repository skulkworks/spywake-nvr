use std::error::Error as StdError;
use std::io;
use std::sync::Arc;

use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{self, ClientConfig, RootCertStore};

use crate::types::{ConfigError, Reason, SendError};

/// Maximum length of a server host name in ASCII bytes.
const MAX_HOST_LEN: usize = 253;

/// Validated TLS client connector and peer server name.
#[derive(Clone)]
pub(crate) struct TlsState {
    pub(crate) connector: TlsConnector,
    pub(crate) server_name: ServerName<'static>,
}

/// Validates a server host (1..=253 ASCII DNS name or IP address, no white space or control
/// characters) and converts it into a [`ServerName`].
pub(crate) fn parse_host(host: &str) -> Result<ServerName<'static>, ConfigError> {
    if host.is_empty()
        || host.len() > MAX_HOST_LEN
        || !host.is_ascii()
        || host
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(ConfigError::InvalidHost);
    }
    ServerName::try_from(host.to_owned()).map_err(|_| ConfigError::InvalidHost)
}

/// Builds a rustls [`TlsConnector`] using the platform's trusted root certificates plus any
/// extra test roots, naming the `ring` crypto provider explicitly (never the process default).
pub(crate) fn build_tls_connector(
    extra_roots: &[CertificateDer<'static>],
) -> Result<TlsConnector, ConfigError> {
    let native = rustls_native_certs::load_native_certs();
    if native.certs.is_empty() {
        return Err(ConfigError::TlsRoots);
    }
    let mut roots = RootCertStore::empty();
    let (added, _ignored) = roots.add_parsable_certificates(native.certs);
    if added == 0 {
        return Err(ConfigError::TlsRoots);
    }
    for cert in extra_roots {
        roots.add(cert.clone()).map_err(|_| ConfigError::TlsRoots)?;
    }

    // Use the ring provider explicitly without relying on a process-wide default provider.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let client_config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| ConfigError::TlsConfig)?
        .with_root_certificates(roots)
        .with_no_client_auth();

    Ok(TlsConnector::from(Arc::new(client_config)))
}

/// Returns true if `err` wraps a [`rustls::Error`] (directly or in its source chain).
///
/// Non-rustls `InvalidData` errors (for example invalid UTF-8) return false so they are not
/// misclassified as TLS failures.
pub(crate) fn is_tls_peer_error(err: &io::Error) -> bool {
    let mut current: Option<&(dyn StdError + 'static)> =
        err.get_ref().map(|e| e as &(dyn StdError + 'static));
    while let Some(source) = current {
        if source.downcast_ref::<rustls::Error>().is_some() {
            return true;
        }
        current = source.source();
    }
    false
}

/// Classifies an I/O error from TCP connect or name lookup.
pub(crate) fn classify_tcp_connect_error(err: &io::Error) -> SendError {
    if err.kind() == io::ErrorKind::TimedOut {
        return SendError::Retryable {
            reason: Reason::Timeout,
            retry_after: None,
        };
    }
    SendError::Retryable {
        reason: Reason::Connect,
        retry_after: None,
    }
}

/// Classifies an I/O error from a TLS handshake, distinguishing a peer TLS failure
/// (`Permanent { Tls }`) from a closed or reset connection (`Retryable { Connect }`).
pub(crate) fn classify_tls_handshake_error(err: &io::Error) -> SendError {
    if err.kind() == io::ErrorKind::TimedOut {
        return SendError::Retryable {
            reason: Reason::Timeout,
            retry_after: None,
        };
    }
    if is_tls_peer_error(err) {
        return SendError::Permanent {
            reason: Reason::Tls,
        };
    }
    SendError::Retryable {
        reason: Reason::Connect,
        retry_after: None,
    }
}

/// Classifies an I/O error after the connection (and any TLS handshake) is established.
pub(crate) fn classify_post_handshake_io_error(err: &io::Error, is_tls: bool) -> SendError {
    if err.kind() == io::ErrorKind::TimedOut {
        return SendError::Retryable {
            reason: Reason::Timeout,
            retry_after: None,
        };
    }
    if is_tls && is_tls_peer_error(err) {
        return SendError::Permanent {
            reason: Reason::Tls,
        };
    }
    SendError::Retryable {
        reason: Reason::Protocol,
        retry_after: None,
    }
}
