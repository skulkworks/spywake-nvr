//! Online storage: the owner's own bucket in a store that speaks S3.
//!
//! A process of its own ([`serve`]) signs in to the store, locks each file with the owner's key and sends it. The server
//! reads the event and says what goes when ([`Ask`]); it hears of every file whether the store has it ([`Say`]). The
//! storage key comes over the stream between them, never as an argument others on the computer could read.
use crate::{
    Fault,
    age::Recipient,
    helper::{LONGEST, Wire},
    s3::{Answer, Limit, Store, Target},
};
use bytes::Bytes;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    io,
    os::unix::net::UnixStream,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
    task::JoinSet,
};

/// The longest file this takes.
pub const LARGEST: usize = LONGEST;
/// How long a copy is locked, from its upload on.
pub const LOCK_DAYS: i64 = 30;
/// The folder of the events in the bucket: the owner's rule there deletes what is in it by age.
pub const EVENTS: &str = "events/";
/// The files that try the store out. Among the events, so that rule clears them too.
const TEST: &str = "events/setup-test/";
/// The page that opens copies with no server, in the bucket beside them.
const PAGE_NAME: &str = "Open a backup.html";
/// The page itself, made by `page/build.sh`.
pub const PAGE: &str = include_str!("../page/open-a-backup.html");
const READ_ME_NAME: &str = "Read me.txt";
/// How many of each there are at most.
const PAGES: u32 = 20;
const READ_ME: &str = "These are copies of events from security cameras, locked with their owner's backup key.

To open them:

1. Download \"Open a backup.html\" (if there are several, the one with the highest number) and the folder of the day you want, which is in \"events\".
2. Open the page in a browser on a computer. It needs no internet and sends nothing anywhere.
3. Choose the folder and type the backup key. It starts with AGE-SECRET-KEY-PQ-1.

Each file is also an ordinary age file: with the program age (version 1.3 or later) and the key in a text file, \"age -d -i key.txt small-01.mp4.age > part.mp4\" opens one.

Without the backup key nobody can open them, the storage company included.
";
/// While files are on their way, the server hears this often that the process is alive.
const STEP: Duration = Duration::from_millis(500);
/// How long uploads go without a lock after the store refused one, before it is asked again.
const LOCKLESS: Duration = Duration::from_secs(3600);
/// Most files under other names when a bucket's lock holds on to a first one.
const NAMES: u32 = 5;
const DAY_US: i64 = 86_400_000_000;

/// What stands against deleting the copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lock {
    /// The store locks each copy for 30 days, as it is asked to, and that was seen to hold.
    Copies,
    /// The bucket has a rule of its own that locks what is in it.
    Bucket,
    /// The store took the lock, and whether it holds couldn't be seen with this key.
    Unseen,
    /// Nothing locks them.
    None,
}

/// What trying a store out showed. It could add files, or it would be a [`Fault`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    /// A file came back as it was sent.
    pub can_read: bool,
    /// The key can delete a file that isn't locked.
    pub can_delete: bool,
    /// See [`Lock`].
    pub lock: Lock,
    /// The key can lift the lock, so whoever has it can delete copies all the same.
    pub can_lift: bool,
    /// Why the store took no lock, in its own word.
    pub lock_refusal: Option<String>,
    /// How fast the line sent, in bits a second.
    pub upload_bps: Option<u64>,
    /// Whether a rule of the bucket deletes what is in [`EVENTS`] by age; none when the key may not look.
    pub clears: Option<bool>,
}

/// To the process.
#[derive(Serialize, Deserialize)]
pub enum Ask {
    /// The store, what locks (none to only try the store out), and the upload limit in bits a second.
    Open {
        /// The store and its key.
        target: Target,
        /// The public half of the owner's key.
        locks_to: Option<String>,
        /// 0 for no limit.
        limit_bps: u64,
    },
    /// Try the store out, with how fast the line is.
    Check {
        /// Whether to measure the line, which takes a few seconds.
        speed: bool,
    },
    /// Another limit from now on.
    Limit(u64),
    /// A file, whose bytes follow.
    Put(Put),
}

/// A file to lock and send.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Put {
    /// The server's number for it.
    pub job: u64,
    /// Its name in the bucket.
    pub object: String,
    /// It goes before large ones.
    pub small: bool,
    /// Whether the store is asked to lock it.
    pub lock: bool,
    /// How many bytes follow.
    pub length: usize,
}

/// From the process.
#[derive(Serialize, Deserialize)]
pub enum Say {
    /// It is still at work.
    Step,
    /// What [`Ask::Check`] showed.
    Checked(Result<Check, Broken>),
    /// The store has confirmed the file, or it couldn't be sent.
    Done(u64, Result<Stored, Broken>),
}

/// A [`Fault`] on its way to the server.
#[derive(Serialize, Deserialize)]
pub struct Broken(Wire);
impl From<&Fault> for Broken {
    fn from(fault: &Fault) -> Broken {
        Broken(fault.into())
    }
}
impl From<Broken> for Fault {
    fn from(broken: Broken) -> Fault {
        broken.0.into()
    }
}

/// A file the store confirmed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    /// The name it has.
    pub object: String,
    /// Its size, locked.
    pub size: u64,
    /// Its checksum; none for one that was there already from before a restart.
    pub sha256: Option<[u8; 32]>,
    /// When the store's lock on it ends, when it took one.
    pub locked_until_us: Option<i64>,
    /// The store refused to lock it, with its word for why. It has the file all the same.
    pub lock_refusal: Option<String>,
}

fn now_us() -> i64 {
    jiff::Timestamp::now().as_microsecond()
}

/// Whether an answer says the file that is there can't be replaced.
fn held(answer: &Answer) -> bool {
    matches!(answer.status, 409 | 412)
        || answer.code.contains("Locked")
        || answer.code.contains("ObjectLock") && answer.status == 403
}

/// Whether a refusal of a locked upload can be about the lock. A busy or full store, a wrong clock, bucket or key, and an
/// upload that broke have nothing to do with it.
fn about_lock(answer: &Answer) -> bool {
    let broke = [
        "RequestTimeout",
        "IncompleteBody",
        "BadDigest",
        "XAmzContentSHA256Mismatch",
        "EntityTooLarge",
    ];
    match (answer.status, answer.code.as_str()) {
        (_, code) if code.contains("ObjectLock") => true,
        // The header isn't known there.
        (501, _) => true,
        // Also what a key gets that may add files and not lock them.
        (403, "" | "AccessDenied") => true,
        (400, code) => matches!(answer.fault(), Fault::Refused(_)) && !broke.contains(&code),
        _ => false,
    }
}

/// A sender: the store, the key that locks, and whether the store takes locks.
#[derive(Clone)]
struct Sender {
    store: Store,
    recipient: Option<Recipient>,
    /// When the store last refused a lock, and its word for it.
    refused: Arc<Mutex<Option<(Instant, String)>>>,
}

impl Sender {
    fn refusal(&self) -> Option<String> {
        let refused = self.refused.lock().unwrap_or_else(|e| e.into_inner());
        let recent = refused.as_ref().filter(|(at, _)| at.elapsed() < LOCKLESS);
        recent.map(|(_, why)| why.clone())
    }

    /// Sends a file, once more when the line dropped it: a kept connection may have been closed meanwhile.
    async fn send(
        &self,
        object: &str,
        body: &Bytes,
        until_us: Option<i64>,
        small: bool,
    ) -> Result<Answer, Fault> {
        match self.store.put(object, body.clone(), until_us, small).await {
            Err(Fault::Connect) => self.store.put(object, body.clone(), until_us, small).await,
            other => other,
        }
    }

    async fn put(&self, put: &Put, plain: Vec<u8>) -> Result<Stored, Fault> {
        let recipient = self.recipient.as_ref().ok_or(Fault::Stopped)?;
        let sealed = recipient
            .seal(&plain)
            .map_err(|e| Fault::Disk(io::Error::other(e)))?;
        drop(plain);
        let body = Bytes::from(sealed);
        let mut stored = Stored {
            object: put.object.clone(),
            size: body.len() as u64,
            sha256: Some(Sha256::digest(&body).into()),
            locked_until_us: None,
            lock_refusal: self.refusal().filter(|_| put.lock),
        };
        let until = now_us() + LOCK_DAYS * DAY_US;
        let mut lock = (put.lock && stored.lock_refusal.is_none()).then_some(until);
        for n in 2..=NAMES + 1 {
            let mut answer = self.send(&stored.object, &body, lock, put.small).await?;
            // A copy that isn't locked is better than none, and the owner is told.
            if !answer.ok() && !held(&answer) && lock.is_some() && about_lock(&answer) {
                let why = said(&answer);
                let bare = self.send(&stored.object, &body, None, put.small).await?;
                if bare.ok() {
                    let mut refused = self.refused.lock().unwrap_or_else(|e| e.into_inner());
                    *refused = Some((Instant::now(), why.clone()));
                    stored.lock_refusal = Some(why);
                    lock = None;
                }
                answer = bare;
            }
            if answer.ok() {
                stored.locked_until_us = lock;
                return Ok(stored);
            }
            if !held(&answer) {
                answer.or_fault()?;
                continue;
            }
            // The bucket's lock keeps the first file: sent before a restart, and never heard of.
            let there = self.store.head(&stored.object).await?;
            let size = there.header("content-length").and_then(|l| l.parse().ok());
            if there.ok() && size == Some(stored.size) {
                stored.sha256 = None;
                return Ok(stored);
            }
            stored.object = another(&put.object, n);
        }
        Err(Fault::Refused("ObjectLocked".into()))
    }

    /// Puts the page and the note beside the copies, unless they are there. Where the bucket's lock holds on to an older
    /// one, the new one gets a number behind its name. The one with the highest number is always the newest.
    async fn leave_page(&self) -> Result<(), Fault> {
        let numbered = |name: &str, n: u32| match name.rsplit_once('.') {
            Some((name, kind)) if n > 1 => format!("{name} {n}.{kind}"),
            _ => name.to_owned(),
        };
        for (name, text) in [(PAGE_NAME, PAGE), (READ_ME_NAME, READ_ME)] {
            let mut n = 1;
            let mut there = self.store.head(name).await?;
            while there.ok() && n < PAGES {
                let next = self.store.head(&numbered(name, n + 1)).await?;
                if !next.ok() {
                    break;
                }
                (n, there) = (n + 1, next);
            }
            let size = there.header("content-length").and_then(|l| l.parse().ok());
            if there.ok() && size == Some(text.len() as u64) {
                continue;
            }
            let body = Bytes::from_static(text.as_bytes());
            for n in n..=PAGES {
                let answer = self.send(&numbered(name, n), &body, None, true).await?;
                if !held(&answer) {
                    answer.or_fault()?;
                    break;
                }
            }
        }
        Ok(())
    }

    /// Adds a file, reads it back, tries to lock one and to delete each, and looks how fast the line is.
    async fn check(&self, speed: bool) -> Result<Check, Fault> {
        let store = &self.store;
        let mark = crate::s3::hex(&random::<8>()?);
        let body = Bytes::from(format!("A test of this storage: {mark}"));

        let bare = format!("{TEST}{mark}.txt");
        let added = self.send(&bare, &body, None, true).await?.or_fault()?;
        let back = store.get(&bare).await?;
        let can_read = back.ok() && back.body == body;
        let own_rule = back.header("x-amz-object-lock-mode").is_some();
        let deleted = store.delete(&bare, version(&added), false).await?;
        let can_delete = deleted.ok();
        let bucket = own_rule || (!deleted.ok() && deleted.code.contains("Locked"));

        let mut check = Check {
            can_read,
            can_delete,
            lock: if bucket { Lock::Bucket } else { Lock::None },
            can_lift: false,
            lock_refusal: None,
            upload_bps: None,
            clears: store.clears(EVENTS).await?,
        };
        if bucket {
            let lifted = store.delete(&bare, version(&added), true).await?;
            check.can_lift = lifted.ok();
        } else {
            let locked = format!("{TEST}{mark}-locked.txt");
            let until = Some(now_us() + DAY_US);
            let answer = self.send(&locked, &body, until, true).await?;
            if answer.ok() {
                let shown = store.head(&locked).await?;
                let shown = shown.header("x-amz-object-lock-mode").is_some();
                let kept = !store.delete(&locked, version(&answer), false).await?.ok();
                check.lock = match (kept, shown || can_delete) {
                    (true, true) => Lock::Copies,
                    // A key that can't delete anything is refused either way.
                    (true, false) => Lock::Unseen,
                    (false, _) => Lock::None,
                };
                if kept {
                    let lifted = store.delete(&locked, version(&answer), true).await?;
                    check.can_lift = lifted.ok();
                }
            } else if about_lock(&answer) || held(&answer) {
                check.lock_refusal = Some(said(&answer));
            } else {
                answer.or_fault()?;
            }
        }
        if speed {
            check.upload_bps = self.speed(&mark).await?;
        }
        Ok(check)
    }

    /// How fast the line sends: a little first, and more when that was quick.
    async fn speed(&self, mark: &str) -> Result<Option<u64>, Fault> {
        let mut bps = None;
        for (n, kb) in [512usize, 4096].into_iter().enumerate() {
            let mut noise = vec![0; kb * 1024];
            getrandom::fill(&mut noise).map_err(|_| no_randomness())?;
            let object = format!("{TEST}{mark}-speed-{n}.bin");
            let started = Instant::now();
            let bits = noise.len() as f64 * 8.0;
            let sent = self.send(&object, &noise.into(), None, false).await?;
            let took = started.elapsed();
            if !sent.ok() {
                return Ok(bps);
            }
            bps = Some((bits / took.as_secs_f64().max(0.001)) as u64);
            let _ = self.store.delete(&object, version(&sent), false).await;
            if took > Duration::from_secs(1) {
                break;
            }
        }
        Ok(bps)
    }
}

fn version(answer: &Answer) -> Option<&str> {
    answer
        .header("x-amz-version-id")
        .filter(|v| *v != "null" && !v.is_empty())
}

/// The store's own word for a refusal.
fn said(answer: &Answer) -> String {
    match answer.code.as_str() {
        "" => answer.status.to_string(),
        code => code.to_owned(),
    }
}

/// `full-03-2.mp4.age` for `full-03.mp4.age`.
fn another(object: &str, n: u32) -> String {
    let folder = object.rfind('/').map_or(0, |i| i + 1);
    match object[folder..].find('.') {
        Some(dot) => {
            let (name, kind) = object.split_at(folder + dot);
            format!("{name}-{n}{kind}")
        }
        None => format!("{object}-{n}"),
    }
}

fn no_randomness() -> Fault {
    Fault::Disk(io::Error::other("no randomness"))
}

fn random<const N: usize>() -> Result<[u8; N], Fault> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| no_randomness())?;
    Ok(bytes)
}

async fn receive<T: DeserializeOwned>(stream: &mut (impl AsyncReadExt + Unpin)) -> io::Result<T> {
    let mut length = [0; 4];
    stream.read_exact(&mut length).await?;
    let text = bytes(stream, u32::from_le_bytes(length) as usize).await?;
    Ok(serde_json::from_slice(&text)?)
}

async fn bytes(stream: &mut (impl AsyncReadExt + Unpin), length: usize) -> io::Result<Vec<u8>> {
    if length > LONGEST {
        return Err(io::Error::other("a message is too long"));
    }
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes).await?;
    Ok(bytes)
}

/// The process: does what the server asks over `stream` until the server closes it or ends.
pub fn serve(stream: UnixStream) -> io::Result<()> {
    stream.set_nonblocking(true)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        match work(tokio::net::UnixStream::from_std(stream)?).await {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(()),
            other => other,
        }
    })
}

async fn work(stream: tokio::net::UnixStream) -> io::Result<()> {
    let (mut from, mut to) = stream.into_split();
    // Read apart from the rest: a message that is half in can't be left.
    let (asks, mut asked) = mpsc::channel::<io::Result<(Ask, Vec<u8>)>>(1);
    tokio::spawn(async move {
        loop {
            let ask = async {
                let ask = receive::<Ask>(&mut from).await?;
                let body = match &ask {
                    Ask::Put(put) => bytes(&mut from, put.length).await?,
                    _ => vec![],
                };
                Ok((ask, body))
            }
            .await;
            let last = ask.is_err();
            if asks.send(ask).await.is_err() || last {
                return;
            }
        }
    });
    // Written apart as well: a server that is busy sending a file doesn't read, and would wait for ever if nothing here read
    // that file until it did. What is said waits its turn, but never more than one step.
    let (says, mut said) = mpsc::unbounded_channel::<Say>();
    let (steps, mut stepped) = mpsc::channel::<()>(1);
    tokio::spawn(async move {
        loop {
            let say = tokio::select! {
                biased;
                Some(say) = said.recv() => say,
                Some(()) = stepped.recv() => Say::Step,
                else => return,
            };
            // The reading side notices that the server is gone.
            if tell(&mut to, &say).await.is_err() {
                return;
            }
        }
    });
    let mut sender: Option<Sender> = None;
    let mut jobs: JoinSet<Say> = JoinSet::new();
    let mut step = tokio::time::interval(STEP);
    loop {
        let say = tokio::select! {
            ask = asked.recv() => {
                let Some(ask) = ask else { return Ok(()) };
                let (ask, body) = ask?;
                let now = sender.clone();
                match (ask, now) {
                    (Ask::Open { target, locks_to, limit_bps }, _) => {
                        let recipient = locks_to
                            .map(|text| Recipient::parse(&text))
                            .transpose()
                            .map_err(io::Error::other)?;
                        let store = Store::new(target, Limit::new(limit_bps)).map_err(io::Error::other)?;
                        sender = Some(Sender { store, recipient, refused: Arc::default() });
                    }
                    (Ask::Limit(bps), Some(sender)) => sender.store.limit.set(bps),
                    (Ask::Check { speed }, Some(sender)) => {
                        jobs.spawn(async move {
                            let check = sender.check(speed).await;
                            // Only where copies go: trying out a store leaves nothing but its tests.
                            let left = match &check {
                                Ok(_) if sender.recipient.is_some() => sender.leave_page().await,
                                _ => Ok(()),
                            };
                            let check = left.and(check);
                            Say::Checked(check.map_err(|fault| (&fault).into()))
                        });
                    }
                    (Ask::Put(put), Some(sender)) => {
                        jobs.spawn(async move {
                            let stored = sender.put(&put, body).await;
                            Say::Done(put.job, stored.map_err(|fault| (&fault).into()))
                        });
                    }
                    (_, None) => return Err(io::Error::other("no store was opened")),
                }
                continue;
            }
            Some(done) = jobs.join_next() => done.map_err(io::Error::other)?,
            _ = step.tick(), if !jobs.is_empty() => {
                let _ = steps.try_send(());
                continue;
            }
        };
        let _ = says.send(say);
    }
}

async fn tell(to: &mut (impl AsyncWriteExt + Unpin), say: &Say) -> io::Result<()> {
    let text = serde_json::to_vec(say)?;
    let length = u32::try_from(text.len()).map_err(io::Error::other)?;
    to.write_all(&length.to_le_bytes()).await?;
    to.write_all(&text).await
}

#[cfg(test)]
#[path = "online/tests.rs"]
mod tests;
