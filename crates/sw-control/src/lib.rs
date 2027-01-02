//! Durable control state in the recorder's existing SQLite configuration database.
#![deny(missing_docs)]

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, TransactionBehavior, params};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use sw_api::Id;
use thiserror::Error;

/// A control operation failed. Database values and secrets are never included in messages.
#[derive(Clone, Debug, Error)]
pub enum Error {
    /// Storage, clock or entropy unavailable.
    #[error("control state unavailable")]
    Unavailable,
    /// Request failed a contract rule.
    #[error("{0}")]
    Rule(&'static str),
    /// Authentication has been paused for the given number of seconds.
    #[error("rate_limited")]
    Throttled(u64),
    /// Conditional edit failed against the current visible version.
    #[error("stale_version")]
    Stale(Option<u64>),
    /// Request failed a contract rule, with a message naming what failed (public IDs and routes only, never names or
    /// other stored values) and optionally the offending field.
    #[error("{code}")]
    Detail {
        /// The registry code.
        code: &'static str,
        /// What the caller should know, for a person.
        message: String,
        /// The offending field path, when there is one.
        field: Option<String>,
    },
    /// An `invalid_value` refusal with the reason the check found: one reason code per check, documented under
    /// Refusal reasons in `docs/api.md`. Its registry code is always `invalid_value`, so a caller that knows only the
    /// code sees the refusal it always did.
    #[error("invalid_value")]
    Invalid {
        /// The check's reason code.
        reason: &'static str,
        /// What the caller should know, for a person (public IDs and routes only, never names or other stored
        /// values).
        message: String,
        /// The offending field path, when there is one.
        field: Option<String>,
    },
}

impl Error {
    /// The registry code of a rule failure, whether or not it carries a message.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::Rule(code) | Self::Detail { code, .. } => Some(code),
            Self::Invalid { .. } => Some("invalid_value"),
            Self::Throttled(_) => Some("rate_limited"),
            _ => None,
        }
    }

    /// The reason code of an `invalid_value` refusal that has one.
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Invalid { reason, .. } => Some(reason),
            _ => None,
        }
    }

    /// An `invalid_value` refusal for `reason`, saying `message`, about `field` when there is one.
    pub(crate) fn invalid(
        reason: &'static str,
        message: impl Into<String>,
        field: Option<&str>,
    ) -> Self {
        Self::Invalid {
            reason,
            message: message.into(),
            field: field.map(str::to_owned),
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::Unavailable
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::Unavailable
    }
}
impl From<sw_api::ScalarError> for Error {
    fn from(_: sw_api::ScalarError) -> Self {
        Self::Unavailable
    }
}

/// Result of a durable control operation.
pub type Result<T> = std::result::Result<T, Error>;

/// One connection to the installation's durable control state. Open on a blocking worker.
pub struct Control {
    db: Connection,
    /// The database file, for opening further connections.
    path: PathBuf,
    /// How long an operation waits for another connection's write lock.
    busy: Duration,
    installation: Id,
    digest_key: Vec<u8>,
    /// Set while work on a storage directory runs for this connection's writes.
    drive: Arc<std::sync::atomic::AtomicBool>,
    /// Redemption attempts across the installation this minute, shared by every connection.
    redemptions: Arc<Mutex<access::Ceiling>>,
    local_tickets: accounts::LocalTickets,
    app_tickets: accounts::LocalTickets,
    app_asked: accounts::Asked,
    /// The visits to a demo server, shared by every connection.
    visits: visits::Visits,
    /// The newest journal revision committed in this process, shared by every connection to the database.
    journal: JournalHead,
}

/// The newest journal revision committed through any connection this process opened on one control database. An event
/// socket reads the journal only when this has moved past what it has scanned.
#[derive(Clone)]
pub struct JournalHead(Arc<std::sync::atomic::AtomicU64>);
impl JournalHead {
    /// The newest revision known to be committed.
    pub fn get(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }
    fn advance(&self, revision: i64) {
        if let Ok(revision) = u64::try_from(revision) {
            self.0
                .fetch_max(revision, std::sync::atomic::Ordering::AcqRel);
        }
    }
    /// The head shared by every connection to the database at `path`, at least `current`.
    fn shared(path: &Path, current: i64) -> Self {
        use std::{collections::HashMap, sync::Weak};
        type Heads = Mutex<HashMap<PathBuf, Weak<std::sync::atomic::AtomicU64>>>;
        static HEADS: std::sync::OnceLock<Heads> = std::sync::OnceLock::new();
        let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let mut heads = HEADS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        heads.retain(|_, head| head.strong_count() > 0);
        let head = match heads.get(&key).and_then(Weak::upgrade) {
            Some(head) => head,
            None => {
                let head = Arc::new(std::sync::atomic::AtomicU64::new(0));
                heads.insert(key, Arc::downgrade(&head));
                head
            }
        };
        let head = Self(head);
        head.advance(current);
        head
    }
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable)?;
    Ok(bytes)
}

fn id() -> Result<Id> {
    uuid(random::<16>()?)
}

fn uuid(mut bytes: [u8; 16]) -> Result<Id> {
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let n = u128::from_be_bytes(bytes);
    Ok(format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        n >> 96,
        (n >> 80) & 0xffff,
        (n >> 64) & 0xffff,
        (n >> 48) & 0xffff,
        n & 0xffffffffffff
    )
    .try_into()?)
}

fn secret() -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(random::<32>()?))
}

/// Server time between the slots on which event sockets checkpoint skipped history: twelve hours, half the journal's
/// retention, so a connected viewer's cursor never expires.
pub const CHECKPOINT_US: i64 = 43_200_000_000;

/// The checkpoint slot at or before `now`. Slots fall on fixed multiples of `CHECKPOINT_US` of server time, so when a
/// checkpoint is sent, and what it carries, never follow a change the viewer cannot see.
pub fn checkpoint_slot(now: i64) -> i64 {
    now.div_euclid(CHECKPOINT_US) * CHECKPOINT_US
}

/// Current server UTC clock in microseconds.
pub fn now_us() -> Result<i64> {
    let now: i64 = std::time::UNIX_EPOCH
        .elapsed()
        .map_err(|_| Error::Unavailable)?
        .as_micros()
        .try_into()
        .map_err(|_| Error::Unavailable)?;
    #[cfg(feature = "test-fixtures")]
    let now = now + CLOCK_OFFSET.load(std::sync::atomic::Ordering::Relaxed);
    Ok(now)
}

#[cfg(feature = "test-fixtures")]
static CLOCK_OFFSET: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// Test builds only: move the control clock by this many microseconds from the real clock.
#[cfg(feature = "test-fixtures")]
pub fn set_clock_offset(us: i64) {
    CLOCK_OFFSET.store(us, std::sync::atomic::Ordering::Relaxed);
}

impl Control {
    /// Migrate the recorder database in place, leaving archive keys and vault references intact.
    pub fn open(data: &Path) -> Result<Self> {
        let path = data.join("config.db");
        let mut db = Connection::open(&path)?;
        db.busy_timeout(Duration::from_secs(3))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(include_str!("schema.sql"))?;
        tx.execute(
            "INSERT OR IGNORE INTO control_identity VALUES(1,?,?,NULL)",
            params![id()?.as_str(), random::<32>()?.as_slice()],
        )?;
        let (installation, digest_key): (String, Vec<u8>) = tx.query_row(
            "SELECT installation,digest_key FROM control_identity WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let default_analysis_val = policy::default_analysis_settings();
        let default_analysis = serde_json::to_string(&default_analysis_val)?;
        let mut seeded_changes = Vec::new();
        if tx.execute(
            "INSERT OR IGNORE INTO control_items(kind,id,version,value) VALUES('analysis',?,1,?)",
            params![&installation, &default_analysis],
        )? > 0
        {
            seeded_changes.push(serde_json::json!({
                "op": "upsert",
                "entry": {
                    "id": &installation,
                    "version": 1,
                    "resource": {
                        "kind": "analysis",
                        "data": &default_analysis_val,
                    }
                }
            }));
        }
        let missing_cameras: Vec<String> = {
            let mut q = tx.prepare(
                "SELECT c.id FROM control_items c \
                 WHERE c.kind='camera' AND c.value IS NOT NULL \
                 AND NOT EXISTS (SELECT 1 FROM control_items ca WHERE ca.kind='camera_analysis' AND ca.id=c.id) \
                 ORDER BY c.id",
            )?;
            let rows = q.query_map([], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for cam_id in missing_cameras {
            tx.execute(
                "INSERT INTO control_items(kind,id,version,value) VALUES('camera_analysis',?,1,'{}')",
                [&cam_id],
            )?;
            seeded_changes.push(serde_json::json!({
                "op": "upsert",
                "entry": {
                    "id": cam_id,
                    "version": 1,
                    "resource": {
                        "kind": "camera_analysis",
                        "data": {},
                    }
                }
            }));
        }
        viewing::seed(&tx, &installation, &mut seeded_changes)?;
        backup::seed(&tx, &installation, &mut seeded_changes)?;
        modes::seed(&tx, &installation, &mut seeded_changes)?;
        if !seeded_changes.is_empty() {
            let now = now_us()?;
            tx.execute(
                "INSERT INTO control_journal(created,changes) VALUES(?,?)",
                params![now, serde_json::to_string(&seeded_changes)?],
            )?;
        }
        let revision: i64 = tx.query_row(
            "SELECT coalesce(max(revision),0) FROM control_journal",
            [],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(Self {
            db,
            journal: JournalHead::shared(&path, revision),
            path,
            busy: Duration::from_secs(3),
            drive: Default::default(),
            installation: installation.try_into()?,
            digest_key,
            redemptions: Default::default(),
            local_tickets: Default::default(),
            app_tickets: Default::default(),
            app_asked: Default::default(),
            visits: Default::default(),
        })
    }

    /// Another connection to the same database, for reads that must not queue behind this one: in WAL mode a read
    /// neither waits for nor blocks a writer on another connection.
    pub fn reader(&self) -> Result<Self> {
        let db = Connection::open(&self.path)?;
        db.busy_timeout(Duration::from_secs(3))?;
        Ok(Self {
            db,
            path: self.path.clone(),
            busy: Duration::from_secs(3),
            drive: self.drive.clone(),
            installation: self.installation.clone(),
            digest_key: self.digest_key.clone(),
            redemptions: self.redemptions.clone(),
            local_tickets: Default::default(),
            app_tickets: Default::default(),
            app_asked: Default::default(),
            visits: self.visits.clone(),
            journal: self.journal.clone(),
        })
    }

    /// The newest journal revision committed through any connection this process opened on this database.
    pub fn journal_head(&self) -> JournalHead {
        self.journal.clone()
    }

    /// Stable public installation ID, including across upgrades and restarts.
    pub fn installation(&self) -> &Id {
        &self.installation
    }

    /// The installation's volume IDs ([`VolumeIds`]), keyed from its digest key.
    pub fn volume_ids(&self) -> Result<VolumeIds> {
        VolumeIds::new(&self.digest_key)
    }
}

/// The volume IDs `GET /status` gives drives: a keyed digest (HMAC-SHA256) of a drive's
/// identity, so the same drive gives the same ID across restarts and remounts for as long as its identity holds, while
/// nothing about the drive (a volume UUID, a filesystem ID, a device number) can be read or matched from it outside this
/// installation. The key is derived from the installation's random digest key, generated once with the configuration
/// database and kept in it (`control_identity.digest_key` in `config.db`, with the token and pairing digests it already
/// keys), under a label of its own; neither key is ever logged, sent or shown.
pub struct VolumeIds(hmac::Hmac<sha2::Sha256>);

impl VolumeIds {
    fn new(digest_key: &[u8]) -> Result<VolumeIds> {
        use hmac::Mac;
        let key = mac(digest_key, &[b"volume ids"])?;
        Ok(VolumeIds(
            hmac::Hmac::new_from_slice(&key).map_err(|_| Error::Unavailable)?,
        ))
    }

    /// The opaque 32-character ID of the drive with identity `drive`.
    pub fn id(&self, drive: &sw_store::drive::Identity) -> String {
        use hmac::Mac;
        let mut digest = self.0.clone();
        let bytes = drive.bytes();
        digest.update(&(bytes.len() as u64).to_be_bytes());
        digest.update(bytes);
        digest.finalize().into_bytes()[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

impl std::fmt::Debug for VolumeIds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VolumeIds(..)")
    }
}

mod access;
mod analysis;
pub mod backup;
#[cfg(test)]
mod backup_tests;
mod camera_events;
#[cfg(test)]
mod camera_events_tests;
pub mod clip_links;
#[cfg(test)]
mod clip_links_tests;
mod confidence;
#[cfg(test)]
mod confidence_tests;
mod detail_tiles;
#[cfg(test)]
mod detail_tiles_tests;
mod hearing;
mod import_preview;
#[cfg(test)]
mod import_preview_tests;
mod items;
mod local;
mod locations;
mod migrate;
mod mirror;
mod modes;
#[cfg(test)]
mod modes_tests;
pub mod notifications;
mod policy;
mod record_classes;
#[cfg(test)]
mod record_classes_tests;
mod removal;
#[cfg(test)]
mod removal_tests;
mod resources;
mod retention;
#[cfg(test)]
mod retention_tests;
mod search;
#[cfg(test)]
mod search_tests;
mod sound;
#[cfg(test)]
mod sound_tests;
/// Puts what is kept beside an item, and never in it, into it where it is read or sent (sound.rs, talk.rs).
fn beside(db: &Connection, kind: &str, id: &str, value: &mut serde_json::Value) -> Result<()> {
    sound::fill(db, kind, id, value)?;
    backup::fill(db, kind, id, value)?;
    talk::fill(db, kind, id, value)
}
mod states;
#[cfg(test)]
mod states_tests;
mod stills;
#[cfg(test)]
mod stills_tests;
mod talk;
#[cfg(test)]
mod talk_tests;
mod text_overlays;
#[cfg(test)]
mod timed_stills_tests;
pub mod tunnel_keys;
mod viewing;
#[cfg(test)]
mod viewing_tests;
pub mod visits;
pub use local::{
    DroppedCredential, LocalImport, MAX_QUOTA_BYTES, MIN_QUOTA_BYTES, check_quota,
    is_unprintable_display_char, parse_quota, parse_size, sanitize_display_name,
    valid_display_name,
};
pub use pairing::for_host_cookie;
pub use policy::{
    validate_analysis, validate_camera_analysis, validate_mask, validate_outline, validate_zone,
};
pub use record_classes::AnalysisFields;
pub use removal::PendingRemoval;
pub use resources::ResourceKind;
pub use states::{Lifecycle, state_filter};
pub use talk::{Began, NoTalk, SpeakerTarget};
pub mod accounts;
/// Apple device registration and delivery.
pub mod apple_push;
mod copy;
pub mod credentials;
#[cfg(test)]
mod credentials_tests;
mod pairing;
pub mod plans;
#[cfg(test)]
mod plans_tests;
#[cfg(test)]
mod receipts_tests;
pub mod recorder;
pub mod recording;
pub mod secrets;
pub use access::{Authorized, Credential, Prepared};
pub use analysis::AnalysisChange;
pub use camera_events::{CameraEventsPlan, CameraEventsTarget, events_endpoint_key};
pub use import_preview::Dropping;
pub use items::{Collection, Condition};
pub use locations::{CheckedDrives, DriveChecks, open_folder, unwritable_folder};
pub use modes::ModeHistory;
pub use pairing::{Issued, Receipt, Reservation, Settled};
pub use retention::{LocatedLimits, RetentionPlan, RetentionScope, ScopedCamera, StreamLimits};

/// An HMAC-SHA256 key for signing and verifying a single message.
pub struct Sha256Mac(hmac::Hmac<sha2::Sha256>);

impl Sha256Mac {
    /// Create a MAC from a key supplied by the caller.
    pub fn new(key: &[u8]) -> Result<Self> {
        use hmac::Mac;
        Ok(Self(
            hmac::Hmac::new_from_slice(key).map_err(|_| Error::Unavailable)?,
        ))
    }

    /// Sign the message.
    pub fn sign(&self, message: &[u8]) -> [u8; 32] {
        use hmac::Mac;
        self.0
            .clone()
            .chain_update(message)
            .finalize()
            .into_bytes()
            .into()
    }

    /// Verify a message's tag using a constant-time comparison.
    pub fn verify(&self, message: &[u8], tag: &[u8]) -> bool {
        use hmac::Mac;
        self.0
            .clone()
            .chain_update(message)
            .verify_slice(tag)
            .is_ok()
    }
}

fn mac(key: &[u8], parts: &[&[u8]]) -> Result<[u8; 32]> {
    use hmac::{Hmac, Mac};
    let mut digest = Hmac::<sha2::Sha256>::new_from_slice(key).map_err(|_| Error::Unavailable)?;
    for part in parts {
        digest.update(&(part.len() as u64).to_be_bytes());
        digest.update(part);
    }
    Ok(digest.finalize().into_bytes().into())
}

#[cfg(test)]
mod analysis_tests;
#[cfg(test)]
mod left_objects_tests;
#[cfg(test)]
mod mirror_analysis_tests;
#[cfg(test)]
mod notifications_tests;
#[cfg(test)]
mod refusal_tests;
#[cfg(test)]
mod tests;
