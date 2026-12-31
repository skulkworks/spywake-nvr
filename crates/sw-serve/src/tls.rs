use crate::ServeError;
use base64::{Engine, engine::general_purpose::STANDARD};
use rcgen::{
    CertificateParams, DistinguishedName, ExtendedKeyUsagePurpose, KeyPair, KeyUsagePurpose,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufReader, Write},
    net::SocketAddr,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::Arc,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        self, ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
        server::{ClientHello, ResolvesServerCert},
        sign::CertifiedKey,
    },
};

#[derive(Serialize, Deserialize)]
struct Generated {
    hosts: Vec<String>,
    renew_at: i64,
    pem: String,
    key: String,
}

#[derive(Clone)]
pub(crate) struct Identity {
    pub acceptor: TlsAcceptor,
    pub spki: sw_api::SpkiSha256,
    pub fingerprint: String,
}

/// Resolve the HTTPS origin for a listener, requiring an exact configured origin for wildcard addresses.
pub fn origin(address: SocketAddr, configured: Option<&str>) -> Result<url::Url, ServeError> {
    let url = if let Some(configured) = configured {
        let url = url::Url::parse(configured).map_err(|_| ServeError::Origin)?;
        if url.origin().ascii_serialization() != configured {
            return Err(ServeError::Origin);
        }
        url
    } else {
        if address.ip().is_unspecified() {
            return Err(ServeError::Origin);
        }
        url::Url::parse(&format!("https://{address}")).map_err(|_| ServeError::Origin)?
    };
    if url.scheme() != "https" || url.host().is_none() {
        return Err(ServeError::Origin);
    }
    Ok(url)
}

fn generated(
    data: &Path,
    hosts: Vec<String>,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), ServeError> {
    let path = data.join("tls-identity.json");
    let old: Option<Generated> = match read_private(&path) {
        Ok(file) => Some(serde_json::from_reader(file).map_err(|_| ServeError::Identity)?),
        Err(ServeError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let now = time::OffsetDateTime::now_utc();
    let stored = match old {
        Some(g) if g.hosts == hosts && g.renew_at > now.unix_timestamp() => g,
        old => {
            let key = match old {
                Some(g) => KeyPair::from_pem(&g.key),
                None => KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256),
            }
            .map_err(|_| ServeError::Identity)?;
            let mut params =
                CertificateParams::new(hosts.clone()).map_err(|_| ServeError::Identity)?;
            params.distinguished_name = DistinguishedName::new();
            params.not_before = now - time::Duration::minutes(5);
            params.not_after = params.not_before + time::Duration::days(365);
            params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
            params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
            let cert = params.self_signed(&key).map_err(|_| ServeError::Identity)?;
            let g = Generated {
                hosts,
                renew_at: (now + time::Duration::days(335)).unix_timestamp(),
                pem: cert.pem(),
                key: key.serialize_pem(),
            };
            let mut file = tempfile::NamedTempFile::new_in(data)?;
            serde_json::to_writer(&mut file, &g).map_err(|_| ServeError::Identity)?;
            file.flush()?;
            file.as_file().sync_all()?;
            file.persist(path).map_err(|e| ServeError::Io(e.error))?;
            fs::File::open(data)?.sync_all()?;
            g
        }
    };
    let cert =
        CertificateDer::from_pem_slice(stored.pem.as_bytes()).map_err(|_| ServeError::Identity)?;
    let key =
        PrivateKeyDer::from_pem_slice(stored.key.as_bytes()).map_err(|_| ServeError::Identity)?;
    Ok((vec![cert], key))
}

pub(crate) fn read_private(path: &Path) -> Result<fs::File, ServeError> {
    let m = path.symlink_metadata()?;
    if !m.is_file() || m.mode() & 0o077 != 0 || m.uid() != rustix::process::geteuid().as_raw() {
        return Err(ServeError::Identity);
    }
    Ok(fs::File::open(path)?)
}

pub(crate) fn provider() -> rustls::crypto::CryptoProvider {
    // The v0 self-signed identity uses the reviewed P-256 ring provider.
    #[allow(deprecated)]
    let mut provider = rustls::crypto::ring::default_provider();
    // Browsers and the apps send a key for X25519 with their first message. Offered P-384 as well, rustls (since
    // 0.23.48) picks it by rank whatever the order here, and asks for a second message: a round trip more for every
    // connection. Every TLS 1.3 client has P-256. (Certificates with P-384 keys are not affected.)
    provider
        .kx_groups
        .retain(|group| group.name() != rustls::NamedGroup::secp384r1);
    provider
}

pub(crate) fn spki(key: &CertifiedKey) -> Result<sw_api::SpkiSha256, ServeError> {
    let spki = key.key.public_key().ok_or(ServeError::Identity)?;
    STANDARD
        .encode(Sha256::digest(spki.as_ref()))
        .try_into()
        .map_err(|_| ServeError::Identity)
}

/// The pin of a certificate received from the other side.
pub(crate) fn certificate_spki(certificate: &CertificateDer<'_>) -> Option<sw_api::SpkiSha256> {
    use x509_parser::prelude::{FromDer, X509Certificate};
    let (_, parsed) = X509Certificate::from_der(certificate).ok()?;
    STANDARD
        .encode(Sha256::digest(parsed.public_key().raw))
        .try_into()
        .ok()
}

struct Certificates {
    local: Arc<CertifiedKey>,
    remote: Option<Arc<crate::remote::Remote>>,
}

impl std::fmt::Debug for Certificates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Certificates")
    }
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let asked = self.remote.as_ref().zip(hello.server_name());
        if asked.is_some_and(|(remote, host)| remote.refuses(host)) {
            // No connection at all, rather than a warning that a person clicks away to sign in at a name that may be
            // somebody else's.
            return None;
        }
        let named = asked.and_then(|(remote, host)| remote.certificate_for(host));
        Some(named.unwrap_or_else(|| self.local.clone()))
    }
}

impl Identity {
    pub fn load(
        data: &Path,
        address: SocketAddr,
        origin: &url::Url,
        remote: Option<Arc<crate::remote::Remote>>,
    ) -> Result<Self, ServeError> {
        let chain = data.join("tls-chain.pem");
        let owner_key = data.join("tls-key.pem");
        let owner = chain.try_exists()? || owner_key.try_exists()?;
        let (certs, key) = if owner {
            let certs =
                CertificateDer::pem_reader_iter(&mut BufReader::new(fs::File::open(chain)?))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| ServeError::Identity)?;
            let key =
                PrivateKeyDer::from_pem_reader(&mut BufReader::new(read_private(&owner_key)?))
                    .map_err(|_| ServeError::Identity)?;
            (certs, key)
        } else {
            let host = match origin.host().ok_or(ServeError::Origin)? {
                url::Host::Domain(name) => name.to_string(),
                url::Host::Ipv4(ip) => ip.to_string(),
                url::Host::Ipv6(ip) => ip.to_string(),
            };
            let mut hosts = vec![host];
            if !address.ip().is_unspecified() && !hosts.contains(&address.ip().to_string()) {
                hosts.push(address.ip().to_string());
            }
            generated(data, hosts)?
        };
        let leaf = certs.first().ok_or(ServeError::Identity)?;
        let fingerprint = Sha256::digest(leaf.as_ref())
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        let provider = Arc::new(provider());
        let signer = provider.key_provider.load_private_key(key).map_err(|_| {
            if owner {
                ServeError::IdentityKeyType
            } else {
                ServeError::Identity
            }
        })?;
        let local = Arc::new(CertifiedKey::new(certs, signer));
        local.keys_match().map_err(|_| ServeError::Identity)?;
        let spki = spki(&local)?;
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| ServeError::Identity)?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(Certificates { local, remote }));
        Ok(Self {
            acceptor: TlsAcceptor::from(Arc::new(config)),
            spki,
            fingerprint,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn owner_files_with_a_mismatched_key_are_refused() {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let addr = "127.0.0.1:0".parse().unwrap();
        let public = origin(addr, None).unwrap();
        let write = |dir: &Path, cert_key: &rcgen::KeyPair, key: &rcgen::KeyPair| {
            let params = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
            fs::write(
                dir.join("tls-chain.pem"),
                params.self_signed(cert_key).unwrap().pem(),
            )
            .unwrap();
            let _ = fs::remove_file(dir.join("tls-key.pem"));
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(dir.join("tls-key.pem"))
                .unwrap()
                .write_all(key.serialize_pem().as_bytes())
                .unwrap();
        };
        let a = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let b = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), &a, &a);
        assert!(Identity::load(dir.path(), addr, &public, None).is_ok());
        write(dir.path(), &a, &b);
        assert!(matches!(
            Identity::load(dir.path(), addr, &public, None),
            Err(ServeError::Identity)
        ));
    }
    #[test]
    fn owner_key_types_the_provider_cannot_use_are_refused_with_a_clear_message() {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let addr = "127.0.0.1:0".parse().unwrap();
        let public = origin(addr, None).unwrap();
        let write = |dir: &Path, chain: String, key: &[u8]| {
            fs::write(dir.join("tls-chain.pem"), chain).unwrap();
            let _ = fs::remove_file(dir.join("tls-key.pem"));
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(dir.join("tls-key.pem"))
                .unwrap()
                .write_all(key)
                .unwrap();
        };
        let params = || rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        for alg in [
            &rcgen::PKCS_ECDSA_P256_SHA256,
            &rcgen::PKCS_ECDSA_P384_SHA384,
            &rcgen::PKCS_ED25519,
        ] {
            let key = rcgen::KeyPair::generate_for(alg).unwrap();
            let chain = params().self_signed(&key).unwrap().pem();
            write(dir.path(), chain, key.serialize_pem().as_bytes());
            assert!(
                Identity::load(dir.path(), addr, &public, None).is_ok(),
                "{alg:?}"
            );
        }
        // An X25519 key is a valid PKCS#8 key that can only agree keys, never sign.
        let mut der = vec![
            0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x04, 0x22,
            0x04, 0x20,
        ];
        der.extend(Sha256::digest(b"throwaway test key material"));
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            STANDARD.encode(&der)
        );
        let signer = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        write(
            dir.path(),
            params().self_signed(&signer).unwrap().pem(),
            pem.as_bytes(),
        );
        let error = Identity::load(dir.path(), addr, &public, None)
            .err()
            .unwrap();
        assert!(matches!(error, ServeError::IdentityKeyType));
        let message = error.to_string();
        assert!(
            message.contains("tls-key.pem") && message.contains("cannot use"),
            "{message}"
        );
    }
    /// Asked for a key it didn't send, a client answers with a second hello: a round trip more for every connection.
    #[test]
    fn a_browser_s_first_hello_is_enough() {
        use rustls::crypto::ring::{self, kx_group::*};
        let dir = tempfile::tempdir().unwrap();
        let addr = "127.0.0.1:0".parse().unwrap();
        let identity =
            Identity::load(dir.path(), addr, &origin(addr, None).unwrap(), None).unwrap();
        // As Chrome, Safari and the apps: a key for X25519, and P-256 and P-384 named as known too.
        #[allow(deprecated)]
        let mut like_a_browser = ring::default_provider();
        like_a_browser.kx_groups = vec![X25519, SECP256R1, SECP384R1];
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(like_a_browser))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        let name = "recorder.example".try_into().unwrap();
        let mut client = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
        let mut server = rustls::ServerConnection::new(identity.acceptor.config().clone()).unwrap();
        let mut hello = Vec::new();
        client.write_tls(&mut hello).unwrap();
        server.read_tls(&mut hello.as_slice()).unwrap();
        server.process_new_packets().unwrap();
        assert_eq!(server.handshake_kind(), Some(rustls::HandshakeKind::Full));
    }
    #[test]
    fn same_key_renewal_survives_restart_and_host_changes() {
        let dir = tempfile::tempdir().unwrap();
        let addr = "127.0.0.1:0".parse().unwrap();
        let public = origin(addr, Some("https://recorder.example")).unwrap();
        let first = Identity::load(dir.path(), addr, &public, None).unwrap();
        let second = Identity::load(dir.path(), addr, &public, None).unwrap();
        assert_eq!(first.fingerprint, second.fingerprint);
        let file = dir.path().join("tls-identity.json");
        let mut existing: Generated =
            serde_json::from_reader(fs::File::open(&file).unwrap()).unwrap();
        existing.renew_at = 0;
        fs::write(&file, serde_json::to_vec(&existing).unwrap()).unwrap();
        let renewed = Identity::load(dir.path(), addr, &public, None).unwrap();
        assert_eq!(first.spki, renewed.spki);
        assert_ne!(first.fingerprint, renewed.fingerprint);
        assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
        for bad in [
            "http://localhost",
            "https://user@host",
            "https://host/path",
            "https://host#fragment",
        ] {
            assert!(origin(addr, Some(bad)).is_err());
        }
    }
}
