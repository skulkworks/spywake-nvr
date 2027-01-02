//! Authenticated HTTPS and owner-only local control transports.
#![deny(missing_docs)]

mod clip_links;
mod down_watch;
mod own_name;
mod playable;
mod plus;
mod remote;
pub use remote::{PushDelivery, PushEnvironment, PushError, PushOutcome, PushRelay, send_push};
mod tls;

use thiserror::Error;

/// Failure to initialize or run a listener. Protected configuration is never formatted.
#[derive(Debug, Error)]
pub enum ServeError {
    /// The local request was refused or failed to complete.
    #[error("local control request failed")]
    Local,
    /// The local request was refused by the server with a status, rule code, and safe message.
    #[error("{message}")]
    Refused {
        /// HTTP status code returned on the local socket.
        status: u16,
        /// Stable rule code when the server provided one.
        code: Option<String>,
        /// Safe message explaining the refusal.
        message: String,
    },
    /// A socket or filesystem operation failed.
    #[error("listener or private state I/O failed")]
    Io(#[from] std::io::Error),
    /// The exact public HTTPS origin is invalid or missing.
    #[error("configure an exact HTTPS origin for this listener")]
    Origin,
    /// The server could not prepare its certificate or matching private key.
    #[error("TLS identity unavailable or invalid")]
    Identity,
    /// The owner-supplied private key is of a type the TLS provider cannot sign with.
    #[error(
        "tls-key.pem holds a key type this server cannot use; supply an ECDSA P-256 or P-384, Ed25519 or RSA key"
    )]
    IdentityKeyType,
    /// Failed to open durable control state.
    #[error("control state unavailable")]
    Control(#[from] sw_control::Error),
}

/// Analysis read route state and store-to-API conversions.
pub mod analysis;
/// Re-exported camera ONVIF/driver client for the server binary (no extra workspace dependency).
pub use sw_camera;
mod deadline;
mod enhance;
mod events;
mod export;
mod footage;
/// A recent frame of each camera (`GET /v0/cameras/{id}/frame`).
pub mod frames;
mod http;
mod images;
/// How live media lanes reach each analysed camera's track bus.
pub mod live_tracks;
mod media;
mod recorder;
pub mod removal;
mod renditions;
mod retention;
pub mod search;
mod sockets;
mod talk;
mod transport;
mod tunnel;
mod visits;
mod web;
#[cfg(test)]
mod web_list;
pub use analysis::{
    AnalysisRoutes, incident_to_api, local_midnight_us, snapshot_to_api, track_to_api,
};
pub use enhance::{Decoder, EnhanceMaker, EnhanceModel, Enhanced, NotEnhanced, Until};
pub use frames::{FrameImage, FrameMaker, LowPriorityPermit};
pub use http::backup::Backups;
pub use http::reruns::{Later, RerunMaker};
pub use http::trials::{Prepared, TrialMaker, TrialResult, TrialWork, Tried, VideoCheck};
pub use live_tracks::{AnalysedCamera, LiveTracks};
pub use playable::{
    PLAYABLE_BITS, PLAYABLE_FPS, PLAYABLE_LONG, PLAYABLE_SHORT, Playable, PlayableError,
    PlayableMaker,
};
pub use recorder::Recorder;
pub use renditions::{RenditionStore, WIDTH as RENDITION_WIDTH};
use std::{
    net::IpAddr,
    sync::{Arc, Mutex, RwLock},
};
pub use tls::origin as https_origin;
use tokio::sync::Semaphore;

#[derive(Clone)]
enum Peer {
    Owner,
    Tls(IpAddr),
    Named {
        ip: IpAddr,
        origin: String,
        spki: sw_api::SpkiSha256,
    },
    /// An app that came through the tunnel. It is always away from home, whatever its address.
    Tunnel {
        key: sw_control::tunnel_keys::Key,
        /// Whether what the server sends it goes through the relay right now.
        relayed: tokio::sync::watch::Receiver<bool>,
        /// Set when it asked for the server's name, as for [`Peer::Named`].
        named: Option<(String, sw_api::SpkiSha256)>,
    },
}

impl Peer {
    /// The name's origin and pin, for a connection that asked for the name.
    fn named(&self) -> Option<(&str, &sw_api::SpkiSha256)> {
        match self {
            Self::Named { origin, spki, .. } => Some((origin, spki)),
            Self::Tunnel { named, .. } => named.as_ref().map(|(origin, spki)| (&**origin, spki)),
            _ => None,
        }
    }

    fn origin<'a>(&'a self, configured: &'a str) -> &'a str {
        self.named().map_or(configured, |(origin, _)| origin)
    }

    fn ip(&self) -> Option<IpAddr> {
        match self {
            Self::Owner | Self::Tunnel { .. } => None,
            Self::Tls(ip) | Self::Named { ip, .. } => Some(*ip),
        }
    }

    /// What refused credentials are counted against: the address, or the device's key, since everything that comes
    /// through the tunnel would otherwise share one.
    fn source(&self) -> String {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        match self {
            Self::Owner => "unix".to_owned(),
            Self::Tls(ip) | Self::Named { ip, .. } => ip.to_string(),
            Self::Tunnel { key, .. } => format!("tunnel:{}", URL_SAFE_NO_PAD.encode(key)),
        }
    }
}
struct Shared {
    admission: media::Registry,
    exports: export::Slots,
    footage: footage::Footage,
    /// The threads recorded lanes read the analysis store on, apart from the footage threads.
    track_reads: footage::Footage,
    bindings: footage::BindingBudget,
    /// The one connection that writes. Taken with a bounded wait, so a write stuck on a busy moment delays others
    /// only that long.
    control: Arc<tokio::sync::Mutex<sw_control::Control>>,
    /// Connections that only read, so reads never queue behind the writer or each other.
    readers: Arc<Mutex<Vec<sw_control::Control>>>,
    /// One permit per reader connection.
    read_permits: Arc<Semaphore>,
    /// The picture reads' own permits ([`http::PICTURE_READERS`]), and how many wait for one.
    picture_permits: Arc<Semaphore>,
    picture_waiting: std::sync::atomic::AtomicUsize,
    recorder: Recorder,
    /// Private camera password files; the API writes and removes them and never reads one back into a response.
    secrets: Arc<sw_control::secrets::FileSecrets>,
    /// The push credentials notification picture tickets are checked with, read once.
    apple_keys: std::sync::OnceLock<sw_control::apple_push::Keys>,
    /// Discovery jobs and the camera login vault.
    discoveries: http::setup::Discoveries,
    /// Video settings plans and the executor that serializes hardware changes.
    plans: http::Plans,
    /// Retention previews kept for their apply.
    retention: http::RetentionPreviews,
    /// Trials of a change on a day that has been: what works them out, and the results kept.
    trials: http::trials::Trials,
    /// What makes the copies of events; `None` until the server installs it.
    backups: RwLock<Option<Arc<dyn Backups>>>,
    reruns: std::sync::RwLock<Option<std::sync::Arc<dyn RerunMaker>>>,
    /// The newest committed journal revision, so an event socket reads only when the journal has grown.
    journal: sw_control::JournalHead,
    /// Analysis store reader factory and server time zone for the analysis read endpoints.
    analysis: RwLock<Option<Arc<analysis::AnalysisRoutes>>>,
    /// Whether analysis is available (store ready and at least one detector model installed) and `GET /v0/info` lists
    /// `analysis.v1`.
    analysis_available: std::sync::atomic::AtomicBool,
    /// Search in words: what makes the vectors, once the server's analysis installs it, and the searches kept for their
    /// next pages.
    searches: search::Searches,
    /// The server's IANA time zone, which `GET /v0/info` reports; `Etc/UTC` until the server sets it.
    timezone: RwLock<String>,
    /// What the server's computer is called, which `GET /v0/info` reports; `None` until the server sets it.
    computer_name: RwLock<Option<String>>,
    /// What a notification channel test sends through; `None` until the server's notification delivery installs it.
    notify_test: RwLock<Option<NotifyTest>>,
    account_mail: RwLock<Option<AccountMail>>,
    password_workers: Arc<Semaphore>,
    lan_peer: RwLock<fn(IpAddr) -> bool>,
    /// Whether an address is the home router's own.
    router_peer: RwLock<fn(IpAddr) -> bool>,
    /// Taken around a notification channel's removal; `None` until the server's notification delivery installs it.
    channel_removal: RwLock<Option<ChannelRemoval>>,
    /// Taken around a camera's removal; `None` until the server's notification delivery installs it.
    camera_removal: RwLock<Option<removal::CameraRemoval>>,
    /// Each analysed camera's track bus for live lanes; `None` until the server's analysis installs it.
    live_tracks: RwLock<Option<Arc<dyn LiveTracks>>>,
    /// Each camera's recent frame, and what makes one; without a maker the server has no frames.
    frames: frames::Frames,
    /// Enhance: what enlarges a part of a recorded picture, and whose turn it is; without a maker there is none.
    enhances: enhance::Enhances,
    /// The snapshots' main-stream renditions being made, and what stores them; without a store there are none.
    renditions: renditions::Renditions,
    identity: RwLock<tls::Identity>,
    remote: Arc<remote::Remote>,
    /// Watching from away in the apps, with no open port.
    tunnel: Arc<tunnel::Tunnel>,
    /// The key for Spywake+, and how it stands.
    plus: Arc<plus::Plus>,
    /// The email our service sends when this server is down.
    down_watch: down_watch::DownWatcher,
    /// Clips sent with a link.
    clip_links: clip_links::ClipLinks,
    operations: Arc<Semaphore>,
    origin: String,
    /// The address the TLS listener is bound to, as `GET /v0/server-settings` reports it.
    listen: std::net::SocketAddr,
    /// The data directory, as `GET /v0/server-settings` reports it.
    data: std::path::PathBuf,
    sockets: sockets::Sockets,
    /// Who is talking through which camera.
    talks: Arc<talk::Desk>,
    /// Set before the server runs, and only when it was started as a demo.
    demo: std::sync::OnceLock<Arc<visits::Demo>>,
    waiting: std::sync::atomic::AtomicUsize,
    /// Signalled when the server clock moves other than by passing time (a test fixture), so timers set from server
    /// time are set again. It never causes database work by itself.
    clock: tokio::sync::watch::Sender<()>,
    /// Test builds only: the data directory, where the `fixture-*` files that steer a request are looked for.
    #[cfg(feature = "test-fixtures")]
    fixtures: std::path::PathBuf,
}
/// What emails call the server: its computer's name, as `GET /v0/info` gives it to the apps and the web, or the name in its
/// address. An address that is only a number is no name.
pub fn server_name(computer: Option<String>, origin: &url::Url) -> Option<String> {
    computer.or_else(|| match origin.host() {
        Some(url::Host::Domain(name)) if name != "localhost" => Some(name.to_owned()),
        _ => None,
    })
}

pub use transport::{CameraOverlayRead, OverlayRefreshes, Server, local_request, offline_request};

/// Orders a notification channel's removal with its deliveries. Awaited with the channel's ID before the removal
/// is committed, it gives a [`RemovalGuard`] held through the commit: while it is held, no request through the channel
/// starts.
pub type ChannelRemoval = Arc<
    dyn Fn(sw_api::Id) -> std::pin::Pin<Box<dyn std::future::Future<Output = RemovalGuard> + Send>>
        + Send
        + Sync,
>;

/// Held by a notification channel's removal from before its commit (see [`ChannelRemoval`]). Dropped without
/// [`RemovalGuard::removed`] (the removal was refused or failed), it lets the channel's deliveries go on.
pub struct RemovalGuard {
    removed: Option<Box<dyn FnOnce() + Send>>,
}

impl RemovalGuard {
    /// A guard that runs `removed` once the removal is committed. Whatever `removed` holds is held as long as the
    /// guard is, and let go with it.
    pub fn new(removed: impl FnOnce() + Send + 'static) -> RemovalGuard {
        RemovalGuard {
            removed: Some(Box::new(removed)),
        }
    }

    /// The removal is committed: a request through the channel in flight is dropped, and its sender goes.
    pub fn removed(mut self) {
        if let Some(removed) = self.removed.take() {
            removed();
        }
    }
}

/// Sends one test notification through the notification channel with this ID and reports what the receiver answered.
/// `not_found` when the channel does not exist.
pub type NotifyTest = Arc<
    dyn Fn(
            sw_api::Id,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = sw_control::Result<ChannelTestRun>> + Send>,
        > + Send
        + Sync,
>;

/// Sends the account email directly, without a delivery record.
pub type AccountMail = Arc<
    dyn Fn(
            sw_control::accounts::Recipient,
            sw_notify::AccountEmail,
        )
            -> std::pin::Pin<Box<dyn std::future::Future<Output = sw_control::Result<()>> + Send>>
        + Send
        + Sync,
>;

/// What one channel test did ([`NotifyTest`]).
#[derive(Clone, Debug)]
pub struct ChannelTestRun {
    /// What the request answers.
    pub result: sw_api::ChannelTestResult,
    /// Whether a send was attempted. `false` when the test stopped before it (the channel's settings could not be
    /// loaded, or its sender could not be set up), so nothing left the server and the test's key is released; `true`
    /// once a send started, whatever came of it, so the key keeps the outcome and never sends again.
    pub attempted: bool,
}
impl Shared {
    /// Whether `GET /v0/info` lists analysis.still: it is listed with analysis.v1.
    fn still_offered(&self) -> bool {
        self.analysis_available
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Where a recorded tracks lane reads the analysis store: `None` while the server does not advertise
    /// `analysis.v1` or has no store (no `AnalysisRoutes`), so its lanes send no Tracks records and a zero detector
    /// period. A read lock held for two pointer copies.
    fn stored_reads(&self) -> Option<media::stored::Reads> {
        if !self
            .analysis_available
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return None;
        }
        let routes = self
            .analysis
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        Some(media::stored::Reads {
            pool: self.track_reads.clone(),
            reader: routes.reader.clone(),
        })
    }
    /// The installed live analysis, if any. A read lock held for a pointer copy.
    fn live_tracks(&self) -> Option<Arc<dyn LiveTracks>> {
        self.live_tracks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[cfg(all(feature = "web-ui", not(web_fixture)))]
macro_rules! web_line {
    () => {
        "web application: embedded"
    };
}
// A test build with no SW_WEB_DIST embeds the checked-in fixture (see build.rs).
#[cfg(all(feature = "web-ui", web_fixture))]
macro_rules! web_line {
    () => {
        "web application: embedded (test fixture)"
    };
}
#[cfg(not(feature = "web-ui"))]
macro_rules! web_line {
    () => {
        "web application: not embedded"
    };
}
#[cfg(feature = "test-fixtures")]
macro_rules! hooks_line {
    () => {
        "\ntest hooks: test-fixtures"
    };
}
#[cfg(not(feature = "test-fixtures"))]
macro_rules! hooks_line {
    () => {
        ""
    };
}
/// What `spywake --version` prints after the program name: the version, whether the browser application is embedded
/// (the `web-ui` feature) and whether that is the test fixture, and, in a build with the test hooks, a line saying so,
/// which the API test harness checks before it starts a server.
pub const BUILD: &str = concat!(env!("CARGO_PKG_VERSION"), "\n", web_line!(), hooks_line!());

/// True only in a build with the test hooks (the `test-fixtures` feature, which only the server's dev-dependencies
/// enable). The server guards its own test hooks with it, so a shipped build compiles them out.
pub const TEST_HOOKS: bool = cfg!(feature = "test-fixtures");

/// Test builds only: the items or statements given, in a build with the test hooks (`test-fixtures`). Without them it
/// expands to nothing, so a release build has neither a hook nor its calls.
#[cfg(feature = "test-fixtures")]
#[macro_export]
macro_rules! test_hooks {
    ($($code:tt)*) => { $($code)* };
}

/// Test builds only: see the definition with the test hooks; in a release build this expands to nothing.
#[cfg(not(feature = "test-fixtures"))]
#[macro_export]
macro_rules! test_hooks {
    ($($code:tt)*) => {};
}

/// Test builds only: a duration in milliseconds from the environment variable `name`, read once per name. Always
/// `None` in a release build.
pub fn test_duration(name: &'static str) -> Option<std::time::Duration> {
    #[cfg(feature = "test-fixtures")]
    {
        static READ: std::sync::LazyLock<
            std::sync::Mutex<std::collections::HashMap<&'static str, Option<u64>>>,
        > = std::sync::LazyLock::new(Default::default);
        let ms = *READ
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(name)
            .or_insert_with(|| std::env::var(name).ok().and_then(|v| v.parse().ok()));
        ms.map(std::time::Duration::from_millis)
    }
    #[cfg(not(feature = "test-fixtures"))]
    {
        let _ = name;
        None
    }
}

/// Test builds only: whether starting the thread named `name` is refused, while the file `SW_TEST_REFUSE_THREADS` names
/// exists and holds that name on a line of its own (an optional thread the system cannot
/// start). Always `false` in a release build.
pub fn thread_refused(name: &str) -> bool {
    #[cfg(feature = "test-fixtures")]
    {
        std::env::var_os("SW_TEST_REFUSE_THREADS")
            .and_then(|file| std::fs::read_to_string(file).ok())
            .is_some_and(|names| names.lines().any(|line| line.trim() == name))
    }
    #[cfg(not(feature = "test-fixtures"))]
    {
        let _ = name;
        false
    }
}

/// Test builds only: whether `SW_TEST_TRACE_CONTROL` asks for one log line per control operation, so a test can count
/// the database work a socket or request causes.
fn trace_control(kind: &str) {
    #[cfg(feature = "test-fixtures")]
    {
        static ON: std::sync::LazyLock<bool> =
            std::sync::LazyLock::new(|| std::env::var_os("SW_TEST_TRACE_CONTROL").is_some());
        if *ON {
            eprintln!("control operation: {kind}");
        }
    }
    let _ = kind;
}
