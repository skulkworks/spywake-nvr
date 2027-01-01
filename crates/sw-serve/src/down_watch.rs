//! An email when this server is down.
//!
//! A server that is off can't write emails, so the names service does: this server tells it every 5 minutes that it is there,
//! and says goodbye before it stops. Whom it writes to, and that they want it, the service keeps; this server has the same
//! addresses in `down-watch.json`, for the owner's eyes only. They are never logged.
//!
//! Nothing waits for any of this, and recording never looks here.
#[cfg(test)]
mod tests;

use crate::{
    Shared,
    remote::{
        About, Fault, Names, Remote, Retry, Watched, WatchedAddress, now, private_load,
        private_save, watch_offered,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use sw_api::{
    DownWatch, DownWatchAddress, DownWatchProblem, DownWatchState, PutDownWatch, Version,
};
use sw_control::{Condition, Error};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Between two signs of life, in seconds, and up to how much more, so that the servers don't all come at once. After 15 quiet
/// minutes the service writes.
const EVERY: i64 = 285;
const SPREAD: u32 = 31;
/// After a failed one, a few times, so that one lost request isn't a third of the time there is.
const SOON: i64 = 60;
const QUICK: u32 = 3;
/// While this server has no Spywake+. A new key makes it ask at once.
const NEEDS_PLUS: i64 = 3600;
/// How often the clock is looked at. A computer that slept notices within this time.
const LOOK: Duration = Duration::from_secs(60);
/// How long the answer to "are there such emails" counts, and how soon a missing one is asked for again.
const OFFER_KEPT: Duration = Duration::from_secs(3600);
const OFFER_RETRY: Duration = Duration::from_secs(60);
/// How old the state of the addresses on the page may be, and how long a request waits for our service.
const FRESH: Duration = Duration::from_secs(8);
const PATIENCE: Duration = Duration::from_secs(3);
/// The goodbye must not hold up the end.
const GOODBYE: Duration = Duration::from_millis(1000);

const MAX_ADDRESSES: usize = 3;
const MAX_NAME: usize = 48;

/// `down-watch.json`. It has addresses in it, so it has no `Debug`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    version: u64,
    enabled: bool,
    addresses: Vec<String>,
    /// The number this server had at the names service when it was last switched on or looked for there.
    number: Option<String>,
    /// What the service was last told about this server.
    name: String,
    zone: String,
    /// The service no longer had it, and nobody here switched it off.
    gone: bool,
    offered: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            enabled: false,
            addresses: Vec::new(),
            number: None,
            name: String::new(),
            zone: String::new(),
            gone: false,
            offered: false,
        }
    }
}

struct State {
    settings: Settings,
    /// What the service last said of the addresses, and when.
    known: Option<(Instant, Vec<WatchedAddress>)>,
    /// When it was last asked whether there are such emails, and whether there was an answer.
    looked: Option<(Instant, bool)>,
    failed: bool,
    needs_plus: bool,
    /// When the next sign of life is due, by the clock in seconds. 0 is at once.
    next: i64,
    /// Failures in a row.
    failures: u32,
}

pub(crate) struct DownWatcher {
    path: PathBuf,
    state: Mutex<State>,
    /// Held while the service is asked, so that answers are taken in as they were asked for.
    asking: tokio::sync::Mutex<()>,
    wake: tokio::sync::Notify,
    stop: CancellationToken,
}

fn problem(code: &'static str, message: &str, field: Option<&str>) -> Error {
    Error::Detail {
        code,
        message: message.to_owned(),
        field: field.map(str::to_owned),
    }
}

/// Without what can't be seen in a name, such as a line break or a mark that turns the writing round. The service refuses a
/// name with one of them.
fn plain_name(name: &str) -> String {
    let unseen = |c: char| {
        c.is_control()
            || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    let seen: String = name.chars().filter(|c| !unseen(*c)).collect();
    let cut: String = seen.trim().chars().take(MAX_NAME).collect();
    match cut.trim_end() {
        "" => "Your Spywake server".to_owned(),
        name => name.to_owned(),
    }
}

/// What the emails say of this server now.
pub(crate) fn about(shared: &Shared) -> About {
    let computer = shared
        .computer_name
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let name = match url::Url::parse(&shared.origin) {
        Ok(origin) => crate::server_name(computer, &origin),
        Err(_) => computer,
    };
    let zone = shared
        .timezone
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    About {
        name: plain_name(&name.unwrap_or_default()),
        zone,
    }
}

/// An address as the service stores it: the part after the @ in small letters.
fn plain_address(text: &str) -> Option<String> {
    let text = text.trim();
    let (local, domain) = text.rsplit_once('@')?;
    let atom = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+/=?^_`{|}~-".contains(c);
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    let last = domain.rsplit('.').next()?;
    let good = text.len() <= 254
        && local.len() <= 64
        && local
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(atom))
        && domain.contains('.')
        && domain.split('.').all(label)
        && last.len() >= 2
        && last.starts_with(|c: char| c.is_ascii_alphabetic());
    good.then(|| format!("{local}@{}", domain.to_ascii_lowercase()))
}

/// What a round with the service came to.
enum Heard {
    /// It knows that this server is there, or has no business with it.
    Fine,
    /// It has nothing to watch, and could.
    Gone,
}

impl DownWatcher {
    pub fn load(data: &Path) -> Self {
        let path = data.join("down-watch.json");
        let settings = match private_load::<Settings>(&path) {
            Ok(settings) if Version::try_from(settings.version).is_ok() => settings,
            Err(Fault::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            _ => {
                eprintln!(
                    "Email when this server is down: the saved setting could not be read. Switch it on again."
                );
                Settings::default()
            }
        };
        Self {
            path,
            state: Mutex::new(State {
                settings,
                known: None,
                looked: None,
                failed: false,
                needs_plus: false,
                next: 0,
                failures: 0,
            }),
            asking: tokio::sync::Mutex::default(),
            wake: tokio::sync::Notify::new(),
            stop: CancellationToken::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, state: &mut State, settings: Settings) -> Result<(), Fault> {
        private_save(&self.path, &settings)?;
        state.settings = settings;
        Ok(())
    }

    /// Something learned from the service, which is good until the next restart even if the disk is full.
    fn learn(&self, state: &mut State, settings: Settings) {
        state.settings = settings.clone();
        if let Err(fault) = self.save(state, settings) {
            eprintln!("Email when this server is down: {fault}");
        }
    }

    fn took(&self, state: &mut State, watched: Watched) {
        state.known = Some((Instant::now(), watched.addresses));
        (state.failed, state.needs_plus, state.failures) = (false, false, 0);
        state.next = now() + pause();
    }

    /// For the settings page.
    pub fn status(&self) -> sw_control::Result<DownWatch> {
        let state = self.state();
        let settings = &state.settings;
        let known = state.known.as_ref().filter(|_| settings.enabled);
        let addresses = match known {
            Some((_, known)) => known
                .iter()
                .map(|known| DownWatchAddress {
                    address: known.address.clone(),
                    state: Some(match known {
                        known if known.confirmed => DownWatchState::Confirmed,
                        known if known.waiting => DownWatchState::Waiting,
                        _ => DownWatchState::NotSent,
                    }),
                })
                .collect(),
            None => settings
                .addresses
                .iter()
                .map(|address| DownWatchAddress {
                    address: address.clone(),
                    state: None,
                })
                .collect(),
        };
        let problem = match () {
            () if settings.gone => Some(DownWatchProblem::SwitchedOff),
            () if !settings.enabled => None,
            () if state.needs_plus => Some(DownWatchProblem::NeedsPlus),
            () => state.failed.then_some(DownWatchProblem::Unreachable),
        };
        Ok(DownWatch {
            offered: settings.offered,
            version: settings.version.try_into()?,
            enabled: settings.enabled,
            addresses,
            problem,
        })
    }

    /// Find out whether the service has such emails, and how the addresses stand, before that is shown. Only an
    /// administrator who looks causes it.
    pub async fn look(&self, remote: &Remote) {
        let _one = self.asking.lock().await;
        let due = self.state().looked.is_none_or(|(at, answered)| {
            at.elapsed() >= if answered { OFFER_KEPT } else { OFFER_RETRY }
        });
        if due {
            // Without an answer the last one stands.
            let _ = tokio::time::timeout(PATIENCE, self.offered(remote)).await;
        }
        let settings = self.state().settings.clone();
        let stale = (self.state().known.as_ref()).is_none_or(|(at, _)| at.elapsed() >= FRESH);
        if !settings.enabled || !stale || remote.tunnel_id() != settings.number {
            return;
        }
        let asking = async {
            let (names, id) = remote.tunnel_registration().await?;
            names.watched(&id).await
        };
        match tokio::time::timeout(PATIENCE, asking).await {
            Ok(Ok(Some(watched))) => self.keep(watched),
            Ok(Err(Fault::NeedsPlus)) => self.state().needs_plus = true,
            // The next sign of life finds out why.
            Ok(Ok(None)) => {
                self.state().next = 0;
                self.wake.notify_one();
            }
            // Said once the signs of life don't get through either.
            _ => {}
        }
    }

    /// The addresses as the service has them: one that stopped the emails is gone here too.
    fn keep(&self, watched: Watched) {
        let mut state = self.state();
        let addresses: Vec<String> = (watched.addresses.iter())
            .map(|a| a.address.clone())
            .collect();
        state.known = Some((Instant::now(), watched.addresses));
        state.needs_plus = false;
        if state.settings.addresses != addresses {
            let mut settings = state.settings.clone();
            // So that a page that still shows the old ones can't bring back the address that stopped the emails.
            settings.version += 1;
            settings.addresses = addresses;
            self.learn(&mut state, settings);
        }
    }

    async fn offered(&self, remote: &Remote) -> Result<bool, Fault> {
        let answer = watch_offered(remote).await;
        let mut state = self.state();
        state.looked = Some((Instant::now(), answer.is_ok()));
        let offered = answer?;
        if state.settings.offered != offered {
            let mut settings = state.settings.clone();
            settings.offered = offered;
            self.learn(&mut state, settings);
        }
        Ok(offered)
    }

    /// The switch, the addresses, and another email to confirm one. What the service didn't take isn't kept.
    pub async fn change(
        &self,
        remote: &Remote,
        about: About,
        input: PutDownWatch,
        condition: Condition,
    ) -> sw_control::Result<()> {
        let _one = self.asking.lock().await;
        let mut settings = self.state().settings.clone();
        match condition {
            Condition::Match(version) if version == settings.version => {}
            Condition::Create => return Err(Error::Rule("malformed")),
            _ => return Err(Error::Stale(Some(settings.version))),
        }
        Version::try_from(settings.version + 1).map_err(|_| Error::Unavailable)?;
        settings.version += 1;
        settings.gone = false;
        let refused = |fault| match fault {
            Fault::NeedsPlus => crate::plus::needed(),
            Fault::RateLimited(seconds) => Error::Throttled(seconds),
            _ => problem(
                "unavailable",
                "Our service didn’t answer, so nothing was changed. Try again in a few minutes.",
                None,
            ),
        };
        if !input.enabled {
            if settings.enabled && remote.tunnel_id().is_some() {
                let asked = match remote.tunnel_registration().await {
                    Ok((names, id)) => names.unwatch(&id).await,
                    Err(fault) => Err(fault),
                };
                match asked {
                    // The number went to another computer, and this with it.
                    Ok(()) | Err(Fault::Moved) => {}
                    Err(fault) => return Err(refused(fault)),
                }
            }
            settings.enabled = false;
            settings.addresses.clear();
            let mut state = self.state();
            self.save(&mut state, settings)
                .map_err(|_| Error::Unavailable)?;
            state.known = None;
            (state.failed, state.needs_plus) = (false, false);
            return Ok(());
        }

        let invalid = |message: &str| problem("invalid_value", message, Some("addresses"));
        let mut addresses: Vec<String> = Vec::new();
        for typed in &input.addresses {
            let address =
                plain_address(typed).ok_or_else(|| invalid("Enter a valid email address."))?;
            if !addresses.contains(&address) {
                addresses.push(address);
            }
        }
        if addresses.is_empty() {
            return Err(invalid("Enter an email address."));
        }
        if addresses.len() > MAX_ADDRESSES {
            return Err(invalid("Up to three addresses can be entered."));
        }
        let again = input.again.as_deref().map(plain_address);
        if again
            .as_ref()
            .is_some_and(|a| a.as_ref().is_none_or(|a| !addresses.contains(a)))
        {
            return Err(invalid("This address isn’t one of them."));
        }
        // Only the owner of a key has this, and without one no number is asked for.
        if remote.moved_away().is_some() {
            return Err(crate::plus::needed());
        }
        let asked = async {
            let (names, id) = remote.tunnel_registration().await?;
            let watched = names
                .watch(&id, &about, &addresses, again.flatten().as_deref())
                .await?;
            Ok((id, watched))
        };
        let (id, watched) = asked.await.map_err(refused)?;
        let Some(watched) = watched else {
            return Err(problem(
                "down_watch_not_offered",
                "These emails aren’t available yet.",
                None,
            ));
        };
        settings.enabled = true;
        settings.offered = true;
        settings.addresses = addresses;
        settings.number = Some(id);
        (settings.name, settings.zone) = (about.name, about.zone);
        let mut state = self.state();
        // The service has it now, so this server goes along with it until the next restart even if the disk is full.
        let saved = self.save(&mut state, settings.clone());
        state.settings = settings;
        self.took(&mut state, watched);
        drop(state);
        self.wake.notify_one();
        saved.map_err(|_| Error::Unavailable)
    }

    /// The signs of life. Runs beside the listener; nothing waits for it.
    pub async fn run(&self, shared: &Shared) {
        let (remote, plus) = (&shared.remote, &shared.plus);
        let mut key = plus.changed();
        let mut number = remote.settings_changed();
        // For a setting that came with the name from another computer, which is looked for once. Also before the key is
        // entered here: until then the owner would be told that the other computer is down.
        let mut adopting = Retry::default();
        loop {
            let (enabled, due) = {
                let state = self.state();
                // A clock that was ahead and has been set right must not put the next one off.
                let left = state.next - now();
                let moved = remote.tunnel_id() != state.settings.number;
                (
                    state.settings.enabled,
                    left <= 0 || left > NEEDS_PLUS || moved && !state.needs_plus && !state.failed,
                )
            };
            let round = async {
                if enabled && due {
                    self.beat(shared).await;
                } else if !enabled && adopting.due(Instant::now()) {
                    match self.adopt(remote).await {
                        Ok(()) => adopting = Retry::default(),
                        Err(_) => adopting.failed(Instant::now()),
                    }
                }
            };
            tokio::select! {
                () = round => {}
                () = self.stop.cancelled() => return,
            }
            let wait = {
                let state = self.state();
                let left = (state.next - now()).clamp(1, LOOK.as_secs() as i64);
                if state.settings.enabled {
                    Duration::from_secs(left as u64)
                } else {
                    LOOK
                }
            };
            tokio::select! {
                () = self.wake.notified() => {}
                _ = key.changed() => {
                    adopting = Retry::default();
                    let mut state = self.state();
                    if state.needs_plus {
                        state.next = 0;
                    }
                }
                _ = number.changed() => adopting = Retry::default(),
                () = tokio::time::sleep(wait) => {}
                () = self.stop.cancelled() => return,
            }
        }
    }

    /// One sign of life, and when the next is due.
    async fn beat(&self, shared: &Shared) {
        let _one = self.asking.lock().await;
        // It may have been switched off, or changed, in the meantime.
        if !self.state().settings.enabled {
            return;
        }
        let heard = self.tell(&shared.remote, about(shared)).await;
        let mut state = self.state();
        match heard {
            Ok(Heard::Fine) => {
                (state.failed, state.needs_plus, state.failures) = (false, false, 0);
                state.next = now() + pause();
            }
            Ok(Heard::Gone) => {
                eprintln!(
                    "Email when this server is down is off: our service has no address for it any more"
                );
                let mut settings = state.settings.clone();
                settings.version += 1;
                (settings.enabled, settings.gone) = (false, true);
                state.known = None;
                self.learn(&mut state, settings);
            }
            Err(Fault::NeedsPlus) => {
                (state.failed, state.needs_plus, state.failures) = (false, true, 0);
                state.next = now() + NEEDS_PLUS;
            }
            Err(fault) => {
                // Said once, not at every attempt.
                if !std::mem::replace(&mut state.failed, true) {
                    eprintln!("Email when this server is down: {fault}");
                }
                state.failures = state.failures.saturating_add(1);
                state.needs_plus = false;
                let quick = state.failures <= QUICK && !matches!(fault, Fault::RateLimited(_));
                state.next = now() + if quick { SOON } else { pause() };
            }
        }
    }

    async fn tell(&self, remote: &Remote, about: About) -> Result<Heard, Fault> {
        // The key went with the number, and only the owner makes a new one.
        if remote.moved_away().is_some() {
            return Err(Fault::NeedsPlus);
        }
        let settings = self.state().settings.clone();
        let (names, id) = remote.tunnel_registration().await?;
        let told = About {
            name: settings.name.clone(),
            zone: settings.zone.clone(),
        };
        let there = if settings.number.as_ref() == Some(&id) {
            let news = Some(&about).filter(|about| **about != told);
            let alive = names.alive(&id, news, false).await;
            if matches!(alive, Err(Fault::Moved)) {
                remote.tunnel_number_gone().await?;
            }
            alive?
        } else {
            // This server has another number now. Nothing is known under that one yet.
            match names.watch(&id, &about, &settings.addresses, None).await? {
                Some(watched) => {
                    let mut state = self.state();
                    self.took(&mut state, watched);
                    true
                }
                None => false,
            }
        };
        if !there {
            // It may be the service that can't do it for now. That is no reason to switch it off here.
            return match self.offered(remote).await? {
                true => Ok(Heard::Gone),
                false => Err(Fault::Names),
            };
        }
        if told != about || settings.number.as_ref() != Some(&id) {
            let mut state = self.state();
            let mut settings = state.settings.clone();
            settings.number = Some(id);
            (settings.name, settings.zone) = (about.name, about.zone);
            self.learn(&mut state, settings);
        }
        Ok(Heard::Fine)
    }

    /// A name that was moved here from another computer brings its number, and the service goes on waiting for signs of
    /// life from that. So they come from here now, with the same addresses.
    async fn adopt(&self, remote: &Remote) -> Result<(), Fault> {
        let _one = self.asking.lock().await;
        let settings = self.state().settings.clone();
        let Some(number) = remote.tunnel_id() else {
            return Ok(());
        };
        if settings.enabled || settings.number.as_ref() == Some(&number) {
            return Ok(());
        }
        if !self.offered(remote).await? {
            return Err(Fault::Names);
        }
        let (names, id) = remote.tunnel_registration().await?;
        let watched = match names.watched(&id).await {
            // Nothing is kept for a server without Spywake+.
            Err(Fault::NeedsPlus) => None,
            watched => watched?,
        };
        let mut state = self.state();
        let mut settings = state.settings.clone();
        settings.number = Some(id);
        if let Some(watched) = watched {
            settings.version += 1;
            (settings.enabled, settings.gone) = (true, false);
            settings.addresses = (watched.addresses.iter())
                .map(|a| a.address.clone())
                .collect();
            self.took(&mut state, watched);
            // At once, with this computer's name.
            state.next = 0;
        }
        self.learn(&mut state, settings);
        drop(state);
        self.wake.notify_one();
        Ok(())
    }

    /// The server is stopping on purpose: the email, should one be due, then says so. Don't wait long.
    pub async fn say_goodbye(&self, remote: &Remote) {
        self.stop.cancel();
        let settings = self.state().settings.clone();
        if !settings.enabled || settings.number.is_none() || settings.number != remote.tunnel_id() {
            return;
        }
        let goodbye = async {
            let (names, id) = remote.tunnel_registration().await?;
            names.alive(&id, None, true).await
        };
        // Without it the email says that nothing was heard, which is as true.
        let _ = tokio::time::timeout(GOODBYE, goodbye).await;
    }

    /// This server's number and key at the service, before it takes over a name that has others.
    pub async fn before_a_new_number(&self, remote: &Remote) -> Option<(Names, String)> {
        if !self.state().settings.enabled || remote.tunnel_id().is_none() {
            return None;
        }
        remote.tunnel_registration().await.ok()
    }

    /// Nobody will send signs of life under the old number again, so the service is told not to wait for them.
    pub async fn after_a_new_number(&self, remote: &Remote, old: Option<(Names, String)>) {
        let Some((names, id)) = old else { return };
        if remote.tunnel_id().as_ref() != Some(&id) {
            let _ = names.unwatch(&id).await;
        }
    }

    #[cfg(test)]
    fn beat_now(&self) {
        self.state().next = 0;
        self.wake.notify_one();
    }
}

/// How long until the next sign of life, in seconds.
fn pause() -> i64 {
    let mut bytes = [0; 4];
    // Without randomness any time will do.
    let _ = crate::tls::provider().secure_random.fill(&mut bytes);
    EVERY + i64::from(u32::from_le_bytes(bytes) % SPREAD)
}

pub(crate) async fn run(shared: Arc<Shared>) {
    shared.down_watch.run(&shared).await;
}
