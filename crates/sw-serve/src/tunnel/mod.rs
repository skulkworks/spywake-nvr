//! Watching from away in the apps, with no open port.
//!
//! While the switch is on, this server has an end of the tunnel (`sw-tunnel`) at our relay. Devices whose key is known
//! connect to it, and each stream they open goes to the HTTPS listener as if it were a TCP connection.
//!
//! Off means off: no endpoint, no socket, and nothing sent to the relay. The names service hears once more, that the
//! passes can stop, and is asked whether we run a relay at all when an administrator opens the settings. Nothing here is waited for by the listener, the recorder, a start or a stop.
//!
//! **What is logged:** that something failed, never an address, a key or a device.
mod live;
mod probe;
#[cfg(test)]
pub(crate) mod tests;

use crate::{
    Shared,
    plus::Plus,
    remote::{Fault, Passes, Remote, now, private_load, private_save},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use live::Live;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use sw_api::{
    Id, PeerAccess, PeerConnection, PeerDevice, PeerKey, PeerProblem, PeerState, Version,
};
use sw_control::{
    Condition, Error,
    tunnel_keys::{DeviceKeys, Key},
};
use sw_tunnel::{Closed, Link, RelayState};
use tokio::{
    sync::{mpsc, watch},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

/// How long the relay may take to answer before the page says it can't be reached.
const SETTLE: Duration = Duration::from_secs(15);
/// Connections one device may have. An app opens a second one beside a silent one; the oldest makes room.
const LINKS_PER_KEY: usize = 4;
/// Streams waiting for the listener. It takes them at once.
const WAITING: usize = 64;
/// The relay's word for it.
const TAKEN_OVER: &str = "another server has taken over";
const DAY: i64 = 86_400;
const HOUR: i64 = 3600;
const FIRST_RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(3600);
/// Between two requests for passes, when several devices send their keys at once.
const SPACING: Duration = Duration::from_secs(5);
/// How long the answer to "do we run a relay at all" counts, how soon a missing one is asked for again, and how long
/// the settings page waits for it.
const OFFER_KEPT: Duration = Duration::from_secs(3600);
const OFFER_RETRY: Duration = Duration::from_secs(60);
const OFFER_PATIENCE: Duration = Duration::from_secs(3);
/// How long a server that stops gives its devices to hear that it's gone.
const GOODBYE: Duration = Duration::from_millis(500);

/// `watching-from-away.json`, for the owner's eyes only.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    enabled: bool,
    version: u64,
    /// The server's private tunnel key. Kept while the switch is off, so devices go on working when it is on again.
    secret: Option<String>,
    /// The owner turned it on and the names service hasn't heard yet.
    start: bool,
    /// The owner turned it off and the names service hasn't heard yet.
    stop: bool,
    /// Another copy of this installation serves the devices now, so this one turned itself off.
    superseded: bool,
    held: Option<Held>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            version: 1,
            secret: None,
            start: false,
            stop: false,
            superseded: false,
            held: None,
        }
    }
}

/// The passes in hand, kept so that a restart needs nobody.
#[derive(Clone, Serialize, Deserialize)]
struct Held {
    /// The installation's number they were given to.
    id: String,
    /// The device keys they were asked for.
    keys: Vec<String>,
    passes: Passes,
}

struct State {
    settings: Settings,
    /// Who may connect: a device's key, or the one of a test under way.
    allowed: HashMap<Key, Option<Id>>,
    /// Whether `allowed` has been read since the switch was turned on or the server started.
    read: bool,
    links: Vec<(Link, Arc<()>)>,
    relay: RelayState,
    /// Since when the relay is being waited for.
    since: Instant,
    names_failed: bool,
    /// The names service gives this server no passes, because it has no Spywake+.
    needs_plus: bool,
    /// Whether we run a relay at all, when that was last asked, and whether there was an answer.
    offered: (bool, Option<(Instant, bool)>),
}

/// A stream a device opened, on its way to the listener.
pub(crate) struct Arrival {
    pub stream: sw_tunnel::Stream,
    pub key: Key,
    pub relayed: watch::Receiver<bool>,
    /// Held while the stream is in use.
    pub busy: Arc<()>,
}

pub(crate) struct Tunnel {
    path: PathBuf,
    state: Mutex<State>,
    /// The switch, the keys or the reset: the upkeep looks again.
    changed: watch::Sender<()>,
    /// The relay's state, for the upkeep. It interrupts nothing.
    relay_changed: tokio::sync::Notify,
    /// New passes, for a device that waits for its own.
    passes: watch::Sender<()>,
    send: mpsc::Sender<Arrival>,
    receive: tokio::sync::Mutex<mpsc::Receiver<Arrival>>,
    testing: tokio::sync::Mutex<()>,
    asking: tokio::sync::Mutex<()>,
    stop: CancellationToken,
    /// Whether an endpoint is open. A stop waits, briefly, until it has said goodbye.
    open: watch::Sender<bool>,
}

fn text(key: &Key) -> String {
    URL_SAFE_NO_PAD.encode(key)
}

/// A public key as an app sends it.
pub(crate) fn read_key(text: &str) -> Option<Key> {
    let key: Key = URL_SAFE_NO_PAD.decode(text).ok()?.try_into().ok()?;
    sw_tunnel::valid(&key).then_some(key)
}

pub(crate) fn off() -> Error {
    Error::Detail {
        code: "peer_off",
        message: "Watching from away is off on this server.".into(),
        field: None,
    }
}

impl Settings {
    fn secret(&self) -> Option<[u8; 32]> {
        URL_SAFE_NO_PAD
            .decode(self.secret.as_deref()?)
            .ok()?
            .try_into()
            .ok()
    }

    /// The passes in hand, unless they ran out.
    fn current(&self) -> Option<&Held> {
        self.held.as_ref().filter(|h| h.passes.expires_at > now())
    }
}

impl Tunnel {
    pub fn load(data: &Path) -> Self {
        let path = data.join("watching-from-away.json");
        let settings = match private_load::<Settings>(&path) {
            Ok(settings) if Version::try_from(settings.version).is_ok() => settings,
            Err(Fault::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            _ => {
                eprintln!(
                    "watching from away is off: its settings could not be read. Turning it on makes new ones."
                );
                Settings::default()
            }
        };
        let (send, receive) = mpsc::channel(WAITING);
        Self {
            path,
            state: Mutex::new(State {
                settings,
                allowed: HashMap::new(),
                read: false,
                links: Vec::new(),
                relay: RelayState::Connecting,
                since: Instant::now(),
                names_failed: false,
                needs_plus: false,
                offered: (false, None),
            }),
            changed: watch::Sender::new(()),
            relay_changed: tokio::sync::Notify::new(),
            passes: watch::Sender::new(()),
            send,
            receive: tokio::sync::Mutex::new(receive),
            testing: tokio::sync::Mutex::default(),
            asking: tokio::sync::Mutex::default(),
            stop: CancellationToken::new(),
            open: watch::Sender::new(false),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn enabled(&self) -> bool {
        self.state().settings.enabled
    }

    fn save(&self, state: &mut State, settings: Settings) -> Result<(), Fault> {
        private_save(&self.path, &settings)?;
        state.settings = settings;
        Ok(())
    }

    /// A change by the owner, which moves the version on.
    fn change(
        &self,
        condition: Condition,
        edit: impl FnOnce(&mut Settings) -> bool,
    ) -> sw_control::Result<()> {
        let mut state = self.state();
        let mut settings = state.settings.clone();
        match condition {
            Condition::Match(version) if version == settings.version => {}
            Condition::Create => return Err(Error::Rule("malformed")),
            _ => return Err(Error::Stale(Some(settings.version))),
        }
        if !edit(&mut settings) {
            return Ok(());
        }
        settings.version += 1;
        Version::try_from(settings.version).map_err(|_| Error::Unavailable)?;
        self.save(&mut state, settings)
            .map_err(|_| Error::Unavailable)?;
        state.since = Instant::now();
        state.relay = RelayState::Connecting;
        state.names_failed = false;
        state.needs_plus = false;
        state.read = false;
        drop(state);
        self.changed.send_replace(());
        Ok(())
    }

    /// The switch. Turning it off cuts every connection before this returns.
    pub fn configure(&self, enabled: bool, condition: Condition) -> sw_control::Result<()> {
        self.change(condition, |settings| {
            if settings.enabled == enabled {
                return false;
            }
            settings.enabled = enabled;
            settings.start = enabled;
            settings.stop = !enabled;
            settings.superseded = false;
            settings.held = None;
            if enabled && settings.secret().is_none() {
                settings.secret = Some(text(&sw_tunnel::generate()));
            }
            true
        })?;
        if !enabled {
            self.allow(HashMap::new(), Closed::Off);
        }
        Ok(())
    }

    /// A new key for this server. Its devices have to come by a way they already know before they can use the tunnel
    /// again; their own keys are deleted by the caller.
    pub fn reset(&self, condition: Condition) -> sw_control::Result<()> {
        self.change(condition, |settings| {
            settings.secret = Some(text(&sw_tunnel::generate()));
            settings.held = None;
            true
        })?;
        self.allow(HashMap::new(), Closed::Unknown);
        Ok(())
    }

    /// Before the settings page is shown with the switch off: ask the names service whether we run a relay at all. This
    /// is the one thing it is asked while the switch is off, it says nothing about this server, and only an
    /// administrator who looks causes it.
    pub async fn look_for_offer(&self, remote: &Remote) {
        let _one = self.asking.lock().await;
        let due = {
            let state = self.state();
            !state.settings.enabled
                && state.offered.1.is_none_or(|(at, answered)| {
                    at.elapsed() >= if answered { OFFER_KEPT } else { OFFER_RETRY }
                })
        };
        if !due {
            return;
        }
        let answer = tokio::time::timeout(OFFER_PATIENCE, remote.relays_offered()).await;
        let mut state = self.state();
        // Without an answer the last one stands.
        if let Ok(Ok(offered)) = answer {
            state.offered = (offered, Some((Instant::now(), true)));
        } else {
            state.offered.1 = Some((Instant::now(), false));
        }
    }

    /// For the settings page.
    pub fn status(&self, devices: Vec<PeerDevice>) -> sw_control::Result<PeerAccess> {
        let state = self.state();
        let settings = &state.settings;
        let waiting = state.since.elapsed() < SETTLE;
        let (is, problem) = if !settings.enabled {
            let elsewhere = settings.superseded.then_some(PeerProblem::AnotherServer);
            (PeerState::Off, elsewhere)
        } else if settings.current().is_none() {
            match state.names_failed || !waiting {
                true if state.needs_plus => (PeerState::Unreachable, Some(PeerProblem::NeedsPlus)),
                true => (PeerState::Unreachable, Some(PeerProblem::NameService)),
                false => (PeerState::Starting, None),
            }
        } else {
            match &state.relay {
                RelayState::Connected => (PeerState::Ready, None),
                RelayState::Refused(_) => (PeerState::Unreachable, Some(PeerProblem::Pass)),
                RelayState::Connecting if waiting => (PeerState::Starting, None),
                _ => (PeerState::Unreachable, Some(PeerProblem::Relay)),
            }
        };
        Ok(PeerAccess {
            offered: settings.enabled || settings.superseded || state.offered.0,
            enabled: settings.enabled,
            version: settings.version.try_into()?,
            state: is,
            problem,
            devices,
        })
    }

    /// What the device holding `keys` needs to come from away. `None` while the switch is off.
    pub fn connection(&self, keys: DeviceKeys) -> Option<PeerConnection> {
        let state = self.state();
        let settings = Some(&state.settings).filter(|s| s.enabled)?;
        let held = settings.current().map(|held| &held.passes);
        let known = |key: Key| {
            let key = text(&key);
            let pass = held.and_then(|h| Some((h.devices.get(&key)?.clone(), h.expires_at)));
            PeerKey {
                key,
                pass_expires_us: pass
                    .as_ref()
                    .and_then(|(_, until)| until.checked_mul(1_000_000)?.try_into().ok()),
                pass: pass.map(|(pass, _)| pass),
            }
        };
        Some(PeerConnection {
            server_key: text(&sw_tunnel::public(&settings.secret()?)),
            relays: held.map_or_else(Vec::new, |h| h.relays.clone()),
            app: keys.app.map(known),
            notifications: keys.notifications.map(known),
        })
    }

    /// Whether this is the server's own key, which no device may send.
    pub fn is_own_key(&self, key: &Key) -> bool {
        let own = self.state().settings.secret();
        own.is_some_and(|secret| sw_tunnel::public(&secret) == *key)
    }

    /// Wait until these keys have their passes, or `patience` is over.
    pub async fn wait_for_passes(&self, keys: DeviceKeys, patience: Duration) {
        let mut passes = self.passes.subscribe();
        let ready = async {
            loop {
                let missing = self.connection(keys).is_some_and(|peer| {
                    [peer.app, peer.notifications]
                        .iter()
                        .flatten()
                        .any(|key| key.pass.is_none())
                });
                if !missing || passes.changed().await.is_err() {
                    return;
                }
            }
        };
        let _ = tokio::time::timeout(patience, ready).await;
    }

    /// The next stream from a device, for the listener.
    pub async fn arrival(&self) -> Arrival {
        match self.receive.lock().await.recv().await {
            Some(arrival) => arrival,
            // The sender lives as long as the tunnel.
            None => std::future::pending().await,
        }
    }

    /// Replace who may connect and cut everybody else, in one step.
    fn allow(&self, mut allowed: HashMap<Key, Option<Id>>, why: Closed) {
        let mut state = self.state();
        if !state.settings.enabled {
            allowed.clear();
        }
        state.links.retain(|(link, _)| {
            let stays = allowed.contains_key(link.key());
            if !stays {
                link.close(why);
            }
            stays
        });
        state.allowed = allowed;
    }

    /// Who may connect, read from the devices' sign-ins again at every change. A removed device is cut here.
    async fn keep_keys(&self, shared: &Shared) {
        let mut access = shared.recorder.access();
        let mut changed = self.changed.subscribe();
        loop {
            let mut again = None;
            if self.enabled() {
                access.borrow_and_update();
                match shared.read(|c| c.allowed_tunnel_keys()).await {
                    Ok(found) => {
                        again = crate::events::at_server_time(found.until);
                        let mut allowed: HashMap<_, _> = found
                            .keys
                            .into_iter()
                            .map(|(k, id)| (k, Some(id)))
                            .collect();
                        let news = {
                            let mut state = self.state();
                            allowed.extend(
                                state
                                    .allowed
                                    .iter()
                                    .filter(|(_, device)| device.is_none())
                                    .map(|(key, _)| (*key, None)),
                            );
                            !std::mem::replace(&mut state.read, true) || state.allowed != allowed
                        };
                        if news {
                            self.allow(allowed, Closed::Unknown);
                            // The passes follow. Our own signal is not news to us.
                            self.changed.send_replace(());
                            changed.borrow_and_update();
                        }
                    }
                    Err(_) => again = Some(Instant::now() + Duration::from_millis(250)),
                }
            }
            tokio::select! {
                _ = changed.changed() => {}
                gone = access.changed() => if gone.is_err() { return },
                () = tokio::time::sleep_until(again.unwrap_or_else(Instant::now)), if again.is_some() => {}
            }
        }
    }

    /// Runs with the listener, beside it.
    pub async fn run(self: Arc<Self>, shared: Arc<Shared>) {
        for (link, _) in std::mem::take(&mut self.state().links) {
            link.close(Closed::Restarting);
        }
        tokio::select! {
            () = self.keep_keys(&shared) => {}
            () = self.upkeep(&shared.remote, &shared.plus) => {}
        }
    }

    async fn upkeep(self: &Arc<Self>, remote: &Remote, plus: &Plus) {
        let mut changed = self.changed.subscribe();
        let mut name_changed = remote.settings_changed();
        let mut plus_changed = plus.changed();
        let mut round = Round::default();
        loop {
            // A change interrupts a request under way. Asking again is harmless.
            let pause = tokio::select! {
                pause = self.cycle(remote, plus, &mut round) => pause,
                _ = changed.changed() => continue,
                () = self.stop.cancelled() => break,
            };
            tokio::select! {
                _ = changed.changed() => {}
                _ = name_changed.changed() => {}
                // A key was entered or renewed: what was refused for want of one is tried again at once.
                _ = plus_changed.changed() => if self.plus_came(plus) { round.succeeded() },
                () = self.relay_changed.notified() => {}
                () = tokio::time::sleep(pause) => {}
                () = self.stop.cancelled() => break,
            }
        }
        if let Some(live) = round.live.take() {
            live.end(self, Closed::Restarting).goodbye(GOODBYE).await;
        }
        self.open.send_replace(false);
    }

    /// Whether passes were refused for want of Spywake+ and it is there now.
    pub(crate) fn plus_came(&self, plus: &Plus) -> bool {
        self.state().needs_plus && plus.ready()
    }

    /// The server is stopping: tell the devices, and don't wait long.
    pub async fn say_goodbye(&self) {
        self.stop.cancel();
        let mut open = self.open.subscribe();
        let _ = tokio::time::timeout(GOODBYE * 2, open.wait_for(|open| !*open)).await;
    }

    /// Bring everything in line with the switch. Returns how long nothing more is due.
    async fn cycle(self: &Arc<Self>, remote: &Remote, plus: &Plus, round: &mut Round) -> Duration {
        let settings = self.state().settings.clone();
        if settings.version != round.version {
            // The owner did something: whatever was being waited for no longer counts.
            round.version = settings.version;
            round.succeeded();
            round.asked = None;
        }
        if !settings.enabled {
            if let Some(live) = round.live.take() {
                live.end(self, Closed::Off).in_the_background();
                self.open.send_replace(false);
            }
            if settings.stop && round.due() {
                self.tell_stopped(remote, &settings, round).await;
            }
            return round.pause();
        }
        if matches!(&self.state().relay, RelayState::Refused(why) if why == TAKEN_OVER) {
            eprintln!("watching from away is off: another server of this home has taken over");
            self.turned_off_elsewhere();
            return Duration::ZERO;
        }
        // Only the owner's turning it on makes a new home of a server whose name went to another computer.
        if !settings.start && remote.tunnel_moved_away() {
            eprintln!("watching from away is off: this server's name was moved to another one");
            self.turned_off_elsewhere();
            return Duration::ZERO;
        }
        self.keep_open(&settings, round).await;
        if !self.state().read {
            // Which devices to ask for isn't known yet. It will be in a moment, with a signal.
            return round.pause();
        }
        if self.needs_passes(&settings, remote, round) && round.due() {
            round.asked = Some(Instant::now());
            match self.fetch(remote, &settings).await {
                Ok(()) => {
                    round.succeeded();
                    round.renew = false;
                    let settings = self.state().settings.clone();
                    self.keep_open(&settings, round).await;
                }
                Err(fault) => {
                    // Said once, not at every attempt.
                    let needs_plus = matches!(fault, Fault::NeedsPlus);
                    let first = {
                        let mut state = self.state();
                        state.needs_plus = needs_plus;
                        !std::mem::replace(&mut state.names_failed, true)
                    };
                    if needs_plus {
                        plus.refused();
                    }
                    if first && !matches!(fault, Fault::Changed) {
                        eprintln!("watching from away, relay passes: {fault}");
                    }
                    round.failed(&fault);
                }
            }
        }
        round.pause()
    }

    fn needs_passes(&self, settings: &Settings, remote: &Remote, round: &mut Round) -> bool {
        // The relay says so when a pass ran out or was signed with a key that has been taken out.
        let refused = matches!(&self.state().relay, RelayState::Refused(why)
            if why == "pass expired" || why == "pass not valid");
        let ask_again = refused
            && round
                .refused
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(HOUR as u64));
        if ask_again {
            round.refused = Some(Instant::now());
            round.renew = true;
        }
        round.renew
            || settings.start
            || settings.current().is_none_or(|held| {
                held.passes.renew_at <= now()
                    || held.keys != self.device_keys()
                    || remote.tunnel_id().is_some_and(|id| id != held.id)
            })
    }

    fn device_keys(&self) -> Vec<String> {
        let state = self.state();
        let devices = state.allowed.iter().filter(|(_, device)| device.is_some());
        let mut keys: Vec<_> = devices.map(|(key, _)| text(key)).collect();
        keys.sort();
        keys
    }

    async fn fetch(&self, remote: &Remote, settings: &Settings) -> Result<(), Fault> {
        let secret = settings.secret().ok_or(Fault::State)?;
        let keys = self.device_keys();
        let (names, id) = remote.tunnel_registration().await?;
        // Another installation number means another home at the relay, which was never stopped or started.
        let start = settings.start || settings.held.as_ref().is_some_and(|held| held.id != id);
        let answer = names
            .passes(&id, &text(&sw_tunnel::public(&secret)), &keys, start)
            .await;
        match answer {
            Ok(passes) => {
                let mut state = self.state();
                if state.settings.version != settings.version {
                    return Err(Fault::Changed);
                }
                let mut next = state.settings.clone();
                next.start = false;
                next.held = Some(Held { id, keys, passes });
                state.names_failed = false;
                state.needs_plus = false;
                // Good until the next restart even if the disk is full.
                state.settings = next.clone();
                let saved = self.save(&mut state, next);
                drop(state);
                self.passes.send_replace(());
                saved
            }
            Err(Fault::Moved) => {
                if remote.tunnel_number_gone().await? {
                    self.turned_off_elsewhere();
                }
                Err(Fault::Moved)
            }
            Err(Fault::Stopped) => {
                self.turned_off_elsewhere();
                Err(Fault::Stopped)
            }
            Err(fault) => Err(fault),
        }
    }

    /// The names service or the relay says that a copy of this installation lives on elsewhere. The passes are that one's
    /// now, so they aren't stopped.
    fn turned_off_elsewhere(&self) {
        let version = self.state().settings.version;
        if self.configure(false, Condition::Match(version)).is_ok() {
            let mut state = self.state();
            let mut settings = state.settings.clone();
            settings.stop = false;
            settings.superseded = true;
            let _ = self.save(&mut state, settings);
        }
    }

    async fn tell_stopped(&self, remote: &Remote, settings: &Settings, round: &mut Round) {
        let told = match remote.tunnel_id() {
            // Never registered, so there is nothing to stop.
            None => Ok(()),
            Some(_) => match remote.tunnel_registration().await {
                Ok((names, id)) => names.stop_passes(&id).await,
                Err(fault) => Err(fault),
            },
        };
        match told {
            Ok(()) | Err(Fault::Moved) => {
                round.succeeded();
                let mut state = self.state();
                if state.settings.version == settings.version {
                    let mut settings = settings.clone();
                    settings.stop = false;
                    let _ = self.save(&mut state, settings);
                }
            }
            Err(fault) => round.failed(&fault),
        }
    }

    /// Open the endpoint once there is a pass, and open it anew when the pass it runs with is old.
    ///
    /// iroh keeps the pass an endpoint was given, whatever it is told later, so a renewed one needs a new endpoint. That
    /// cuts everybody off for about a second. There are seven days to do it while nobody is connected; see `Live::quiet`.
    async fn keep_open(self: &Arc<Self>, settings: &Settings, round: &mut Round) {
        let (Some(held), Some(secret)) = (settings.current(), settings.secret()) else {
            if let Some(live) = round.live.take() {
                live.end(self, Closed::Restarting).in_the_background();
                self.open.send_replace(false);
            }
            return;
        };
        if let Some(live) = &round.live {
            let other_key = live.secret != secret;
            let state = self.state();
            let old = live.outdated(held, &state) && live.quiet(&state);
            drop(state);
            if !other_key && !old {
                return;
            }
        }
        if let Some(live) = round.live.take() {
            live.end(self, Closed::Restarting).goodbye(GOODBYE).await;
        }
        match Live::open(self, secret, held).await {
            Ok(live) => {
                round.live = Some(live);
                self.open.send_replace(true);
            }
            Err(fault) => {
                let before = std::mem::replace(&mut self.state().relay, RelayState::Unreachable);
                if before != RelayState::Unreachable {
                    eprintln!("watching from away: {fault}");
                }
            }
        }
    }

    /// Take a device's new connection in, unless its key went away meanwhile.
    fn admit(&self, link: &Link) -> Option<Arc<()>> {
        let mut state = self.state();
        if !state.allowed.contains_key(link.key()) {
            link.close(Closed::Unknown);
            return None;
        }
        let mine = |(other, _): &&(Link, Arc<()>)| other.key() == link.key();
        if state.links.iter().filter(mine).count() >= LINKS_PER_KEY
            && let Some(oldest) = state.links.iter().position(|other| mine(&other))
        {
            state.links.remove(oldest).0.close(Closed::TooMany);
        }
        let busy = Arc::new(());
        state.links.push((link.clone(), busy.clone()));
        Some(busy)
    }

    fn forget(&self, link: &Link) {
        self.state().links.retain(|(l, _)| l.id() != link.id());
    }
}

/// What the upkeep remembers between its rounds.
#[derive(Default)]
struct Round {
    live: Option<Live>,
    /// The settings' version this round goes by.
    version: u64,
    next: Option<Instant>,
    delay: Option<Duration>,
    asked: Option<Instant>,
    /// When passes were last asked for because the relay refused one.
    refused: Option<Instant>,
    renew: bool,
}

impl Round {
    fn due(&self) -> bool {
        let now = Instant::now();
        self.next.is_none_or(|next| now >= next)
            && self.asked.is_none_or(|asked| now >= asked + SPACING)
    }

    fn succeeded(&mut self) {
        self.next = None;
        self.delay = None;
    }

    fn failed(&mut self, fault: &Fault) {
        let delay = self
            .delay
            .map_or(FIRST_RETRY, |delay| (delay * 2).min(MAX_RETRY));
        self.delay = Some(delay);
        let delay = match fault {
            Fault::RateLimited(seconds) => Duration::from_secs((*seconds).clamp(1, HOUR as u64)),
            _ => delay,
        };
        self.next = Some(Instant::now() + delay);
    }

    /// Until something is due: a retry, a second request, or the next look at the clock and at who is connected.
    fn pause(&self) -> Duration {
        let now = Instant::now();
        [self.next, self.asked.map(|asked| asked + SPACING)]
            .into_iter()
            .flatten()
            .map(|at| at.saturating_duration_since(now))
            .filter(|wait| !wait.is_zero())
            .fold(Duration::from_secs(30), Duration::min)
    }
}
