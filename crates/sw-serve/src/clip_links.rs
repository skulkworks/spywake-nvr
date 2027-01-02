//! A clip sent with a link: made from the recording, locked here and sent to our service, where a browser opens it with the
//! key that is in the link.
//!
//! - **One at a time.** A clip is read, locked and sent, and the others wait. It is made only for somebody who may send
//!   links and play the camera back, while that stays so ([`make`]), and that is looked at again before it is announced
//!   and whenever sending goes on after a pause.
//! - **The key and the link are passwords.** They are in `clip-links.json`, for the owner's eyes only, as the address to
//!   send to is, and in the answer to whoever made the link or administers the server. They are in no log and no error:
//!   nothing here that holds one has a `Debug`.
//! - **What was locked is sent, and nothing else under that key** ([`lock`]). It waits beside the footage, so sending goes
//!   on after a restart. A clip that was still being made then is made anew, under a new key.
//! - **Our service has the last word** on how many there may be, and on which are still there. It is asked when somebody
//!   looks, and once an hour.
//! - **Nobody who looks waits for a disk.** The links are written down on a thread for that, one version after another
//!   ([`ClipLinks::written`]), and only what may not be forgotten is waited for: a key and its number at the service,
//!   before the link can work. What is done on the drive beside the footage has a time limit.
//!
//! Recording waits for none of this.
mod lock;
mod make;
mod send;
#[cfg(test)]
pub(crate) mod tests;

use crate::{
    PlayableMaker, Shared,
    http::{Proof, transient},
    remote::{
        Begun, Clips, Fault, Limits, Remote, Retry, Used, now, private_load, private_save,
        share_service,
    },
};
use lock::{File, PIECE, locked, pieces};
use make::{Made, Order, Stop, play_bytes};
use send::Refused;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeSet, HashMap},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use sw_api::{
    CLIP_LINK_DAYS, CLIP_LINK_MAX_DURATION_US, ClipLink, ClipLinkProblem, ClipLinkState, Id,
    NewClipLink,
};
use sw_control::{Credential, Error, clip_links::ClipSource};
use sw_media::{StreamKey, StreamKind};
use sw_store::{ArchiveReader, ExportLimits};
use tokio::{sync::OwnedMutexGuard, time::Instant};
use tokio_util::sync::CancellationToken;

const DAY: i64 = 86_400;
/// How often the clock is looked at.
const LOOK: Duration = Duration::from_secs(60);
/// How often our service is asked about this server's clips without anybody looking, how old its answer may be when
/// somebody does, and how long a request waits for it.
const EVERY: Duration = Duration::from_secs(3600);
const FRESH: Duration = Duration::from_secs(15);
const PATIENCE: Duration = Duration::from_secs(3);
/// After something couldn't be sent: the first pause, which doubles each time, and the longest.
const FIRST_PAUSE: Duration = match cfg!(test) {
    true => Duration::from_millis(50),
    false => Duration::from_secs(5),
};
const LONGEST_PAUSE: Duration = Duration::from_secs(600);
/// The service takes a clip's pieces for this long.
const SENDING_ENDS: i64 = DAY;
/// How long one that failed is listed, in seconds.
const FAILED_KEPT: i64 = DAY;
/// How often a file is sent again in part before it counts as not taken.
const ROUNDS: u32 = 5;
/// A clip begins with a whole picture, which may be a while before the moment asked for.
const LEAD_US: u64 = 60_000_000;
/// The most bytes of a clip until the service has said its own number.
const CLIP_BYTES: u64 = 1 << 30;
/// What the description of a clip takes at most, locked.
const ABOUT: u64 = 4096 + 16;
/// Longest wait for the index, and between two checks of the rights while the database is busy.
const FIND_WAIT: Duration = Duration::from_secs(10);
const AGAIN: Duration = Duration::from_millis(250);
/// Longest wait for a drive that deletes a file or gives a piece of one, and for the next picture of a recording.
const DRIVE_WAIT: Duration = Duration::from_secs(20);
const SILENCE: Duration = Duration::from_secs(120);
/// Between two versions of `clip-links.json`, and after one that couldn't be written.
const SAVE_PAUSE: Duration = match cfg!(test) {
    true => Duration::from_millis(20),
    false => Duration::from_secs(3),
};
const SAVE_RETRY: Duration = match cfg!(test) {
    true => Duration::from_millis(50),
    false => Duration::from_secs(30),
};
/// A key that couldn't be written down is given up, as a link that nobody remembers can't be ended.
const NOT_SAVED: &str =
    "The link couldn’t be saved on this server’s disk. Make some room and try again.";
/// For a link that works, and that is all that is wrong with it.
const NO_ORIGINAL: &str = "The original recording couldn’t be sent. The link works.";

/// A file of a clip that is on its way.
#[derive(Clone, Serialize, Deserialize)]
struct Waiting {
    file: File,
    /// Locked, in bytes.
    size: u64,
    /// The pieces that have arrived, from the first on.
    sent: u32,
    /// The service has all of it.
    done: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    /// Waiting to be made, or being made.
    Preparing,
    /// Locked, and on its way.
    Sending,
    /// Nothing is left to be sent.
    Done,
    Failed,
}

/// A clip and its link. It has the key in it, so it has no `Debug`.
#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    id: Id,
    /// The request it came from, so that the same one sent again doesn't make two.
    request: Id,
    user: Id,
    camera: Id,
    /// The camera's lifecycle generation then: another one means that it was disabled since.
    #[serde(default)]
    generation: Option<u64>,
    camera_name: String,
    start_us: i64,
    end_us: i64,
    /// The times that were asked for. The two above are the clip's own once it is made.
    #[serde(default)]
    span: Option<(i64, i64)>,
    /// About how many bytes it will take at the service.
    #[serde(default)]
    expected: u64,
    /// Seconds, as all times but the two above.
    made_at: i64,
    days: u8,
    plays_everywhere: bool,
    /// Whether sound was asked for, and whether there turned out to be none.
    #[serde(default)]
    sound: bool,
    #[serde(default)]
    silent: bool,
    stage: Stage,
    problem: Option<(String, String)>,
    failed_at: Option<i64>,
    key: Option<String>,
    /// The service's own ID for it, what lets this server send to it, and this server's number in that request.
    clip: Option<String>,
    upload: Option<String>,
    number: Option<String>,
    stops_at: Option<i64>,
    /// Since when it seems to have stopped by this server's clock, which may be wrong.
    #[serde(default)]
    over_since: Option<i64>,
    /// The storage location the locked files lie in.
    place: Option<Id>,
    files: Vec<Waiting>,
    opened: u64,
    last_opened_at: Option<i64>,
}

impl Entry {
    /// What the link needs to work: the version for everyone, or else the recording.
    fn first(&self) -> Option<&Waiting> {
        self.files.iter().find(|f| f.file != File::About)
    }

    fn works(&self) -> bool {
        self.clip.is_some()
            && self.stage != Stage::Failed
            && self.first().is_some_and(|first| first.done)
    }

    /// Whether anything of it is still to be made or sent.
    fn on_its_way(&self) -> bool {
        matches!(self.stage, Stage::Preparing | Stage::Sending)
    }

    /// Whether it has nothing more to say at `now`.
    fn over(&self, now: i64) -> bool {
        self.stops_at.is_some_and(|at| at <= now)
            || (self.failed_at).is_some_and(|at| at + FAILED_KEPT <= now)
    }
}

/// `clip-links.json`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    version: u32,
    /// Whether our service last said that this server may send clips.
    offered: bool,
    links: Vec<Entry>,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            version: 1,
            offered: false,
            links: Vec::new(),
        }
    }
}

/// What of a clip is only good until the next restart.
#[derive(Default)]
struct Live {
    /// The sign-in it was asked for with, while the clip is made.
    proof: Option<Proof>,
    cancel: CancellationToken,
    /// Bytes of the piece that is on its way.
    moving: Arc<AtomicU64>,
    tries: u32,
    next: Option<Instant>,
}

struct State {
    saved: Saved,
    /// Counts the changes, so that it is known which of them are written down.
    changes: u64,
    live: HashMap<Id, Live>,
    /// The clips whose locked files nobody needs any more, and the storage locations they lie in.
    left: Vec<(Id, Id)>,
    /// When the service was last asked how this server's clips stand, and how much there may be.
    asked: Option<Instant>,
    room: Option<(Limits, Used)>,
}

/// What was last written down.
#[derive(Default)]
struct Written {
    changes: u64,
    /// The last try failed, which was said.
    failing: bool,
}

pub(crate) struct ClipLinks {
    path: PathBuf,
    state: Mutex<State>,
    maker: RwLock<Option<Arc<dyn PlayableMaker>>>,
    /// Held while the service is asked how the clips stand, so that answers are taken in as they were asked for.
    asking: tokio::sync::Mutex<()>,
    /// Held while the file is written, by the thread that does it.
    writing: Arc<tokio::sync::Mutex<Written>>,
    /// Held while a clip is read from a drive, by the thread that does it: one that hangs there keeps no second one.
    reading: Arc<tokio::sync::Mutex<()>>,
    /// The same for what is done beside the footage, for each storage location.
    drives: Mutex<HashMap<Id, Arc<tokio::sync::Mutex<()>>>>,
    wake: tokio::sync::Notify,
    changed: tokio::sync::Notify,
    tidy: tokio::sync::Notify,
}

/// What came of one step on the way.
enum Step {
    /// Go on with the next one.
    On,
    /// It isn't wanted any more, or nothing is left to do.
    Over,
    /// This server itself is too busy for it. Again in a moment.
    Soon,
    /// Not now, and why. Later again.
    Later(&'static str, Option<u64>),
    /// Never, and why.
    Never(&'static str, String),
}

/// Why it is tried again, or never again, in words.
fn words(code: &str) -> &'static str {
    match code {
        "unreachable" => "Our service can’t be reached. It is tried again by itself.",
        "no_drive" => {
            "The drive with the recordings can’t be read. Sending goes on once it is back."
        }
        "needs_plus" => "This server has no Spywake+ any more.",
        "not_offered" => "Links aren’t available for this server right now.",
        "footage_gone" => "This recording was deleted, or its drive was taken away.",
        "no_space" => "There isn’t enough free space on the drive with the recordings.",
        "not_allowed" => "You can no longer send clips of this camera.",
        "too_late" => "The video couldn’t be sent within a day. Make the link again.",
        "stopped" => "This link was stopped by our service.",
        _ => "The link couldn’t be made. Try again.",
    }
}

/// The service's limits in words, by the names it gives them.
fn limit_words(why: &str, limits: Option<Limits>) -> String {
    match (why, limits) {
        ("clips", Some(Limits { clips, .. })) => {
            format!("There are {clips} links already. End one, or wait until one stops.")
        }
        ("clips", None) => "There are too many links already. End one, or wait until one stops.".into(),
        ("bytes", _) => {
            "The clips sent so far take up all the room there is. End a link, or wait until one stops.".into()
        }
        ("a_day", Some(Limits { a_day, .. })) => {
            format!("This server can make {a_day} new links a day. Try again tomorrow.")
        }
        ("a_day", None) => "No more new links can be made today. Try again tomorrow.".into(),
        ("clip_bytes", _) => "This clip is too large for a link. Choose a shorter one.".into(),
        ("held", _) => {
            "This server can’t send links for now, because a clip was reported. Please write to us.".into()
        }
        _ => "Our service doesn’t take another link right now.".into(),
    }
}

/// A limit as the POST says it: `share_limit`, and which one in `reason`.
pub(crate) struct Limited(pub &'static str, pub String);

/// The limits this server knows, by their names in an answer.
fn known_limit(why: &str) -> &'static str {
    ["clips", "bytes", "a_day", "clip_bytes", "held"]
        .into_iter()
        .find(|known| *known == why)
        .unwrap_or("other")
}

/// Why a new link was refused.
pub(crate) enum Refusal {
    Error(Error),
    /// The recording changes its format at this moment.
    FormatChange(i64),
    Limit(Limited),
}

impl<E: Into<Error>> From<E> for Refusal {
    fn from(error: E) -> Self {
        Self::Error(error.into())
    }
}

fn detail(code: &'static str, message: &str, field: Option<&str>) -> Error {
    Error::Detail {
        code,
        message: message.to_owned(),
        field: field.map(str::to_owned),
    }
}

fn limits(most: Option<Limits>) -> ExportLimits {
    ExportLimits {
        duration_us: CLIP_LINK_MAX_DURATION_US + LEAD_US,
        bytes: most.map_or(CLIP_BYTES, |most| most.clip_bytes),
        gaps: usize::from(crate::export::MAX_GAPS),
    }
}

fn time_us(seconds: i64) -> sw_control::Result<sw_api::TimeUs> {
    let us = seconds.checked_mul(1_000_000).ok_or(Error::Unavailable)?;
    Ok(us.try_into()?)
}

/// The locations footage is read from and a clip may lie beside.
fn places(shared: &Shared) -> Vec<(Id, ArchiveReader)> {
    let open = shared.recorder.locations().unwrap_or_default();
    open.into_iter().map(|l| (l.id, l.reader)).collect()
}

fn place(shared: &Shared, id: &Id) -> Option<ArchiveReader> {
    let mut places = places(shared).into_iter();
    places.find(|(place, _)| place == id).map(|(_, r)| r)
}

/// Where the recording is, or when its format changes, and the turn that `find` was given.
type Found = (
    Result<(Id, ArchiveReader, sw_store::ExportStream), i64>,
    Option<OwnedMutexGuard<()>>,
);

impl ClipLinks {
    pub fn load(data: &Path) -> Self {
        let path = data.join("clip-links.json");
        let saved = match private_load::<Saved>(&path) {
            Ok(saved) if saved.version == 1 => saved,
            Err(Fault::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            _ => {
                eprintln!(
                    "Clips sent with a link: the saved links could not be read. They stop by themselves."
                );
                Saved::default()
            }
        };
        Self {
            path,
            state: Mutex::new(State {
                saved,
                changes: 0,
                live: HashMap::new(),
                left: Vec::new(),
                asked: None,
                room: None,
            }),
            maker: RwLock::default(),
            asking: tokio::sync::Mutex::default(),
            writing: Arc::default(),
            reading: Arc::default(),
            drives: Mutex::default(),
            wake: tokio::sync::Notify::new(),
            changed: tokio::sync::Notify::new(),
            tidy: tokio::sync::Notify::new(),
        }
    }

    pub(crate) fn set_maker(&self, maker: Arc<dyn PlayableMaker>) {
        *self.maker.write().unwrap_or_else(|e| e.into_inner()) = Some(maker);
    }

    fn maker(&self) -> Option<Arc<dyn PlayableMaker>> {
        let maker = self.maker.read().unwrap_or_else(|e| e.into_inner()).clone();
        maker.filter(|maker| maker.available())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Something has changed, and is written down soon.
    fn touch(&self, state: &mut State) {
        state.changes += 1;
        self.changed.notify_one();
    }

    /// Waits until everything that has changed so far is on the disk. A caller that goes away meanwhile changes nothing:
    /// the thread that writes has the turn.
    async fn written(&self) -> Result<(), Fault> {
        let wanted = self.state().changes;
        let mut turn = self.writing.clone().lock_owned().await;
        if turn.changes >= wanted {
            return Ok(());
        }
        let (changes, saved) = {
            let state = self.state();
            (state.changes, state.saved.clone())
        };
        let path = self.path.clone();
        let write = move || {
            let result = private_save(&path, &saved);
            match &result {
                Ok(()) => turn.changes = changes,
                // Said once. What is known is good until the next restart even if the disk is full.
                Err(fault) if !turn.failing => {
                    eprintln!("Clips sent with a link could not be saved: {fault}");
                }
                Err(_) => {}
            }
            turn.failing = result.is_err();
            result
        };
        tokio::task::spawn_blocking(write)
            .await
            .map_err(|_| Fault::State)?
    }

    /// Writes down what has changed, not more often than every few seconds.
    async fn save_up(&self) {
        loop {
            self.changed.notified().await;
            let pause = match self.written().await {
                Ok(()) => SAVE_PAUSE,
                Err(_) => {
                    self.changed.notify_one();
                    SAVE_RETRY
                }
            };
            tokio::time::sleep(pause).await;
        }
    }

    /// Changes a clip, or does nothing when it has been ended meanwhile.
    fn update<T>(&self, id: &Id, change: impl FnOnce(&mut Entry) -> T) -> Option<T> {
        let mut state = self.state();
        let entry = state.saved.links.iter_mut().find(|entry| entry.id == *id)?;
        let changed = change(entry);
        self.touch(&mut state);
        Some(changed)
    }

    /// Has a clip's locked files deleted.
    fn leave(&self, state: &mut State, place: Option<Id>, id: &Id) {
        if let Some(place) = place {
            state.left.push((place, id.clone()));
            self.tidy.notify_one();
        }
    }

    fn entry(&self, id: &Id) -> Option<Entry> {
        let state = self.state();
        state.saved.links.iter().find(|e| e.id == *id).cloned()
    }

    /// Whether anybody can send clips here at all, which is what `GET /v0/info` lists.
    pub fn available(&self, plus: &crate::plus::Plus) -> bool {
        self.state().saved.offered && plus.active()
    }

    /// Whether there are links that work or may still do so. Spywake+ isn't needed to end them.
    pub fn any_out(&self) -> bool {
        let now = now();
        let out = |e: &Entry| e.stage != Stage::Failed && !e.over(now);
        self.state().saved.links.iter().any(out)
    }

    /// Takes away what failed a day ago, and what has stopped. That only this clock says so isn't enough, as it may be
    /// wrong and the key would be lost: such a link is out of sight, and goes once the service doesn't know it any more,
    /// or after a day. True when there is a new one to ask the service about.
    fn forget_old(&self) -> bool {
        let now = now();
        let mut state = self.state();
        let State {
            saved, live, left, ..
        } = &mut *state;
        let (mut changed, mut ask) = (false, false);
        saved.links.retain_mut(|entry| {
            let stays = match (entry.over(now), entry.over_since) {
                (false, None) => return true,
                (false, Some(_)) => {
                    entry.over_since = None;
                    true
                }
                (true, _) if entry.stage == Stage::Failed => false,
                (true, Some(since)) if since <= now && now < since + DAY => return true,
                (true, Some(since)) if since <= now => false,
                (true, _) => {
                    entry.over_since = Some(now);
                    ask = true;
                    true
                }
            };
            changed = true;
            if !stays {
                left.extend(entry.place.take().map(|place| (place, entry.id.clone())));
                if let Some(live) = live.remove(&entry.id) {
                    live.cancel.cancel();
                }
            }
            stays
        });
        if changed {
            self.tidy.notify_one();
            self.touch(&mut state);
        }
        ask
    }

    /// Asks the service how this server's clips stand.
    async fn ask(&self, shared: &Shared) -> Result<(), Fault> {
        let remote = &shared.remote;
        let _one = self.asking.lock().await;
        // Nothing is asked with a number that went to another computer, and none is made for asking.
        if remote.moved_away().is_some() {
            return Err(Fault::Moved);
        }
        // What was there before the question. A clip begun meanwhile may not be in the answer.
        let before: BTreeSet<Id> = {
            let mut state = self.state();
            state.asked = Some(Instant::now());
            let sent = state.saved.links.iter().filter(|e| e.clip.is_some());
            sent.map(|entry| entry.id.clone()).collect()
        };
        let (names, number) = remote.tunnel_registration().await?;
        match names.clips(&number).await {
            Ok(Some(clips)) => {
                self.take_in(clips, &number, &before);
                Ok(())
            }
            Ok(None) => {
                self.offer(false);
                Ok(())
            }
            Err(fault) => {
                if matches!(fault, Fault::NeedsPlus) {
                    shared.plus.refused();
                }
                Err(fault)
            }
        }
    }

    fn offer(&self, offered: bool) {
        let mut state = self.state();
        if state.saved.offered != offered {
            state.saved.offered = offered;
            self.touch(&mut state);
        }
    }

    fn take_in(&self, clips: Clips, number: &str, before: &BTreeSet<Id>) {
        self.offer(true);
        let now = now();
        let mut state = self.state();
        state.room = Some((clips.limits, clips.used));
        let State {
            saved, live, left, ..
        } = &mut *state;
        let mut changed = false;
        saved.links.retain_mut(|entry| {
            let ours = entry.number.as_deref() == Some(number) && before.contains(&entry.id);
            if !ours || entry.stage == Stage::Failed {
                return true;
            }
            let Some(there) = (clips.clips.iter()).find(|c| Some(&c.clip) == entry.clip.as_ref())
            else {
                changed = true;
                // A piece of it may be on its way.
                if let Some(live) = live.remove(&entry.id) {
                    live.cancel.cancel();
                }
                left.extend(entry.place.take().map(|place| (place, entry.id.clone())));
                let over = entry.over(now);
                fail(entry, "stopped", words("stopped").to_owned());
                return !over;
            };
            let said = (there.opened, there.last_opened_at, Some(there.stops_at));
            if said != (entry.opened, entry.last_opened_at, entry.stops_at) {
                (entry.opened, entry.last_opened_at, entry.stops_at) = said;
                changed = true;
            }
            // It works on, whatever this server's clock says.
            if entry.over_since.is_some_and(|since| since != now) {
                entry.over_since = Some(now);
                changed = true;
            }
            true
        });
        if changed {
            self.tidy.notify_one();
            self.touch(&mut state);
        }
    }

    /// Before the links are shown: how they stand, unless the last answer is new enough.
    pub async fn look(&self, shared: &Shared) {
        let ask = self.forget_old();
        let due = {
            let mut state = self.state();
            if ask {
                state.asked = None;
            }
            state.saved.links.iter().any(|entry| entry.clip.is_some())
                && state.asked.is_none_or(|at| at.elapsed() >= FRESH)
        };
        if due {
            // Without an answer the last one stands.
            let _ = tokio::time::timeout(PATIENCE, self.ask(shared)).await;
        }
    }

    /// The clips of `user`, or everybody's, newest first, and who made them.
    fn listed(&self, user: Option<&Id>) -> Vec<(Entry, u64)> {
        let state = self.state();
        let now = now();
        let mine = |entry: &&Entry| user.is_none_or(|user| entry.user == *user) && !entry.over(now);
        let with_moving = |entry: &Entry| {
            let live = state.live.get(&entry.id);
            let moving = live.map_or(0, |live| live.moving.load(Ordering::Relaxed));
            (entry.clone(), moving)
        };
        let links = state.saved.links.iter().rev().filter(mine);
        links.map(with_moving).collect()
    }

    /// What the caller sees: their own links, and an administrator everybody's. The link itself only while they may play
    /// that camera back.
    pub fn seen_by(
        &self,
        a: &sw_control::Authorized<'_>,
        remote: &Remote,
    ) -> sw_control::Result<Vec<ClipLink>> {
        let session = a.session();
        let me = &session.user_id;
        let own = a.admin().is_err().then_some(me);
        let entries = self.listed(own);
        let names = a.names_of(entries.iter().map(|(e, _)| e.user.clone()).collect())?;
        let share = share_service(remote).ok();
        let shown = entries.into_iter().map(|(entry, moving)| {
            let sound = entry.sound && !entry.silent;
            let allowed = a.camera_access(&entry.camera, false, true).is_ok()
                && a.camera_video(&entry.camera).is_ok()
                && (!sound || a.may_hear_recorded(&entry.camera));
            let works = entry.works();
            let link = match (&share, &entry.clip, &entry.key) {
                (Some(share), Some(clip), Some(key)) if works && allowed => {
                    Some(format!("{share}{clip}#{key}").into())
                }
                _ => None,
            };
            let parts = entry.files.iter().filter(|f| f.file != File::About);
            let total: u64 = parts.clone().map(|f| f.size).sum();
            let sent: u64 = parts.map(|f| (u64::from(f.sent) * PIECE).min(f.size)).sum();
            let recording = entry.files.last();
            Ok(ClipLink {
                sound,
                mine: entry.user == *me,
                made_by: names.get(&entry.user).cloned(),
                start_us: entry.start_us.try_into()?,
                end_us: entry.end_us.try_into()?,
                made_at_us: time_us(entry.made_at)?,
                days: entry.days,
                stops_at_us: entry.stops_at.map(time_us).transpose()?,
                state: match entry.stage {
                    Stage::Preparing => ClipLinkState::Preparing,
                    Stage::Failed => ClipLinkState::Failed,
                    _ if works => ClipLinkState::Ready,
                    _ => ClipLinkState::Uploading,
                },
                sent_bytes: (sent + moving).min(total).try_into()?,
                total_bytes: total.try_into()?,
                link,
                original_ready: works && recording.is_some_and(|f| f.done),
                plays_everywhere: entry.plays_everywhere,
                opened: entry.opened.try_into()?,
                last_opened_at_us: entry.last_opened_at.map(time_us).transpose()?,
                problem: (entry.problem).map(|(code, message)| ClipLinkProblem { code, message }),
                id: entry.id,
                camera_id: entry.camera,
                camera_name: entry.camera_name,
            })
        });
        shown.collect()
    }

    /// A new link, or the one that the same request made before. Answers its ID; the work goes on by itself.
    pub async fn create(
        &self,
        shared: &Arc<Shared>,
        proof: Proof,
        new: NewClipLink,
        request: Id,
    ) -> Result<Id, Refusal> {
        let (auth, camera, sound) = (proof.clone(), new.camera_id.clone(), new.sound);
        let (user, source) = shared
            .read(move |c| {
                auth.read_only(c, |a| {
                    Ok((a.session().user_id.clone(), a.clip_source(&camera, sound)?))
                })
            })
            .await?;
        let span = (i64::from(new.start_us), i64::from(new.end_us));
        // The same request again is the same link, and another one under its key a mistake.
        let same = |state: &State| {
            let now = now();
            let mut links = state.saved.links.iter();
            let there = links.find(|e| e.request == request && e.user == user && !e.over(now))?;
            let asked = (
                &there.camera,
                there.days,
                there.span.unwrap_or(span),
                there.sound,
            );
            Some(match asked == (&new.camera_id, new.days, span, new.sound) {
                true => Ok(there.id.clone()),
                false => Err(Error::Rule("idempotency_mismatch")),
            })
        };
        if let Some(there) = same(&self.state()) {
            return Ok(there?);
        }
        let (start, end) = span;
        if start >= end {
            return Err(Error::Rule("invalid_value").into());
        }
        if !CLIP_LINK_DAYS.contains(&new.days) {
            let message = "A link works for 1, 7 or 30 days.";
            return Err(detail("invalid_value", message, Some("days")).into());
        }
        if end.abs_diff(start) > CLIP_LINK_MAX_DURATION_US {
            return Err(Error::Rule("too_large").into());
        }
        if !shared.plus.active() {
            return Err(crate::plus::needed().into());
        }
        if !self.state().saved.offered {
            return Err(detail("links_not_offered", "Links aren’t available yet.", None).into());
        }

        // How much there may be. Without an answer the service says it when the clip is ready.
        let asked = tokio::time::timeout(PATIENCE, self.ask(shared)).await;
        if matches!(asked, Ok(Err(Fault::NeedsPlus))) {
            return Err(crate::plus::needed().into());
        }
        let room = self.state().room.filter(|_| matches!(asked, Ok(Ok(()))));
        let most = room.map(|(limits, _)| limits);
        let found = self
            .find(shared, &source, span, most, new.sound, None)
            .await;
        let limit = |why| Refusal::Limit(Limited(why, limit_words(why, most)));
        let found = match found {
            // Its length was looked at above.
            Err(Error::Rule("too_large")) => return Err(limit("clip_bytes")),
            found => found?,
        };
        let (bytes, heard, as_it_is) = match found {
            (Ok((_, _, mut export)), _) => {
                let (bytes, heard) = (export.content_length, export.sound_bytes());
                let begun = export.begin().map_err(|_| Error::Unavailable)?;
                let as_it_is = begun.is_some_and(|(_, p)| make::plays_as_it_is(&p));
                (bytes, heard, as_it_is)
            }
            (Err(at_us), _) => return Err(Refusal::FormatChange(at_us)),
        };

        let makes = !as_it_is && self.maker().is_some();
        let plays_everywhere = as_it_is || makes;
        // Everything that is sent of it, which is what the service counts.
        let play = match makes {
            true => locked(play_bytes(end.abs_diff(start)) + heard),
            false => 0,
        };
        let expected = locked(bytes) + play + ABOUT;
        if expected > most.map_or(CLIP_BYTES, |most| most.clip_bytes) {
            return Err(limit("clip_bytes"));
        }
        let id: Id = uuid::Uuid::new_v4()
            .hyphenated()
            .to_string()
            .try_into()
            .map_err(|_| Error::Unavailable)?;
        {
            let mut state = self.state();
            if let Some(there) = same(&state) {
                return Ok(there?);
            }
            if let Some((most, used)) = room {
                // Those that wait here aren't among the service's yet.
                let links = state.saved.links.iter();
                let (waiting, wanted) = links
                    .filter(|e| e.clip.is_none() && e.on_its_way())
                    .fold((0, 0), |(n, bytes), e| (n + 1, bytes + e.expected));
                let why = match () {
                    () if used.clips + waiting >= most.clips => Some("clips"),
                    () if used.today + waiting >= most.a_day => Some("a_day"),
                    () if used.bytes + wanted + expected > most.bytes => Some("bytes"),
                    () => None,
                };
                if let Some(why) = why {
                    return Err(limit(why));
                }
            }
            state.saved.links.push(Entry {
                id: id.clone(),
                request,
                user,
                camera: new.camera_id.clone(),
                generation: Some(source.generation),
                camera_name: source.name,
                start_us: start,
                end_us: end,
                span: Some(span),
                expected,
                made_at: now(),
                days: new.days,
                plays_everywhere,
                sound: new.sound,
                silent: heard == 0,
                stage: Stage::Preparing,
                problem: None,
                failed_at: None,
                key: None,
                clip: None,
                upload: None,
                number: None,
                stops_at: None,
                over_since: None,
                place: None,
                files: Vec::new(),
                opened: 0,
                last_opened_at: None,
            });
            let live = Live {
                proof: Some(proof),
                ..Live::default()
            };
            state.live.insert(id.clone(), live);
            self.touch(&mut state);
        }
        self.wake.notify_one();
        if self.written().await.is_err() {
            self.remove(&mut self.state(), &id);
            return Err(Error::Unavailable.into());
        }
        Ok(id)
    }

    /// The recording of the clip, looked up on the footage threads. `turn` is held by the thread as long as it takes, and
    /// comes back with what was found.
    async fn find(
        &self,
        shared: &Shared,
        source: &ClipSource,
        span: (i64, i64),
        most: Option<Limits>,
        sound: bool,
        turn: Option<OwnedMutexGuard<()>>,
    ) -> sw_control::Result<Found> {
        let stream = StreamKey::new(&source.archive, StreamKind::Main);
        let stream = stream.map_err(|_| Error::Unavailable)?;
        let places = places(shared);
        let most = limits(most);
        let find = move || Ok((make::find(places, &stream, span, most, sound)?, turn));
        shared.footage.run(FIND_WAIT, find).await
    }

    /// Does something beside the footage on the footage threads, one thing at a time for each storage location: a drive
    /// that no longer answers keeps one of them, and everybody else waits no longer than this.
    async fn on_drive<T: Send + 'static>(
        &self,
        shared: &Shared,
        place: &Id,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let turn = {
            let mut drives = self.drives.lock().unwrap_or_else(|e| e.into_inner());
            drives.entry(place.clone()).or_default().clone()
        };
        let turn = tokio::time::timeout(DRIVE_WAIT, turn.lock_owned()).await;
        let turn = turn.ok()?;
        let work = move || {
            let _turn = turn;
            Ok(work())
        };
        shared.footage.run(DRIVE_WAIT, work).await.ok()
    }

    /// Ends a link, or stops making it. `user` is whoever may only end their own.
    pub async fn end(&self, shared: &Shared, user: Option<&Id>, id: &Id) -> sw_control::Result<()> {
        // All of it as it is at one moment: it may be announced just now.
        let there = {
            let mut state = self.state();
            let now = now();
            let mine =
                |e: &&Entry| e.id == *id && !e.over(now) && user.is_none_or(|user| e.user == *user);
            let entry = state.saved.links.iter().find(mine).cloned();
            let entry = entry.ok_or(Error::Rule("not_found"))?;
            let there = entry.clip.clone().filter(|_| entry.stage != Stage::Failed);
            if there.is_none() {
                // One without a number at the service is gone with its entry. Should it get one just now, the worker
                // finds nobody waiting for it and ends it.
                self.remove(&mut state, id);
            }
            there.map(|clip| (entry, clip))
        };
        if let Some((entry, clip)) = there {
            self.end_there(shared, &entry, &clip).await?;
            self.remove(&mut self.state(), id);
        }
        self.wake.notify_one();
        // Its key goes with it. If that fails now, it is tried again.
        let _ = self.written().await;
        Ok(())
    }

    /// Forgets a clip, and has its files deleted.
    fn remove(&self, state: &mut State, id: &Id) {
        let links = &mut state.saved.links;
        let Some(at) = links.iter().position(|entry| entry.id == *id) else {
            return;
        };
        let entry = links.remove(at);
        if let Some(live) = state.live.remove(id) {
            live.cancel.cancel();
        }
        self.leave(state, entry.place, id);
        self.touch(state);
    }

    /// Has the service end a clip. Nobody is told that a link has stopped before it has.
    async fn end_there(
        &self,
        shared: &Shared,
        entry: &Entry,
        clip: &str,
    ) -> sw_control::Result<()> {
        if shared.remote.tunnel_id() != entry.number {
            let message = "This link was made before the server’s name moved, so it can’t be ended from here. It stops by itself.";
            return Err(detail("unavailable", message, None));
        }
        let ended = match shared.remote.tunnel_registration().await {
            Ok((names, number)) => names.end_clip(&number, clip).await,
            Err(fault) => Err(fault),
        };
        match ended {
            Ok(true) => Ok(()),
            Err(Fault::RateLimited(seconds)) => Err(Error::Throttled(seconds)),
            Ok(false) | Err(_) => {
                let message = "Our service didn’t answer, so the link still works. Try again in a few minutes.";
                Err(detail("unavailable", message, None))
            }
        }
    }

    /// The next clip to work on: the oldest whose time it is. And when to look again, if one waits for its next try.
    fn next(&self) -> (Option<Id>, Option<Instant>) {
        let state = self.state();
        let now = Instant::now();
        let (mut ready, mut later, mut held) = (None, None, false);
        for entry in &state.saved.links {
            if !entry.on_its_way() {
                continue;
            }
            match state.live.get(&entry.id).and_then(|live| live.next) {
                Some(at) if at > now => {
                    later = Some(later.map_or(at, |l: Instant| l.min(at)));
                    // While nothing can be sent, no other clip is made: they would only fill the drive. One whose own
                    // drive is away holds nobody up.
                    let away = matches!(&entry.problem, Some((code, _)) if code == "no_drive");
                    held |= entry.stage == Stage::Sending && !away;
                }
                _ if entry.stage == Stage::Sending => return (Some(entry.id.clone()), None),
                _ => ready = ready.or(Some(entry.id.clone())),
            }
        }
        match ready.filter(|_| !held) {
            Some(ready) => (Some(ready), None),
            None => (None, later),
        }
    }

    /// Makes and sends one clip after another.
    async fn work(&self, shared: &Arc<Shared>) {
        let client = send::client();
        loop {
            let (next, later) = self.next();
            let Some(id) = next else {
                let wait = later.unwrap_or_else(|| Instant::now() + LOOK);
                tokio::select! {
                    () = self.wake.notified() => {}
                    () = tokio::time::sleep_until(wait) => {}
                }
                continue;
            };
            let step = match self.entry(&id) {
                Some(entry) if entry.stage == Stage::Preparing => self.prepare(shared, entry).await,
                Some(entry) => self.send(shared, client.as_ref(), entry).await,
                None => Step::Over,
            };
            self.took(shared, &id, step).await;
        }
    }

    /// Takes in what came of a step. The clip may have been ended meanwhile, here or by the service, and then nothing of
    /// it counts any more.
    async fn took(&self, shared: &Shared, id: &Id, step: Step) {
        let ended = {
            let mut state = self.state();
            let State { saved, live, .. } = &mut *state;
            let entry = saved.links.iter_mut().find(|e| e.id == *id);
            let Some(entry) = entry.filter(|e| e.on_its_way()) else {
                live.remove(id);
                return;
            };
            match step {
                Step::On => {
                    let live = live.entry(id.clone()).or_default();
                    (live.tries, live.next) = (0, None);
                    // It was needed while the clip was made, and is somebody's sign-in.
                    live.proof = None;
                    if entry.problem.take().is_some() {
                        self.touch(&mut state);
                    }
                    return;
                }
                Step::Over => {
                    live.remove(id);
                    return;
                }
                Step::Soon => {
                    let live = live.entry(id.clone()).or_default();
                    live.next = Some(Instant::now() + AGAIN);
                    return;
                }
                Step::Later(code, seconds) => {
                    let live = live.entry(id.clone()).or_default();
                    let pause =
                        (FIRST_PAUSE * 2u32.saturating_pow(live.tries.min(16))).min(LONGEST_PAUSE);
                    live.tries += 1;
                    live.next = Some(Instant::now() + seconds.map_or(pause, Duration::from_secs));
                    let problem = (code.to_owned(), words(code).to_owned());
                    if entry.problem.as_ref() != Some(&problem) {
                        // Said once, not at every attempt.
                        eprintln!("Clip link {}: {code}", id.as_str());
                        entry.problem = Some(problem);
                        self.touch(&mut state);
                    }
                    return;
                }
                Step::Never(code, message) => {
                    eprintln!("Clip link {}: {code}", id.as_str());
                    live.remove(id);
                    let works = entry.works();
                    if works {
                        // A link that works goes on without the recording.
                        entry.stage = Stage::Done;
                        entry.upload = None;
                        entry.problem = Some((code.to_owned(), NO_ORIGINAL.to_owned()));
                    } else {
                        fail(entry, code, message);
                    }
                    let (place, entry) = (entry.place.take(), entry.clone());
                    if works {
                        // Should the service have ended the link itself, whoever looks next hears of it.
                        state.asked = None;
                    }
                    self.leave(&mut state, place, id);
                    self.touch(&mut state);
                    entry
                }
            }
        };
        if let Some(clip) = (ended.clip.as_ref()).filter(|_| ended.stage == Stage::Failed) {
            // It will never be whole. Without an answer the service clears it away within a day.
            let _ = self.end_there(shared, &ended, clip).await;
        }
    }

    /// Reads the recording, makes the version for everyone and locks it, while whoever asked still may.
    async fn prepare(&self, shared: &Arc<Shared>, entry: Entry) -> Step {
        let never = |code| Step::Never(code, words(code).to_owned());
        if now() >= entry.made_at + SENDING_ENDS {
            return never("too_late");
        }
        let (proof, cancel) = {
            let mut state = self.state();
            if !state.saved.links.iter().any(|e| e.id == entry.id) {
                return Step::Over;
            }
            let live = state.live.entry(entry.id.clone()).or_default();
            (live.proof.clone(), live.cancel.clone())
        };
        let rights = Rights::of(&entry, proof);
        let source = match allowed(shared, &rights).await {
            Ok((source, _)) => source,
            Err(error) => return refused(&error),
        };
        // A thread that still waits for a drive is the only one.
        let Ok(turn) = self.reading.clone().try_lock_owned() else {
            return Step::Later("no_drive", None);
        };
        let most = self.state().room.map(|(limits, _)| limits);
        let span = entry.span.unwrap_or((entry.start_us, entry.end_us));
        let found = self
            .find(shared, &source, span, most, entry.sound, Some(turn))
            .await;
        let ((place, reader, export), turn) = match found {
            Ok((Ok(found), turn)) => (found, turn),
            Ok((Err(_), _)) => return never("failed"),
            Err(Error::Rule("range_gap" | "expired")) => return never("footage_gone"),
            Err(Error::Rule("too_large")) => {
                return Step::Never("share_limit", limit_words("clip_bytes", most));
            }
            Err(_) => return Step::Later("no_drive", None),
        };
        let zone = shared.timezone.read();
        let order = Order {
            id: entry.id.as_str().to_owned(),
            start_us: span.0,
            end_us: span.1,
            camera: entry.camera_name.clone(),
            zone: zone.unwrap_or_else(|e| e.into_inner()).clone(),
        };
        let maker = self.maker();
        let (tell, told) = tokio::sync::oneshot::channel();
        // Stopped as well when nobody waits for it any more, as at the server's end. The thread clears up after itself.
        let stop = cancel.child_token();
        let _stop = stop.clone().drop_guard();
        let read = Arc::new(AtomicU64::new(0));
        let (beside, count) = (reader.clone(), read.clone());
        // A thread of its own: it reads for a while and blocks as long as the drive does.
        let thread = std::thread::Builder::new()
            .name("sw-clip".into())
            .spawn(move || {
                let _turn = turn;
                let maker = maker.as_deref();
                let _ = tell.send(make::make(&order, &beside, export, maker, &stop, &count));
            });
        if thread.is_err() {
            return never("failed");
        }
        let silent = async {
            let mut before = 0;
            loop {
                tokio::time::sleep(SILENCE).await;
                let now = read.load(Ordering::Relaxed);
                if now == before {
                    return;
                }
                before = now;
            }
        };
        let made = tokio::select! {
            made = told => match made {
                Ok(Ok(made)) => made,
                Ok(Err(Stop::Cancelled)) => return Step::Over,
                Ok(Err(Stop::Gone)) => return never("footage_gone"),
                Ok(Err(Stop::NoSpace)) => return never("no_space"),
                Ok(Err(Stop::Failed(why))) => {
                    eprintln!("Clip link {}: {why}", entry.id.as_str());
                    return never("failed");
                }
                Err(_) => return never("failed"),
            },
            error = until_refused(shared, &rights) => return refused(&error),
            () = silent => return Step::Later("no_drive", None),
        };
        // Once more, right before the clip counts as made. A busy database is waited for, as the work is done.
        let may = loop {
            match allowed(shared, &rights).await {
                Err(error) if transient(&error) => tokio::time::sleep(AGAIN).await,
                may => break may,
            }
        };
        let step = match may {
            Err(error) => refused(&error),
            Ok(_) => match self.update(&entry.id, |entry| keep(entry, made, place.clone())) {
                // Ended meanwhile.
                None => Step::Over,
                // Its key has to be there after a restart, or it can never be ended.
                Some(()) => match self.written().await {
                    Ok(()) => return Step::On,
                    Err(_) => return Step::Never("failed", NOT_SAVED.to_owned()),
                },
            },
        };
        self.leave(&mut self.state(), Some(place), &entry.id);
        step
    }

    /// Sends the next part of a clip that is locked: its announcement, a piece, or that a file is whole.
    async fn send(
        &self,
        shared: &Arc<Shared>,
        client: Option<&reqwest::Client>,
        entry: Entry,
    ) -> Step {
        let never = |code| Step::Never(code, words(code).to_owned());
        // What is whole needs nobody any more.
        let Some(waiting) = entry.files.iter().find(|f| !f.done) else {
            let mut state = self.state();
            let found = state.saved.links.iter_mut().find(|e| e.id == entry.id);
            if let Some(entry) = found.filter(|e| e.on_its_way()) {
                (entry.stage, entry.upload, entry.problem) = (Stage::Done, None, None);
                let (place, id) = (entry.place.take(), entry.id.clone());
                self.leave(&mut state, place, &id);
                self.touch(&mut state);
            }
            return Step::Over;
        };
        let Some(client) = client else {
            return never("failed");
        };
        // From its announcement on, the service says when its time is up.
        if entry.clip.is_none() && now() >= entry.made_at + SENDING_ENDS {
            return never("too_late");
        }
        // Before each piece, so that one of them at most goes on after a right was taken away.
        if let Err(error) = allowed(shared, &Rights::of(&entry, None)).await {
            return refused(&error);
        }
        let fault = |fault| match fault {
            Fault::NeedsPlus => {
                shared.plus.refused();
                never("needs_plus")
            }
            Fault::Moved => never("stopped"),
            Fault::RateLimited(seconds) => Step::Later("unreachable", Some(seconds.min(3600))),
            _ => Step::Later("unreachable", None),
        };
        if shared.remote.moved_away().is_some() {
            return never("stopped");
        }
        let (names, number) = match shared.remote.tunnel_registration().await {
            Ok(registered) => registered,
            Err(error) => return fault(error),
        };
        let Some((clip, upload)) = entry.clip.clone().zip(entry.upload.clone()) else {
            let sizes = entry
                .files
                .iter()
                .map(|f| (f.file.name().into(), f.size.into()));
            let sizes: Map<String, Value> = sizes.collect();
            let begun = names.begin_clip(&number, entry.days, sizes.into()).await;
            let new = match begun {
                Ok(Some(Begun::Clip(new))) => new,
                Ok(Some(Begun::Limit(why))) => {
                    let most = self.state().room.map(|(limits, _)| limits);
                    return Step::Never("share_limit", limit_words(&why, most));
                }
                Ok(None) => return never("not_offered"),
                Err(error) => return fault(error),
            };
            let clip = new.clip.clone();
            let kept = self.update(&entry.id, |entry| {
                (entry.clip, entry.upload) = (Some(new.clip), Some(new.upload));
                (entry.number, entry.stops_at) = (Some(number.clone()), Some(new.stops_at));
            });
            if kept.is_none() {
                // Ended while it was being announced.
                let _ = names.end_clip(&number, &clip).await;
                return Step::Over;
            }
            // Before anything of it is sent, so that no link works that isn't known here after a restart.
            return match self.written().await {
                Ok(()) => Step::On,
                Err(_) => Step::Never("failed", NOT_SAVED.to_owned()),
            };
        };
        if entry.number.as_ref() != Some(&number) {
            return never("stopped");
        }
        let file = waiting.file;
        let on = entry
            .place
            .as_ref()
            .and_then(|id| Some((id, place(shared, id)?)));
        let Some((place, reader)) = on else {
            return Step::Later("no_drive", None);
        };
        let (cancel, moving) = {
            let mut state = self.state();
            if !state.saved.links.iter().any(|e| e.id == entry.id) {
                return Step::Over;
            }
            let live = state.live.entry(entry.id.clone()).or_default();
            (live.cancel.clone(), live.moving.clone())
        };
        let piece = async |number: u32| -> Result<(), Step> {
            let (from, name) = (reader.clone(), make::file_name(entry.id.as_str(), file));
            let size = waiting.size;
            // Without the file although the drive is there, it is gone for good.
            let read = move || {
                read_piece(&from, &name, size, number).map_err(|error| {
                    error.kind() == std::io::ErrorKind::NotFound && from.free_bytes().is_ok()
                })
            };
            let data = match self.on_drive(shared, place, read).await {
                Some(Ok(data)) => data,
                Some(Err(true)) => return Err(never("failed")),
                _ => return Err(Step::Later("no_drive", None)),
            };
            let address = share_service(&shared.remote)
                .ok()
                .and_then(|at| at.join(&format!("up/{clip}/{}/{number}", file.name())).ok());
            let Some(address) = address else {
                return Err(never("failed"));
            };
            let sent = send::piece(
                client,
                address,
                &upload,
                data.into(),
                &shared.recorder,
                moving.clone(),
                &cancel,
            );
            sent.await.map_err(|refused| match refused {
                Refused::Unreachable => Step::Later("unreachable", None),
                Refused::Wait(seconds) => Step::Later("unreachable", Some(seconds.min(3600))),
                Refused::TooLate => never("too_late"),
                Refused::Stopped => never("stopped"),
                Refused::Wrong => never("failed"),
                Refused::Cancelled => Step::Over,
            })
        };
        if waiting.sent < pieces(waiting.size) {
            let step = piece(waiting.sent).await;
            // Together, so that whoever looks doesn't see the piece twice or not at all.
            let mut state = self.state();
            moving.store(0, Ordering::Relaxed);
            if let Err(step) = step {
                return step;
            }
            let found = state.saved.links.iter_mut().find(|e| e.id == entry.id);
            let Some(there) = found else {
                return Step::Over;
            };
            for waiting in there.files.iter_mut().filter(|f| f.file == file) {
                waiting.sent += 1;
            }
            // Sent twice after a restart does no harm, so nobody waits for the disk.
            self.touch(&mut state);
            return Step::On;
        }
        for _ in 0..ROUNDS {
            let missing = match names.clip_done(&number, &clip, file.name()).await {
                Ok(Some(missing)) => missing,
                Ok(None) => return never("stopped"),
                Err(error) => return fault(error),
            };
            if missing.is_empty() {
                self.update(&entry.id, |entry| {
                    for waiting in entry.files.iter_mut().filter(|f| f.file == file) {
                        waiting.done = true;
                    }
                });
                return Step::On;
            }
            for number in missing.into_iter().filter(|n| *n < pieces(waiting.size)) {
                let step = piece(number).await;
                moving.store(0, Ordering::Relaxed);
                if let Err(step) = step {
                    return step;
                }
            }
        }
        never("failed")
    }

    /// Keeps up with our service, and deletes what nobody waits for any more.
    async fn keep_up(&self, shared: &Arc<Shared>) {
        let mut key = shared.plus.changed();
        let mut retry = Retry::default();
        let mut due = Instant::now();
        let mut swept: HashMap<Id, Instant> = HashMap::new();
        loop {
            if self.forget_old() {
                due = Instant::now();
            }
            self.sweep(shared, &mut swept).await;
            // A server without Spywake+ says nothing of itself.
            if shared.plus.active() && Instant::now() >= due && retry.due(Instant::now()) {
                match self.ask(shared).await {
                    Ok(()) => {
                        retry = Retry::default();
                        due = Instant::now() + EVERY;
                    }
                    Err(fault) => retry.failed_by(&fault, Instant::now()),
                }
            }
            tokio::select! {
                _ = key.changed() => (due, retry) = (Instant::now(), Retry::default()),
                () = self.tidy.notified() => {}
                () = tokio::time::sleep(LOOK) => {}
            }
        }
    }

    /// Deletes the files of clips that are no longer on their way, left by a server that ended in the middle or by a drive
    /// that was away: on each drive when it is first seen, and then once an hour.
    async fn sweep(&self, shared: &Arc<Shared>, swept: &mut HashMap<Id, Instant>) {
        let left = std::mem::take(&mut self.state().left);
        for (at, id) in left {
            let gone = match place(shared, &at) {
                Some(reader) => {
                    let clear = move || make::clear(&reader, id.as_str());
                    self.on_drive(shared, &at, clear).await
                }
                None => None,
            };
            if gone != Some(true) {
                swept.remove(&at);
            }
        }
        let places = places(shared);
        swept.retain(|id, at| places.iter().any(|(place, _)| place == id) && at.elapsed() < EVERY);
        for (id, reader) in places {
            if swept.contains_key(&id) {
                continue;
            }
            let all = shared.clone();
            let sweep = move || {
                let Ok(names) = reader.names_beside() else {
                    return false;
                };
                let mut left = names.iter().filter(|name| !all.clip_links.wants(name));
                left.all(|name| reader.remove_beside(name).is_ok())
            };
            if self.on_drive(shared, &id, sweep).await == Some(true) {
                swept.insert(id, Instant::now());
            }
        }
    }

    /// Whether a file beside the footage belongs to a clip that is on its way.
    fn wants(&self, name: &str) -> bool {
        let state = self.state();
        let mut links = state.saved.links.iter();
        links.any(|entry| entry.on_its_way() && name.starts_with(entry.id.as_str()))
    }
}

/// What was made, taken over into the clip: from here on only these bytes are sent under its key.
fn keep(entry: &mut Entry, made: Made, place: Id) {
    entry.stage = Stage::Sending;
    entry.key = Some(made.key);
    entry.place = Some(place);
    (entry.start_us, entry.end_us) = (made.start_us, made.end_us);
    entry.plays_everywhere = made.plays_everywhere;
    entry.silent = !made.sound;
    let waiting = |(file, size)| Waiting {
        file,
        size,
        sent: 0,
        done: false,
    };
    entry.files = made.files.into_iter().map(waiting).collect();
}

/// It won't come to anything any more, and its key is good for nothing.
fn fail(entry: &mut Entry, code: &str, message: String) {
    entry.stage = Stage::Failed;
    entry.failed_at = Some(now());
    entry.problem = Some((code.to_owned(), message));
    (entry.key, entry.upload) = (None, None);
}

/// One piece of a locked file. It is as long as it has to be, or an error.
fn read_piece(
    reader: &ArchiveReader,
    name: &str,
    size: u64,
    number: u32,
) -> std::io::Result<Vec<u8>> {
    use std::io::{Seek, SeekFrom};
    let from = u64::from(number) * PIECE;
    let length = size.saturating_sub(from).min(PIECE);
    let mut file = reader.open_beside(name)?;
    if file.metadata()?.len() != size {
        // Not all of it was written before the computer went off.
        return Err(std::io::ErrorKind::NotFound.into());
    }
    file.seek(SeekFrom::Start(from))?;
    let mut data = vec![0; length as usize];
    file.read_exact(&mut data)?;
    Ok(data)
}

/// Whose clip it is, to see whether they still may: by the sign-in it was asked for with as long as there is one, and by
/// the person always.
struct Rights {
    proof: Option<Proof>,
    person: Id,
    camera: Id,
    generation: Option<u64>,
    sound: bool,
}

impl Rights {
    fn of(entry: &Entry, proof: Option<Proof>) -> Self {
        Self {
            proof,
            person: entry.user.clone(),
            camera: entry.camera.clone(),
            generation: entry.generation,
            sound: entry.sound && !entry.silent,
        }
    }
}

/// The camera of a clip, if it may be sent, and until when that is known.
async fn allowed(
    shared: &Shared,
    rights: &Rights,
) -> sw_control::Result<(ClipSource, Option<i64>)> {
    let (proof, person) = (rights.proof.clone(), rights.person.clone());
    let (camera, generation) = (rights.camera.clone(), rights.generation);
    let sound = rights.sound;
    let check = move |c: &mut sw_control::Control| {
        let expires = match proof {
            Some(proof) => proof.recheck(c, |a| Ok(a.expires_us()))?,
            None => None,
        };
        let source = c.recheck(Credential::Owner, "server", |a| {
            a.clip_source_for(&person, &camera, sound)
        })?;
        match generation.is_none_or(|then| then == source.generation) {
            true => Ok((source, expires)),
            false => Err(Error::Rule("camera_disabled")),
        }
    };
    shared.read(check).await
}

/// What a refusal by [`allowed`] means for the clip. A database that is busy is asked again.
fn refused(error: &Error) -> Step {
    match error {
        error if transient(error) => Step::Soon,
        Error::Rule("camera_disabled" | "forbidden" | "not_found" | "unauthenticated") => {
            Step::Never("not_allowed", words("not_allowed").to_owned())
        }
        _ => Step::Never("failed", words("failed").to_owned()),
    }
}

/// Waits until they no longer may: looked at when something has changed, and when their sign-in runs out.
async fn until_refused(shared: &Shared, rights: &Rights) -> Error {
    let mut changes = shared.recorder.access();
    loop {
        changes.borrow_and_update();
        let deadline = match allowed(shared, rights).await {
            Ok((_, expires)) => crate::events::at_server_time(expires),
            Err(error) if transient(&error) => Some(Instant::now() + AGAIN),
            Err(error) => return error,
        };
        let expired = async {
            match deadline {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = expired => {}
            changed = changes.changed() => if changed.is_err() {
                return std::future::pending().await;
            },
        }
    }
}

pub(crate) async fn run(shared: Arc<Shared>) {
    let links = &shared.clip_links;
    tokio::join!(links.work(&shared), links.keep_up(&shared), links.save_up());
}

/// The refusal of a new link as an answer.
pub(crate) fn limited(Limited(why, message): Limited) -> (Error, sw_api::ApiError) {
    let body = sw_api::ApiError {
        code: "share_limit".into(),
        message: message.clone(),
        field: None,
        current_version: None,
        reason: Some(known_limit(why).into()),
    };
    (detail("share_limit", &message, None), body)
}
