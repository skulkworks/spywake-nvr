//! Copies of events kept somewhere else (capability `backup.v1`): what is copied, the places
//! copies go to, and how each place is doing.
use crate::*;
use serde::{Deserialize, Serialize};

/// Most places an installation copies to.
pub const MAX_BACKUP_PLACES: usize = 8;
/// The longest a folder may keep copies, in days.
pub const MAX_BACKUP_KEEP_DAYS: u32 = 3_650;
/// The kind of a place that is a folder on another disk or a network drive.
pub const BACKUP_FOLDER: &str = "folder";

/// The kind of a place that is a bucket in a store that speaks S3 (capability `backup.online.v1`).
pub const BACKUP_S3: &str = "s3";
/// The highest upload limit, in bits a second.
pub const MAX_BACKUP_UPLOAD_BPS: u64 = 10_000_000_000;

/// Which events are copied. Also the PUT body, which gives every field; one added later keeps its value when it is left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BackupSettings {
    /// Class codes: an event is copied when it has one of them, matched as an alert rule's are (a top-level code also
    /// matches its kinds). Empty for none. At most 32, no repeats.
    #[cfg_attr(feature = "schema", schemars(length(max = 32)))]
    pub classes: Vec<u16>,
    /// Whether left and removed objects are copied.
    pub left_objects: bool,
    /// Whether events with only motion are copied.
    pub motion: bool,
    /// Cameras whose events are copied; empty for every camera. At most 256, no repeats. A removed camera's ID stays.
    #[cfg_attr(feature = "schema", schemars(length(max = 256)))]
    pub cameras: Vec<Id>,
    /// Whether copies have the recorded sound (capability `media.sound.recorded`). Yes unless somebody said no.
    #[serde(default = "with_sound")]
    pub sound: bool,
}

fn with_sound() -> bool {
    true
}

impl Default for BackupSettings {
    /// Events with a person, a vehicle or an animal, from every camera.
    fn default() -> Self {
        BackupSettings {
            classes: vec![1, 2, 3],
            left_objects: false,
            motion: false,
            cameras: vec![],
            sound: true,
        }
    }
}

/// Where a place is, by its kind. A `folder` has `directory` and `keep_days`. An `s3` has the others and `keep_days`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BackupPlaceSettings {
    /// The chosen folder, an absolute path. The server makes a folder of its own in it and touches nothing beside that.
    /// It moves only to where the server's folder went: another folder is another place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    /// How many days copies are kept, 1 to 3650. In a folder the server deletes them, the oldest earlier when the disk is
    /// full. In a bucket the owner's own rule there does, and this says what it is set to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 3650)))]
    pub keep_days: Option<u32>,
    /// The store's address, like `https://s3.us-west-004.backblazeb2.com`. `https://` may be left out. `http://` is only
    /// for a store at home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(length(max = 253)))]
    pub endpoint: Option<String>,
    /// The region uploads are signed for; without it the one the address names, or the store's usual one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(length(max = 64)))]
    pub region: Option<String>,
    /// The bucket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(length(max = 100)))]
    pub bucket: Option<String>,
    /// The storage key's ID. The key itself is written with `secret_access_key` and never read back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(length(max = 256)))]
    pub access_key_id: Option<String>,
    /// Whether the server has the storage key. Read only: ignored in a PUT, and not in a settings file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_set: Option<bool>,
    /// `full` (the default) sends the small video and then the full one, `small` only the small one, for a slow line.
    /// An event without a small video sends the full one either way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<BackupVideo>,
    /// The most uploads may use of the line, in bits a second. Left out or 0 for no limit. Half of it counts while
    /// somebody watches from away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_limit_bps: Option<Uint>,
}

/// Which video goes to online storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BackupVideo {
    /// The small one first, then the full one.
    Full,
    /// Only the small one.
    Small,
}

/// A place copies go to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BackupPlace {
    /// The owner's name for it, 1 to 64 characters.
    #[cfg_attr(feature = "schema", schemars(length(min = 1, max = 64)))]
    pub name: String,
    /// A place that is off gets no copies; the ones it has stay, and age clears them as before.
    pub enabled: bool,
    /// What it is, an open string: `folder` (another disk or a network drive) or `s3` (a bucket of the owner's). A client shows the name of a place of a
    /// kind it doesn't know, and offers no changes to it.
    pub kind: String,
    /// Where it is.
    pub settings: BackupPlaceSettings,
}

/// Body of PUT /backup-places/{id}. The settings that belong to another kind are refused.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PutBackupPlace {
    /// See [`BackupPlace`].
    #[cfg_attr(feature = "schema", schemars(length(min = 1, max = 64)))]
    pub name: String,
    /// See [`BackupPlace`].
    pub enabled: bool,
    /// See [`BackupPlace`].
    pub kind: String,
    /// See [`BackupPlace`].
    pub settings: BackupPlaceSettings,
    /// The storage key of an `s3`. Write only. Left out, the server keeps the one it has, as long as `endpoint` and
    /// `access_key_id` stay the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_access_key: Option<Secret>,
}

/// Body of POST /backup-places/{id}/test: a store to try out before it is saved, or the one the place has.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TestBackupPlace {
    /// The store. Only an `s3`'s settings.
    pub settings: BackupPlaceSettings,
    /// As in [`PutBackupPlace`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_access_key: Option<Secret>,
}

/// What trying a store out showed. Everything but `error` and `detail` says nothing while `error` is set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BackupPlaceTest {
    /// A file was added.
    pub can_add: bool,
    /// It came back as it was sent.
    pub can_read: bool,
    /// The key can delete a file that isn't locked.
    pub can_delete: bool,
    /// `copies` (the store locked a file for the server, and wouldn't delete it), `bucket` (a rule of the bucket's own locks
    /// what is in it), `unseen` (the store took the lock, and this key can't show whether it holds) or `none`. An open string.
    pub lock: String,
    /// The key can lift the lock: whoever has it can delete copies all the same.
    pub can_lift_lock: bool,
    /// The store's own word for refusing a lock.
    pub lock_refusal: Option<String>,
    /// How fast the line sent.
    pub upload_bps: Option<Uint>,
    /// Whether a rule of the bucket deletes copies by age; null when this key may not look.
    pub clears_copies: Option<bool>,
    /// Why nothing could be added, as in [`BackupPlaceStatus::error`].
    pub error: Option<String>,
    /// The store's own word for `refused`.
    pub detail: Option<String>,
}

/// Answer of POST /backup-key, given once: the server doesn't keep the key.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BackupKey {
    /// What opens online copies made from now on, 77 characters. Nothing is locked to it before it is confirmed.
    pub key: Secret,
}

/// Body of POST /backup-key/confirm.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ConfirmBackupKey {
    /// The key's last eight letters, typed by whoever kept it. Spaces and capitals don't matter.
    #[cfg_attr(feature = "schema", schemars(length(max = 32)))]
    pub last: Secret,
}

/// Answer of POST /backup-key/confirm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BackupKeyMade {
    /// When online copies began to be locked to it.
    pub made_us: TimeUs,
}

/// How copying is doing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BackupStatus {
    /// Each place, by ID.
    pub places: Vec<BackupPlaceStatus>,
    /// When the backup key online copies are locked to was made; null before there is one.
    pub key_made_us: Option<TimeUs>,
}

/// How a place is doing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BackupPlaceStatus {
    /// The place.
    pub id: Id,
    /// `checking` (since the server started or the place was added, nothing is known of its disk yet), `ok` (nothing waits,
    /// or what waits is being copied), `behind` (something has waited more than ten minutes),
    /// `making_way` (online storage: somebody watches from away, so only what happens now is sent), `failing` (the last try failed, see `error`) or `off`. An open string.
    pub state: String,
    /// Why it is failing, an open string, null otherwise: `not_connected` (the disk or the folder isn't there),
    /// `folder_gone` (the disk is there and the server's folder on it isn't), `not_allowed` (the computer doesn't let
    /// the server use it), `not_writable`, `full`, `not_answering`, `same_drive` (it is on the same disk as the recordings
    /// or the database), `io_error` or `server_error` (the server can't read or write its own data). Online storage has
    /// `auth` (it refuses the key), `not_found` (no such bucket), `connect`, `timeout`, `tls`, `clock` (the computer's time
    /// is wrong), `busy`, `full`, `refused` (see `error_detail`), `needs_credential` (the server hasn't got the storage key)
    /// and `needs_key` (no backup key was confirmed).
    pub error: Option<String>,
    /// The store's own word for `refused`.
    pub error_detail: Option<String>,
    /// Since when it has been failing without a break.
    pub failing_since_us: Option<TimeUs>,
    /// When the next try is, while it is failing.
    pub next_try_us: Option<TimeUs>,
    /// The folder the server made for its copies, null before the first.
    pub folder: Option<String>,
    /// When the newest copy was finished.
    pub last_copy_us: Option<TimeUs>,
    /// The camera of that copy.
    pub last_camera_id: Option<Id>,
    /// Ended events waiting to be copied.
    pub waiting_events: Uint,
    /// About how much they come to, from the copies made so far; null before there are any.
    pub waiting_bytes: Option<Uint>,
    /// Since when the one that waits longest has waited; null when nothing waits.
    pub waiting_since_us: Option<TimeUs>,
    /// When the server deletes the footage of the oldest one waiting, by its age; null when nothing waits or footage is
    /// kept by size alone.
    pub oldest_lost_us: Option<TimeUs>,
    /// Events whose footage was deleted here before they could be copied, over the last 30 days.
    pub missed_events: Uint,
    /// When the newest of those began.
    pub missed_last_us: Option<TimeUs>,
    /// Copies there now.
    pub stored_events: Uint,
    /// Their size.
    pub stored_bytes: Uint,
    /// When the oldest copy there began.
    pub oldest_copy_us: Option<TimeUs>,
    /// Whether the oldest copies went before their time in the last day, because the disk is full.
    pub cleared_early: bool,
    /// The disk's free bytes when last looked at.
    pub free_bytes: Option<Uint>,
    /// Online storage: what trying it out showed when it was last set or tried again, as in [`BackupPlaceTest`]; null before.
    pub lock: Option<String>,
    /// See [`BackupPlaceTest`].
    pub can_lift_lock: Option<bool>,
    /// The store's own word for refusing to lock copies.
    pub lock_refusal: Option<String>,
    /// Copies there with a file the store wasn't seen to lock. For `bucket` that is every one, since its rule says nothing.
    pub unlocked_events: Option<Uint>,
    /// Online storage: of `stored_events`, those with only part of their event. The rest was deleted here before it was sent.
    pub partial_events: Option<Uint>,
}

/// Body of POST /backup-places/{id}/try.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TryBackupPlace {
    /// Make a new folder when the server's is gone from the disk (`folder_gone`), and copy again what is still here.
    /// Without it a place whose folder is gone stays as it is: another disk may be connected in its place.
    #[serde(default)]
    pub new_folder: bool,
}
