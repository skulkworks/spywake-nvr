//! Leased TCP mappings to the server's IPv4 listener.

use igd_next::{
    AddPortError, GatewayIpVersion, PortMappingProtocol, RemovePortError, SearchOptions,
    aio::tokio as igd,
};
use natpmp::{Error as PmpFault, Protocol, Response, new_natpmp_async_with};
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    time::Duration,
};
use sw_api::OutsideMapping;
use tokio::{
    net::UdpSocket,
    time::{Instant, timeout},
};
use url::{Host, Url};

const LIFETIME: u32 = 7200;
const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Network {
    pub lan: Ipv4Addr,
    pub natpmp: Option<SocketAddrV4>,
    /// Where the UPnP search goes: the standard multicast group (routers answer only that; a search sent straight to
    /// the gateway goes unanswered on some, such as TP-Link Omada).
    pub ssdp: Option<SocketAddrV4>,
    /// The default IPv4 gateway: the only device whose UPnP answer is used.
    pub gateway: Option<Ipv4Addr>,
}

impl Network {
    #[cfg(not(test))]
    pub fn current(lan: Ipv4Addr) -> Self {
        let gateway = natpmp::get_default_gateway().ok();
        Self {
            lan,
            natpmp: gateway.map(|ip| SocketAddrV4::new(ip, natpmp::NATPMP_PORT)),
            ssdp: gateway.map(|_| SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900)),
            gateway,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub network: Network,
    pub internal: u16,
    pub requested: u16,
}

pub(super) struct Lease {
    target: Target,
    method: Method,
    pub port: u16,
    pub renew_after: Duration,
    pub confirmed: bool,
    expires: Instant,
    /// A UPnP mapping the router made permanent: it never lapses by itself, so removal is retried until confirmed.
    permanent: bool,
}

#[derive(Clone, Copy)]
enum MappingError {
    Refused,
    Unknown,
}

enum Method {
    NatPmp(SocketAddrV4),
    Upnp(Box<igd_next::aio::Gateway<igd::Tokio>>),
}

impl Target {
    pub async fn map(self) -> Option<Lease> {
        // A router without NAT-PMP never answers, which looks like a lost reply; ask for its public address first
        // (no side effect) so only a router that speaks NAT-PMP gets the lost-reply rule.
        if let Some(gateway) = self.network.natpmp
            && self.pmp_answers(gateway).await
        {
            match self.pmp(gateway, self.requested, LIFETIME).await {
                Ok((port, lifetime)) => {
                    return Some(Lease::new(self, Method::NatPmp(gateway), port, lifetime));
                }
                Err(MappingError::Unknown) => {
                    return Some(Lease::pending(self, Method::NatPmp(gateway)));
                }
                Err(MappingError::Refused) => {
                    eprintln!("router port: NAT-PMP refused; trying UPnP")
                }
            }
        } else if self.network.natpmp.is_some() {
            eprintln!("router port: no NAT-PMP answer from the gateway; trying UPnP");
        }
        let Some(gateway) = self.network.gateway else {
            eprintln!("router port: no default gateway found");
            return None;
        };
        self.map_upnp(gateway).await
    }

    pub(super) async fn map_upnp(self, expected: Ipv4Addr) -> Option<Lease> {
        let ssdp = self.network.ssdp?;
        let mut options = SearchOptions::default();
        options.bind_addr = (self.network.lan, 0).into();
        options.broadcast_address = ssdp.into();
        options.gateway_ip_version = GatewayIpVersion::V4;
        #[cfg(test)]
        options.allowed_gateway_ips.push((*ssdp.ip()).into());
        options.single_search_timeout = Some(CONTROL_TIMEOUT);
        let gateway = match timeout(CONTROL_TIMEOUT, igd::search_gateway(options)).await {
            Ok(Ok(gateway)) => gateway,
            Ok(Err(err)) => {
                eprintln!("router port: UPnP search: {err}");
                return None;
            }
            Err(_) => {
                eprintln!("router port: UPnP search: no router answered");
                return None;
            }
        };
        let descriptor = Url::parse(&format!("http://{}/", gateway.addr)).ok()?;
        let control = descriptor.join(&gateway.control_url).ok()?;
        if gateway.addr.ip() != expected || control.host() != Some(Host::Ipv4(expected)) {
            eprintln!(
                "router port: UPnP answered from a device that is not the default gateway; not used"
            );
            return None;
        }
        let add = self.add_upnp(&gateway, self.requested).await;
        let method = Method::Upnp(Box::new(gateway));
        match add {
            Ok(permanent) => Some(Lease::upnp(self, method, self.requested, permanent)),
            Err(MappingError::Refused) => None,
            Err(MappingError::Unknown) => Some(Lease::pending(self, method)),
        }
    }

    /// AddPortMapping with the usual lease, or a permanent one when the router only takes those (UPnP error 725):
    /// true when the mapping is permanent.
    async fn add_upnp(
        self,
        gateway: &igd_next::aio::Gateway<igd::Tokio>,
        port: u16,
    ) -> Result<bool, MappingError> {
        let mut lease = LIFETIME;
        // Named like other apps' entries (Name-8443) so the owner can tell it apart in the router's list.
        let description = format!("Spywake-{port}");
        loop {
            let add = gateway.add_port(
                PortMappingProtocol::TCP,
                port,
                (self.network.lan, self.internal).into(),
                lease,
                &description,
            );
            match timeout(CONTROL_TIMEOUT, add).await {
                Ok(Ok(())) => return Ok(lease == 0),
                Ok(Err(AddPortError::OnlyPermanentLeasesSupported)) if lease != 0 => lease = 0,
                Ok(Err(err)) => {
                    eprintln!("router port: UPnP refused the mapping: {err}");
                    return Err(MappingError::Refused);
                }
                Err(_) => {
                    eprintln!("router port: UPnP gave no answer to the mapping request");
                    return Err(MappingError::Unknown);
                }
            }
        }
    }

    async fn pmp_answers(self, gateway: SocketAddrV4) -> bool {
        let Ok(socket) = UdpSocket::bind((self.network.lan, 0)).await else {
            return false;
        };
        if socket.connect(gateway).await.is_err() {
            return false;
        }
        let mut client = new_natpmp_async_with(socket, *gateway.ip());
        for wait in [250, 500, 1000] {
            if client.send_public_address_request().await.is_err() {
                return false;
            }
            match timeout(Duration::from_millis(wait), client.read_response_or_retry()).await {
                Ok(Ok(Response::Gateway(_))) => return true,
                Ok(_) => return false,
                Err(_) => continue,
            }
        }
        false
    }

    async fn pmp(
        self,
        gateway: SocketAddrV4,
        port: u16,
        lifetime: u32,
    ) -> Result<(u16, Duration), MappingError> {
        let socket = UdpSocket::bind((self.network.lan, 0))
            .await
            .map_err(|_| MappingError::Unknown)?;
        socket
            .connect(gateway)
            .await
            .map_err(|_| MappingError::Unknown)?;
        let client = new_natpmp_async_with(socket, *gateway.ip());
        for wait in [250, 500, 1000] {
            client
                .send_port_mapping_request(Protocol::TCP, self.internal, port, lifetime)
                .await
                .map_err(|_| MappingError::Unknown)?;
            match timeout(Duration::from_millis(wait), client.read_response_or_retry()).await {
                Ok(Ok(Response::TCP(mapping))) if mapping.private_port() == self.internal => {
                    let granted = *mapping.lifetime();
                    if lifetime == 0 && granted.is_zero()
                        || lifetime > 0 && !granted.is_zero() && mapping.public_port() > 0
                    {
                        return Ok((mapping.public_port(), granted));
                    }
                    return Err(MappingError::Unknown);
                }
                Ok(Err(
                    PmpFault::NATPMP_ERR_UNSUPPORTEDVERSION
                    | PmpFault::NATPMP_ERR_UNSUPPORTEDOPCODE
                    | PmpFault::NATPMP_ERR_NOTAUTHORIZED
                    | PmpFault::NATPMP_ERR_NETWORKFAILURE
                    | PmpFault::NATPMP_ERR_OUTOFRESOURCES
                    | PmpFault::NATPMP_ERR_UNDEFINEDERROR,
                )) => return Err(MappingError::Refused),
                Ok(_) => return Err(MappingError::Unknown),
                Err(_) => continue,
            }
        }
        Err(MappingError::Unknown)
    }
}

impl Lease {
    fn new(target: Target, method: Method, port: u16, lifetime: Duration) -> Self {
        Self {
            target,
            method,
            port,
            renew_after: lifetime / 2,
            confirmed: true,
            expires: Instant::now() + lifetime,
            permanent: false,
        }
    }

    fn upnp(target: Target, method: Method, port: u16, permanent: bool) -> Self {
        let mut lease = Self::new(target, method, port, Duration::from_secs(LIFETIME.into()));
        lease.permanent = permanent;
        lease
    }

    fn pending(target: Target, method: Method) -> Self {
        let mut lease = Self::new(
            target,
            method,
            target.requested,
            Duration::from_secs(LIFETIME.into()),
        );
        lease.unconfirmed();
        lease
    }

    fn unconfirmed(&mut self) {
        self.confirmed = false;
        self.expires = self
            .expires
            .max(Instant::now() + Duration::from_secs(LIFETIME.into()));
        self.renew_after = super::POLL;
    }

    pub fn method(&self) -> OutsideMapping {
        match self.method {
            Method::NatPmp(_) => OutsideMapping::NatPmp,
            Method::Upnp(_) => OutsideMapping::Upnp,
        }
    }

    pub async fn renew(&mut self) -> Option<()> {
        let (port, lifetime) = match &self.method {
            Method::NatPmp(gateway) => match self.target.pmp(*gateway, self.port, LIFETIME).await {
                Ok(reply) => reply,
                Err(MappingError::Unknown) => {
                    self.unconfirmed();
                    return Some(());
                }
                Err(MappingError::Refused) => return None,
            },
            Method::Upnp(gateway) => match self.target.add_upnp(gateway, self.port).await {
                Ok(permanent) => {
                    self.permanent = permanent;
                    (self.port, Duration::from_secs(LIFETIME.into()))
                }
                Err(MappingError::Refused) => return None,
                Err(MappingError::Unknown) => {
                    self.unconfirmed();
                    return Some(());
                }
            },
        };
        self.port = port;
        self.renew_after = lifetime / 2;
        self.expires = Instant::now() + lifetime;
        self.confirmed = true;
        Some(())
    }

    pub async fn remove(&self) -> bool {
        if !self.permanent && self.expires <= Instant::now() {
            return true;
        }
        match &self.method {
            Method::NatPmp(gateway) => {
                // NAT-PMP deletion selects the TCP mapping by its private port.
                self.target.pmp(*gateway, 0, 0).await.is_ok()
            }
            Method::Upnp(gateway) => matches!(
                timeout(
                    CONTROL_TIMEOUT,
                    gateway.remove_port(PortMappingProtocol::TCP, self.port)
                )
                .await,
                Ok(Ok(()) | Err(RemovePortError::NoSuchPortMapping))
            ),
        }
    }
}
