//! Bounded, cancellable discovery without sending credentials to responders.
use crate::{Error, Result};
use if_addrs::IfAddr;
use ipnet::Ipv4Net;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};
use tokio::{
    net::{TcpStream, UdpSocket},
    sync::{mpsc, watch},
    time::{Instant, timeout},
};
use url::Url;
use uuid::Uuid;

/// Discovery transport which observed the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// ONVIF WS-Discovery ProbeMatch.
    Onvif,
    /// Resolved RTSP DNS-SD service.
    Bonjour,
    /// TCP connection accepted on the RTSP port.
    Subnet,
}
/// A deduplicated result with scan-local identity.
#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    /// Stable UUID for this scan.
    pub id: Uuid,
    /// ONVIF endpoint reference or canonical credential-free RTSP endpoint.
    pub duplicate_key: String,
    /// Mechanisms that observed the device.
    pub methods: BTreeSet<Method>,
    /// Address that can be displayed before sign-in.
    pub address: IpAddr,
    /// All observed addresses.
    pub addresses: BTreeSet<IpAddr>,
    /// Credential-free ONVIF management URLs.
    pub device_services: BTreeSet<Url>,
    /// Best proposed RTSP address before authentication.
    pub rtsp: Url,
    /// Manufacturer if advertised.
    pub make: Option<String>,
    /// Model if advertised.
    pub model: Option<String>,
}
/// Optional restrictions apply to all three methods before accepting results or connecting.
pub struct Scan {
    /// WS-Discovery destination. Use the multicast default or a loopback test peer.
    pub ws: Option<SocketAddr>,
    /// Browse _rtsp._tcp.local. with DNS-SD.
    pub bonjour: bool,
    /// Local IPv4 networks to try, using TCP port 554.
    pub subnets: Vec<Ipv4Net>,
    /// Explicit opt-in to a range larger than /22.
    pub wide: bool,
    /// Only selected hosts when present.
    pub allowed: Option<BTreeSet<IpAddr>>,
    /// Always excluded, including from follow-up candidates.
    pub excluded: BTreeSet<IpAddr>,
    /// End the scan and return results so far at the deadline.
    pub limit: Duration,
}
impl Default for Scan {
    fn default() -> Self {
        Self {
            ws: Some(SocketAddr::from(([239, 255, 255, 250], 3702))),
            bonjour: true,
            subnets: vec![],
            wide: false,
            allowed: None,
            excluded: BTreeSet::new(),
            limit: Duration::from_secs(5),
        }
    }
}
/// Private IPv4 interface networks, limited to the closest /22 by default.
pub fn local_subnets() -> Result<Vec<Ipv4Net>> {
    let mut nets = BTreeSet::new();
    for i in if_addrs::get_if_addrs().map_err(|_| Error::Offline)? {
        if let IfAddr::V4(v) = i.addr
            && v.ip.is_private()
        {
            let prefix = u32::from(v.netmask).leading_ones() as u8;
            nets.insert(
                Ipv4Net::new(v.ip, prefix.max(22))
                    .map_err(|_| Error::Invalid)?
                    .trunc(),
            );
        }
    }
    Ok(nets.into_iter().collect())
}
impl Scan {
    /// Enable all three methods against locally attached private networks.
    pub fn local() -> Result<Self> {
        Ok(Self {
            subnets: local_subnets()?,
            ..Self::default()
        })
    }
    fn permits(&self, ip: IpAddr) -> bool {
        !self.excluded.contains(&ip) && self.allowed.as_ref().is_none_or(|s| s.contains(&ip))
    }
    fn validate(&self) -> Result<()> {
        if self.limit.is_zero()
            || self.limit > Duration::from_secs(300)
            || self.ws.is_some_and(|s| {
                !s.ip().is_loopback() && s != SocketAddr::from(([239, 255, 255, 250], 3702))
            })
        {
            return Err(Error::Invalid);
        }
        if !self.subnets.is_empty() {
            let local = if_addrs::get_if_addrs().map_err(|_| Error::Offline)?;
            for n in &self.subnets {
                let attached = local.iter().any(|interface| {
                    let IfAddr::V4(v) = &interface.addr else {
                        return false;
                    };
                    let prefix = u32::from(v.netmask).leading_ones() as u8;
                    Ipv4Net::new(v.ip, prefix).is_ok_and(|net| net.contains(n))
                });
                if !attached
                    || !n.network().is_private()
                    || !n.broadcast().is_private()
                    || (!self.wide && n.prefix_len() < 22)
                {
                    return Err(Error::Invalid);
                }
            }
        }
        Ok(())
    }
}
fn rtsp(ip: IpAddr, port: u16) -> Result<Url> {
    let mut u = Url::parse(&format!("rtsp://{}/", SocketAddr::new(ip, port)))
        .map_err(|_| Error::Invalid)?;
    if port == 554 {
        let _ = u.set_port(None);
    }
    Ok(u)
}
struct Hit {
    ip: IpAddr,
    method: Method,
    epr: Option<String>,
    service: Option<Url>,
    endpoint: Url,
    model: Option<String>,
    make: Option<String>,
}
const MAX_CANDIDATES: usize = 256;
const MAX_MATCHES: usize = 32;
const MAX_ENDPOINTS: usize = 8;
const MAX_URL: usize = 2048;
const MAX_LABEL: usize = 256;
fn merge(all: &mut Vec<Candidate>, h: Hit) -> bool {
    let exact = all.iter().position(|c| {
        h.epr.as_ref() == Some(&c.duplicate_key)
            || (c.rtsp == h.endpoint
                && h.epr
                    .as_ref()
                    .is_none_or(|e| c.duplicate_key.starts_with("rtsp:") || e == &c.duplicate_key))
    });
    let found = exact.or_else(|| {
        let mut compatible = all.iter().enumerate().filter(|(_, c)| {
            c.addresses.contains(&h.ip)
                && match h.method {
                    Method::Onvif => c.duplicate_key.starts_with("rtsp:"),
                    Method::Bonjour => !c.methods.contains(&Method::Bonjour),
                    Method::Subnet => true,
                }
        });
        let first = compatible.next()?.0;
        compatible.next().is_none().then_some(first)
    });
    let c = if let Some(i) = found {
        &mut all[i]
    } else {
        if all.len() >= MAX_CANDIDATES {
            return false;
        }
        all.push(Candidate {
            id: Uuid::new_v4(),
            duplicate_key: h.endpoint.to_string(),
            methods: BTreeSet::new(),
            address: h.ip,
            addresses: BTreeSet::new(),
            device_services: BTreeSet::new(),
            rtsp: h.endpoint.clone(),
            make: None,
            model: None,
        });
        let i = all.len() - 1;
        &mut all[i]
    };
    let first_bonjour = h.method == Method::Bonjour && !c.methods.contains(&Method::Bonjour);
    let mut changed = c.methods.insert(h.method);
    if c.addresses.len() < MAX_ENDPOINTS {
        changed |= c.addresses.insert(h.ip);
    }
    if let Some(service) = h.service
        && c.device_services.len() < MAX_ENDPOINTS
    {
        changed |= c.device_services.insert(service);
    }
    if c.model.is_none() && h.model.is_some() {
        c.model = h.model;
        changed = true;
    }
    if c.make.is_none() && h.make.is_some() {
        c.make = h.make;
        changed = true;
    }
    if first_bonjour && c.rtsp != h.endpoint {
        c.rtsp = h.endpoint;
        changed = true;
    }
    let key = h.epr.as_deref().unwrap_or_else(|| {
        if c.duplicate_key.starts_with("rtsp:") {
            c.rtsp.as_str()
        } else {
            &c.duplicate_key
        }
    });
    if c.duplicate_key != key {
        c.duplicate_key = key.to_owned();
        changed = true;
    }
    changed
}
/// A scope segment's percent escapes decoded ("MacBook%20Pro%20Camera" is "MacBook Pro Camera"). A malformed escape,
/// or bytes that aren't UTF-8 once decoded, leave the text as it came. `+` stays: a scope is a URI, not a form.
fn unescape(segment: &str) -> String {
    let raw = segment.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' {
            let hex = raw
                .get(i + 1..i + 3)
                .filter(|h| h.iter().all(u8::is_ascii_hexdigit))
                .and_then(|h| std::str::from_utf8(h).ok())
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            let Some(byte) = hex else {
                return segment.to_owned();
            };
            out.push(byte);
            i += 3;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| segment.to_owned())
}
fn matches(data: &str, ip: IpAddr, id: &str) -> Vec<Hit> {
    if data.len() > 65535 {
        return vec![];
    }
    let Ok(doc) = roxmltree::Document::parse(data) else {
        return vec![];
    };
    if doc
        .descendants()
        .find(|n| n.has_tag_name("RelatesTo"))
        .and_then(|n| n.text())
        != Some(id)
    {
        return vec![];
    }
    doc.descendants()
        .filter(|n| n.has_tag_name("ProbeMatch"))
        .take(MAX_MATCHES)
        .filter_map(|m| {
            let value = |tag: &str| {
                m.descendants()
                    .find(|n| n.has_tag_name(tag))
                    .and_then(|n| n.text())
            };
            let service = value("XAddrs")?
                .split_whitespace()
                .take(MAX_ENDPOINTS)
                .filter(|s| s.len() <= MAX_URL)
                .filter_map(|s| Url::parse(s).ok())
                .find(|u| {
                    matches!(u.scheme(), "http" | "https")
                        && u.port_or_known_default().is_some_and(|p| p != 0)
                        && u.host_str()
                            .and_then(|s| s.trim_matches(['[', ']']).parse::<IpAddr>().ok())
                            == Some(ip)
                        && u.username().is_empty()
                        && u.password().is_none()
                        && u.query().is_none()
                        && u.fragment().is_none()
                        && crate::transport::clean_endpoint(u, None)
                })?;
            let model = value("Scopes").and_then(|s| {
                s.split_whitespace().find_map(|v| {
                    v.split_once("/hardware/")
                        .and_then(|(_, r)| (r.len() <= MAX_LABEL).then(|| unescape(r)))
                })
            });
            Some(Hit {
                ip,
                method: Method::Onvif,
                epr: value("Address")
                    .filter(|s| s.len() <= MAX_LABEL)
                    .map(str::to_owned),
                service: Some(service),
                endpoint: rtsp(ip, 554).ok()?,
                model,
                make: None,
            })
        })
        .collect()
}
async fn ws(opts: &Scan, tx: mpsc::Sender<Hit>) -> Result<()> {
    let Some(dst) = opts.ws else { return Ok(()) };
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .await
        .map_err(|_| Error::Offline)?;
    let id = format!("urn:uuid:{}", Uuid::new_v4());
    let body = format!(
        r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:a="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:n="http://www.onvif.org/ver10/network/wsdl"><s:Header><a:MessageID>{id}</a:MessageID><a:To>urn:schemas-xmlsoap-org:ws:2005:04:discovery</a:To><a:Action>http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</a:Action></s:Header><s:Body><d:Probe><d:Types>n:NetworkVideoTransmitter</d:Types></d:Probe></s:Body></s:Envelope>"#
    );
    socket
        .send_to(body.as_bytes(), dst)
        .await
        .map_err(|_| Error::Offline)?;
    let mut buf = vec![0; 65535];
    loop {
        let (n, peer) = socket
            .recv_from(&mut buf)
            .await
            .map_err(|_| Error::Offline)?;
        if opts.permits(peer.ip())
            && let Ok(data) = std::str::from_utf8(&buf[..n])
        {
            for h in matches(data, peer.ip(), &id) {
                tx.send(h).await.map_err(|_| Error::Offline)?;
            }
        }
    }
}
struct Daemon(ServiceDaemon);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}
async fn bonjour(opts: &Scan, tx: mpsc::Sender<Hit>) -> Result<()> {
    if !opts.bonjour {
        return Ok(());
    }
    let daemon = Daemon(ServiceDaemon::new().map_err(|_| Error::Offline)?);
    let rx = daemon
        .0
        .browse("_rtsp._tcp.local.")
        .map_err(|_| Error::Offline)?;
    while let Ok(event) = rx.recv_async().await {
        if let ServiceEvent::ServiceResolved(s) = event {
            for hit in bonjour_hits(opts, &s)? {
                tx.send(hit).await.map_err(|_| Error::Offline)?;
            }
        }
    }
    Ok(())
}
fn bonjour_hits(opts: &Scan, s: &ServiceInfo) -> Result<Vec<Hit>> {
    let mut found = vec![];
    if s.get_port() == 0
        || s.get_property_val_str("path")
            .is_some_and(|p| p.len() > MAX_URL)
    {
        return Ok(found);
    }
    for ip in s
        .get_addresses()
        .iter()
        .copied()
        .filter(|ip| {
            opts.permits(*ip)
                && (opts.allowed.is_some()
                    || match ip {
                        IpAddr::V4(v) => v.is_private() || v.is_link_local(),
                        IpAddr::V6(v) => v.is_unique_local() || v.is_unicast_link_local(),
                    })
        })
        .take(MAX_ENDPOINTS)
    {
        let mut endpoint = rtsp(ip, s.get_port())?;
        if let Some(p) = s.get_property_val_str("path") {
            let (path, query) = p.split_once('?').map_or((p, None), |(a, b)| (a, Some(b)));
            endpoint.set_path(path);
            endpoint.set_query(query);
            if endpoint.as_str().len() > MAX_URL
                || !crate::transport::clean_endpoint(&endpoint, None)
            {
                continue;
            }
        }
        found.push(Hit {
            ip,
            method: Method::Bonjour,
            epr: None,
            service: None,
            endpoint,
            model: s
                .get_property_val_str("model")
                .filter(|s| s.len() <= MAX_LABEL)
                .map(str::to_owned),
            make: s
                .get_property_val_str("manufacturer")
                .filter(|s| s.len() <= MAX_LABEL)
                .map(str::to_owned),
        });
    }
    Ok(found)
}
async fn accepts_connection(addr: SocketAddr) -> bool {
    TcpStream::connect(addr).await.is_ok()
}
async fn subnet(opts: &Scan, tx: mpsc::Sender<Hit>) -> Result<()> {
    scan_hosts(opts, tx, accepts_connection).await
}
/// Subnet probes in flight at once, which is what paces a scan.
pub const SUBNET_PARALLEL: usize = 16;
/// How long one subnet probe waits for its connection.
const SUBNET_CONNECT: Duration = Duration::from_millis(150);

/// How long a scan of these networks takes to try every address, at most 300 s: set a scan's limit from it so the
/// scan reports complete only once it has tried them all.
pub fn subnet_duration(subnets: &[Ipv4Net]) -> Duration {
    let hosts: u32 = subnets
        .iter()
        .map(|n| u32::try_from(n.hosts().count()).unwrap_or(u32::MAX))
        .fold(0, u32::saturating_add);
    // Each round of SUBNET_PARALLEL probes takes at most the connection time.
    SUBNET_CONNECT
        .saturating_mul(hosts.div_ceil(SUBNET_PARALLEL as u32))
        .saturating_add(Duration::from_secs(1))
        .min(Duration::from_secs(300))
}

async fn scan_hosts<F: std::future::Future<Output = bool>>(
    opts: &Scan,
    tx: mpsc::Sender<Hit>,
    mut connect: impl FnMut(SocketAddr) -> F,
) -> Result<()> {
    use futures_util::{StreamExt, TryStreamExt};
    // Collected first: a stream that borrows the options is not Send for every lifetime, so a caller could not
    // spawn the scan.
    let hosts: Vec<IpAddr> = opts
        .subnets
        .iter()
        .flat_map(|n| n.hosts().map(IpAddr::V4))
        .filter(|ip| opts.permits(*ip))
        .collect();
    // Every address once, at most SUBNET_PARALLEL at a time: connect and close only.
    futures_util::stream::iter(hosts)
        .map(move |host| {
            let probe = connect(SocketAddr::new(host, 554));
            let tx = tx.clone();
            async move {
                if timeout(SUBNET_CONNECT, probe).await.unwrap_or(false) {
                    tx.send(Hit {
                        ip: host,
                        method: Method::Subnet,
                        epr: None,
                        service: None,
                        endpoint: rtsp(host, 554)?,
                        model: None,
                        make: None,
                    })
                    .await
                    .map_err(|_| Error::Offline)?;
                }
                Ok::<_, Error>(())
            }
        })
        .buffer_unordered(SUBNET_PARALLEL)
        .try_collect::<()>()
        .await
}
/// Run selected methods concurrently. Setting cancel to true or dropping its sender returns partial results.
/// The callback receives current candidates after each observation, with stable IDs.
pub async fn discover(
    opts: &Scan,
    mut cancel: watch::Receiver<bool>,
    mut update: impl FnMut(&[Candidate]),
) -> Result<Vec<Candidate>> {
    let report = discover_report(opts, &mut cancel, &mut update).await?;
    let selected = usize::from(opts.ws.is_some())
        + usize::from(opts.bonjour)
        + usize::from(!opts.subnets.is_empty());
    if selected > 0 && report.failures.len() == selected && report.candidates.is_empty() {
        return Err(Error::Offline);
    }
    Ok(report.candidates)
}
/// A completed discovery, including errors from individual transports.
pub struct ScanReport {
    /// Candidates collected before the scan ended or was cancelled.
    pub candidates: Vec<Candidate>,
    /// Local transport errors. Other methods continue when one fails.
    pub failures: BTreeMap<Method, Error>,
}
/// Detailed form of discovery for callers that show individual method status.
pub async fn discover_report(
    opts: &Scan,
    cancel: &mut watch::Receiver<bool>,
    mut update: impl FnMut(&[Candidate]),
) -> Result<ScanReport> {
    opts.validate()?;
    let mut report = ScanReport {
        candidates: vec![],
        failures: BTreeMap::new(),
    };
    if *cancel.borrow() {
        return Ok(report);
    }
    let (tx, mut rx) = mpsc::channel(64);
    let onvif = ws(opts, tx.clone());
    let dns = bonjour(opts, tx.clone());
    let tcp = subnet(opts, tx);
    tokio::pin!(onvif, dns, tcp);
    let mut finished = BTreeSet::new();
    let deadline = Instant::now() + opts.limit;
    loop {
        let completion = tokio::select! {
            _=tokio::time::sleep_until(deadline)=>break,
            _=cancel.wait_for(|b|*b)=>break,
            result=&mut onvif,if !finished.contains(&Method::Onvif)=>Some((Method::Onvif,result)),
            result=&mut dns,if !finished.contains(&Method::Bonjour)=>Some((Method::Bonjour,result)),
            result=&mut tcp,if !finished.contains(&Method::Subnet)=>Some((Method::Subnet,result)),
            Some(h)=rx.recv()=>{if merge(&mut report.candidates,h){update(&report.candidates);}None}
        };
        if let Some((method, result)) = completion {
            finished.insert(method);
            if let Err(e) = result {
                report.failures.insert(method, e);
            }
        }
        if finished.len() == 3 {
            while let Ok(h) = rx.try_recv() {
                if merge(&mut report.candidates, h) {
                    update(&report.candidates);
                }
            }
            break;
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_key_upgrades_without_replacing_candidate_id() {
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let hit = |method, epr: Option<&str>, path: &str| {
            let mut endpoint = rtsp(ip, 554).unwrap();
            endpoint.set_path(path);
            Hit {
                ip,
                method,
                epr: epr.map(str::to_owned),
                service: None,
                endpoint,
                model: None,
                make: None,
            }
        };
        let mut results = vec![];
        merge(&mut results, hit(Method::Subnet, None, "/"));
        let id = results[0].id;
        merge(&mut results, hit(Method::Bonjour, None, "/video"));
        assert_eq!(results[0].duplicate_key, "rtsp://127.0.0.1/video");
        merge(
            &mut results,
            hit(Method::Onvif, Some("urn:uuid:example"), "/"),
        );
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, id);
        assert_eq!(results[0].duplicate_key, "urn:uuid:example");
        assert_eq!(results[0].methods.len(), 3);
        merge(
            &mut results,
            hit(Method::Onvif, Some("urn:uuid:other"), "/"),
        );
        assert_eq!(results.len(), 2);
    }
    #[test]
    fn resolved_service_obeys_address_scope_and_preserves_rtsp_query() {
        let props = std::collections::HashMap::from([
            ("path".to_string(), "/video?channel=1".to_string()),
            ("manufacturer".into(), "Fixture".into()),
        ]);
        let info = ServiceInfo::new(
            "_rtsp._tcp.local.",
            "Test",
            "example.local.",
            "127.0.0.1",
            554,
            props,
        )
        .unwrap();
        assert!(bonjour_hits(&Scan::default(), &info).unwrap().is_empty());
        let mut opts = Scan {
            allowed: Some(BTreeSet::from([IpAddr::V4(Ipv4Addr::LOCALHOST)])),
            ..Default::default()
        };
        let hits = bonjour_hits(&opts, &info).unwrap();
        assert_eq!(
            hits[0].endpoint.as_str(),
            "rtsp://127.0.0.1/video?channel=1"
        );
        assert_eq!(hits[0].make.as_deref(), Some("Fixture"));
        opts.excluded.insert(IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert!(bonjour_hits(&opts, &info).unwrap().is_empty());
    }
    #[tokio::test]
    async fn subnet_transport_closes_without_sending_bytes() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let (accepted, bytes) = tokio::join!(accepts_connection(addr), async {
            let (mut connection, _) = listener.accept().await.unwrap();
            let mut buffer = vec![];
            connection.read_to_end(&mut buffer).await.unwrap()
        });
        assert!(accepted);
        assert_eq!(bytes, 0);
    }
    #[tokio::test]
    async fn cancellation_and_bounds_precede_network_io() {
        let (tx, rx) = watch::channel(true);
        assert!(
            discover(&Scan::default(), rx.clone(), |_| panic!())
                .await
                .unwrap()
                .is_empty()
        );
        for range in ["8.8.8.0/24", "10.0.0.0/21"] {
            let opts = Scan {
                subnets: vec![range.parse().unwrap()],
                ..Scan::default()
            };
            assert!(matches!(
                discover(&opts, rx.clone(), |_| {}).await,
                Err(Error::Invalid)
            ));
        }
        drop(tx);
    }

    #[tokio::test(start_paused = true)]
    async fn actual_scan_loop_excludes_hosts_and_limits_connection_time() {
        let opts = Scan {
            subnets: vec!["192.0.2.0/29".parse().unwrap()],
            excluded: BTreeSet::from(["192.0.2.2".parse().unwrap()]),
            ..Default::default()
        };
        let attempts = std::sync::Mutex::new(Vec::new());
        let (tx, mut rx) = mpsc::channel(8);
        scan_hosts(&opts, tx, |addr| {
            let attempts = &attempts;
            async move {
                attempts.lock().unwrap().push((addr, Instant::now()));
                if addr.ip() == "192.0.2.1".parse::<IpAddr>().unwrap() {
                    std::future::pending::<()>().await;
                }
                true
            }
        })
        .await
        .unwrap();
        let mut attempts = attempts.into_inner().unwrap();
        attempts.sort_by_key(|(_, at)| *at);
        assert_eq!(attempts.len(), 5);
        assert!(
            attempts
                .iter()
                .all(|(a, _)| a.port() == 554 && !opts.excluded.contains(&a.ip()))
        );
        // A silent address costs its own probe the connection time, not the others'.
        assert!(attempts[4].1 - attempts[0].1 < SUBNET_CONNECT);
        assert_eq!(std::iter::from_fn(|| rx.try_recv().ok()).count(), 4);
    }

    #[tokio::test]
    async fn a_scan_can_run_in_a_task_of_its_own() {
        // Compiles only while the scan's future is Send for every lifetime, as tokio::spawn needs.
        let (_tx, rx) = watch::channel(false);
        let task = tokio::spawn(async move {
            let opts = Scan {
                ws: None,
                bonjour: false,
                ..Scan::default()
            };
            // The callback borrows state of the task, as a caller's progress record does.
            let seen = std::sync::Arc::new(std::sync::Mutex::new(0));
            let progress = &seen;
            discover_report(&opts, &mut rx.clone(), |c| {
                *progress.lock().unwrap() = c.len();
            })
            .await
            .map(|r| r.candidates.len())
        });
        assert_eq!(task.await.unwrap().unwrap(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slash_22_scan_tries_every_address_once_with_a_bounded_number_at_once_in_time() {
        use std::sync::{
            Mutex,
            atomic::{AtomicUsize, Ordering},
        };
        // Loopback stands in for a private /22; the fake network never opens a connection.
        let net: Ipv4Net = "127.0.0.0/22".parse().unwrap();
        let opts = Scan {
            subnets: vec![net],
            ..Default::default()
        };
        let visited = Mutex::new(BTreeMap::<IpAddr, usize>::new());
        let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        struct InFlight<'a>(&'a AtomicUsize);
        impl Drop for InFlight<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let (tx, mut rx) = mpsc::channel(2048);
        let started = Instant::now();
        scan_hosts(&opts, tx, |addr| {
            let (visited, now, most) = (&visited, &now, &most);
            async move {
                *visited.lock().unwrap().entry(addr.ip()).or_default() += 1;
                let _held = InFlight(now);
                most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                // Every fourth address answers at once; the rest stay silent past the connection time.
                if u32::from(match addr.ip() {
                    IpAddr::V4(v) => v,
                    IpAddr::V6(_) => unreachable!(),
                }) % 4
                    == 0
                {
                    return true;
                }
                std::future::pending::<bool>().await
            }
        })
        .await
        .unwrap();
        let took = started.elapsed();
        let visited = visited.into_inner().unwrap();
        assert_eq!(visited.len(), 1022);
        assert!(visited.values().all(|n| *n == 1));
        assert!(
            visited
                .keys()
                .all(|ip| matches!(ip, IpAddr::V4(v) if net.contains(v)))
        );
        assert_eq!(most.load(Ordering::SeqCst), SUBNET_PARALLEL);
        assert_eq!(now.load(Ordering::SeqCst), 0);
        assert_eq!(std::iter::from_fn(|| rx.try_recv().ok()).count(), 255);
        // Done well inside 30 s, and inside the limit a scan of this network is given, so it is never cut short.
        assert!(took < Duration::from_secs(30), "{took:?}");
        assert!(took < subnet_duration(&[net]), "{took:?}");
        assert!(subnet_duration(&[net]) <= Duration::from_secs(30));
    }
    /// A scope value is a URI segment, so a model with spaces arrives percent-encoded; the candidate carries the
    /// model as the device meant it, and a malformed escape or bytes that aren't UTF-8 leave the text as it came.
    #[test]
    fn a_models_percent_escapes_are_decoded_and_a_malformed_one_is_kept_as_it_came() {
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let model = |scope: &str| {
            let reply = format!(
                "<doc><RelatesTo>id</RelatesTo><ProbeMatch><Address>urn:uuid:1</Address><XAddrs>http://127.0.0.1/onvif/device_service</XAddrs><Scopes>onvif://www.onvif.org/name/x onvif://www.onvif.org/hardware/{scope}</Scopes></ProbeMatch></doc>"
            );
            matches(&reply, ip, "id").remove(0).model
        };
        for (scope, shown) in [
            ("MacBook%20Pro%20Camera", "MacBook Pro Camera"),
            (
                "OBSBOT%20Meet%202%20StreamCamera",
                "OBSBOT Meet 2 StreamCamera",
            ),
            ("LNB9232S", "LNB9232S"),
            ("Caf%C3%A9+Cam", "Café+Cam"),
            ("100%25", "100%"),
            ("Bad%2", "Bad%2"),
            ("Bad%zzEscape", "Bad%zzEscape"),
            ("Sign%+1", "Sign%+1"),
            ("Not%FFText", "Not%FFText"),
        ] {
            assert_eq!(model(scope).as_deref(), Some(shown), "{scope}");
        }
    }

    #[test]
    fn discovery_bounds_urls_labels_and_addresses_per_candidate() {
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let xml = |url: &str, label: &str| {
            format!(
                "<doc><RelatesTo>id</RelatesTo><ProbeMatch><Address>{label}</Address><XAddrs>{url}</XAddrs><Scopes>onvif://fixture/hardware/{label}</Scopes></ProbeMatch></doc>"
            )
        };
        let base = "http://127.0.0.1/";
        let url = format!("{base}{}", "p".repeat(MAX_URL - base.len()));
        let label = "a".repeat(MAX_LABEL);
        let hit = matches(&xml(&url, &label), ip, "id").remove(0);
        assert_eq!(hit.epr.as_ref(), Some(&label));
        assert_eq!(hit.model.as_ref(), Some(&label));
        assert!(matches(&xml(&format!("{url}p"), &label), ip, "id").is_empty());
        let long = matches(&xml(&url, &format!("{label}a")), ip, "id").remove(0);
        assert!(long.epr.is_none() && long.model.is_none());

        let mut all = Vec::new();
        for i in 1..=MAX_ENDPOINTS + 2 {
            let ip = IpAddr::V4(Ipv4Addr::new(127, 0, 0, i as u8));
            let reply = xml(&format!("http://{ip}/"), &label);
            merge(&mut all, matches(&reply, ip, "id").remove(0));
        }
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].addresses.len(), MAX_ENDPOINTS);
        assert!(!all[0].addresses.contains(&IpAddr::V4(Ipv4Addr::new(
            127,
            0,
            0,
            (MAX_ENDPOINTS + 1) as u8
        ))));
    }

    #[test]
    fn datagrams_candidates_and_service_lists_are_bounded() {
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let element = |i: usize| {
            format!(
                "<ProbeMatch><Address>urn:uuid:{i}</Address><XAddrs>http://127.0.0.1/onvif/{i}</XAddrs></ProbeMatch>"
            )
        };
        let batch = |first| {
            format!(
                "<Envelope><RelatesTo>id</RelatesTo>{}</Envelope>",
                (first..first + 100).map(element).collect::<String>()
            )
        };
        assert!(matches("<!DOCTYPE x><Envelope/>", ip, "id").is_empty());
        assert!(matches(&batch(0), ip, "wrong").is_empty());
        assert_eq!(matches(&batch(0), ip, "id").len(), MAX_MATCHES);
        let mut all = Vec::new();
        for i in 0..12 {
            for h in matches(&batch(i * 100), ip, "id") {
                merge(&mut all, h);
            }
        }
        assert_eq!(all.len(), MAX_CANDIDATES);
        let mut h = matches(&batch(0), ip, "id").remove(0);
        assert!(!merge(&mut all, h));
        for i in 0..40 {
            h = matches(&batch(0), ip, "id").remove(0);
            h.service = Some(Url::parse(&format!("http://127.0.0.1/alternate/{i}")).unwrap());
            merge(&mut all, h);
        }
        assert_eq!(all[0].device_services.len(), MAX_ENDPOINTS);
        for service in [
            "http://127.0.0.2/path",
            "http://127.0.0.1:0/path",
            "http://fixture@127.0.0.1/path",
        ] {
            let xml = format!(
                "<doc><RelatesTo>id</RelatesTo><ProbeMatch><XAddrs>{service}</XAddrs></ProbeMatch></doc>"
            );
            assert!(matches(&xml, ip, "id").is_empty());
        }
        for (host, port, expected) in [
            ("192.0.2.1", 554, 0),
            ("192.168.8.1", 0, 0),
            ("169.254.1.1", 554, 1),
            ("fd00::1", 554, 1),
        ] {
            let service = ServiceInfo::new(
                "_rtsp._tcp.local.",
                "Test",
                "fixture.local.",
                host,
                port,
                None,
            )
            .unwrap();
            assert_eq!(
                bonjour_hits(&Scan::default(), &service).unwrap().len(),
                expected
            );
        }
    }
}
