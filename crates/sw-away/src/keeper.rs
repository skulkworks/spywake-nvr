//! Keeps one connection to the server up, for as long as the tunnel is open.
//!
//! A connection from which nothing has come for 3 seconds gets another one beside it. Whichever is there first goes on:
//! usually iroh finds another path for the old one, and then nothing that plays notices. If the new one is first, the old
//! one is closed, so whatever still used it learns that at once and connects again.
use crate::{Setup, proxy};
use std::{future::Future, net::TcpListener, sync::Arc, time::Duration};
use sw_tunnel::{Closed, Fault, Key, Link, RelayState, Tunnel};
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
    time::{Instant, sleep, timeout},
};

/// Nothing heard for this long: open another connection beside this one.
pub(crate) const SILENT: Duration = Duration::from_secs(3);
/// How often a connection is asked whether anything came.
const LISTEN: Duration = Duration::from_millis(250);
/// One attempt to connect.
const PATIENCE: Duration = Duration::from_secs(10);
/// The first one. Its handshake can get lost before the relay has either end, and another is there sooner than its repeats.
/// It doesn't wait for `RelayState::Connected`: iroh says that only once it has measured the network, up to 2 s after the
/// first connection could have been there.
const FIRST: Duration = Duration::from_secs(4);
/// The waits between attempts. The last one repeats.
const WAITS: [Duration; 5] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
const GOODBYE: Duration = Duration::from_millis(300);

/// `AwayPhase` in the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    /// Not connected, and trying.
    Connecting = 0,
    /// The server is there.
    Connected = 1,
    /// The server doesn't know this device's key.
    UnknownKey = 2,
    /// Watching from away was turned off.
    Off = 3,
    /// The relay turned the pass away.
    PassRefused = 4,
    /// It couldn't start on this device.
    Failed = 5,
}

/// `AwayState` in the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct State {
    /// Where it has got to.
    pub phase: Phase,
    /// Whether what this device sends goes through the relay.
    pub relayed: bool,
}

impl State {
    pub(crate) fn of(phase: Phase) -> Self {
        Self {
            phase,
            relayed: true,
        }
    }
}

/// What a new connection of the app's finds.
#[derive(Clone)]
pub(crate) enum Way {
    /// Not there, or silent since the network changed. It may come.
    Waiting,
    Open(Link),
    /// It won't come.
    Closed,
}

pub(crate) async fn run(
    setup: Setup,
    listener: TcpListener,
    moves: mpsc::UnboundedReceiver<()>,
    mut closed: watch::Receiver<()>,
    tell: impl Fn(State) + Send + 'static,
) {
    let (way, ways) = watch::channel(Way::Waiting);
    let tunnel = Tunnel::open(sw_tunnel::Setup {
        secret: &setup.secret,
        relays: &setup.relays,
        pass: &setup.pass,
        trust: setup.trust,
        relay_only: setup.relay_only,
    });
    let mut tunnel = std::pin::pin!(tunnel);
    let tunnel = tokio::select! {
        opened = &mut tunnel => match opened {
            Ok(tunnel) => Arc::new(tunnel),
            Err(_) => return tell(State::of(Phase::Failed)),
        },
        _ = closed.changed() => return,
    };
    let mut keeper = Keeper {
        tunnel: tunnel.clone(),
        server: setup.server,
        way,
        tell,
        told: None,
        moves,
    };
    tokio::select! {
        () = proxy::serve(listener, setup.user, setup.password, ways) => {}
        () = keeper.keep() => {}
        // The sender is gone: the app closed the tunnel.
        _ = closed.changed() => {}
    }
    tunnel.close(GOODBYE).await;
}

struct Keeper<T> {
    tunnel: Arc<Tunnel>,
    server: Key,
    way: watch::Sender<Way>,
    tell: T,
    told: Option<State>,
    moves: mpsc::UnboundedReceiver<()>,
}

/// How a connection ended.
enum End {
    /// The server closed it with this number, or it broke.
    Closed(Option<u64>),
    /// Another took its place.
    Replaced(Link),
}

impl<T: Fn(State)> Keeper<T> {
    fn say(&mut self, state: State) {
        if self.told != Some(state) {
            self.told = Some(state);
            (self.tell)(state);
        }
    }

    async fn keep(&mut self) {
        let (relay, mut relay_state) = watch::channel(RelayState::Connecting);
        let watched = self.tunnel.clone();
        let mut watching = JoinSet::new();
        watching.spawn(async move { watched.watch_relay(|s| drop(relay.send_replace(s))).await });
        let mut next = None;
        loop {
            let link = match next.take() {
                Some(link) => link,
                None => self.connect(&mut relay_state).await,
            };
            match self.hold(link).await {
                End::Replaced(link) => next = Some(link),
                End::Closed(code) => {
                    let over = [
                        (Closed::Unknown, Phase::UnknownKey),
                        (Closed::Off, Phase::Off),
                    ];
                    let over = over.iter().find(|(why, _)| code == Some(*why as u64));
                    if let Some((_, phase)) = over {
                        self.way.send_replace(Way::Closed);
                        self.say(State::of(*phase));
                        // The proxy goes on saying so until the app closes it.
                        return std::future::pending().await;
                    }
                    self.way.send_replace(Way::Waiting);
                }
            }
        }
    }

    /// Try until the server is there.
    async fn connect(&mut self, relay: &mut watch::Receiver<RelayState>) -> Link {
        let tunnel = self.tunnel.clone();
        let server = self.server;
        let mut trying = std::pin::pin!(async {
            let mut patience = FIRST;
            for wait in WAITS.into_iter().chain(std::iter::repeat(WAITS[4])) {
                if let Ok(link) = attempt(patience, tunnel.connect(&server)).await {
                    return link;
                }
                patience = PATIENCE;
                sleep(wait).await;
            }
            unreachable!("the waits never end")
        });
        loop {
            // A refused pass ends the wait of whoever asks now. iroh goes on asking the relay.
            let refused = matches!(*relay.borrow_and_update(), RelayState::Refused(_));
            self.way.send_if_modified(|way| match (refused, &*way) {
                (true, Way::Waiting) => {
                    *way = Way::Closed;
                    true
                }
                (false, Way::Closed) => {
                    *way = Way::Waiting;
                    true
                }
                _ => false,
            });
            self.say(State::of(if refused {
                Phase::PassRefused
            } else {
                Phase::Connecting
            }));
            tokio::select! {
                link = &mut trying => return link,
                Ok(()) = relay.changed() => {}
                Some(()) = self.moves.recv() => self.tunnel.network_changed().await,
            }
        }
    }

    /// Use a connection until it ends.
    async fn hold(&mut self, link: Link) -> End {
        self.way.send_replace(Way::Open(link.clone()));
        let mut relayed = link.relayed();
        let mut silence = Silence::new(link.heard(), Instant::now());
        let mut beside: JoinSet<Result<Link, Fault>> = JoinSet::new();
        // The app marks its pictures as the last ones while this is so.
        let mut lost = false;
        loop {
            let now = *relayed.borrow_and_update();
            self.say(State {
                phase: if lost {
                    Phase::Connecting
                } else {
                    Phase::Connected
                },
                relayed: now,
            });
            tokio::select! {
                code = link.closed() => return End::Closed(code),
                Ok(()) = relayed.changed() => {}
                Some(()) = self.moves.recv() => {
                    // Whoever connects now waits until this one is known to have come along, or another is there.
                    self.way.send_replace(Way::Waiting);
                    self.tunnel.network_changed().await;
                    silence.doubt(link.heard());
                }
                Some(other) = beside.join_next() => {
                    if let Ok(Ok(other)) = other {
                        link.close(Closed::Restarting);
                        return End::Replaced(other);
                    }
                }
                () = sleep(LISTEN) => match silence.check(link.heard(), Instant::now()) {
                    Heard::Alive { again } => {
                        lost = false;
                        beside.abort_all();
                        if again { self.way.send_replace(Way::Open(link.clone())); }
                    }
                    Heard::Quiet => {}
                    Heard::Silent => {
                        lost = true;
                        if beside.is_empty() {
                            self.way.send_replace(Way::Waiting);
                            silence.doubt(link.heard());
                            let (tunnel, server) = (self.tunnel.clone(), self.server);
                            beside.spawn(async move { attempt(PATIENCE, tunnel.connect(&server)).await });
                        }
                    }
                },
            }
        }
    }
}

async fn attempt(
    patience: Duration,
    connect: impl Future<Output = Result<Link, Fault>>,
) -> Result<Link, Fault> {
    timeout(patience, connect)
        .await
        .unwrap_or(Err(Fault::Connect))
}

/// When a connection was last heard.
#[derive(Debug)]
pub(crate) struct Silence {
    heard: u64,
    since: Instant,
    doubted: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Heard {
    /// Something came. `again` when it was in doubt before.
    Alive { again: bool },
    /// Nothing just now.
    Quiet,
    /// Nothing for too long.
    Silent,
}

impl Silence {
    pub(crate) fn new(heard: u64, now: Instant) -> Self {
        Self {
            heard,
            since: now,
            doubted: false,
        }
    }

    /// What came before this says nothing about now.
    pub(crate) fn doubt(&mut self, heard: u64) {
        (self.heard, self.doubted) = (heard, true);
    }

    pub(crate) fn check(&mut self, heard: u64, now: Instant) -> Heard {
        if heard > self.heard {
            let again = std::mem::take(&mut self.doubted);
            (self.heard, self.since) = (heard, now);
            Heard::Alive { again }
        } else if now - self.since >= SILENT {
            Heard::Silent
        } else {
            Heard::Quiet
        }
    }
}
