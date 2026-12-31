//! Check the actual peer address against the server's active LAN interfaces.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub fn contains(peer: IpAddr) -> bool {
    let mut first = std::ptr::null_mut();
    // SAFETY: getifaddrs takes an output pointer and returns an owned linked list on success.
    if unsafe { libc::getifaddrs(&mut first) } != 0 {
        return false;
    }
    // SAFETY: getifaddrs filled this list. Interface address and netmask remain valid until freeifaddrs.
    unsafe {
        let mut entry = first;
        let mut found = false;
        while let Some(interface) = entry.as_ref() {
            if matches_interface(interface, peer) {
                found = true;
                break;
            }
            entry = interface.ifa_next;
        }
        libc::freeifaddrs(first);
        found
    }
}

unsafe fn matches_interface(interface: &libc::ifaddrs, peer: IpAddr) -> bool {
    let flags = interface.ifa_flags;
    if flags & (libc::IFF_UP | libc::IFF_POINTOPOINT | libc::IFF_LOOPBACK) as u32
        != libc::IFF_UP as u32
    {
        return false;
    }
    // SAFETY: Both pointers belong to the live getifaddrs entry. Without an address and mask there is no subnet.
    let (Some(address), Some(mask)) = (unsafe { interface.ifa_addr.as_ref() }, unsafe {
        interface.ifa_netmask.as_ref()
    }) else {
        return false;
    };
    if address.sa_family != mask.sa_family {
        return false;
    }
    // SAFETY: The address family identifies the socket address types supplied by getifaddrs.
    unsafe {
        match (i32::from(address.sa_family), peer) {
            (libc::AF_INET, IpAddr::V4(peer)) => {
                let read = |p: *const libc::sockaddr| {
                    Ipv4Addr::from(
                        (*p.cast::<libc::sockaddr_in>())
                            .sin_addr
                            .s_addr
                            .to_ne_bytes(),
                    )
                };
                in_subnet(
                    u32::from(peer).into(),
                    u32::from(read(address)).into(),
                    u32::from(read(mask)).into(),
                )
            }
            (libc::AF_INET6, IpAddr::V6(peer)) => {
                let read = |p: *const libc::sockaddr| {
                    Ipv6Addr::from((*p.cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr)
                };
                in_subnet(u128::from(peer), read(address).into(), read(mask).into())
            }
            _ => false,
        }
    }
}

fn in_subnet(peer: u128, local: u128, mask: u128) -> bool {
    mask != 0 && peer & mask == local & mask
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_lan_compares_the_network_with_its_interface_mask() {
        let ip = |ip| u128::from(u32::from(ip));
        let local = ip(Ipv4Addr::new(192, 168, 10, 100));
        let mask = ip(Ipv4Addr::new(255, 255, 255, 128));
        assert!(in_subnet(ip(Ipv4Addr::new(192, 168, 10, 5)), local, mask));
        assert!(!in_subnet(
            ip(Ipv4Addr::new(192, 168, 10, 200)),
            local,
            mask
        ));
        assert!(!in_subnet(local, local, 0));
    }
}
