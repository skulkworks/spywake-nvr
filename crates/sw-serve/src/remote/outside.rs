//! Direct IPv4 access through router leases and public DNS.

use super::{
    ADDRESS_REFRESH, Fault, NAMES_DOMAIN, POLL, Remote, Result, Settings, State, dns, domain,
    name_client, name_client_builder,
    names::Names,
    router::{Lease, Network, Target},
};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};
use sw_api::{LastRemoteAccessTest, OutsideAccess, OutsideMapping};
use tokio::time::Instant;
use url::{Host, Url};

#[derive(Default)]
pub(super) struct Status {
    pub port: Option<u16>,
    pub(super) mapping: Option<OutsideMapping>,
    pub(super) forward_to: Option<SocketAddr>,
    pub(super) published: Option<(Ipv4Addr, String)>,
    pub(super) last_test: Option<LastRemoteAccessTest>,
    pub(super) checked: Option<Instant>,
    pub(super) probe: Option<super::public_test::Probe>,
    pub(super) manual_cleanup: bool,
    remove_failed: bool,
}

impl Status {
    /// The router may still pass callers on from the time when outside access was on.
    pub(super) fn may_be_open(&self) -> bool {
        self.remove_failed || self.manual_cleanup
    }

    pub(super) fn effective_port(&self, configured: u16) -> Option<u16> {
        self.port
            .or((self.mapping == Some(OutsideMapping::Manual)).then_some(configured))
    }

    fn forget_public_record(&mut self) {
        self.published = None;
        self.last_test = None;
        self.checked = None;
        self.probe = None;
    }
}

#[derive(Default)]
pub(super) struct Upkeep {
    target: Option<Target>,
    lease: Option<(Lease, Instant)>,
    dns: Option<Publication>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DnsMode {
    Clear,
    Lan(Ipv4Addr),
    Public(Target, u16),
}

struct Publication {
    version: u64,
    mode: DnsMode,
    next: Instant,
    check_again: bool,
}

/// Most time a name's first address has to reach our name servers.
const FIRST_ADDRESS: Duration = Duration::from_secs(60);

struct Ipv4Dns;

impl reqwest::dns::Resolve for Ipv4Dns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(SocketAddr::is_ipv4)
                .collect();
            Ok(Box::new(addresses.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

impl Remote {
    pub(super) fn outside_status(&self, state: &State) -> OutsideAccess {
        let settings = &state.settings;
        let current = &state.outside;
        let enabled = settings.outside_enabled;
        let port = current.effective_port(settings.external_port);
        OutsideAccess {
            enabled,
            external_port: settings.external_port,
            mapped_port: current.port,
            mapping: if enabled {
                current.mapping.unwrap_or(OutsideMapping::Pending)
            } else {
                OutsideMapping::Disabled
            },
            forward_to: current.forward_to.map(|addr| addr.to_string()),
            public_address: current.published.as_ref().map(|(_, masked)| masked.clone()),
            last_test: if enabled { current.last_test } else { None },
            cleanup_warning: if current.remove_failed {
                Some("Couldn't remove the router port; your router drops it within 2 hours".into())
            } else if current.manual_cleanup {
                Some("Remove the manual port forward on your router.".into())
            } else {
                None
            },
            url: settings
                .id
                .as_ref()
                .filter(|_| enabled && current.published.is_some())
                .filter(|_| port.is_some())
                .map(|id| format!("{}/", self.named_origin(&domain(id), state))),
        }
    }

    fn network(&self) -> Option<Network> {
        #[cfg(test)]
        {
            *self.test_network.lock().unwrap()
        }
        #[cfg(not(test))]
        {
            self.lan_address().map(Network::current)
        }
    }

    pub async fn run_outside(self: &std::sync::Arc<Self>) {
        let mut changed = self.changed.subscribe();
        loop {
            let mut upkeep = self.outside_upkeep.lock().await;
            if self.outside_stop.is_cancelled() {
                break;
            }
            let settings = self.state().settings.clone();
            self.upkeep_mapping(&settings, &mut upkeep).await;
            let result = tokio::select! {
                result = self.publish_address(&settings, &mut upkeep) => result,
                _ = self.outside_stop.cancelled() => break,
            };
            if let Err(fault) = result {
                if matches!(fault, Fault::Moved) {
                    let _action = self.name_action.lock().await;
                    if let Err(error) = self.mark_moved() {
                        eprintln!("{NAMES_DOMAIN} name: {error}");
                    }
                } else if !matches!(fault, Fault::Changed) {
                    eprintln!("{NAMES_DOMAIN} outside access: {fault}");
                }
            }
            let active = {
                let state = self.state();
                state.settings.enabled || state.settings.cleanup_pending || upkeep.lease.is_some()
            };
            let now = Instant::now();
            let next = [
                upkeep.lease.as_ref().map(|(_, renew)| *renew),
                upkeep.dns.as_ref().map(|dns| dns.next),
                Some(self.state().dns_after),
            ]
            .into_iter()
            .flatten()
            .filter(|deadline| *deadline > now)
            .fold(now + POLL, Instant::min);
            drop(upkeep);
            if self
                .next_public_test()
                .is_some_and(|when| when <= Instant::now())
            {
                tokio::select! {
                    _ = self.test_public() => {}
                    _ = self.outside_stop.cancelled() => break,
                }
            }
            let next = self
                .next_public_test()
                .filter(|when| *when > Instant::now())
                .map_or(next, |when| next.min(when));
            tokio::select! {
                _ = changed.changed() => {},
                _ = self.outside_wake.notified() => {},
                _ = self.outside_stop.cancelled() => break,
                _ = tokio::time::sleep_until(next), if active => {},
            }
        }
        // The listener keeps serving until the service shuts it down.
        std::future::pending::<()>().await;
    }

    pub async fn stop_outside(&self) {
        self.outside_stop.cancel();
        self.outside_upkeep.lock().await.remove().await;
    }

    async fn upkeep_mapping(&self, settings: &Settings, upkeep: &mut Upkeep) {
        if !settings.outside_enabled {
            self.remove_mapping(upkeep).await;
            upkeep.target = None;
            return;
        }
        if settings.id.is_none() || Instant::now() < self.state().dns_after {
            return;
        }
        let target = self.network().map(|network| Target {
            network,
            internal: self.listen.port(),
            requested: settings.external_port,
        });
        let changed = upkeep.target != target || target.is_none() && upkeep.lease.is_some();
        if changed {
            {
                let mut state = self.state();
                state.outside.port = None;
                state.outside.forget_public_record();
                state.outside.mapping = None;
            }
            if !self.remove_mapping(upkeep).await {
                return;
            }
            upkeep.target = target;
        }
        let Some(target) = target else {
            self.state().outside = Status {
                mapping: Some(OutsideMapping::Manual),
                ..Status::default()
            };
            return;
        };
        if changed {
            upkeep.lease = target.map().await.map(new_lease);
        } else if let Some((lease, renew)) = upkeep.lease.as_mut()
            && Instant::now() >= *renew
        {
            if lease.renew().await.is_some() {
                *renew = Instant::now() + lease.renew_after;
            } else {
                upkeep.target = None;
                {
                    let mut state = self.state();
                    if state.outside.published.is_some() && !state.dns_publish_failed {
                        upkeep.dns = None;
                    }
                    state.outside.forget_public_record();
                }
                if !self.remove_mapping(upkeep).await {
                    return;
                }
                upkeep.target = Some(target);
                upkeep.lease = target.map().await.map(new_lease);
            }
        }
        let mapped = upkeep.lease.as_ref().map(|(lease, _)| lease);
        {
            let mut state = self.state();
            if !same_settings(settings, &state.settings) {
                return;
            }
            let confirmed = mapped.filter(|lease| lease.confirmed);
            let port = confirmed.map(|lease| lease.port);
            if state.outside.port != port {
                state.outside.forget_public_record();
            }
            state.outside.port = port;
            state.outside.mapping = Some(match mapped {
                Some(lease) if lease.confirmed => lease.method(),
                Some(_) => OutsideMapping::Pending,
                None => OutsideMapping::Manual,
            });
            state.outside.forward_to = Some((target.network.lan, target.internal).into());
        }
    }

    async fn publish_address(&self, settings: &Settings, upkeep: &mut Upkeep) -> Result<()> {
        let Some(id) = settings
            .id
            .as_deref()
            .filter(|_| (settings.enabled || settings.cleanup_pending) && !settings.rebind_pending)
        else {
            upkeep.dns = None;
            return Ok(());
        };
        let mode = {
            let state = self.state();
            if !same_settings(settings, &state.settings) || Instant::now() < state.dns_after {
                return Ok(());
            }
            if !settings.enabled {
                DnsMode::Clear
            } else if settings.outside_enabled {
                upkeep
                    .target
                    .zip(state.outside.effective_port(settings.external_port))
                    .map_or(DnsMode::Clear, |(target, port)| {
                        DnsMode::Public(target, port)
                    })
            } else {
                self.lan_address().map_or(DnsMode::Clear, DnsMode::Lan)
            }
        };
        let mut changed = self.settings_changed();
        let previous = upkeep
            .dns
            .as_ref()
            .filter(|dns| dns.version == settings.version && dns.mode == mode);
        if previous.is_some_and(|dns| Instant::now() < dns.next) {
            return Ok(());
        }
        let rechecking = previous.is_some_and(|dns| !dns.check_again);
        let mut result = self.write_address(settings, id, mode, rechecking).await;
        // Clients are told about the name once it has its address. One that asked before would remember for minutes
        // that there is none.
        let first = {
            let state = self.state();
            state.certificate.is_none() && state.lan.flatten().is_none()
        };
        if first
            && let (Ok(_), DnsMode::Lan(address)) = (&result, mode)
            && !super::test_http(&settings.endpoints()?.1)
        {
            tokio::select! {
                _ = dns::everywhere(id, dns::Record::Address(address), FIRST_ADDRESS) => {}
                _ = changed.changed() => {}
            }
        }
        let mut state = self.state();
        if !same_settings(settings, &state.settings) {
            return Err(Fault::Changed);
        }
        if result.is_ok() && settings.cleanup_pending && rechecking {
            let mut clean = state.settings.clone();
            clean.cleanup_pending = false;
            result = self.save(&mut state, clean).map(|()| None);
        }
        // Check a successful transition again in case a timed-out older write landed late.
        let delay = match &result {
            Ok(_) if rechecking => ADDRESS_REFRESH,
            Err(Fault::RateLimited(seconds)) => {
                Duration::from_secs((*seconds).clamp(1, ADDRESS_REFRESH.as_secs()))
            }
            _ => POLL,
        };
        upkeep.dns = Some(Publication {
            version: settings.version,
            mode,
            next: Instant::now() + delay,
            check_again: result.is_err(),
        });

        state.dns_publish_failed = result.is_err();
        state.lan =
            (settings.enabled && !settings.outside_enabled).then_some(match (&result, mode) {
                (Ok(_), DnsMode::Lan(address)) => Some(address),
                _ => None,
            });
        let public = result?;
        if let Some(address) = public {
            let [a, b, _, _] = address.octets();
            if state
                .outside
                .published
                .as_ref()
                .is_some_and(|(old, _)| *old != address)
            {
                state.outside.forget_public_record();
            }
            state.outside.published = Some((address, format!("{a}.{b}.×.×")));
        } else {
            state.outside.forget_public_record();
        }
        Ok(())
    }

    async fn write_address(
        &self,
        settings: &Settings,
        id: &str,
        mode: DnsMode,
        confirmed: bool,
    ) -> Result<Option<Ipv4Addr>> {
        let (base, _) = settings.endpoints()?;
        let client = match mode {
            DnsMode::Public(target, _) => public_client(&base, target.network.lan)?,
            _ => name_client()?,
        };
        let names = Names::open(&client, &base, &self.path, true)?;
        let sequence = self.next_dns_sequence(id, settings.version)?;
        match mode {
            DnsMode::Public(..) => names.public(id, sequence).await.map(Some),
            DnsMode::Lan(address) => names.lan(id, sequence, Some(address)).await.map(|()| None),
            DnsMode::Clear => {
                names.lan(id, sequence, None).await?;
                if settings.cleanup_pending && confirmed {
                    names
                        .put(id, "/acme", serde_json::json!({ "values": [] }))
                        .await?;
                }
                Ok(None)
            }
        }
    }

    async fn remove_mapping(&self, upkeep: &mut Upkeep) -> bool {
        let removed = upkeep.remove().await;
        self.state().outside.remove_failed = !removed;
        removed
    }
}

impl Upkeep {
    async fn remove(&mut self) -> bool {
        if let Some((lease, next)) = self.lease.as_mut()
            && !lease.remove().await
        {
            *next = Instant::now() + POLL;
            return false;
        }
        self.lease = None;
        true
    }
}

fn new_lease(lease: Lease) -> (Lease, Instant) {
    let renew = Instant::now() + lease.renew_after;
    (lease, renew)
}

fn same_settings(left: &Settings, right: &Settings) -> bool {
    left.version == right.version && left.id == right.id && !right.moved
}

fn public_client(base: &Url, local: Ipv4Addr) -> Result<reqwest::Client> {
    if matches!(base.host(), Some(Host::Ipv6(_))) || cfg!(test) && !super::test_http(base) {
        return Err(Fault::Names);
    }
    name_client_builder()
        .dns_resolver2(Ipv4Dns)
        .local_address(IpAddr::V4(local))
        .build()
        .map_err(|_| Fault::Names)
}
