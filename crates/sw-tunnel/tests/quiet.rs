//! Who an endpoint talks to. This program has its own versions of the system calls that send, connect and look names up,
//! which every library linked into it uses. They write down where to and pass the call on.
use libc::{c_char, c_int, c_void, msghdr, size_t, sockaddr, socklen_t, ssize_t};
use std::{
    collections::BTreeSet,
    ffi::CStr,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket},
    sync::Mutex,
    time::Duration,
};
use sw_tunnel::{RelayState, Setup, Tunnel, generate, public, testing::TestRelay};

static SENT_TO: Mutex<BTreeSet<IpAddr>> = Mutex::new(BTreeSet::new());
static LOOKED_UP: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// The system's own version of a call. Unsafe: the type given must be that of the C library's function of that name.
macro_rules! real {
    ($name:literal as $kind:ty) => {
        std::mem::transmute::<*mut c_void, $kind>(libc::dlsym(libc::RTLD_NEXT, $name.as_ptr()))
    };
}

unsafe fn note(address: *const sockaddr) {
    if address.is_null() {
        return;
    }
    // SAFETY: the caller passes a socket address whose family says how long it is.
    let ip = unsafe {
        match i32::from((*address).sa_family) {
            libc::AF_INET => {
                let ip = (*address.cast::<libc::sockaddr_in>()).sin_addr.s_addr;
                IpAddr::V4(Ipv4Addr::from(ip.to_ne_bytes()))
            }
            libc::AF_INET6 => {
                let ip = (*address.cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr;
                IpAddr::V6(Ipv6Addr::from(ip)).to_canonical()
            }
            _ => return,
        }
    };
    SENT_TO.lock().unwrap().insert(ip);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sendmsg(socket: c_int, message: *const msghdr, flags: c_int) -> ssize_t {
    type Call = unsafe extern "C" fn(c_int, *const msghdr, c_int) -> ssize_t;
    unsafe {
        note((*message).msg_name.cast());
        real!(c"sendmsg" as Call)(socket, message, flags)
    }
}

#[cfg(target_os = "linux")]
#[unsafe(no_mangle)]
unsafe extern "C" fn sendmmsg(
    socket: c_int,
    messages: *mut libc::mmsghdr,
    count: libc::c_uint,
    flags: c_int,
) -> c_int {
    for i in 0..count as usize {
        unsafe { note((*messages.add(i)).msg_hdr.msg_name.cast()) };
    }
    type Call = unsafe extern "C" fn(c_int, *mut libc::mmsghdr, libc::c_uint, c_int) -> c_int;
    unsafe { real!(c"sendmmsg" as Call)(socket, messages, count, flags) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sendto(
    socket: c_int,
    data: *const c_void,
    length: size_t,
    flags: c_int,
    address: *const sockaddr,
    size: socklen_t,
) -> ssize_t {
    unsafe { note(address) };
    type Call = unsafe extern "C" fn(
        c_int,
        *const c_void,
        size_t,
        c_int,
        *const sockaddr,
        socklen_t,
    ) -> ssize_t;
    unsafe { real!(c"sendto" as Call)(socket, data, length, flags, address, size) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn connect(socket: c_int, address: *const sockaddr, size: socklen_t) -> c_int {
    // For UDP it sends nothing: the computer's own address is found that way.
    let mut kind: c_int = 0;
    let mut length = size_of::<c_int>() as socklen_t;
    unsafe {
        libc::getsockopt(
            socket,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&raw mut kind).cast(),
            &raw mut length,
        );
        if kind == libc::SOCK_STREAM {
            note(address);
        }
        type Call = unsafe extern "C" fn(c_int, *const sockaddr, socklen_t) -> c_int;
        real!(c"connect" as Call)(socket, address, size)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn getaddrinfo(
    host: *const c_char,
    service: *const c_char,
    hints: *const libc::addrinfo,
    found: *mut *mut libc::addrinfo,
) -> c_int {
    if !host.is_null() {
        let host = unsafe { CStr::from_ptr(host) };
        let host = host.to_string_lossy().into_owned();
        LOOKED_UP.lock().unwrap().insert(host);
    }
    type Call = unsafe extern "C" fn(
        *const c_char,
        *const c_char,
        *const libc::addrinfo,
        *mut *mut libc::addrinfo,
    ) -> c_int;
    unsafe { real!(c"getaddrinfo" as Call)(host, service, hints, found) }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_endpoint_talks_to_our_relay_and_its_own_devices_only() {
    // The watch itself works: this address is set aside for documentation.
    let documentation: IpAddr = Ipv4Addr::new(192, 0, 2, 1).into();
    let _ = UdpSocket::bind("0.0.0.0:0")
        .unwrap()
        .send_to(b"x", (documentation, 9));
    assert!(SENT_TO.lock().unwrap().remove(&documentation));

    let relay = TestRelay::start_as("localhost").await;
    let (home, phone) = (generate(), generate());
    let open = |secret| {
        Tunnel::open(Setup {
            secret,
            relays: std::slice::from_ref(&relay.relay),
            pass: "",
            trust: relay.trust(),
            relay_only: false,
        })
    };
    let server = std::sync::Arc::new(open(&home).await.unwrap());
    let (at_relay, mut wait) = tokio::sync::watch::channel(false);
    let (tell, mut links) = tokio::sync::mpsc::channel(1);
    let (watched, serving) = (server.clone(), server.clone());
    let known = public(&phone);
    tokio::spawn(async move {
        let connected = |state| {
            at_relay.send_replace(state == RelayState::Connected);
        };
        watched.watch_relay(connected).await
    });
    tokio::spawn(async move { serving.serve(move |key| *key == known, tell).await });
    let soon = Duration::from_secs(8);
    let _ = tokio::time::timeout(soon, wait.wait_for(|there| *there))
        .await
        .unwrap();
    // Past its first look at the network, which takes up to 5 s.
    tokio::time::sleep(Duration::from_secs(6)).await;

    // The relay, which is on this computer.
    let alone = std::mem::take(&mut *SENT_TO.lock().unwrap());
    assert!(!alone.is_empty());
    assert!(alone.iter().all(IpAddr::is_loopback), "{alone:?}");

    // A device, whose own addresses are this computer's.
    let device = open(&phone).await.unwrap();
    let _link = tokio::time::timeout(soon, device.connect(&public(&home)))
        .await
        .unwrap()
        .unwrap();
    let mut relayed = links.recv().await.unwrap().relayed();
    let _ = tokio::time::timeout(soon, relayed.wait_for(|relayed| !*relayed))
        .await
        .unwrap();
    let together = SENT_TO.lock().unwrap().clone();
    let elsewhere: Vec<_> = together
        .iter()
        .filter(|ip| UdpSocket::bind((**ip, 0)).is_err())
        .collect();
    assert!(elsewhere.is_empty(), "{elsewhere:?}");

    let names = LOOKED_UP.lock().unwrap().clone();
    assert_eq!(names, BTreeSet::from(["localhost".to_owned()]));
}
