//! The system's own name lookup. iroh's resolver reads the system's settings itself and, when those servers fail, asks
//! public ones (Google's and others), who would learn that this home uses our relay.
use iroh::dns::{BoxIter, DnsError, DnsResolver, Resolver, TxtRecordData};
use n0_error::AnyError;
use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    pin::Pin,
};

type Answer<T> = Pin<Box<dyn Future<Output = Result<BoxIter<T>, DnsError>> + Send>>;

pub(crate) fn system() -> DnsResolver {
    DnsResolver::custom(System)
}

#[derive(Debug)]
struct System;

fn failed(why: impl Into<AnyError>) -> DnsError {
    DnsError::from(why.into())
}

async fn look_up(host: String) -> Result<Vec<IpAddr>, DnsError> {
    let found = tokio::net::lookup_host((host.as_str(), 0))
        .await
        .map_err(failed)?;
    Ok(found.map(|address| address.ip()).collect())
}

impl Resolver for System {
    fn lookup_ipv4(&self, host: String) -> Answer<Ipv4Addr> {
        Box::pin(async move {
            let found = look_up(host).await?.into_iter().filter_map(|ip| match ip {
                IpAddr::V4(ip) => Some(ip),
                IpAddr::V6(_) => None,
            });
            Ok(Box::new(found) as BoxIter<_>)
        })
    }

    fn lookup_ipv6(&self, host: String) -> Answer<Ipv6Addr> {
        Box::pin(async move {
            let found = look_up(host).await?.into_iter().filter_map(|ip| match ip {
                IpAddr::V6(ip) => Some(ip),
                IpAddr::V4(_) => None,
            });
            Ok(Box::new(found) as BoxIter<_>)
        })
    }

    /// Only iroh's discovery by DNS uses these, and we don't.
    fn lookup_txt(&self, _: String) -> Answer<TxtRecordData> {
        Box::pin(async { Err(failed("text records are not looked up")) })
    }

    fn clear_cache(&self) {}

    fn reset(&self) -> Box<dyn Resolver> {
        Box::new(System)
    }
}
