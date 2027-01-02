//! Spywake+, the subscription for alerts in the apps and for watching from away.
//!
//! The names service decides who has it. This server keeps the key, has it checked once a day, and shows what came of it.
//! Recording, detection and every other kind of alert never look here.
//!
//! **The key** is in `spywake-plus.json`, for the owner's eyes only, and goes nowhere but to the names service. It is
//! never logged and never in an answer: those have its last four characters.
#[cfg(test)]
mod tests;

use crate::remote::{
    Answer, Fault, Remote, Retry, Standing, now, plus_required, private_load, private_save,
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use sw_api::{PlusAccess, PlusProblem, PlusStatus, PutPlus, TimeUs, Version};
use sw_control::{Condition, Error};
use tokio::{sync::watch, time::Instant};

const DAY: i64 = 86_400;
/// How often the clock is looked at. A computer that slept notices within this time.
const LOOK: Duration = Duration::from_secs(60);
/// How long the answer to "does anything need Spywake+" counts, how soon a missing one is asked for again, and how long
/// a request waits for it.
const OFFER_KEPT: Duration = Duration::from_secs(3600);
const OFFER_RETRY: Duration = Duration::from_secs(60);
const OFFER_PATIENCE: Duration = Duration::from_secs(3);
/// Between two checks made because something was refused.
const EXTRA: Duration = Duration::from_secs(3600);

const UNREACHABLE: &str = "Couldn’t check the key just now. Try again in a few minutes.";

/// `spywake-plus.json`. It holds the key, so it has no `Debug`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    version: u64,
    key: Option<String>,
    standing: Option<Standing>,
    /// The key is in use on another server, and on which.
    elsewhere: bool,
    server: Option<String>,
    unknown: bool,
    /// When the service last answered about the key, in Unix seconds.
    asked: i64,
    /// This server's number in that request. `None` once its number went to another computer.
    number: Option<String>,
    /// The second of the day (UTC) at which this server asks.
    at: Option<i64>,
    offered: bool,
    required: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            key: None,
            standing: None,
            elsewhere: false,
            server: None,
            unknown: false,
            asked: 0,
            number: None,
            at: None,
            offered: false,
            required: false,
        }
    }
}

impl Settings {
    fn active(&self) -> bool {
        self.key.is_some()
            && self.standing.as_ref().is_some_and(|s| {
                matches!(s.status, PlusStatus::Active | PlusStatus::Expired)
                    && now() < s.works_until
            })
    }

    /// Whether the day's check is due: the server's own time of day has come by since the last answer.
    fn due(&self, now: i64) -> bool {
        let at = self.at.unwrap_or(0);
        // A clock that was ahead and has been set right must not put the next check off.
        self.asked > now || now >= self.asked - (self.asked - at).rem_euclid(DAY) + DAY
    }

    /// Take in what the service said about the key. What it says about itself by that, `offer` has.
    fn note(&mut self, answer: Answer, number: Option<String>) {
        self.asked = now();
        self.number = number;
        self.elsewhere = false;
        self.server = None;
        self.unknown = false;
        match answer {
            Answer::Known(standing) => self.standing = Some(standing),
            Answer::Elsewhere(server) => {
                self.standing = None;
                self.elsewhere = true;
                self.server = server;
            }
            // What was known counts until it runs out.
            Answer::Unknown => self.unknown = true,
            Answer::NotOffered => {}
        }
    }
}

struct State {
    settings: Settings,
    /// The last check got no answer.
    failed: bool,
    /// When it was last asked whether anything needs Spywake+, and whether there was an answer.
    looked: Option<(Instant, bool)>,
    /// When something was last refused although there is a key.
    refused: Option<Instant>,
    /// Ask at once.
    soon: bool,
}

pub(crate) struct Plus {
    path: PathBuf,
    state: Mutex<State>,
    /// Held while the service is asked about a key, so that no answer is about a key that has gone.
    asking: tokio::sync::Mutex<()>,
    looking: tokio::sync::Mutex<()>,
    wake: tokio::sync::Notify,
    /// The service answered about the key, or the key has gone.
    changed: watch::Sender<()>,
}

/// A key as the shop compares keys.
fn compact(key: &str) -> String {
    let letters = key.chars().filter(char::is_ascii_alphanumeric);
    letters.map(|c| c.to_ascii_uppercase()).collect()
}

fn problem(code: &'static str, message: impl Into<String>) -> Error {
    Error::Detail {
        code,
        message: message.into(),
        field: None,
    }
}

/// What a request that needs Spywake+ is told.
pub(crate) fn needed() -> Error {
    problem("needs_plus", "Needs Spywake+ on this server.")
}

fn time_us(seconds: i64) -> Option<TimeUs> {
    seconds.checked_mul(1_000_000)?.try_into().ok()
}

impl Plus {
    pub fn load(data: &Path) -> Self {
        let path = data.join("spywake-plus.json");
        let settings = match private_load::<Settings>(&path) {
            Ok(settings) if Version::try_from(settings.version).is_ok() => settings,
            Err(Fault::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            _ => {
                eprintln!("Spywake+: the saved key could not be read. Enter it again.");
                Settings::default()
            }
        };
        Self {
            path,
            state: Mutex::new(State {
                settings,
                failed: false,
                looked: None,
                refused: None,
                soon: false,
            }),
            asking: tokio::sync::Mutex::default(),
            looking: tokio::sync::Mutex::default(),
            wake: tokio::sync::Notify::new(),
            changed: watch::Sender::new(()),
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

    /// Signalled when it may be worth trying again what was refused.
    pub fn changed(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    pub fn has_key(&self) -> bool {
        self.state().settings.key.is_some()
    }

    /// Whether this server has Spywake+ now.
    pub fn active(&self) -> bool {
        self.state().settings.active()
    }

    /// Whether alerts can go to the apps as far as Spywake+ is concerned.
    pub fn ready(&self) -> bool {
        let settings = &self.state().settings;
        !settings.required || settings.active()
    }

    /// Find out whether anything needs Spywake+, before that is shown or told. Only an administrator who looks and an
    /// app that asks for alerts cause it, and it says nothing about this server.
    pub async fn look(&self, remote: &Remote) {
        let _one = self.looking.lock().await;
        let due = self.state().looked.is_none_or(|(at, answered)| {
            at.elapsed() >= if answered { OFFER_KEPT } else { OFFER_RETRY }
        });
        if !due {
            return;
        }
        let answer = tokio::time::timeout(OFFER_PATIENCE, plus_required(remote)).await;
        let mut state = self.state();
        // Without an answer the last one stands.
        let Ok(Ok(required)) = answer else {
            state.looked = Some((Instant::now(), false));
            return;
        };
        state.looked = Some((Instant::now(), true));
        self.learn(&mut state, required.is_some(), required == Some(true));
    }

    /// An answer about a key also says whether the service has such a thing at all.
    fn offer(&self, state: &mut State, taken: bool) {
        let required = taken && state.settings.required;
        self.learn(state, taken, required);
    }

    fn learn(&self, state: &mut State, offered: bool, required: bool) {
        if (state.settings.offered, state.settings.required) == (offered, required) {
            return;
        }
        let mut settings = state.settings.clone();
        (settings.offered, settings.required) = (offered, required);
        // Good until the next restart even if the disk is full.
        state.settings = settings.clone();
        let _ = self.save(state, settings);
    }

    /// The names service refused an alert or passes for want of Spywake+. With a key it is asked about it once more.
    pub fn refused(&self) {
        let mut state = self.state();
        self.learn(&mut state, true, true);
        let due = state.refused.is_none_or(|at| at.elapsed() >= EXTRA);
        if state.settings.key.is_some() && due {
            state.refused = Some(Instant::now());
            state.soon = true;
            self.wake.notify_one();
        }
    }

    /// For the settings page.
    pub fn status(&self) -> sw_control::Result<PlusAccess> {
        let state = self.state();
        let settings = &state.settings;
        let standing = settings.standing.as_ref();
        let problem = if settings.key.is_none() {
            None
        } else if settings.elsewhere {
            Some(PlusProblem::AnotherServer)
        } else if settings.unknown {
            Some(PlusProblem::UnknownKey)
        } else {
            state.failed.then_some(PlusProblem::Unreachable)
        };
        Ok(PlusAccess {
            offered: settings.offered,
            required: settings.required,
            active: settings.active(),
            version: settings.version.try_into()?,
            key_ending: settings.key.as_deref().map(|key| {
                let key = compact(key);
                key[key.len().saturating_sub(4)..].to_owned()
            }),
            status: standing.map(|s| s.status),
            until_us: standing.and_then(|s| time_us(s.until?)),
            works_until_us: standing
                .filter(|s| s.works_until > 0)
                .and_then(|s| time_us(s.works_until)),
            problem,
            server: settings.server.as_deref().map(crate::remote::domain),
        })
    }

    fn check_version(&self, condition: Condition) -> sw_control::Result<Settings> {
        let settings = self.state().settings.clone();
        match condition {
            Condition::Match(version) if version == settings.version => Ok(settings),
            Condition::Create => Err(Error::Rule("malformed")),
            _ => Err(Error::Stale(Some(settings.version))),
        }
    }

    /// A change by the owner, which moves the version on.
    fn commit(&self, mut settings: Settings) -> sw_control::Result<()> {
        settings.version += 1;
        Version::try_from(settings.version).map_err(|_| Error::Unavailable)?;
        let mut state = self.state();
        // What was learned meanwhile about the service stays.
        settings.offered = state.settings.offered;
        settings.required = state.settings.required;
        self.save(&mut state, settings)
            .map_err(|_| Error::Unavailable)?;
        state.failed = false;
        drop(state);
        self.changed.send_replace(());
        self.wake.notify_one();
        Ok(())
    }

    /// Enter a key, ask about the one in hand, or take it from another server. A new key is kept only once the shop has
    /// said that it is one.
    pub async fn enter(
        &self,
        remote: &Arc<Remote>,
        input: PutPlus,
        condition: Condition,
    ) -> sw_control::Result<()> {
        let _one = self.asking.lock().await;
        let mut settings = self.check_version(condition)?;
        let invalid = |message: &str| Error::Detail {
            code: "invalid_value",
            message: message.to_owned(),
            field: Some("key".to_owned()),
        };
        let held = settings.key.clone();
        let key = match input.key {
            Some(key) => key.expose().trim().to_owned(),
            None => held.clone().unwrap_or_default(),
        };
        if compact(&key).is_empty() {
            return Err(invalid("Enter the key."));
        }
        let same = held.as_ref().is_some_and(|h| compact(h) == compact(&key));
        let (answer, number) = match ask(remote, &key, input.take).await {
            Ok(answered) => answered,
            Err(Fault::RateLimited(seconds)) => return Err(Error::Throttled(seconds)),
            Err(_) => return Err(problem("unavailable", UNREACHABLE)),
        };
        match &answer {
            Answer::Known(_) => {}
            // About the key this server has, the page shows it. A new one isn't taken.
            _ if same => {}
            Answer::Elsewhere(server) => {
                let place = server
                    .as_deref()
                    .map_or_else(String::new, |id| format!(", {}", crate::remote::domain(id)));
                let message = format!("This key is in use on another server{place}.");
                return Err(problem("plus_in_use", message));
            }
            Answer::Unknown => {
                return Err(invalid(
                    "That isn’t a key for Spywake+. Check it and try again.",
                ));
            }
            Answer::NotOffered => {
                return Err(problem("plus_off", "Spywake+ isn’t available yet."));
            }
        }
        self.offer(&mut self.state(), !matches!(answer, Answer::NotOffered));
        settings.key = Some(key);
        settings.at.get_or_insert_with(time_of_day);
        settings.note(answer, number);
        self.commit(settings)?;
        if let Some(old) = held.filter(|_| !same) {
            // The other key can be used elsewhere again. If this fails, that server can still take it.
            let remote = remote.clone();
            tokio::spawn(async move {
                if let Ok((names, id)) = remote.tunnel_registration().await {
                    let _ = names.give_back_plus(&id, &old).await;
                }
            });
        }
        Ok(())
    }

    /// Give the key back and forget it.
    pub async fn remove(&self, remote: &Remote, condition: Condition) -> sw_control::Result<()> {
        let _one = self.asking.lock().await;
        let mut settings = self.check_version(condition)?;
        let Some(key) = settings.key.take() else {
            return Ok(());
        };
        // A server whose number went to another computer has no seat to give back.
        if remote.tunnel_id().is_some() {
            let given = match remote.tunnel_registration().await {
                Ok((names, id)) => names.give_back_plus(&id, &key).await,
                Err(fault) => Err(fault),
            };
            match given {
                Ok(()) | Err(Fault::Moved) => {}
                Err(Fault::RateLimited(seconds)) => return Err(Error::Throttled(seconds)),
                Err(_) => {
                    return Err(problem(
                        "unavailable",
                        "Couldn’t remove the key just now, because our service didn’t answer. Try again in a few minutes.",
                    ));
                }
            }
        }
        settings.standing = None;
        settings.elsewhere = false;
        settings.server = None;
        settings.unknown = false;
        self.commit(settings)
    }

    /// The daily check. Runs beside the listener; nothing waits for it.
    pub async fn run(&self, remote: &Remote) {
        let mut retry = Retry::default();
        let mut name_changed = remote.settings_changed();
        loop {
            let due = {
                let state = self.state();
                let settings = &state.settings;
                settings.key.is_some() && (state.soon || settings.due(now()))
            } || self.renumbered(remote);
            if due && retry.due(Instant::now()) {
                match self.check(remote).await {
                    Ok(()) => retry = Retry::default(),
                    Err(fault) => {
                        // Said once, not at every attempt.
                        if !std::mem::replace(&mut self.state().failed, true) {
                            eprintln!("Spywake+: {fault}");
                        }
                        retry.failed_by(&fault, Instant::now());
                    }
                }
                continue;
            }
            tokio::select! {
                () = self.wake.notified() => {}
                // The name's other settings say nothing about the key.
                _ = name_changed.changed() => if self.renumbered(remote) { retry = Retry::default() },
                () = tokio::time::sleep(LOOK) => {}
            }
        }
    }

    /// Whether this server has another number than the one its key was last asked about with, or none any more.
    fn renumbered(&self, remote: &Remote) -> bool {
        let number = {
            let settings = &self.state().settings;
            if settings.key.is_none() {
                return false;
            }
            settings.number.clone()
        };
        number != remote.tunnel_id()
    }

    async fn check(&self, remote: &Remote) -> Result<(), Fault> {
        let _one = self.asking.lock().await;
        let mut settings = self.state().settings.clone();
        let Some(key) = settings.key.clone() else {
            return Ok(());
        };
        // Only the owner makes a new number for a server whose name went to another computer. The key went with it.
        let (answer, number) = match remote.moved_away() {
            Some(id) => (Answer::Elsewhere(Some(id)), None),
            None => ask(remote, &key, false).await?,
        };
        let mut state = self.state();
        self.offer(&mut state, !matches!(answer, Answer::NotOffered));
        settings.offered = state.settings.offered;
        settings.required = state.settings.required;
        settings.note(answer, number);
        state.failed = false;
        state.soon = false;
        // Good until the next restart even if the disk is full.
        state.settings = settings.clone();
        let saved = self.save(&mut state, settings);
        drop(state);
        self.changed.send_replace(());
        if let Err(fault) = saved {
            eprintln!("Spywake+: {fault}");
        }
        Ok(())
    }
}

/// Ask the names service about a key, with a number of this server's own, which comes back with the answer.
async fn ask(remote: &Remote, key: &str, take: bool) -> Result<(Answer, Option<String>), Fault> {
    let (names, id) = remote.tunnel_registration().await?;
    let answer = names.plus(&id, key, take).await;
    if matches!(answer, Err(Fault::Moved)) && remote.tunnel_number_gone().await? {
        return Ok((Answer::Elsewhere(Some(id)), None));
    }
    answer.map(|answer| (answer, Some(id)))
}

/// A second of the day for this server's checks, so that they don't all come at once.
fn time_of_day() -> i64 {
    let mut bytes = [0; 4];
    // Without randomness any time will do.
    let _ = crate::tls::provider().secure_random.fill(&mut bytes);
    i64::from(u32::from_le_bytes(bytes)) % DAY
}
