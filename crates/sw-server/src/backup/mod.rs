//! Copies of events on another disk, a network drive or the owner's online storage.
//!
//! - One thread, [`run`], reads the settings and the event store and keeps the queue (`backup.sqlite`): an event is queued
//!   for each place once it has ended, and marked missed when it is deleted here first. It never touches a place's disk.
//! - Online storage gets an event while it still goes on ([`online`]): one is queued there as soon as it has begun.
//! - Each place has a thread ([`worker`]) that reads the events, and a process of its own ([`helper`]) that does everything on
//!   its disk and may be stuck there for minutes.
//! - Neither shares anything with the recorder but the archive's reader, which playback uses, and neither is waited for: not
//!   by the status, which gives what is known, and not by the server's stop. What a stop cuts short is made again.
mod disks;
pub mod fetch;
mod helper;
mod online;
mod source;
mod worker;

use anyhow::{Context, Result};
use helper::Left;
pub use helper::run_if_asked;
use jiff::tz::TimeZone;
use source::{Home, Reader};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use sw_analysis_store::{IncidentQuery, IncidentRecord, StoreReader};
use sw_api::{
    BACKUP_S3, BackupKey, BackupKeyMade, BackupPlace, BackupPlaceSettings, BackupPlaceStatus,
    BackupPlaceTest, BackupSettings, BackupStatus, BackupVideo, Id, Secret,
};
use sw_backup::{
    Fault, Queue,
    age::{self, Identity},
    online::Lock,
    place::Rules,
    queue::Event,
    s3::Target,
};
use sw_control::{Control, Credential, Error, secrets::FileSecrets};
use uuid::Uuid;
use worker::{Arguments, Goal, Seen, Worker};

/// How often new events are looked for and the figures are counted.
const TURN: Duration = Duration::from_secs(2);
/// How often new events are looked for while there is online storage: they are sent as they happen.
const SOON_TURN: Duration = Duration::from_secs(1);
/// How long after an event ended it is copied: its last pictures and its best picture are stored by then.
const SETTLE_US: i64 = 10_000_000;
/// How far back a quick look goes, and how often every event is gone over, which also finds a longer one and one missed.
const RECENT_US: i64 = 2 * 3600 * 1_000_000;
const ALL_EVERY: Duration = Duration::from_secs(3600);
const ALL_WHILE_WAITING: Duration = Duration::from_secs(60);
/// Something that waited this long is behind.
const BEHIND_US: i64 = 600_000_000;
const DAY_US: i64 = 86_400_000_000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The server's copies of events.
pub struct Backup {
    shared: Arc<Shared>,
}

/// What the thread shares with the status and the API.
pub struct Shared {
    data: PathBuf,
    /// The settings are read here for a look at a folder, apart from the thread's own connection.
    control: Mutex<Control>,
    state: Mutex<State>,
    wake: Condvar,
    stop: AtomicBool,
    /// A folder is being looked at.
    looking: AtomicBool,
    /// Held while online storage is tried out.
    testing: Mutex<()>,
    /// The key made last, until it is confirmed or the server ends.
    new_key: Mutex<Option<NewKey>>,
    left: Arc<Left>,
}

/// What is known of a key that was shown and not confirmed: not the key.
struct NewKey {
    locks_to: String,
    /// Its last letters.
    last: String,
}

#[derive(Default)]
struct State {
    status: Option<BackupStatus>,
    /// Places to try again at once, with whether a new folder may be made.
    again: BTreeMap<Id, bool>,
    /// A backup key was confirmed.
    new_key: bool,
}

/// How soon the thread starts over after its first failure.
const SOON: Duration = Duration::from_secs(2);

impl State {
    /// The server can't read its own data: no place is said to be fine meanwhile.
    fn fail(&mut self) {
        let now = sw_api::TimeUs::try_from(sw_ingest::wall_clock_us()).ok();
        for place in self.status.iter_mut().flat_map(|s| &mut s.places) {
            if place.state != "off" && place.state != "failing" {
                place.state = "failing".into();
                place.error = Some("server_error".into());
                place.failing_since_us = now;
            }
        }
    }
}

impl Backup {
    /// Starts making copies for the server with data directory `data`, whose recordings `api` can read, its days counted
    /// in `zone`.
    pub fn start(data: &Path, zone: TimeZone, api: &sw_serve::Server) -> Result<Backup> {
        let shared = Arc::new(Shared {
            data: data.to_owned(),
            control: Mutex::new(Control::open(data)?),
            state: Mutex::default(),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            looking: AtomicBool::new(false),
            testing: Mutex::default(),
            new_key: Mutex::default(),
            left: Arc::default(),
        });
        let (own, recorder) = (shared.clone(), api.recorder());
        std::thread::Builder::new()
            .name("backup".into())
            .spawn(move || run(&own, &zone, &recorder))
            .context("starting the backup thread")?;
        api.set_backups(shared.clone());
        Ok(Backup { shared })
    }

    /// The part the status reads.
    pub fn shared(&self) -> Arc<Shared> {
        self.shared.clone()
    }

    /// Tells every thread to end, and waits for none: one may be held by a disk that doesn't answer.
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.wake.notify_all();
    }
}

impl Shared {
    /// The backup part of the server's status; `None` until it was first worked out.
    pub fn status(&self) -> Option<BackupStatus> {
        lock(&self.state).status.clone()
    }
}

impl sw_serve::Backups for Shared {
    fn check(&self, id: &Id, directory: &str, moved: bool) -> sw_control::Result<()> {
        let home =
            lock(&self.control).read(Credential::Owner, "unix", |a| disks::home(&self.data, a))?;
        disks::check(
            &self.looking,
            &self.left,
            &disks::Look {
                directory: directory.into(),
                home,
                queue: queue_path(&self.data),
                moved: moved.then(|| id.as_str().to_owned()),
            },
        )
    }

    fn try_again(&self, id: &Id, new_folder: bool) -> sw_control::Result<BackupPlaceStatus> {
        let mut state = lock(&self.state);
        let status = state
            .status
            .as_ref()
            .and_then(|s| s.places.iter().find(|p| &p.id == id))
            .cloned()
            .ok_or(Error::Unavailable)?;
        state.again.insert(id.clone(), new_folder);
        self.wake.notify_all();
        Ok(status)
    }

    fn test(
        &self,
        store: &BackupPlaceSettings,
        secret: &Secret,
    ) -> sw_control::Result<BackupPlaceTest> {
        let target = target(store, secret.expose().to_owned()).ok_or(Error::Unavailable)?;
        Ok(match online::try_store(self, target)? {
            Ok(check) => BackupPlaceTest {
                can_add: true,
                can_read: check.can_read,
                can_delete: check.can_delete,
                lock: said(check.lock).into(),
                can_lift_lock: check.can_lift,
                lock_refusal: check.lock_refusal,
                upload_bps: check.upload_bps.map(TryInto::try_into).transpose()?,
                clears_copies: check.clears,
                ..Default::default()
            },
            Err(fault) => BackupPlaceTest {
                lock: said(Lock::None).into(),
                error: Some(fault.code().unwrap_or("io_error").into()),
                detail: match fault {
                    Fault::Refused(why) => Some(why),
                    _ => None,
                },
                ..Default::default()
            },
        })
    }

    fn new_key(&self) -> sw_control::Result<BackupKey> {
        let key = Identity::new().map_err(|_| Error::Unavailable)?;
        let text = key.text();
        *lock(&self.new_key) = Some(NewKey {
            locks_to: key.recipient().text(),
            last: text[text.len() - age::LAST..].to_owned(),
        });
        Ok(BackupKey { key: text.into() })
    }

    fn confirm_key(&self, last: &Secret) -> sw_control::Result<BackupKeyMade> {
        let mut new = lock(&self.new_key);
        let key = new.as_ref().ok_or(Error::Rule("not_found"))?;
        if !age::ends_with(&key.last, last.expose()) {
            return Err(Error::Invalid {
                reason: "key_mistyped",
                message: "These aren't the last eight letters of the key.".into(),
                field: Some("last".into()),
            });
        }
        let made_us = sw_ingest::wall_clock_us();
        Queue::open(&queue_path(&self.data))
            .and_then(|queue| queue.set_key(&key.locks_to, made_us))
            .map_err(|_| Error::Unavailable)?;
        *new = None;
        lock(&self.state).new_key = true;
        self.wake.notify_all();
        Ok(BackupKeyMade {
            made_us: made_us.try_into()?,
        })
    }
}

/// The store a place's settings name.
fn target(settings: &BackupPlaceSettings, secret: String) -> Option<Target> {
    let endpoint = settings.endpoint.clone()?;
    Some(Target {
        region: sw_control::backup::store_region(&endpoint, settings.region.as_deref()),
        endpoint,
        bucket: settings.bucket.clone()?,
        key_id: settings.access_key_id.clone()?,
        secret,
    })
}

/// What stands against deleting copies, as the API calls it.
fn said(lock: Lock) -> &'static str {
    match lock {
        Lock::Copies => "copies",
        Lock::Bucket => "bucket",
        Lock::Unseen => "unseen",
        Lock::None => "none",
    }
}

fn queue_path(data: &Path) -> PathBuf {
    data.join("backup.sqlite")
}

/// The thread: tries again a while after anything goes wrong.
fn run(shared: &Shared, zone: &TimeZone, recorder: &sw_serve::Recorder) {
    let mut logged = String::new();
    // Soon at first: while a server starts, its database can be busy for longer than a reader waits.
    let mut rest = SOON;
    while !shared.stop.load(Ordering::Acquire) {
        let started = Instant::now();
        if let Err(error) = Keeper::open(shared, zone, recorder).and_then(|mut k| k.keep()) {
            if started.elapsed() > Duration::from_secs(60) {
                rest = SOON;
            }
            // Not for a moment's trouble: at the second failure in a row.
            if rest > SOON {
                lock(&shared.state).fail();
            }
            let text = format!("{error:#}");
            if text != logged {
                eprintln!("copying events elsewhere: {text}; trying again");
                logged = text;
            }
            sleep(shared, rest);
            rest = (rest * 2).min(Duration::from_secs(60));
        }
    }
}

/// Sleeps for `rest`, or until the server stops or a place is to be tried again.
fn sleep(shared: &Shared, rest: Duration) {
    let state = lock(&shared.state);
    let asleep =
        |s: &mut State| s.again.is_empty() && !s.new_key && !shared.stop.load(Ordering::Acquire);
    drop(shared.wake.wait_timeout_while(state, rest, asleep));
}

/// Everything the thread works with.
struct Keeper<'a> {
    shared: &'a Shared,
    recorder: &'a sw_serve::Recorder,
    zone: &'a TimeZone,
    control: Control,
    queue: Queue,
    /// The configuration as last read, with its version.
    config: Option<(u64, Config)>,
    workers: BTreeMap<Id, Worker>,
    /// When every event was last gone over.
    all: Option<Instant>,
}

/// What the configuration says.
struct Config {
    settings: BackupSettings,
    places: BTreeMap<Id, BackupPlace>,
    home: Arc<Home>,
    disks: Vec<disks::Kept>,
    /// The reference of each place's storage key.
    secrets: BTreeMap<String, String>,
}

impl Config {
    /// Whether events are sent anywhere as they happen.
    fn online(&self) -> bool {
        self.places
            .values()
            .any(|p| p.enabled && p.kind == BACKUP_S3)
    }
}

impl<'a> Keeper<'a> {
    fn open(
        shared: &'a Shared,
        zone: &'a TimeZone,
        recorder: &'a sw_serve::Recorder,
    ) -> Result<Self> {
        Ok(Keeper {
            shared,
            recorder,
            zone,
            control: Control::open(&shared.data)?,
            queue: Queue::open(&queue_path(&shared.data))?,
            config: None,
            workers: BTreeMap::new(),
            all: None,
        })
    }

    fn keep(&mut self) -> Result<()> {
        while !self.shared.stop.load(Ordering::Acquire) {
            self.read_config()?;
            self.look_for_events()?;
            self.try_again()?;
            self.publish()?;
            let online = self.config.as_ref().is_some_and(|(_, c)| c.online());
            sleep(self.shared, if online { SOON_TURN } else { TURN });
        }
        Ok(())
    }

    /// Reads the configuration when something was written to it, and gives each place its worker.
    fn read_config(&mut self) -> Result<()> {
        let version = self
            .control
            .read(Credential::Owner, "unix", |a| a.config_version())?;
        let new_key = std::mem::take(&mut lock(&self.shared.state).new_key);
        if !new_key && self.config.as_ref().is_some_and(|(at, _)| *at == version) {
            return Ok(());
        }
        let data = &self.shared.data;
        let zone = self.zone;
        let config = self.control.read(Credential::Owner, "unix", |a| {
            Ok(Config {
                settings: a.backup_settings()?.value,
                places: a.backup_places()?,
                home: Arc::new(Home::read(data, zone, a)?),
                disks: disks::home(data, a)?,
                secrets: a.backup_secrets()?,
            })
        })?;
        let before = self.config.as_ref().map(|(_, c)| (&c.settings, &c.places));
        if before != Some((&config.settings, &config.places)) {
            self.all = None;
        }
        self.workers.retain(|id, _| config.places.contains_key(id));
        for (id, place) in &config.places {
            let goal = if place.kind == BACKUP_S3 {
                self.online(id, place, &config)?
            } else {
                Goal::Folder(Rules {
                    directory: place.settings.directory.clone().unwrap_or_default(),
                    keep_days: place.settings.keep_days.unwrap_or(1),
                    copying: place.enabled,
                    others: (config.places.keys().filter(|other| *other != id))
                        .map(|other| other.as_str().to_owned())
                        .collect(),
                })
            };
            match self.workers.get(id) {
                Some(worker) => worker.set(goal, config.home.clone(), config.disks.clone()),
                None => {
                    let place = Arguments {
                        queue: queue_path(data),
                        id: id.clone(),
                        server: self.control.installation().clone(),
                        left: self.shared.left.clone(),
                    };
                    let worker = Worker::start(
                        place,
                        goal,
                        config.home.clone(),
                        config.disks.clone(),
                        self.recorder.clone(),
                    )?;
                    self.workers.insert(id.clone(), worker);
                }
            }
        }
        self.config = Some((version, config));
        Ok(())
    }

    /// What a place in online storage is to do.
    fn online(&self, id: &Id, place: &BackupPlace, config: &Config) -> Result<Goal> {
        let settings = &place.settings;
        let reference = config.secrets.get(id.as_str());
        // A key that can't be read is missing: the place says so, and the others go on.
        let secret = reference.and_then(|r| {
            let secrets = FileSecrets::open(&self.shared.data).ok()?;
            secrets.get_backup(r).ok()
        });
        let target = secret.and_then(|secret| target(settings, secret));
        Ok(Goal::Online(Box::new(online::Goal {
            copying: place.enabled,
            keep_days: settings.keep_days.unwrap_or(1),
            // With the page that lies beside the copies: another one is put there when the store is tried out again.
            tried: format!(
                "{target:?} {} {} {}",
                sw_backup::online::PAGE.len(),
                settings.access_key_id.as_deref().unwrap_or_default(),
                reference.map_or("", String::as_str)
            ),
            target,
            locks_to: self.queue.key()?.map(|(locks_to, _)| locks_to),
            full: settings.video != Some(BackupVideo::Small),
            limit_bps: settings.upload_limit_bps.map_or(0, u64::from),
        })))
    }

    /// Queues the events that ended, and settles those that wait and are gone from here or not wanted any more.
    fn look_for_events(&mut self) -> Result<()> {
        let Some((_, config)) = &self.config else {
            return Ok(());
        };
        if config.places.is_empty() {
            return Ok(());
        }
        let now = sw_ingest::wall_clock_us();
        let mut waiting = false;
        for id in config.places.keys() {
            waiting |= self.queue.next(id.as_str(), i64::MAX)?.is_some();
        }
        let every = if waiting {
            ALL_WHILE_WAITING
        } else {
            ALL_EVERY
        };
        let all = self.all.is_none_or(|at| at.elapsed() >= every);
        let reader = StoreReader::open(&config.home.store, &config.home.images)
            .context("reading the event store")?;
        let from = if all { None } else { Some(now - RECENT_US) };
        let events = wanted(&reader, config, from)?;
        let here: HashSet<&str> = events.iter().map(|f| f.event.id.as_str()).collect();
        for (id, place) in &config.places {
            let place_id = id.as_str();
            let oldest = now - i64::from(place.settings.keep_days.unwrap_or(1)) * DAY_US;
            if place.enabled {
                if all {
                    self.queue.bring_back(place_id, oldest)?;
                }
                let known = self.queue.known(place_id, from.unwrap_or(oldest))?;
                let new = events
                    .iter()
                    .filter(|f| f.event.start_us >= oldest && !known.contains(&f.event.id));
                let added = if place.kind == BACKUP_S3 {
                    let new: Vec<_> = new.map(|f| (f.event.clone(), f.open)).collect();
                    !new.is_empty() && self.queue.add_online(place_id, &new, now)? > 0
                } else {
                    let new: Vec<_> = new
                        .filter(|f| !f.open && f.event.end_us <= now - SETTLE_US)
                        .map(|f| f.event.clone())
                        .collect();
                    !new.is_empty() && self.queue.add(place_id, &new, now)? > 0
                };
                if added && let Some(worker) = self.workers.get(id) {
                    worker.wake();
                }
            }
            if !all {
                continue;
            }
            for copy in self.queue.waiting(place_id)? {
                let event = &copy.event;
                if here.contains(event.id.as_str()) && event.start_us >= oldest {
                    continue;
                }
                let there = Uuid::parse_str(&event.id)
                    .ok()
                    .map(|id| reader.incident(id))
                    .transpose()?
                    .flatten();
                // Deleted with its footage, or with its camera, which is what the owner asked for.
                if there.is_none() && config.home.has(&event.camera) {
                    self.queue.missed(copy.id, now)?;
                } else {
                    self.queue.drop_waiting(copy.id)?;
                }
            }
        }
        if all {
            let everything = every_event(&reader)?;
            self.queue.forget(now, &everything)?;
            self.all = Some(Instant::now());
        }
        Ok(())
    }

    /// Wakes the places somebody asked to try again.
    fn try_again(&mut self) -> Result<()> {
        let again = std::mem::take(&mut lock(&self.shared.state).again);
        for (id, new_folder) in again {
            let Some(worker) = self.workers.get(&id) else {
                continue;
            };
            if new_folder && worker.seen().error == Some("folder_gone") {
                self.queue.start_over(id.as_str())?;
                self.all = None;
            }
            worker.try_again();
        }
        Ok(())
    }

    fn publish(&mut self) -> Result<()> {
        self.shared.left.look();
        let Some((_, config)) = &self.config else {
            return Ok(());
        };
        let now = sw_ingest::wall_clock_us();
        let mut places = Vec::new();
        for (id, place) in &config.places {
            let figures = self.queue.figures(id.as_str(), now)?;
            let waiting = self.queue.waiting(id.as_str())?;
            let made = self.queue.made(id.as_str())?;
            let seen = self.workers.get(id).map(Worker::seen).unwrap_or_default();
            let state = state(place.enabled, &seen, figures.waiting_since_us, now);
            let failing = state == "failing";
            let store_place = place.kind == BACKUP_S3;
            let held = store_place && figures.waiting > 0 && self.recorder.watched_from_away();
            let state = match state {
                "ok" | "behind" if held => "making_way",
                state => state,
            };
            let store = match store_place {
                true => self.queue.found(id.as_str())?,
                false => None,
            };
            let unlocked = match store {
                Some(_) => Some(self.queue.unlocked(id.as_str())?.try_into()?),
                None => None,
            };
            places.push(BackupPlaceStatus {
                id: id.clone(),
                state: state.into(),
                error: seen.error.filter(|_| failing).map(str::to_owned),
                error_detail: seen.detail.filter(|_| failing),
                failing_since_us: time(seen.since_us.filter(|_| failing))?,
                next_try_us: time(seen.next_us.filter(|_| failing))?,
                folder: made.and_then(|made| {
                    let directory = place.settings.directory.as_ref()?;
                    Some(Path::new(directory).join(made.name).to_str()?.to_owned())
                }),
                last_copy_us: time(figures.last.as_ref().map(|(at, _)| *at))?,
                last_camera_id: figures.last.and_then(|(_, camera)| camera.try_into().ok()),
                waiting_events: figures.waiting.try_into()?,
                waiting_bytes: figures.waiting_bytes.map(TryInto::try_into).transpose()?,
                waiting_since_us: time(figures.waiting_since_us)?,
                oldest_lost_us: time(
                    waiting
                        .iter()
                        .filter_map(|c| config.home.deleted_at(&c.event))
                        .min(),
                )?,
                missed_events: figures.missed.try_into()?,
                missed_last_us: time(figures.missed_last_us)?,
                stored_events: figures.stored.try_into()?,
                stored_bytes: figures.stored_bytes.try_into()?,
                oldest_copy_us: time(figures.oldest_us)?,
                cleared_early: figures.cleared_early,
                free_bytes: seen.free.map(TryInto::try_into).transpose()?,
                lock: store.as_ref().map(|s| said(s.lock).to_owned()),
                can_lift_lock: store.as_ref().map(|s| s.can_lift),
                lock_refusal: store.and_then(|s| s.lock_refusal),
                unlocked_events: unlocked,
                partial_events: store_place
                    .then(|| figures.partial.try_into())
                    .transpose()?,
            });
        }
        let key_made_us = time(self.queue.key()?.map(|(_, made)| made))?;
        lock(&self.shared.state).status = Some(BackupStatus {
            places,
            key_made_us,
        });
        Ok(())
    }
}

/// A place's state, with when the event that waits longest was queued.
fn state(enabled: bool, seen: &Seen, waiting_since_us: Option<i64>, now_us: i64) -> &'static str {
    if !enabled {
        "off"
    } else if seen.error.is_some() {
        "failing"
    } else if !seen.checked {
        "checking"
    } else if waiting_since_us.is_some_and(|since| now_us - since > BEHIND_US) {
        "behind"
    } else {
        "ok"
    }
}

fn time(us: Option<i64>) -> Result<Option<sw_api::TimeUs>> {
    Ok(us.map(TryInto::try_into).transpose()?)
}

/// Goes over the events of `query`, a page at a time.
fn pages(
    reader: &StoreReader,
    mut query: IncidentQuery,
    mut each: impl FnMut(&IncidentRecord),
) -> Result<()> {
    query.ascending = true;
    loop {
        let (page, next) = reader.incidents(&query)?;
        page.iter().for_each(&mut each);
        match next {
            Some(cursor) => query.cursor = Some(cursor),
            None => return Ok(()),
        }
    }
}

/// An event to be copied.
struct Found {
    event: Event,
    /// It still goes on.
    open: bool,
}

/// The events to be copied, of those since `from`.
fn wanted(reader: &StoreReader, config: &Config, from: Option<i64>) -> Result<Vec<Found>> {
    let settings = &config.settings;
    let kinds: Vec<String> = [
        (!settings.classes.is_empty(), "object"),
        (settings.motion, "motion"),
        (settings.left_objects, "left_object"),
        (settings.left_objects, "object_removed"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, kind)| (*kind).to_owned())
    .collect();
    let mut events = vec![];
    if kinds.is_empty() {
        return Ok(events);
    }
    let query = IncidentQuery {
        cameras: settings.cameras.iter().map(|c| c.as_str().into()).collect(),
        kinds,
        start_us: from,
        ..Default::default()
    };
    pages(reader, query, |record| {
        let row = &record.row;
        if config.home.has(&row.camera) && copied(settings, &row.kind, &row.classes) {
            let end_us = row.end_us.unwrap_or(row.activity_end_us);
            events.push(Found {
                event: Event {
                    id: row.uuid.to_string(),
                    camera: row.camera.clone(),
                    start_us: row.start_us,
                    end_us: end_us.max(row.start_us + 1),
                },
                open: row.end_us.is_none(),
            });
        }
    })?;
    Ok(events)
}

/// Whether an event of this kind with these classes is one the owner wants copied: classes match as an alert rule's do.
fn copied(settings: &BackupSettings, kind: &str, classes: &[(u16, u16)]) -> bool {
    match kind {
        "object" => classes
            .iter()
            .any(|(class, _)| sw_geom::list_covers_class(&settings.classes, *class)),
        "motion" => settings.motion,
        "left_object" | "object_removed" => settings.left_objects,
        _ => false,
    }
}

/// The ID of every event the server has.
fn every_event(reader: &StoreReader) -> Result<HashSet<String>> {
    let mut all = HashSet::new();
    let query = IncidentQuery {
        kinds: ["object", "motion", "left_object", "object_removed"]
            .map(String::from)
            .into(),
        ..Default::default()
    };
    pages(reader, query, |r| {
        all.insert(r.row.uuid.to_string());
    })?;
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_fine_only_once_it_was_seen_to_be() {
        let mut seen = Seen::default();
        assert_eq!(state(true, &seen, None, 0), "checking");
        seen.checked = true;
        assert_eq!(state(true, &seen, None, 0), "ok");
        assert_eq!(state(true, &seen, Some(0), BEHIND_US + 1), "behind");
        seen.error = Some("full");
        assert_eq!(state(true, &seen, None, 0), "failing");
        assert_eq!(state(false, &seen, None, 0), "off");
    }

    #[test]
    fn what_is_copied_follows_the_settings() {
        let settings = BackupSettings::default();
        let object = |class| copied(&settings, "object", &[(class, sw_geom::parent(class))]);
        assert!(object(1) && object(205) && object(303) && object(101));
        // Something recognised that is none of them, and what isn't an object.
        assert!(!object(0) && !copied(&settings, "object", &[]));
        assert!(!copied(&settings, "motion", &[]) && !copied(&settings, "left_object", &[]));
        let motion = BackupSettings {
            classes: vec![],
            motion: true,
            left_objects: true,
            cameras: vec![],
            sound: true,
        };
        assert!(copied(&motion, "motion", &[]) && copied(&motion, "object_removed", &[]));
        assert!(!copied(&motion, "object", &[(1, 1)]));
    }
}
