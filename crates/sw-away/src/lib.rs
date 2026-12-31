//! The apps' end of the tunnel (`sw-tunnel`): a proxy on the device itself that leads to the home server.
//!
//! An app gives its networking (`URLSession`) this proxy and goes on asking for the server's home address. Each connection
//! it makes becomes one stream of the tunnel, so TLS, the pinned certificate and the sign-in run from the app to the
//! server as ever, and nothing here can read them. The proxy listens on 127.0.0.1 only and asks for a password that is new
//! every time, because every app on the device can reach that address.
//!
//! The C functions are declared in `include/away_tunnel.h`. The apps link them as a static library (the `apps` profile).
//!
//! **Logging.** Nothing here writes a log. What the library wants to say is in [`State`].
#![deny(missing_docs)]

mod keeper;
mod proxy;
#[cfg(test)]
mod tests;

pub use keeper::{Phase, State};
use std::{
    ffi::{CStr, c_char, c_void},
    net::{Ipv4Addr, TcpListener},
    sync::{Arc, Mutex},
    thread,
};
use sw_tunnel::{Key, Relay, Trust};
use tokio::sync::{mpsc, watch};

/// What a tunnel is opened with.
pub struct Setup {
    /// This device's private key.
    pub secret: [u8; 32],
    /// The server's public key.
    pub server: Key,
    /// The relays to meet the server at.
    pub relays: Vec<Relay>,
    /// The relay pass for this device's key.
    pub pass: String,
    /// Who vouches for the relays.
    pub trust: Trust,
    /// Never look for a direct path. For tests.
    pub relay_only: bool,
    /// The proxy's user name.
    pub user: String,
    /// The proxy's password.
    pub password: String,
}

type Changed = Box<dyn Fn(State) + Send>;

/// An open tunnel and its proxy.
pub struct Away {
    port: u16,
    moved: mpsc::UnboundedSender<()>,
    changed: Arc<Mutex<Option<Changed>>>,
    // Dropping it ends the thread.
    _open: watch::Sender<()>,
}

impl Away {
    /// Open the proxy, and the tunnel behind it on a thread of its own. `changed` is called there at every change.
    pub fn open(setup: Setup, changed: impl Fn(State) + Send + 'static) -> Option<Self> {
        if !sw_tunnel::valid(&setup.server) || setup.relays.is_empty() {
            return None;
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        listener.set_nonblocking(true).ok()?;
        let port = listener.local_addr().ok()?.port();
        let (moved, moves) = mpsc::unbounded_channel();
        let (open, closed) = watch::channel(());
        let changed: Arc<Mutex<Option<Changed>>> = Arc::new(Mutex::new(Some(Box::new(changed))));
        let tell = {
            let changed = changed.clone();
            move |state| {
                if let Some(changed) = &*changed.lock().unwrap_or_else(|e| e.into_inner()) {
                    changed(state);
                }
            }
        };
        let run = move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match runtime {
                Ok(runtime) => runtime.block_on(keeper::run(setup, listener, moves, closed, tell)),
                Err(_) => tell(State::of(Phase::Failed)),
            }
        };
        thread::Builder::new()
            .name("away-tunnel".into())
            .spawn(run)
            .ok()?;
        Some(Self {
            port,
            moved,
            changed,
            _open: open,
        })
    }

    /// The proxy's port on 127.0.0.1.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The device moved to another network.
    pub fn network_changed(&self) {
        let _ = self.moved.send(());
    }
}

impl Drop for Away {
    /// Nobody is told of anything from here on.
    fn drop(&mut self) {
        self.changed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }
}

/// `AwayRelay` in the header.
#[repr(C)]
pub struct AwayRelay {
    url: *const c_char,
    discovery_port: u16,
}

/// `AwaySetup` in the header.
#[repr(C)]
pub struct AwaySetup {
    secret: *const u8,
    server: *const u8,
    pass: *const c_char,
    relays: *const AwayRelay,
    relay_count: usize,
    user: *const c_char,
    password: *const c_char,
    relay_certificate: *const u8,
    relay_certificate_length: usize,
    relay_only: bool,
}

struct Context(*mut c_void);
// SAFETY: the header says that `changed` is called with it on another thread.
unsafe impl Send for Context {}

impl Context {
    fn pointer(&self) -> *mut c_void {
        self.0
    }
}

unsafe fn text(from: *const c_char) -> Option<String> {
    if from.is_null() {
        return None;
    }
    // SAFETY: the caller passes a C string.
    unsafe { CStr::from_ptr(from) }
        .to_str()
        .ok()
        .map(Into::into)
}

unsafe fn key(from: *const u8) -> Option<[u8; 32]> {
    // SAFETY: the caller passes 32 bytes, which need no alignment.
    (!from.is_null()).then(|| unsafe { from.cast::<[u8; 32]>().read() })
}

unsafe fn read(setup: &AwaySetup) -> Option<Setup> {
    // SAFETY: `away_open` passes on what its caller promised about each of these.
    unsafe {
        let relays = if setup.relays.is_null() {
            &[]
        } else {
            std::slice::from_raw_parts(setup.relays, setup.relay_count)
        };
        let relays = relays.iter().map(|relay| {
            Some(Relay {
                url: text(relay.url)?,
                discovery_port: relay.discovery_port,
            })
        });
        Some(Setup {
            secret: key(setup.secret)?,
            server: key(setup.server)?,
            relays: relays.collect::<Option<_>>()?,
            pass: text(setup.pass)?,
            trust: if setup.relay_certificate.is_null() {
                Trust::Authorities
            } else {
                let der = std::slice::from_raw_parts(
                    setup.relay_certificate,
                    setup.relay_certificate_length,
                );
                Trust::Only(der.to_vec())
            },
            relay_only: setup.relay_only,
            user: text(setup.user)?,
            password: text(setup.password)?,
        })
    }
}

/// See the header.
///
/// # Safety
/// `setup` and everything in it must be as the header says, and `changed` callable from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn away_open(
    setup: *const AwaySetup,
    changed: extern "C" fn(*mut c_void, State),
    context: *mut c_void,
) -> *mut Away {
    // SAFETY: the caller passes a setup.
    let setup = unsafe { setup.as_ref().and_then(|setup| read(setup)) };
    let context = Context(context);
    setup
        .and_then(|setup| Away::open(setup, move |state| changed(context.pointer(), state)))
        .map_or(std::ptr::null_mut(), |away| Box::into_raw(Box::new(away)))
}

/// See the header.
///
/// # Safety
/// `tunnel` must come from [`away_open`] and not be closed yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn away_port(tunnel: *const Away) -> u16 {
    // SAFETY: as above.
    unsafe { (*tunnel).port() }
}

/// See the header.
///
/// # Safety
/// `tunnel` must come from [`away_open`] and not be closed yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn away_network_changed(tunnel: *const Away) {
    // SAFETY: as above.
    unsafe { (*tunnel).network_changed() }
}

/// See the header.
///
/// # Safety
/// `tunnel` must come from [`away_open`] and not be closed yet. It is gone afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn away_close(tunnel: *mut Away) {
    // SAFETY: as above.
    drop(unsafe { Box::from_raw(tunnel) });
}
