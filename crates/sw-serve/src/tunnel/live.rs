//! The open endpoint and the tasks that serve it.
use super::{Arrival, DAY, HOUR, Held, State, Tunnel};
use crate::remote::{Passes, now};
use std::{sync::Arc, time::Duration};
use sw_api::PeerRelay;
use sw_tunnel::{Closed, Fault, Link, Relay, Setup, Trust};
use tokio::{sync::mpsc, task::JoinSet};

pub(super) struct Live {
    endpoint: Arc<sw_tunnel::Tunnel>,
    _tasks: JoinSet<()>,
    pub secret: [u8; 32],
    /// The installation's number its pass is for: which home it is at the relay.
    id: String,
    pass: String,
    expires_at: i64,
    relays: Vec<PeerRelay>,
}

/// Who vouches for the relays. Test builds can name a certificate of their own.
pub(super) fn trust(tunnel: &Tunnel) -> Trust {
    #[cfg(any(test, feature = "test-fixtures"))]
    if let Ok(der) = std::fs::read(tunnel.path.with_file_name("fixture-relay-root.der")) {
        return Trust::Only(der);
    }
    let _ = tunnel;
    Trust::Authorities
}

pub(super) fn relays(passes: &Passes) -> Vec<Relay> {
    let listed = passes.relays.iter();
    listed
        .map(|relay| Relay {
            url: relay.url.clone(),
            discovery_port: relay.discovery_port,
        })
        .collect()
}

impl Live {
    pub async fn open(tunnel: &Arc<Tunnel>, secret: [u8; 32], held: &Held) -> Result<Self, Fault> {
        let passes = &held.passes;
        let endpoint = Arc::new(
            sw_tunnel::Tunnel::open(Setup {
                secret: &secret,
                relays: &relays(passes),
                pass: &passes.server,
                trust: trust(tunnel),
                relay_only: false,
            })
            .await?,
        );
        let mut tasks = JoinSet::new();
        let (watched, home) = (endpoint.clone(), tunnel.clone());
        tasks.spawn(async move {
            let note = |relay| {
                home.state().relay = relay;
                home.relay_changed.notify_one();
            };
            watched.watch_relay(note).await;
        });
        let (tell, mut links) = mpsc::channel(16);
        let (serving, home) = (endpoint.clone(), tunnel.clone());
        tasks.spawn(async move {
            let known = move |key: &_| home.state().allowed.contains_key(key);
            serving.serve(known, tell).await;
        });
        let home = tunnel.clone();
        tasks.spawn(async move {
            let mut devices = JoinSet::new();
            loop {
                tokio::select! {
                    link = links.recv() => match link {
                        Some(link) => { devices.spawn(serve(home.clone(), link)); }
                        None => return,
                    },
                    Some(_) = devices.join_next() => {}
                }
            }
        });
        Ok(Self {
            endpoint,
            _tasks: tasks,
            secret,
            id: held.id.clone(),
            pass: passes.server.clone(),
            expires_at: passes.expires_at,
            relays: passes.relays.clone(),
        })
    }

    /// Whether these passes should replace the one in use. A request for one more device brings a new pass for the
    /// server too, which isn't worth a new endpoint. One for another home is, and any when the relay refused the old.
    pub fn outdated(&self, held: &Held, state: &State) -> bool {
        let passes = &held.passes;
        self.pass != passes.server
            && (matches!(state.relay, sw_tunnel::RelayState::Refused(_))
                || self.id != held.id
                || passes.expires_at - self.expires_at >= DAY
                || self.expires_at - now() < DAY
                || self.relays != passes.relays)
    }

    /// Whether opening a new endpoint now would disturb nobody. The nearer the end of the pass, the less it takes: from
    /// a day before, no stream in use; in the last hour, and after it, nothing.
    pub fn quiet(&self, state: &State) -> bool {
        let left = self.expires_at - now();
        let idle = |(_, busy): &(_, Arc<()>)| Arc::strong_count(busy) <= 2;
        state.links.is_empty()
            || left < DAY && state.links.iter().all(idle)
            || left < HOUR
            || matches!(state.relay, sw_tunnel::RelayState::Refused(_))
    }

    /// Cut every connection, telling the devices why.
    pub fn end(self, tunnel: &Tunnel, why: Closed) -> Ending {
        for (link, _) in std::mem::take(&mut tunnel.state().links) {
            link.close(why);
        }
        Ending(self.endpoint)
    }
}

/// An endpoint whose connections are cut and which has yet to leave the relay.
pub(super) struct Ending(Arc<sw_tunnel::Tunnel>);

impl Ending {
    pub async fn goodbye(self, patience: Duration) {
        self.0.close(patience).await;
    }

    pub fn in_the_background(self) {
        tokio::spawn(self.goodbye(Duration::from_secs(3)));
    }
}

/// Pass a device's streams on until its connection ends.
async fn serve(tunnel: Arc<Tunnel>, link: Link) {
    let Some(busy) = tunnel.admit(&link) else {
        return;
    };
    while let Some(stream) = link.accept().await {
        let arrival = Arrival {
            stream,
            key: *link.key(),
            relayed: link.relayed(),
            busy: busy.clone(),
        };
        if tunnel.send.send(arrival).await.is_err() {
            break;
        }
    }
    tunnel.forget(&link);
}
