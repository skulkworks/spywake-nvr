//! A chosen name beside the automatic one, for a server with Spywake+.
//!
//! The automatic name stays what this server is known by everywhere, and nothing here can take its address or its
//! certificate away: the chosen name has files of its own, and a certificate of its own that covers both. While that one
//! is good, the automatic name uses it too and doesn't renew its own. When it runs low without a new one, or the chosen
//! name goes, the automatic name has its own again.
//!
//! The names service says which name the subscription has. A browser may ask for a chosen name only while that is so and its
//! certificate is there; any other name under our domain is refused.
use super::names::own::{Choice, Chosen, Progress};
use super::*;
use sw_api::{KeptName, OwnName, OwnNameCheck, OwnNameReason, OwnNameState, TimeUs};

const FILE: &str = "own-name.json";
const OWN_CHAIN: &str = "own-name-cert-chain.json";
/// With less than this left on the certificate for both names, the automatic name gets one of its own again. Before that
/// the renewal had ten days.
const COVERS: i64 = 20 * 24 * 3600;
/// Shown as a problem only once it matters to somebody.
const RUNNING_OUT: i64 = 14 * 24 * 3600;
/// After the certificate authority's weekly limit for the whole domain. An hour makes no difference to it.
const LIMIT_PAUSE: Duration = Duration::from_secs(6 * 3600);
/// Between two looks at whether the service has such names, while an administrator is on the page.
const LOOK: Duration = Duration::from_secs(3600);
const PATIENCE: Duration = Duration::from_secs(3);

/// `own-name.json`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    version: u64,
    /// The automatic name it was said about.
    id: Option<String>,
    offered: bool,
    chosen: Chosen,
    /// Which of the two emails about its end were sent.
    told_ended: bool,
    told_soon: bool,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            version: 1,
            id: None,
            offered: false,
            chosen: Chosen::default(),
            told_ended: false,
            told_soon: false,
        }
    }
}

impl Chosen {
    /// The name, while it works.
    fn working(&self, now: i64) -> Option<&str> {
        let stopped = self.state == Some(Progress::Stopped);
        (self.name.as_deref()).filter(|_| !stopped && self.stops_at.is_none_or(|end| now < end))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Trouble {
    Failed,
    Limit,
}

pub(super) struct Own {
    saved: Saved,
    certificate: Option<Certificate>,
    trouble: Option<Trouble>,
    unreachable: bool,
    looked: Option<Instant>,
}

/// What an email about the name's end says.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Ending {
    pub name: String,
    /// When it stops, or none when it has.
    pub stops: Option<i64>,
    pub kept_until: Option<i64>,
    soon: bool,
}

/// The pause between two tries for a certificate, for one name.
#[derive(Default)]
pub(crate) struct Issuing {
    name: String,
    retry: Retry,
}

impl Own {
    pub fn load(path: &Path, settings: &Settings, directory: Option<&Url>) -> Self {
        let saved = match private_load::<Saved>(&path.join(FILE)) {
            Ok(saved) if Version::try_from(saved.version).is_ok() => saved,
            Err(Fault::Io(e)) if e.kind() == ErrorKind::NotFound => Saved::default(),
            _ => {
                eprintln!("chosen name: what was known of it could not be read; asking again");
                Saved::default()
            }
        };
        Self {
            saved,
            certificate: directory
                .and_then(|directory| load_certificate(path, OWN_CHAIN, settings, directory)),
            trouble: None,
            unreachable: false,
            looked: None,
        }
    }
}

#[cfg(test)]
impl Own {
    pub(super) fn certificate_for_test(&mut self) -> &mut Certificate {
        self.certificate.as_mut().unwrap()
    }

    pub(super) fn chosen_for_test(&mut self) -> &mut Chosen {
        &mut self.saved.chosen
    }
}

impl State {
    /// The chosen name, while the subscription has it for this server and the automatic one is on.
    fn own_name(&self, now: i64) -> Option<&str> {
        let settings = &self.settings;
        let here = settings.enabled
            && !settings.moved
            && !settings.rebind_pending
            && settings.id.is_some()
            && settings.id == self.own.saved.id;
        self.own.saved.chosen.working(now).filter(|_| here)
    }

    /// The certificate for both names, while it is good for the name chosen now.
    fn both(&self, now: i64) -> Option<&Certificate> {
        let name = self.own_name(now)?;
        (self.own.certificate.as_ref())
            .filter(|cert| cert.current(now) && cert.own.as_deref() == Some(name))
    }

    /// The certificate the automatic name is served with.
    pub(super) fn serving(&self, now: i64) -> Option<&Certificate> {
        self.both(now)
            .or_else(|| self.certificate.as_ref().filter(|cert| cert.current(now)))
            // One for a former name is still one for the automatic name.
            .or_else(|| (self.own.certificate.as_ref()).filter(|cert| cert.current(now)))
            .or(self.certificate.as_ref())
    }

    /// Whether the automatic name can do without renewing its own certificate.
    pub(super) fn covered(&self, now: i64) -> bool {
        self.own_name(now).is_some()
            && (self.own.certificate.as_ref())
                .is_some_and(|cert| cert.current(now) && cert.expires - now > COVERS)
    }

    /// The host of the chosen name, while a browser can use it here.
    pub(super) fn own_host(&self, now: i64) -> Option<String> {
        self.both(now)?;
        self.own_name(now).map(domain)
    }

    /// The same, while others can be sent there as well.
    pub(super) fn own_link_host(&self, now: i64) -> Option<String> {
        self.own_host(now)
            .filter(|_| self.own.saved.chosen.state == Some(Progress::Ready))
    }
}

fn time_us(seconds: i64) -> Option<TimeUs> {
    seconds.checked_mul(1_000_000)?.try_into().ok()
}

fn problem(code: &'static str, message: &str) -> sw_control::Error {
    sw_control::Error::Detail {
        code,
        message: message.to_owned(),
        field: None,
    }
}

fn own_error(fault: Fault) -> sw_control::Error {
    match fault {
        Fault::RateLimited(seconds) => sw_control::Error::Throttled(seconds),
        Fault::NeedsPlus => crate::plus::needed(),
        _ => problem(
            "unavailable",
            "Our service didn’t answer just now. Nothing has changed. Try again in a few minutes.",
        ),
    }
}

impl Remote {
    /// Signalled when the chosen name, or how far it is, changes.
    pub(crate) fn own_changed(&self) -> watch::Receiver<()> {
        self.own_changed.subscribe()
    }

    /// The automatic name to ask with, while it is in use.
    fn own_id(&self) -> Option<String> {
        let settings = &self.state().settings;
        let usable = settings.enabled && !settings.moved && !settings.rebind_pending;
        settings.id.clone().filter(|_| usable)
    }

    fn own_client(&self) -> Result<(names::Names, String)> {
        let id = self.own_id().ok_or(Fault::Changed)?;
        let (base, _) = self.state().settings.endpoints()?;
        let names = names::Names::open(&name_client()?, &base, &self.path, true)?;
        Ok((names, id))
    }

    /// Takes in what the service says. Good until the next restart even if the disk is full.
    fn note_own(&self, id: Option<String>, offered: bool, chosen: Chosen, chose: bool) {
        let mut state = self.state();
        let before = state.own.saved.clone();
        let mut saved = before.clone();
        let renamed = saved.chosen.name != chosen.name || saved.id != id;
        if renamed || chose {
            saved.version += 1;
        }
        if renamed || chosen.stops_at.is_none() && chosen.state != Some(Progress::Stopped) {
            (saved.told_ended, saved.told_soon) = (false, false);
        }
        let moved_on = renamed || saved.chosen.state != chosen.state;
        (saved.id, saved.offered, saved.chosen) = (id, offered, chosen);
        state.own.unreachable = false;
        if renamed {
            state.own.trouble = None;
        }
        state.own.saved = saved.clone();
        if let Err(fault) = private_save(&self.path.join(FILE), &saved) {
            eprintln!("chosen name: {fault}");
        }
        drop(state);
        if moved_on {
            self.own_changed.send_replace(());
        }
    }

    /// Ask the service which name this server's subscription has. Without a key there is none, and nothing to ask.
    /// Returns whether it is still on its way there.
    pub(crate) async fn ask_own(&self, has_key: bool) -> Result<bool> {
        let _one = self.own_action.lock().await;
        if !has_key || self.own_id().is_none() {
            let (known, offered) = {
                let saved = &self.state().own.saved;
                (saved.chosen != Chosen::default(), saved.offered)
            };
            if known {
                self.note_own(None, offered, Chosen::default(), false);
            }
            return Ok(false);
        }
        let asked = async {
            let (names, id) = self.own_client()?;
            Ok((names.own(&id).await?, id))
        };
        let (answer, id) = match asked.await {
            Ok(answered) => answered,
            Err(fault) => {
                self.state().own.unreachable = true;
                return Err(fault);
            }
        };
        let offered = answer.is_some();
        self.note_own(Some(id), offered, answer.unwrap_or_default(), false);
        let state = self.state();
        let chosen = &state.own.saved.chosen;
        Ok(chosen.name.is_some()
            && (matches!(
                chosen.state,
                Some(Progress::SettingUp | Progress::DnsFailed)
            ) || chosen.state != Some(Progress::Stopped) && chosen.working(now()).is_none()))
    }

    /// Before the page is shown: whether the service has such names, for a server that hasn't had a reason to ask.
    pub(crate) async fn look_own(&self) {
        {
            let mut state = self.state();
            let recent = |at: Instant| at.elapsed() < LOOK;
            if state.own.saved.offered || state.own.looked.is_some_and(recent) {
                return;
            }
            state.own.looked = Some(Instant::now());
        }
        let asked = async {
            let (names, id) = self.own_client()?;
            names.own(&id).await
        };
        if let Ok(Ok(Some(_))) = tokio::time::timeout(PATIENCE, asked).await {
            self.state().own.saved.offered = true;
        }
    }

    /// For the settings page.
    pub(crate) fn own_status(&self) -> sw_control::Result<OwnName> {
        // Beside the automatic name, or not at all.
        let beside = self.own_id().is_some();
        let state = self.state();
        let now = now();
        let Own {
            saved,
            trouble,
            unreachable,
            ..
        } = &state.own;
        let chosen = &saved.chosen;
        let host = state.own_host(now);
        let certificate = || match (state.both(now), trouble) {
            (Some(cert), Some(_)) if cert.expires - now <= RUNNING_OUT => {
                OwnNameState::CertificateFailed
            }
            (Some(_), _) => OwnNameState::Ready,
            (None, None) => OwnNameState::Certificate,
            (None, Some(Trouble::Failed)) => OwnNameState::CertificateFailed,
            (None, Some(Trouble::Limit)) => OwnNameState::CertificateLimit,
        };
        let progress = chosen.name.is_some().then(|| match chosen.state {
            _ if chosen.working(now).is_none() => OwnNameState::Stopped,
            Some(Progress::Ready) => certificate(),
            Some(Progress::DnsFailed) => OwnNameState::DnsFailed,
            _ => OwnNameState::Dns,
        });
        let kept = chosen.kept.iter().filter(|kept| kept.until > now);
        Ok(OwnName {
            offered: saved.offered && beside,
            version: saved.version.try_into()?,
            name: chosen.name.clone(),
            url: host.map(|host| format!("{}/", self.named_origin(&host, &state))),
            state: progress,
            stops_us: chosen
                .stops_at
                .filter(|_| progress != Some(OwnNameState::Stopped))
                .and_then(time_us),
            kept_until_us: chosen.kept_until.and_then(time_us),
            change_from_us: (chosen.change_from)
                .or(chosen.change_from_then)
                .filter(|from| *from > now)
                .and_then(time_us),
            correct_until_us: (chosen.correct_until)
                .filter(|until| *until > now)
                .and_then(time_us),
            kept: kept
                .filter_map(|kept| {
                    Some(KeptName {
                        name: kept.name.clone(),
                        until_us: time_us(kept.until)?,
                    })
                })
                .collect(),
            unreachable: *unreachable,
        })
    }

    pub(crate) async fn check_own(&self, name: &str) -> sw_control::Result<OwnNameCheck> {
        let (names, id) = self.own_client().map_err(|_| name_off())?;
        let answer = names.check_own(&id, name).await.map_err(own_error)?;
        answer.ok_or_else(not_offered)
    }

    fn own_version(&self, condition: Condition) -> sw_control::Result<Option<String>> {
        let saved = &self.state().own.saved;
        match condition {
            Condition::Match(version) if version == saved.version => Ok(saved.chosen.name.clone()),
            Condition::Create => Err(sw_control::Error::Rule("malformed")),
            _ => Err(sw_control::Error::Stale(Some(saved.version))),
        }
    }

    /// Choose a name, change it, or take one back.
    pub(crate) async fn choose_own(
        &self,
        name: &str,
        condition: Condition,
    ) -> sw_control::Result<()> {
        let _one = self.own_action.lock().await;
        self.own_version(condition)?;
        let (names, id) = self.own_client().map_err(|_| name_off())?;
        match names.choose_own(&id, name).await.map_err(own_error)? {
            Choice::Done(chosen) => {
                self.note_own(Some(id), true, chosen, true);
                Ok(())
            }
            Choice::NotAllowed(reason) => Err(invalid(not_allowed(reason), "name")),
            Choice::Taken => Err(problem("name_taken", "Somebody else has this name.")),
            Choice::TooSoon(from) => {
                // The page shows the date, which it has from here.
                {
                    let chosen = &mut self.state().own.saved.chosen;
                    (chosen.change_from, chosen.correct_until) = (Some(from), None);
                }
                Err(problem(
                    "name_too_soon",
                    "A name can be changed once in 30 days.",
                ))
            }
            Choice::NotOffered => Err(not_offered()),
        }
    }

    pub(crate) async fn give_up_own(&self, condition: Condition) -> sw_control::Result<()> {
        let _one = self.own_action.lock().await;
        let Some(name) = self.own_version(condition)? else {
            return Ok(());
        };
        let (names, id) = self.own_client().map_err(|_| name_off())?;
        let chosen = names.give_up_own(&id, &name).await.map_err(own_error)?;
        self.note_own(Some(id), true, chosen, true);
        Ok(())
    }

    /// Gets the certificate for both names when it is missing or runs out. One attempt, when it is time for one. True when
    /// the service says that something else about the name has changed, so that it has to be asked what.
    pub(crate) async fn own_certificate(
        &self,
        issuing: &mut Issuing,
        changed: &mut watch::Receiver<()>,
    ) -> bool {
        changed.borrow_and_update();
        let wanted = {
            let state = self.state();
            let now = now();
            let good = |cert: &Certificate| cert.current(now) && cert.expires - now > RENEW_BEFORE;
            // The automatic name comes first: nothing is asked for before that one works.
            let ready = state.own.saved.chosen.state == Some(Progress::Ready)
                && state.serving(now).is_some_and(|cert| cert.current(now))
                && !state.both(now).is_some_and(good);
            state
                .own_name(now)
                .filter(|_| ready)
                .map(str::to_owned)
                .zip(state.settings.endpoints().ok())
        };
        let Some((name, (_, directory))) = wanted else {
            return false;
        };
        if issuing.name != name {
            *issuing = Issuing {
                name: name.clone(),
                retry: Retry::default(),
            };
        }
        if !issuing.retry.due(Instant::now()) {
            return false;
        }
        let patient = issuing.retry.delay.is_some();
        let Err(fault) = self.renew_both(&name, &directory, patient, changed).await else {
            let mut state = self.state();
            let expires = state.own.certificate.as_ref().map(|cert| cert.expires);
            issuing.retry = Retry::renewed(expires);
            state.own.trouble = None;
            return false;
        };
        let at = Instant::now();
        issuing.retry.failed(at);
        // Something else about the name comes first; this wasn't refused.
        if matches!(fault, Fault::Changed) {
            return true;
        }
        let trouble = if matches!(fault, Fault::AcmeLimit) {
            issuing.retry.next = Some(at + LIMIT_PAUSE);
            Trouble::Limit
        } else {
            Trouble::Failed
        };
        self.state().own.trouble = Some(trouble);
        eprintln!("chosen name: {fault}");
        false
    }

    async fn renew_both(
        &self,
        name: &str,
        directory: &Url,
        patient: bool,
        changed: &mut watch::Receiver<()>,
    ) -> Result<()> {
        // The two certificates answer the same question for the automatic name, in the same place.
        let _one = self.issuing.lock().await;
        let (names, id) = self.own_client()?;
        let key = acme::certificate_key(&self.path)?;
        let own = Some(name);
        let pem = acme::issue(
            &names, &id, own, directory, &self.path, &key, patient, changed,
        )
        .await?;
        let chain = Chain {
            id,
            directory: directory.clone(),
            pem,
            own: Some(name.to_owned()),
        };
        let cert = Certificate::load(&chain, &key, false)?;
        let now = now();
        if !cert.current(now) {
            return Err(Fault::Acme);
        }
        let mut state = self.state();
        if state.own_name(now) != Some(name) || state.settings.id.as_ref() != Some(&chain.id) {
            return Err(Fault::Changed);
        }
        private_save(&self.path.join(OWN_CHAIN), &chain)?;
        state.own.certificate = Some(cert);
        Ok(())
    }

    /// The email about the name's end that is due: when the subscription has ended, and a week before the name stops. A
    /// server that was off sends only the later one.
    pub(crate) fn own_ending(&self) -> Option<Ending> {
        let state = self.state();
        let saved = &state.own.saved;
        let now = now();
        let chosen = &saved.chosen;
        let name = chosen.name.clone()?;
        let stops = chosen.stops_at.filter(|stops| now < *stops);
        let ending = |soon| Ending {
            name,
            stops,
            kept_until: chosen.kept_until,
            soon,
        };
        match stops {
            Some(stops) if stops - now <= 7 * 24 * 3600 => (!saved.told_soon).then(|| ending(true)),
            Some(_) => (!saved.told_ended).then(|| ending(false)),
            // Stopped at once, as after a refund. After the ordinary end it was said twice already.
            None if chosen.state == Some(Progress::Stopped) => {
                (!saved.told_ended && !saved.told_soon).then(|| ending(false))
            }
            None => None,
        }
    }

    /// The email went out.
    pub(crate) fn own_told(&self, ending: &Ending) {
        let mut state = self.state();
        let saved = &mut state.own.saved;
        saved.told_ended = true;
        saved.told_soon |= ending.soon || ending.stops.is_none();
        if let Err(fault) = private_save(&self.path.join(FILE), saved) {
            eprintln!("chosen name: {fault}");
        }
    }

    /// Whether a host is a chosen name of our domain that isn't this server's now: one it had before, one whose certificate
    /// isn't there yet, or somebody else's. An automatic name has exactly ten letters and digits, which no chosen one may.
    pub(crate) fn refuses(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let Some(label) = host
            .strip_suffix(NAMES_DOMAIN)
            .and_then(|rest| rest.strip_suffix('.'))
        else {
            return false;
        };
        !names::valid_id(label)
            && !matches_domain(&self.local_host, &host)
            && self.state().own_host(now()).as_deref() != Some(&host)
    }

    /// The origin people are shown in place of this one: the chosen name for the automatic one, while it can be used.
    pub(crate) fn shown_origin(&self, origin: &str) -> String {
        let state = self.state();
        let automatic = (state.settings.id.as_deref())
            .is_some_and(|id| self.named_origin(&domain(id), &state) == origin);
        match state.own_link_host(now()) {
            Some(host) if automatic => self.named_origin(&host, &state),
            _ => origin.to_owned(),
        }
    }

    /// The origin an app is to remember in place of this one: never the chosen name, which can change.
    pub(crate) fn lasting_origin(&self, origin: &str) -> String {
        let state = self.state();
        match (state.own_host(now()), state.settings.id.as_deref()) {
            (Some(host), Some(id)) if self.named_origin(&host, &state) == origin => {
                self.named_origin(&domain(id), &state)
            }
            _ => origin.to_owned(),
        }
    }
}

fn name_off() -> sw_control::Error {
    problem("name_off", "Turn on the name first.")
}

fn not_offered() -> sw_control::Error {
    problem("name_not_offered", "Names can’t be chosen yet.")
}

fn not_allowed(reason: OwnNameReason) -> &'static str {
    match reason {
        OwnNameReason::Automatic => {
            "Names of exactly ten letters and digits look like our automatic ones. Make it longer or shorter, or add a hyphen."
        }
        OwnNameReason::Ours | OwnNameReason::Brand | OwnNameReason::Offensive => {
            "Nobody can have this name."
        }
        _ => {
            "Use 3 to 30 letters a to z, digits and single hyphens. Begin with a letter, and don’t end with a hyphen."
        }
    }
}
