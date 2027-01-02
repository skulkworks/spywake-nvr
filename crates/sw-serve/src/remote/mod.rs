mod acme;
mod dns;
pub(crate) mod names;
pub(crate) use names::Names;
pub(crate) use names::clips::{Begun, Clips, Limits, Used};
pub(crate) use names::passes::Passes;
pub(crate) use names::plus::{Answer, Standing};
pub use names::push::{
    PushDelivery, PushEnvironment, PushError, PushOutcome, PushRelay, send_push,
};
pub(crate) use names::watch::{About, Watched, WatchedAddress};
mod outside;
mod own;
pub(crate) use own::{Ending, Issuing};
mod public_test;
pub(crate) use public_test::echo;
mod router;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::{ErrorKind, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use sw_api::{
    NameHealth, PutRemoteAccess, RebindRemoteName, ReboundRemoteAccess, RemoteAccess,
    RemoteCertificate, RemoteRecoveryCode, SpkiSha256, Version,
};
use sw_control::Condition;
use time::OffsetDateTime;
use tokio::{sync::watch, time::Instant};
use tokio_rustls::rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, pem::PemObject},
    sign::CertifiedKey,
};
use url::{Host, Url};
use x509_parser::prelude::{FromDer, GeneralName, X509Certificate};

const ADDRESS_REFRESH: Duration = Duration::from_secs(3600);
const DNS_SETTLE: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_secs(30);
const FIRST_RETRY: Duration = Duration::from_secs(60);
const MAX_RETRY: Duration = Duration::from_secs(3600);
const RENEW_BEFORE: i64 = 30 * 24 * 3600;
const NAMES_DOMAIN: &str = "spywake.me";
/// The names service. It isn't under the names' own domain, so that domain's DNS can live with any provider.
const NAMES_SERVICE: &str = "https://names.spywake.com/";
/// Where clips sent with a link go, and where they are opened.
const SHARE_SERVICE: &str = "https://share.spywake.com/";
/// The automatic name's certificate.
const CHAIN: &str = "names-cert-chain.json";
const INSTALL_KEY: &str = "names-install-key.json";
/// This installation's number at the names service when only watching from away uses it.
const TUNNEL_ID: &str = "names-tunnel-id.json";

#[derive(thiserror::Error, Debug)]
pub(crate) enum Fault {
    #[error("private name settings or certificate could not be read or saved")]
    State,
    #[error("private name settings or certificate could not be read or saved")]
    Io(#[from] std::io::Error),
    #[error("the name service did not complete the request")]
    Names,
    #[error("the recovery code did not match")]
    RecoveryCode,
    #[error("the name service refused this installation key")]
    Unauthorized,
    #[error("this name moved to another server")]
    Moved,
    #[error("the name service limited the request rate")]
    RateLimited(u64),
    #[error("the certificate authority did not complete the request")]
    Acme,
    #[error("the certificate authority gave out too many certificates for now")]
    AcmeLimit,
    #[error("the name setting changed")]
    Changed,
    #[error("relay passes were stopped for this installation")]
    Stopped,
    #[error("this server has no Spywake+")]
    NeedsPlus,
}
type Result<T> = std::result::Result<T, Fault>;

fn name_client() -> Result<reqwest::Client> {
    name_client_builder().build().map_err(|_| Fault::Names)
}

fn name_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(10))
        .user_agent("name-client/1")
}

fn invalid(message: &str, field: &str) -> sw_control::Error {
    sw_control::Error::Detail {
        code: "invalid_value",
        message: message.to_owned(),
        field: Some(field.to_owned()),
    }
}

fn recovery_error(fault: Fault) -> sw_control::Error {
    match fault {
        Fault::RecoveryCode => invalid("That recovery code does not match this name.", "code"),
        Fault::RateLimited(seconds) => sw_control::Error::Throttled(seconds),
        _ => sw_control::Error::Unavailable,
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    enabled: bool,
    outside_enabled: bool,
    external_port: u16,
    #[serde(rename = "public_cleanup_pending", skip_serializing)]
    legacy_public_cleanup: bool,
    #[serde(alias = "public_sequence")]
    dns_sequence: u64,
    version: u64,
    id: Option<String>,
    cleanup_pending: bool,
    rebind_pending: bool,
    moved: bool,
    handoff_after: i64,
    name_service_url: Option<Url>,
    acme_staging: bool,
    #[cfg(any(test, feature = "test-fixtures"))]
    acme_test_directory_url: Option<Url>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            outside_enabled: false,
            external_port: 8765,
            legacy_public_cleanup: false,
            dns_sequence: 0,
            version: 1,
            id: None,
            cleanup_pending: false,
            rebind_pending: false,
            moved: false,
            handoff_after: 0,
            name_service_url: None,
            acme_staging: false,
            #[cfg(any(test, feature = "test-fixtures"))]
            acme_test_directory_url: None,
        }
    }
}

impl Settings {
    fn endpoints(&self) -> Result<(Url, Url)> {
        let names = match &self.name_service_url {
            Some(url) => url.clone(),
            None => Url::parse(NAMES_SERVICE).map_err(|_| Fault::State)?,
        };
        let ca = if self.acme_staging {
            instant_acme::LetsEncrypt::Staging
        } else {
            instant_acme::LetsEncrypt::Production
        };
        let directory = Url::parse(ca.url()).map_err(|_| Fault::State)?;
        #[cfg(any(test, feature = "test-fixtures"))]
        let directory = match &self.acme_test_directory_url {
            Some(url) if test_http(url) => url.clone(),
            Some(_) => return Err(Fault::State),
            None => directory,
        };
        if !valid_endpoint(&names) || names.path() != "/" || !valid_endpoint(&directory) {
            return Err(Fault::State);
        }
        Ok((names, directory))
    }
}

fn valid_endpoint(url: &Url) -> bool {
    let public_https = url.scheme() == "https"
        && match url.host() {
            Some(Host::Domain(name)) => {
                !name.trim_end_matches('.').eq_ignore_ascii_case("localhost")
            }
            Some(Host::Ipv4(ip)) => !ip.is_loopback(),
            Some(Host::Ipv6(ip)) => !ip
                .to_ipv4_mapped()
                .map_or_else(|| ip.is_loopback(), |mapped| mapped.is_loopback()),
            None => false,
        };
    (public_https || test_http(url))
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn test_http(url: &Url) -> bool {
    cfg!(any(test, feature = "test-fixtures"))
        && url.scheme() == "http"
        && match url.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        }
}

pub(crate) fn private_load<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let file = crate::tls::read_private(path).map_err(|err| match err {
        crate::ServeError::Io(e) => Fault::Io(e),
        _ => Fault::State,
    })?;
    serde_json::from_reader(file).map_err(|_| Fault::State)
}

pub(crate) fn private_save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let data = path.parent().ok_or(Fault::State)?;
    let mut file = tempfile::NamedTempFile::new_in(data)?;
    serde_json::to_writer(&mut file, value).map_err(|_| Fault::State)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    fs::File::open(data)?.sync_all()?;
    Ok(())
}

pub(crate) fn domain(id: &str) -> String {
    format!("{id}.{NAMES_DOMAIN}")
}

fn matches_domain(host: &str, domain: &str) -> bool {
    let host = host.trim_end_matches('.');
    host.eq_ignore_ascii_case(domain)
}

#[derive(Serialize, Deserialize)]
struct Chain {
    id: String,
    directory: Url,
    pem: String,
    /// The chosen name it is for as well.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    own: Option<String>,
}

struct Certificate {
    domain: String,
    own: Option<String>,
    key: Arc<CertifiedKey>,
    spki: SpkiSha256,
    not_before: i64,
    expires: i64,
}

impl Certificate {
    fn load(chain: &Chain, key: &rcgen::KeyPair, allow_legacy: bool) -> Result<Self> {
        let domain = domain(&chain.id);
        let wildcard = format!("*.{domain}");
        let certs = CertificateDer::pem_slice_iter(chain.pem.as_bytes())
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| Fault::Acme)?;
        let leaf = certs.first().ok_or(Fault::Acme)?;
        let (rest, parsed) = X509Certificate::from_der(leaf.as_ref()).map_err(|_| Fault::Acme)?;
        let names = parsed
            .subject_alternative_name()
            .map_err(|_| Fault::Acme)?
            .ok_or(Fault::Acme)?;
        let own = chain.own.as_deref().map(self::domain);
        let names = names.value.general_names.as_slice();
        let exactly = |wanted: &[&str]| {
            names.len() == wanted.len()
                && (wanted.iter()).all(|name| names.contains(&GeneralName::DNSName(name)))
        };
        let right = match &own {
            Some(own) => exactly(&[&domain, own]),
            None => exactly(&[&domain]) || allow_legacy && exactly(&[&domain, &wildcard]),
        };
        if !rest.is_empty() || !right {
            return Err(Fault::Acme);
        }
        let not_before = parsed.validity().not_before.timestamp();
        let expires = parsed.validity().not_after.timestamp();
        let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let key =
            CertifiedKey::from_der(certs, der, &crate::tls::provider()).map_err(|_| Fault::Acme)?;
        let spki = crate::tls::spki(&key).map_err(|_| Fault::Acme)?;
        Ok(Self {
            domain,
            own: chain.own.clone(),
            key: Arc::new(key),
            spki,
            not_before,
            expires,
        })
    }

    fn current(&self, now: i64) -> bool {
        self.not_before <= now && now < self.expires
    }
}

#[derive(Default)]
pub(crate) struct Retry {
    next: Option<Instant>,
    delay: Option<Duration>,
}

impl Retry {
    /// After a new certificate. One that needs renewing as soon as it is there, because it is short or because this
    /// computer's clock is ahead, isn't asked for again at once: that would use up what an authority gives out in a week.
    fn renewed(expires: Option<i64>) -> Self {
        let left = expires.map(|expires| (expires - now()).max(1));
        let wait = |left: i64| Duration::from_secs((left / 2).clamp(1, 86_400) as u64);
        Self {
            next: (left.filter(|left| *left <= RENEW_BEFORE))
                .map(|left| Instant::now() + wait(left)),
            delay: None,
        }
    }

    /// When the next try is due, after a failed one.
    pub(crate) fn next(&self) -> Option<Instant> {
        self.next
    }

    pub(crate) fn due(&self, now: Instant) -> bool {
        self.next.is_none_or(|next| now >= next)
    }

    pub(crate) fn failed(&mut self, now: Instant) {
        let delay = self
            .delay
            .map_or(FIRST_RETRY, |delay| (delay * 2).min(MAX_RETRY));
        self.delay = Some(delay);
        self.next = Some(now + delay);
    }

    /// The same, but as long as the service asked for when it had been asked too often.
    pub(crate) fn failed_by(&mut self, fault: &Fault, now: Instant) {
        self.failed(now);
        if let Fault::RateLimited(seconds) = fault {
            let wait = Duration::from_secs((*seconds).max(1)).min(MAX_RETRY);
            self.next = Some(now + wait);
        }
    }
}

struct State {
    settings: Settings,
    certificate: Option<Certificate>,
    failed: bool,
    // Once attempted, record the LAN address confirmed by the name service, if any.
    lan: Option<Option<Ipv4Addr>>,
    dns_publish_failed: bool,
    renewing: bool,
    pending_code: Option<names::Code>,
    dns_after: Instant,
    outside: outside::Status,
    own: own::Own,
}

pub(crate) struct Remote {
    path: PathBuf,
    listen: SocketAddr,
    local_host: String,
    bad_settings: bool,
    #[cfg(test)]
    test_addresses: Mutex<Option<Vec<IpAddr>>>,
    state: Mutex<State>,
    name_action: tokio::sync::Mutex<()>,
    changed: watch::Sender<()>,
    own_changed: watch::Sender<()>,
    /// Held while the service is asked about the chosen name, so that answers are taken in as they were asked for.
    own_action: tokio::sync::Mutex<()>,
    /// Held while a certificate is asked for.
    issuing: tokio::sync::Mutex<()>,
    outside_wake: tokio::sync::Notify,
    echo_window: Mutex<Option<(Instant, u8)>>,
    outside_stop: tokio_util::sync::CancellationToken,
    outside_upkeep: tokio::sync::Mutex<outside::Upkeep>,
    #[cfg(test)]
    test_network: Mutex<Option<router::Network>>,
    #[cfg(test)]
    test_public_root: Mutex<Option<reqwest::Certificate>>,
}

impl Remote {
    pub fn load(path: &Path, listen: SocketAddr, origin: &Url) -> Self {
        let settings = Self::load_settings(path);
        let bad_settings = settings.is_err();
        let mut settings = settings.unwrap_or_default();
        let local_host = origin.host_str().unwrap_or_default().to_owned();
        if settings
            .id
            .as_ref()
            .is_some_and(|id| matches_domain(&local_host, &domain(id)))
        {
            settings.cleanup_pending |= settings.enabled;
            settings.outside_enabled = false;
            settings.enabled = false;
        }
        settings.cleanup_pending |= !settings.enabled && settings.legacy_public_cleanup;
        let certificate = settings
            .endpoints()
            .ok()
            .and_then(|(_, directory)| load_certificate(path, CHAIN, &settings, &directory));
        let directory = settings.endpoints().ok().map(|(_, directory)| directory);
        let own = own::Own::load(path, &settings, directory.as_ref());
        let wait = settings
            .handoff_after
            .saturating_sub(now())
            .clamp(0, DNS_SETTLE.as_secs() as i64 + 1);
        Self {
            path: path.to_owned(),
            listen,
            local_host,
            bad_settings,
            #[cfg(test)]
            test_addresses: Mutex::new(None),
            state: Mutex::new(State {
                settings,
                certificate,
                failed: false,
                lan: None,
                dns_publish_failed: false,
                renewing: false,
                pending_code: None,
                dns_after: Instant::now() + Duration::from_secs(wait as u64),
                outside: outside::Status::default(),
                own,
            }),
            name_action: tokio::sync::Mutex::new(()),
            changed: watch::Sender::new(()),
            own_changed: watch::Sender::new(()),
            own_action: tokio::sync::Mutex::new(()),
            issuing: tokio::sync::Mutex::new(()),
            outside_wake: tokio::sync::Notify::new(),
            echo_window: Mutex::default(),
            outside_stop: tokio_util::sync::CancellationToken::new(),
            outside_upkeep: tokio::sync::Mutex::default(),
            #[cfg(test)]
            test_network: Mutex::new(None),
            #[cfg(test)]
            test_public_root: Mutex::new(None),
        }
    }

    fn load_settings(path: &Path) -> Result<Settings> {
        let settings = match private_load::<Settings>(&path.join("remote-access.json")) {
            Ok(settings) => settings,
            Err(Fault::Io(e)) if e.kind() == ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e),
        };
        if settings
            .id
            .as_deref()
            .is_some_and(|id| !names::valid_id(id))
        {
            return Err(Fault::State);
        }
        if settings.external_port == 0 || settings.outside_enabled && !settings.enabled {
            return Err(Fault::State);
        }
        Version::try_from(settings.version).map_err(|_| Fault::State)?;
        settings.endpoints()?;
        Ok(settings)
    }

    fn lan_address(&self) -> Option<Ipv4Addr> {
        let listen = self.listen.ip();
        #[cfg(test)]
        if let Some(candidates) = self.test_addresses.lock().unwrap().as_ref() {
            return candidates
                .iter()
                .find_map(|ip| lan_on_default(listen, Some(*ip)));
        }
        #[cfg(not(test))]
        let default = home_address(
            netdev::interface::get_local_ipaddr(),
            netdev::get_interfaces,
        );
        #[cfg(test)]
        let default = None;
        lan_on_default(listen, default)
    }

    fn conflicts(&self, id: &str) -> bool {
        matches_domain(&self.local_host, &domain(id))
    }

    fn unavailable_reason(&self, settings: &Settings) -> Option<&'static str> {
        if self.bad_settings {
            Some("Repair remote-access.json on the server and restart it to use a name.")
        } else if settings.moved {
            Some("This name moved to another server.")
        } else if settings.rebind_pending {
            Some("Checking whether the name moved to this server…")
        } else if settings.id.as_deref().is_some_and(|id| self.conflicts(id)) {
            Some("The configured HTTPS origin and the issued name must use different hostnames.")
        } else if self.lan_address().is_none() {
            Some(
                "No usable LAN address on the default IPv4 route matches this server’s listen address.",
            )
        } else {
            None
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn save(&self, state: &mut State, settings: Settings) -> Result<()> {
        private_save(&self.path.join("remote-access.json"), &settings)?;
        state.settings = settings;
        Ok(())
    }

    #[cfg(test)]
    fn set_enabled(&self, enabled: bool, condition: Condition) -> sw_control::Result<RemoteAccess> {
        self.configure(
            PutRemoteAccess {
                enabled: Some(enabled),
                ..Default::default()
            },
            condition,
        )
    }

    pub fn configure(
        &self,
        change: PutRemoteAccess,
        condition: Condition,
    ) -> sw_control::Result<RemoteAccess> {
        let _action = self
            .name_action
            .try_lock()
            .map_err(|_| sw_control::Error::Unavailable)?;
        let mut state = self.state();
        Self::check_version(&state.settings, condition)?;
        if change.enabled.is_none()
            && change.outside_enabled.is_none()
            && change.external_port.is_none()
        {
            return Err(sw_control::Error::Rule("malformed"));
        }
        let mut settings = state.settings.clone();
        let enabled = change.enabled.unwrap_or(settings.enabled);
        if enabled
            && !settings.enabled
            && let Some(message) = self.unavailable_reason(&settings)
        {
            return Err(invalid(message, "enabled"));
        }
        if change.outside_enabled == Some(true) {
            if !enabled {
                return Err(invalid("Turn on the name first.", "outside_enabled"));
            }
            if !self.listen.is_ipv4() || self.listen.ip().is_loopback() {
                return Err(invalid(
                    "An IPv4 LAN listener is required for outside access.",
                    "outside_enabled",
                ));
            }
        }
        let outside_enabled = enabled && change.outside_enabled.unwrap_or(settings.outside_enabled);
        let external_port = change.external_port.unwrap_or(settings.external_port);
        if external_port == 0 {
            return Err(invalid(
                "Enter a TCP port from 1 to 65535.",
                "external_port",
            ));
        }
        let outside_changed =
            settings.outside_enabled != outside_enabled || settings.external_port != external_port;
        let name_changed = settings.enabled != enabled;
        if name_changed || outside_changed {
            settings.version += 1;
            Version::try_from(settings.version).map_err(|_| sw_control::Error::Unavailable)?;
            if name_changed {
                settings.enabled = enabled;
                settings.cleanup_pending = !enabled && settings.id.is_some();
            }
            settings.outside_enabled = outside_enabled;
            settings.external_port = external_port;
            self.save(&mut state, settings)
                .map_err(|_| sw_control::Error::Unavailable)?;
            if name_changed {
                state.failed = false;
                state.renewing = false;
            }
            state.lan = None;
            state.dns_publish_failed = false;
            self.changed.send_replace(());
            if outside_changed {
                let manual_cleanup = !outside_enabled
                    && (state.outside.manual_cleanup
                        || state.outside.mapping == Some(sw_api::OutsideMapping::Manual)
                            && state.outside.forward_to.is_some());
                state.outside = outside::Status::default();
                state.outside.manual_cleanup = manual_cleanup;
            }
        }
        self.status_in(&state)
    }

    fn check_version(settings: &Settings, condition: Condition) -> sw_control::Result<()> {
        match condition {
            Condition::Match(version) if version == settings.version => Ok(()),
            Condition::Create => Err(sw_control::Error::Rule("malformed")),
            _ => Err(sw_control::Error::Stale(Some(settings.version))),
        }
    }

    pub async fn recovery_code(
        &self,
        replace: bool,
        condition: Condition,
    ) -> sw_control::Result<(u64, RemoteRecoveryCode)> {
        let _action = self.name_action.lock().await;
        let settings = {
            let mut state = self.state();
            Self::check_version(&state.settings, condition)?;
            if !state.settings.enabled {
                return Err(invalid("Turn on the name first.", "enabled"));
            }
            if !replace {
                let code = state
                    .pending_code
                    .take()
                    .ok_or_else(|| sw_control::Error::Detail {
                        code: "already_issued",
                        message:
                            "The recovery code was already shown. Use Make New Code… to replace it."
                                .into(),
                        field: None,
                    })?;
                return Ok((
                    state.settings.version,
                    RemoteRecoveryCode {
                        code: code.grouped(),
                    },
                ));
            }
            state.settings.clone()
        };
        let id = settings
            .id
            .as_deref()
            .ok_or(sw_control::Error::Unavailable)?;
        let (base, _) = settings.endpoints().map_err(recovery_error)?;
        let client = name_client().map_err(recovery_error)?;
        let names = names::Names::open(&client, &base, &self.path, true).map_err(recovery_error)?;
        let code = names::Code::generate().map_err(recovery_error)?;
        Version::try_from(settings.version + 1).map_err(|_| sw_control::Error::Unavailable)?;
        let rotated = names.rotate(id, &code).await;
        if matches!(rotated, Err(Fault::Moved)) {
            self.mark_moved().map_err(recovery_error)?;
        }
        rotated.map_err(recovery_error)?;
        let mut state = self.state();
        let mut settings = state.settings.clone();
        settings.version += 1;
        self.save(&mut state, settings).map_err(recovery_error)?;
        state.pending_code = None;
        Ok((
            state.settings.version,
            RemoteRecoveryCode {
                code: code.grouped(),
            },
        ))
    }

    pub async fn rebind(
        &self,
        request: RebindRemoteName,
        condition: Condition,
    ) -> sw_control::Result<ReboundRemoteAccess> {
        let _action = self.name_action.lock().await;
        let mut settings = self.state().settings.clone();
        Self::check_version(&settings, condition)?;
        if settings.enabled || settings.id.is_some() {
            return Err(invalid("Use a fresh installation to move a name.", "name"));
        }
        let id = names::recovery_id(&request.name).ok_or_else(|| {
            invalid(
                &format!("Enter a {NAMES_DOMAIN} name or its HTTPS address."),
                "name",
            )
        })?;
        let previous = names::Code::parse(&request.code)
            .ok_or_else(|| invalid("That recovery code does not match this name.", "code"))?;
        settings.id = Some(id.clone());
        if let Some(message) = self.unavailable_reason(&settings) {
            return Err(invalid(message, "name"));
        }
        Version::try_from(settings.version + 1).map_err(|_| sw_control::Error::Unavailable)?;
        let (base, _) = settings.endpoints().map_err(recovery_error)?;
        let client = name_client().map_err(recovery_error)?;
        // A key can stand for one installation only. One that was registered for watching from away makes room.
        self.forget_tunnel_registration(true)
            .map_err(recovery_error)?;
        let names =
            names::Names::open(&client, &base, &self.path, false).map_err(recovery_error)?;
        let code = names::Code::generate().map_err(recovery_error)?;
        settings.rebind_pending = true;
        // Leave time for an unanswered request to finish before clearing its intended name.
        settings.handoff_after = now() + POLL.as_secs() as i64;
        self.save(&mut self.state(), settings.clone())
            .map_err(recovery_error)?;
        self.changed.send_replace(());
        if let Err(err) = names.rebind(&id, &previous, &code).await {
            if !matches!(err, Fault::Names) {
                self.finish_rebind(settings, false)
                    .map_err(recovery_error)?;
                return Err(recovery_error(err));
            }
            if !matches!(names.owns(&id).await, Ok(true)) {
                return Err(recovery_error(err));
            }
        }
        self.finish_rebind(settings, true).map_err(recovery_error)?;
        Ok(ReboundRemoteAccess {
            status: self.status()?,
            code: code.grouped(),
        })
    }

    /// The number watching from away asks for its relay passes with: the name's when this server has one, else its own.
    pub(crate) fn tunnel_id(&self) -> Option<String> {
        let settings = self.state().settings.clone();
        let own = || {
            self.path.join(INSTALL_KEY).exists().then_some(())?;
            private_load::<String>(&self.path.join(TUNNEL_ID))
                .ok()
                .filter(|id| names::valid_id(id))
        };
        match settings.id {
            Some(id) if !settings.moved && !settings.rebind_pending => Some(id),
            // The name was given to this same number, which went with it.
            Some(id) if settings.moved => own().filter(|own| *own != id),
            _ => own(),
        }
    }

    /// Whether this server's number went to another computer with its name, and no other was given since.
    pub(crate) fn tunnel_moved_away(&self) -> bool {
        self.moved_away().is_some()
    }

    /// The number that went to another computer, as long as this server has no other.
    pub(crate) fn moved_away(&self) -> Option<String> {
        let id = {
            let settings = &self.state().settings;
            settings.id.clone().filter(|_| settings.moved)
        };
        id.filter(|_| self.tunnel_id().is_none())
    }

    /// Whether this server has a name, which alerts in the apps are sent under.
    pub(crate) fn has_name(&self) -> bool {
        let settings = &self.state().settings;
        settings.id.is_some() && !settings.moved && !settings.rebind_pending
    }

    /// The names service as watching from away uses it, with this installation's number there. A server without a name
    /// is registered first, which gives it a number and nothing else.
    pub(crate) async fn tunnel_registration(&self) -> Result<(names::Names, String)> {
        let client = name_client()?;
        let (names, id) = {
            // Held for the key file only, never while the service is asked.
            let _action = self.name_action.lock().await;
            let settings = self.state().settings.clone();
            if self.bad_settings {
                return Err(Fault::State);
            }
            if settings.rebind_pending {
                return Err(Fault::Changed);
            }
            let (base, _) = settings.endpoints()?;
            let id = self.tunnel_id();
            (
                names::Names::open(&client, &base, &self.path, id.is_some())?,
                id,
            )
        };
        if let Some(id) = id {
            return Ok((names, id));
        }
        let id = names.register_quietly().await?;
        private_save(&self.path.join(TUNNEL_ID), &id)?;
        Ok((names, id))
    }

    /// Whether we run a relay that watching from away could use.
    pub(crate) async fn relays_offered(&self) -> Result<bool> {
        let (base, _) = self.state().settings.endpoints()?;
        names::passes::relays_offered(&name_client()?, &base).await
    }

    /// The names service no longer knows this installation's number under its key. Returns whether that is because its
    /// name was moved to another server.
    pub(crate) async fn tunnel_number_gone(&self) -> Result<bool> {
        let _action = self.name_action.lock().await;
        let named = {
            let settings = &self.state().settings;
            settings.id.is_some() && !settings.moved && !settings.rebind_pending
        };
        if named {
            self.mark_moved()?;
        } else {
            self.forget_tunnel_registration(false)?;
        }
        Ok(named)
    }

    fn forget_tunnel_registration(&self, with_key: bool) -> Result<()> {
        let id = self.path.join(TUNNEL_ID);
        if !id.try_exists()? {
            return Ok(());
        }
        if with_key && self.path.join(INSTALL_KEY).try_exists()? {
            fs::remove_file(self.path.join(INSTALL_KEY))?;
        }
        Ok(fs::remove_file(id)?)
    }

    /// Signalled when the name's settings change.
    pub(crate) fn settings_changed(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    fn finish_rebind(&self, mut settings: Settings, owned: bool) -> Result<()> {
        let mut state = self.state();
        settings.rebind_pending = false;
        if owned {
            settings.version += 1;
            settings.enabled = settings.id.as_deref().is_some_and(|id| !self.conflicts(id));
            settings.handoff_after = now() + DNS_SETTLE.as_secs() as i64 + 1;
            state.dns_after = Instant::now() + DNS_SETTLE;
        } else {
            settings.id = None;
            settings.handoff_after = 0;
        }
        self.save(&mut state, settings)?;
        self.changed.send_replace(());
        Ok(())
    }

    fn mark_moved(&self) -> Result<()> {
        let mut state = self.state();
        state.settings.enabled = false;
        state.settings.cleanup_pending = false;
        state.settings.outside_enabled = false;
        state.outside = outside::Status::default();
        self.outside_wake.notify_one();
        state.settings.moved = true;
        state.pending_code = None;
        self.changed.send_replace(());
        private_save(&self.path.join("remote-access.json"), &state.settings)
    }

    pub fn status(&self) -> sw_control::Result<RemoteAccess> {
        self.status_in(&self.state())
    }

    fn status_in(&self, state: &State) -> sw_control::Result<RemoteAccess> {
        let settings = &state.settings;
        let now = now();
        let serving = state.serving(now);
        let certificate = match (serving, settings.enabled, state.failed) {
            (_, false, _) => RemoteCertificate::Disabled,
            (Some(cert), true, _) if cert.expires <= now => RemoteCertificate::Expired,
            (Some(cert), true, true) if cert.current(now) => RemoteCertificate::RenewalFailed,
            (Some(cert), true, false) if cert.current(now) => RemoteCertificate::Ready,
            (_, true, true) => RemoteCertificate::Failed,
            _ => RemoteCertificate::Pending,
        };
        let unavailable_reason = self.unavailable_reason(settings);
        let url = settings
            .id
            .as_ref()
            .filter(|_| settings.enabled && unavailable_reason.is_none())
            .map(|id| format!("{}/", self.named_origin(&domain(id), state)));
        let expires_us = serving
            .and_then(|cert| cert.expires.checked_mul(1_000_000))
            .and_then(|us| us.try_into().ok());
        Ok(RemoteAccess {
            enabled: settings.enabled,
            version: settings.version.try_into()?,
            url,
            certificate,
            expires_us: if settings.enabled { expires_us } else { None },
            lan_addresses_reported: state.lan.map(|address| address.is_some()),
            name_health: settings.enabled.then(|| name_health(state, now)),
            cleanup_pending: settings.cleanup_pending,
            unavailable_reason: unavailable_reason.map(str::to_owned),
            recovery_code_pending: settings.enabled && state.pending_code.is_some(),
            can_rebind: !settings.enabled && settings.id.is_none() && unavailable_reason.is_none(),
            outside: Some(self.outside_status(state)),
        })
    }

    /// Whether the name leads only to the home network: outside access is off, and no port it had on the router is left.
    /// Some routers give callers from outside an address of the home, so the caller's address alone doesn't tell.
    pub(crate) fn only_at_home(&self) -> bool {
        let state = self.state();
        !state.settings.outside_enabled && !state.outside.may_be_open()
    }

    #[cfg(test)]
    pub(crate) fn tell_settings_changed(&self) {
        self.changed.send_replace(());
    }

    #[cfg(test)]
    pub(crate) fn set_outside(&self, on: bool) {
        self.state().settings.outside_enabled = on;
    }

    /// Where a link in an email leads. A port forwarded by hand is used only once the server has got through it: a link has
    /// no other way to try.
    pub fn password_origin(&self, configured: &str) -> String {
        let proven = {
            let state = self.state();
            !state.settings.outside_enabled
                || state.outside.port.is_some()
                || (state.outside.last_test.as_ref())
                    .is_some_and(|test| test.result == sw_api::RemoteAccessTestResult::Ok)
        };
        self.published_connection()
            .filter(|_| proven)
            .map(|route| {
                let host = self.state().own_link_host(now()).unwrap_or(route.host);
                if route.port == 443 {
                    format!("https://{host}")
                } else {
                    format!("https://{host}:{}", route.port)
                }
            })
            .unwrap_or_else(|| configured.to_owned())
    }

    /// The chosen name's origin, for a link that leads to the configured origin without one: `None` until the name and
    /// the way there work.
    pub(crate) fn own_origin(&self) -> Option<String> {
        self.state().own_link_host(now())?;
        let origin = self.password_origin("");
        (!origin.is_empty()).then_some(origin)
    }

    /// Returns a name only while its certificate and published address can be used together. Always the automatic one: apps
    /// remember it, and it never changes.
    /// With a port forwarded by hand, that is the port chosen in Settings; an app that gets nowhere on it tries its other ways.
    pub(crate) fn published_connection(&self) -> Option<sw_api::NamedConnection> {
        let state = self.state();
        if let Some(cert) = state.serving(now())
            && state.settings.enabled
            && cert.current(now())
            && !state.dns_publish_failed
            && if state.settings.outside_enabled {
                state.outside.published.is_some()
            } else {
                state
                    .lan
                    .flatten()
                    .is_some_and(|address| self.lan_address() == Some(address))
            }
        {
            let port = if state.settings.outside_enabled {
                (state.outside).effective_port(state.settings.external_port)?
            } else {
                self.listen.port()
            };
            return Some(sw_api::NamedConnection {
                host: cert.domain.clone(),
                port,
                spki_sha256: cert.spki.clone(),
            });
        }
        None
    }

    fn named_origin(&self, domain: &str, state: &State) -> String {
        let port = if state.settings.outside_enabled {
            state.outside.port.unwrap_or(state.settings.external_port)
        } else {
            self.listen.port()
        };
        if port == 443 {
            format!("https://{domain}")
        } else {
            format!("https://{domain}:{port}")
        }
    }

    /// The certificate for a host that is one of this server's names now, and that name's origin.
    fn answers(&self, host: &str) -> Option<(Arc<CertifiedKey>, String, SpkiSha256)> {
        let state = self.state();
        let now = now();
        let cert =
            (state.serving(now)).filter(|cert| state.settings.enabled && cert.current(now))?;
        let name = if matches_domain(host, &cert.domain) {
            cert.domain.clone()
        } else {
            state
                .own_host(now)
                .filter(|own| matches_domain(host, own))?
        };
        Some((
            cert.key.clone(),
            self.named_origin(&name, &state),
            cert.spki.clone(),
        ))
    }

    pub fn certificate_for(&self, host: &str) -> Option<Arc<CertifiedKey>> {
        self.answers(host).map(|(key, ..)| key)
    }

    pub fn origin_for(&self, host: &str) -> Option<(String, SpkiSha256)> {
        self.answers(host).map(|(_, origin, spki)| (origin, spki))
    }

    fn next_dns_sequence(&self, id: &str, version: u64) -> Result<u64> {
        let mut state = self.state();
        let mut settings = state.settings.clone();
        if settings.version != version
            || settings.id.as_deref() != Some(id)
            || settings.moved
            || settings.rebind_pending
        {
            return Err(Fault::Changed);
        }
        let sequence = settings.dns_sequence.checked_add(1).ok_or(Fault::State)?;
        Version::try_from(sequence).map_err(|_| Fault::State)?;
        settings.dns_sequence = sequence;
        self.save(&mut state, settings)?;
        Ok(sequence)
    }

    pub async fn run(&self) {
        let mut changed = self.changed.subscribe();
        let mut retry = Retry::default();
        let mut client = None;
        loop {
            let cycle = async {
                let mut settings = self.state().settings.clone();
                let action =
                    if settings.rebind_pending || (settings.enabled && settings.id.is_none()) {
                        let guard = self.name_action.lock().await;
                        settings = self.state().settings.clone();
                        Some(guard)
                    } else {
                        None
                    };
                if !(settings.enabled || settings.rebind_pending) {
                    return Ok(());
                }
                let (base, directory) = settings.endpoints()?;
                if client.is_none() {
                    client = Some(name_client()?);
                }
                let names = names::Names::open(
                    client.as_ref().ok_or(Fault::Names)?,
                    &base,
                    &self.path,
                    settings.id.is_some(),
                )?;
                if settings.rebind_pending {
                    let id = settings.id.as_deref().ok_or(Fault::State)?;
                    let owned = names.owns(id).await?;
                    return if owned || now() >= settings.handoff_after {
                        self.finish_rebind(settings, owned)
                    } else {
                        Ok(())
                    };
                }
                let id = match settings.id.as_deref() {
                    Some(id) => id.to_owned(),
                    None => self.register(&names).await?,
                };
                drop(action);
                let dns_after = self.state().dns_after;
                if dns_after > Instant::now() {
                    let mut wake = changed.clone();
                    tokio::select! {
                        _ = wake.changed() => return Err(Fault::Changed),
                        _ = tokio::time::sleep_until(dns_after) => {}
                    }
                }
                self.update_certificate(
                    &id,
                    &settings,
                    &names,
                    &directory,
                    &mut retry,
                    &mut changed,
                )
                .await
            };
            if let Err(err) = cycle.await
                && !matches!(err, Fault::Changed)
            {
                if matches!(err, Fault::Moved) {
                    let _action = self.name_action.lock().await;
                    if let Err(save) = self.mark_moved() {
                        eprintln!("{NAMES_DOMAIN} name: {save}");
                    }
                } else if self.state().settings.enabled {
                    self.state().failed = true;
                }
                eprintln!("{NAMES_DOMAIN} name: {err}");
            }
            let active = {
                let settings = &self.state().settings;
                settings.enabled || settings.rebind_pending
            };
            tokio::select! {
                _ = changed.changed() => {
                    retry = Retry::default();
                }
                _ = tokio::time::sleep(POLL), if active => {}
            }
        }
    }

    async fn register(&self, names: &names::Names) -> Result<String> {
        let code = names::Code::generate()?;
        let id = names.register(&code).await?;
        let mut state = self.state();
        let mut registered = state.settings.clone();
        registered.id = Some(id.clone());
        if self.conflicts(&id) {
            registered.enabled = false;
            registered.version += 1;
            self.save(&mut state, registered)?;
            return Err(Fault::Changed);
        }
        self.save(&mut state, registered)?;
        state.pending_code = Some(code);
        self.outside_wake.notify_one();
        self.own_changed.send_replace(());
        Ok(id)
    }

    async fn update_certificate(
        &self,
        id: &str,
        settings: &Settings,
        names: &names::Names,
        directory: &Url,
        retry: &mut Retry,
        changed: &mut watch::Receiver<()>,
    ) -> Result<()> {
        if changed.has_changed().unwrap_or(true) {
            return Err(Fault::Changed);
        }
        if !settings.outside_enabled && self.lan_address().is_none() {
            return Ok(());
        }
        let renew = {
            let state = self.state();
            let now = now();
            !state.covered(now)
                && (state.certificate.as_ref())
                    .is_none_or(|cert| !cert.current(now) || cert.expires - now <= RENEW_BEFORE)
        };
        if !renew {
            self.state().failed = false;
        }
        if renew && retry.due(Instant::now()) {
            {
                let mut state = self.state();
                state.renewing = state.certificate.is_some();
            }
            let result = self
                .renew(names, id, directory, retry.delay.is_some(), changed)
                .await;
            self.state().renewing = false;
            match result {
                Ok(()) => {
                    let expires = self.state().certificate.as_ref().map(|cert| cert.expires);
                    *retry = Retry::renewed(expires);
                }
                Err(err) => {
                    retry.failed(Instant::now());
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    async fn renew(
        &self,
        names: &names::Names,
        id: &str,
        directory: &Url,
        patient: bool,
        changed: &mut watch::Receiver<()>,
    ) -> Result<()> {
        let key = acme::certificate_key(&self.path)?;
        let _one = self.issuing.lock().await;
        let pem = acme::issue(
            names, id, None, directory, &self.path, &key, patient, changed,
        )
        .await?;
        let chain = Chain {
            id: id.to_owned(),
            directory: directory.clone(),
            pem,
            own: None,
        };
        let cert = Certificate::load(&chain, &key, false)?;
        if !cert.current(now()) {
            return Err(Fault::Acme);
        }
        let mut state = self.state();
        if changed.has_changed().unwrap_or(true) {
            return Err(Fault::Changed);
        }
        private_save(&self.path.join(CHAIN), &chain)?;
        state.certificate = Some(cert);
        state.failed = false;
        // The chosen name waited for it.
        self.own_changed.send_replace(());
        Ok(())
    }
}

fn name_health(state: &State, now: i64) -> NameHealth {
    use NameHealth::*;
    let published = if state.settings.outside_enabled {
        state.outside.published.is_some()
    } else {
        state.lan.flatten().is_some()
    };
    match state.serving(now) {
        Some(cert) if cert.expires <= now => CertificateExpired,
        _ if state.dns_publish_failed => NameServiceUnreachable,
        _ if state.failed && state.settings.id.is_none() => RetryingRegistration,
        _ if state.failed => RetryingCertificate,
        Some(cert) if cert.current(now) && (state.renewing || cert.expires - now <= 14 * 86400) => {
            RenewingCertificate
        }
        Some(cert) if cert.current(now) && published => Working,
        _ => SettingUp,
    }
}

fn load_certificate(
    path: &Path,
    file: &str,
    settings: &Settings,
    directory: &Url,
) -> Option<Certificate> {
    let id = settings.id.as_ref()?;
    let chain: Chain = private_load(&path.join(file)).ok()?;
    if &chain.id != id || &chain.directory != directory {
        return None;
    }
    let pem: String = private_load(&path.join("names-cert-key.json")).ok()?;
    let key = rcgen::KeyPair::from_pem(&pem).ok()?;
    // Keep the installed certificate only if its SANs cover the current name.
    Certificate::load(&chain, &key, true).ok()
}

pub(crate) fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

/// Whether alerts and relay passes need Spywake+, as the names service says it to anybody. `None`: it has no such thing.
pub(crate) async fn plus_required(remote: &Remote) -> Result<Option<bool>> {
    let (base, _) = remote.state().settings.endpoints()?;
    names::plus::required(&name_client()?, &base).await
}

/// Where clips sent with a link go. Another names service than ours has them at its own address.
pub(crate) fn share_service(remote: &Remote) -> Result<Url> {
    match remote.state().settings.name_service_url.clone() {
        Some(own) => Ok(own),
        None => Url::parse(SHARE_SERVICE).map_err(|_| Fault::State),
    }
}

/// Whether the names service can send an email when a server is down, as it says it to anybody.
pub(crate) async fn watch_offered(remote: &Remote) -> Result<bool> {
    let (base, _) = remote.state().settings.endpoints()?;
    names::watch::offered(&name_client()?, &base).await
}

/// The address this computer has at home. `default` is the one traffic leaves from, which is a tunnel's while a VPN
/// carries it. Nothing at home reaches that one, so then it is the address of a connection with a router of its own.
fn home_address(
    default: Option<IpAddr>,
    interfaces: impl FnOnce() -> Vec<netdev::Interface>,
) -> Option<IpAddr> {
    let Some(IpAddr::V4(address)) = default else {
        return default;
    };
    let interfaces = interfaces();
    let tunnel = |one: &netdev::Interface| one.is_point_to_point() || one.is_tun();
    if !interfaces
        .iter()
        .any(|one| tunnel(one) && one.ipv4.iter().any(|net| net.addr() == address))
    {
        return default;
    }
    interfaces
        .iter()
        .filter(|one| one.is_up() && !tunnel(one))
        .filter(|one| one.gateway.as_ref().is_some_and(|gw| !gw.ipv4.is_empty()))
        .flat_map(|one| &one.ipv4)
        .map(|net| net.addr())
        .find(Ipv4Addr::is_private)
        .map(IpAddr::V4)
}

/// Whether the address is that of a router this computer is connected to.
#[cfg(not(test))]
pub(crate) fn is_router(ip: IpAddr) -> bool {
    a_router_has(&netdev::get_interfaces(), ip)
}

fn a_router_has(interfaces: &[netdev::Interface], ip: IpAddr) -> bool {
    interfaces
        .iter()
        .filter_map(|one| one.gateway.as_ref())
        .any(|router| match ip {
            IpAddr::V4(ip) => router.ipv4.contains(&ip),
            IpAddr::V6(ip) => router.ipv6.contains(&ip),
        })
}

fn lan_on_default(listen: IpAddr, default: Option<IpAddr>) -> Option<Ipv4Addr> {
    let (IpAddr::V4(listen), Some(IpAddr::V4(address))) = (listen, default) else {
        return None;
    };
    (address.is_private() && (listen.is_unspecified() || listen == address)).then_some(address)
}
