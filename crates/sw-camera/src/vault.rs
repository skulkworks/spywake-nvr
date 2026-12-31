//! Secret storage and serialized, bounded login attempts for selected cameras.
use crate::{Error, Login, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::sleep;
use uuid::Uuid;

/// Secret storage keyed only by opaque credential IDs. Implement this for Keychain.
pub trait Secrets: Send + Sync {
    /// Retrieve a password.
    fn get(&self, id: Uuid) -> Result<String>;
    /// Atomically replace a password.
    fn put(&mut self, id: Uuid, password: &str) -> Result<()>;
    /// Remove a password.
    fn delete(&mut self, id: Uuid) -> Result<()>;
    /// Remove every password not in `keep`, with anything else a stopped write left in the store, as far as the
    /// store can list them. Called when the vault opens, before anything can be writing. A store that can't list its
    /// passwords keeps them.
    fn keep_only(&mut self, keep: &HashSet<Uuid>) {
        let _ = keep;
    }
}
/// Volatile secret store.
#[derive(Default)]
pub struct MemorySecrets(HashMap<Uuid, String>);
impl Secrets for MemorySecrets {
    fn get(&self, id: Uuid) -> Result<String> {
        self.0.get(&id).cloned().ok_or(Error::Storage)
    }
    fn put(&mut self, id: Uuid, password: &str) -> Result<()> {
        self.0.insert(id, password.into());
        Ok(())
    }
    fn delete(&mut self, id: Uuid) -> Result<()> {
        self.0.remove(&id);
        Ok(())
    }
}
/// A private directory of atomically replaced, mode 0600 files on Unix.
pub struct FileSecrets(PathBuf);
impl FileSecrets {
    /// Open or create a mode 0700 directory under a trusted parent.
    pub fn open(path: &Path) -> Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        match std::fs::DirBuilder::new().mode(0o700).create(path) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(Error::Storage),
            _ => {}
        }
        let m = path.symlink_metadata().map_err(|_| Error::Storage)?;
        if !m.is_dir() || m.permissions().mode() & 0o077 != 0 {
            return Err(Error::Storage);
        }
        Ok(Self(path.into()))
    }
}
impl Secrets for FileSecrets {
    fn get(&self, id: Uuid) -> Result<String> {
        let p = self.0.join(id.to_string());
        let m = p.symlink_metadata().map_err(|_| Error::Storage)?;
        if !m.is_file() || m.permissions().mode() & 0o077 != 0 || m.nlink() != 1 {
            return Err(Error::Storage);
        }
        let mut f = OpenOptions::new()
            .read(true)
            .mode(0o600)
            .open(p)
            .map_err(|_| Error::Storage)?;
        let open = f.metadata().map_err(|_| Error::Storage)?;
        if open.ino() != m.ino() || open.dev() != m.dev() {
            return Err(Error::Storage);
        }
        let mut value = String::new();
        f.read_to_string(&mut value).map_err(|_| Error::Storage)?;
        Ok(value)
    }
    fn put(&mut self, id: Uuid, password: &str) -> Result<()> {
        let mut f = tempfile::NamedTempFile::new_in(&self.0).map_err(|_| Error::Storage)?;
        f.write_all(password.as_bytes())
            .and_then(|_| f.as_file().sync_all())
            .map_err(|_| Error::Storage)?;
        f.persist(self.0.join(id.to_string()))
            .map_err(|_| Error::Storage)?;
        File::open(&self.0)
            .and_then(|d| d.sync_all())
            .map_err(|_| Error::Storage)
    }
    fn delete(&mut self, id: Uuid) -> Result<()> {
        match std::fs::remove_file(self.0.join(id.to_string())) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(Error::Storage),
        }
    }
    fn keep_only(&mut self, keep: &HashSet<Uuid>) {
        // The directory holds only this store's files: passwords by ID, and temporary files of writes that stopped.
        for entry in std::fs::read_dir(&self.0).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let kept = name
                .to_str()
                .and_then(|n| Uuid::parse_str(n).ok())
                .is_some_and(|id| keep.contains(&id));
            if !kept {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}
/// Public credential metadata.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Credential {
    /// Durable credential identifier.
    pub id: Uuid,
    /// User-assigned display name.
    pub name: String,
    /// Camera account.
    pub username: String,
}
#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    meta: Credential,
    secret_id: Uuid,
    success: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Attempts {
    #[serde(default)]
    pending: Option<[u8; 32]>,
    refused: HashSet<[u8; 32]>,
    scans: HashMap<Uuid, usize>,
    next_ms: i64,
    locked: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Catalog {
    entries: BTreeMap<Uuid, Entry>,
    states: HashMap<String, Attempts>,
    sequence: u64,
    salt: Uuid,
}

fn now_ms() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

struct Journal {
    directory: File,
    root: PathBuf,
}

/// Saved pairs and their refusal history. Use one vault per server.
/// The mutable receiver serializes all login attempts, including attempts from overlapping scans.
pub struct Vault<S> {
    secrets: S,
    catalog: Catalog,
    journal: Option<Journal>,
    pause: Duration,
    limit: usize,
}

impl Vault<FileSecrets> {
    /// Open a durable vault with a lifetime exclusive lock. The directory must be private.
    /// Passwords and refusal reservations survive a crash. A cancelled attempt requires recovery.
    pub fn open_file(path: &Path) -> Result<Self> {
        FileSecrets::open(path)?;
        Self::open(path, FileSecrets::open(&path.join("pairs"))?)
    }
}

impl<S: Secrets> Vault<S> {
    /// Open a durable metadata journal over an existing secret store. Hold its exclusive directory lock until drop.
    pub fn open(path: &Path, secrets: S) -> Result<Self> {
        FileSecrets::open(path)?;
        let directory = File::open(path).map_err(|_| Error::Storage)?;
        directory.try_lock().map_err(|_| Error::Storage)?;
        let mut v = Self::new(secrets);
        let state = path.join("catalog.json");
        let mut fresh = false;
        match std::fs::symlink_metadata(&state) {
            Ok(m) if !m.is_file() || m.nlink() != 1 || m.permissions().mode() & 0o077 != 0 => {
                return Err(Error::Storage);
            }
            Ok(_) => {
                v.catalog = serde_json::from_reader(File::open(state).map_err(|_| Error::Storage)?)
                    .map_err(|_| Error::Storage)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => fresh = true,
            Err(_) => return Err(Error::Storage),
        }
        // A password written whose catalog entry was never saved (the update failed, or the process stopped between
        // them) belongs to no pair: nothing else would ever remove it.
        let keep = v.catalog.entries.values().map(|e| e.secret_id).collect();
        v.secrets.keep_only(&keep);
        v.journal = Some(Journal {
            directory,
            root: path.to_owned(),
        });
        // The salt is written at once, so a digest keyed with it means the same after a restart.
        if fresh {
            v.update(|_| ())?;
        }
        Ok(v)
    }
    /// Create a volatile catalog over the supplied password store.
    pub fn new(secrets: S) -> Self {
        Self {
            secrets,
            catalog: Catalog {
                entries: BTreeMap::new(),
                states: HashMap::new(),
                sequence: 0,
                salt: Uuid::new_v4(),
            },
            journal: None,
            pause: Duration::from_secs(2),
            limit: 2,
        }
    }
    fn update<T>(&mut self, edit: impl FnOnce(&mut Catalog) -> T) -> Result<T> {
        let mut next = self.catalog.clone();
        let output = edit(&mut next);

        if let Some(j) = &self.journal {
            let mut tmp = tempfile::NamedTempFile::new_in(&j.root).map_err(|_| Error::Storage)?;
            serde_json::to_writer(&mut tmp, &next).map_err(|_| Error::Storage)?;
            tmp.as_file().sync_all().map_err(|_| Error::Storage)?;
            tmp.persist(j.root.join("catalog.json"))
                .map_err(|_| Error::Storage)?;
            j.directory.sync_all().map_err(|_| Error::Storage)?;
        }
        self.catalog = next;
        Ok(output)
    }
    /// Set the minimum pause and the per-camera, per-scan failure ceiling.
    pub fn policy(&mut self, pause: Duration, limit: usize) {
        self.pause = pause;
        self.limit = limit;
    }
    /// Replace a pair or edit metadata. Omitting the password preserves the existing secret.
    pub fn put(&mut self, meta: Credential, password: Option<&str>) -> Result<()> {
        let old = self.catalog.entries.get(&meta.id).cloned();
        let existing = old
            .as_ref()
            .map(|o| self.secrets.get(o.secret_id))
            .transpose()?;
        let password = password.or(existing.as_deref()).ok_or(Error::Invalid)?;
        let changed = old
            .as_ref()
            .is_none_or(|e| e.meta.username != meta.username)
            || existing.as_deref() != Some(password);
        let (secret_id, success) = match &old {
            Some(o) if !changed => (o.secret_id, o.success),
            _ => {
                let fresh = Uuid::new_v4();
                self.secrets.put(fresh, password)?;
                (fresh, 0)
            }
        };
        self.update(|c| {
            c.entries.insert(
                meta.id,
                Entry {
                    meta,
                    secret_id,
                    success,
                },
            )
        })?;
        if let Some(o) = old
            && o.secret_id != secret_id
        {
            self.secrets.delete(o.secret_id)?;
        }
        Ok(())
    }
    /// Remove metadata durably before removing the unreferenced secret.
    pub fn delete(&mut self, id: Uuid) -> Result<()> {
        if let Some(e) = self.update(|c| c.entries.remove(&id))? {
            self.secrets.delete(e.secret_id)?;
        }
        Ok(())
    }
    /// Resolve a pinned login without enumerating or attempting other pairs.
    pub fn login(&self, id: Uuid) -> Result<Login> {
        let entry = self.catalog.entries.get(&id).ok_or(Error::Invalid)?;
        Ok(Login::new(
            entry.meta.username.clone(),
            self.secrets.get(entry.secret_id)?,
        ))
    }
    /// Metadata in most-recent-success order, with a stable ID tie-breaker.
    pub fn list(&self) -> Vec<Credential> {
        let mut v: Vec<_> = self.catalog.entries.values().collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.success));
        v.into_iter().map(|e| e.meta.clone()).collect()
    }
    /// Clear a lockout only after explicit operator confirmation of account recovery.
    pub fn unlock(&mut self, camera: &str) -> Result<()> {
        self.update(|c| {
            if let Some(s) = c.states.get_mut(camera) {
                s.locked = false;
                s.pending = None;
            }
        })
    }
    fn fingerprint(&self, login: &Login) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(self.catalog.salt.as_bytes());
        hash.update(login.username.len().to_be_bytes());
        hash.update(login.username.as_bytes());
        hash.update(login.password.as_bytes());
        hash.finalize().into()
    }
    /// A digest of `data` keyed with this vault's salt, which lives only in the vault's own private directory: for a
    /// request that holds a login, so what is kept of the request elsewhere is neither the login nor an unkeyed hash
    /// of it.
    pub fn keyed_digest(&self, data: &[u8]) -> [u8; 32] {
        self.digest_key().digest(data)
    }
    /// The key of [`Self::keyed_digest`], fixed for as long as the vault's directory lasts, to keep beside the vault
    /// so a digest needs no access to it.
    pub fn digest_key(&self) -> DigestKey {
        DigestKey(self.catalog.salt)
    }
    /// Forget a confirmed refusal for this exact camera and saved pair after account repair.
    pub fn clear_refused(&mut self, camera: &str, id: Uuid) -> Result<()> {
        let pair = self.fingerprint(&self.login(id)?);
        self.update(|c| {
            if let Some(state) = c.states.get_mut(camera) {
                state.refused.remove(&pair);
            }
        })
    }
    /// Forget a completed scan's budget, keeping refused pairs and lockouts.
    pub fn finish_scan(&mut self, scan: Uuid) -> Result<()> {
        self.update(|c| {
            for s in c.states.values_mut() {
                s.scans.remove(&scan);
            }
        })
    }
    /// Attempt saved pairs for one explicitly selected camera. A pinned ID disables fallback.
    pub async fn authenticate<F, Fut>(
        &mut self,
        camera: &str,
        scan: Uuid,
        pinned: Option<Uuid>,
        mut check: F,
    ) -> Result<Uuid>
    where
        F: FnMut(Login) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let candidates = self.list();
        let mut refused = false;
        for meta in candidates
            .into_iter()
            .filter(|m| pinned.is_none_or(|p| p == m.id))
        {
            let login = self.login(meta.id)?;
            match self
                .turn(camera, scan, login, Some(meta.id), &mut check)
                .await?
            {
                Turn::Accepted => return Ok(meta.id),
                Turn::Refused => refused = true,
                Turn::Spent => break,
            }
        }
        Err(if refused {
            Error::Refused
        } else {
            Error::NoCredential
        })
    }
    /// Attempt one login that is not saved here, entered for this camera, under the same rules as a saved pair: its
    /// refusal is recorded against the camera exactly as a saved pair's is, so the same entry is never sent to it
    /// again, and the lockout, the pause and the per-scan budget apply. Nothing else is tried.
    pub async fn authenticate_entered<F, Fut>(
        &mut self,
        camera: &str,
        scan: Uuid,
        login: Login,
        mut check: F,
    ) -> Result<()>
    where
        F: FnMut(Login) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        match self.turn(camera, scan, login, None, &mut check).await? {
            Turn::Accepted => Ok(()),
            Turn::Refused => Err(Error::Refused),
            Turn::Spent => Err(Error::NoCredential),
        }
    }
    /// One pair's turn at a camera: skipped when the camera refused it before, or when this scan's budget is spent;
    /// otherwise sent once, with its outcome recorded. `saved` is the pair's ID when it is a saved one.
    async fn turn<F, Fut>(
        &mut self,
        camera: &str,
        scan: Uuid,
        login: Login,
        saved: Option<Uuid>,
        check: &mut F,
    ) -> Result<Turn>
    where
        F: FnMut(Login) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let pause_ms = i64::try_from(self.pause.as_millis()).map_err(|_| Error::Invalid)?;
        let pair = self.fingerprint(&login);
        let empty = Attempts::default();
        let state = self.catalog.states.get(camera).unwrap_or(&empty);
        if state.locked || state.pending.is_some() {
            return Err(Error::Locked);
        }
        if state.refused.contains(&pair) {
            return Ok(Turn::Refused);
        }
        if state.scans.get(&scan).copied().unwrap_or(0) >= self.limit {
            return Ok(Turn::Spent);
        }
        let wait = state.next_ms.saturating_sub(now_ms());
        if wait > 0 {
            sleep(Duration::from_millis(wait.min(pause_ms) as u64)).await;
        }
        // Persist before I/O. Cancellation or process loss cannot grant a free retry.
        self.update(|c| c.states.entry(camera.into()).or_default().pending = Some(pair))?;
        let result = check(login).await;
        self.update(|c| {
            let state = c.states.entry(camera.into()).or_default();
            state.next_ms = now_ms().saturating_add(pause_ms);
            state.locked = matches!(result, Err(Error::Locked));
            state.pending = None;
            if result == Err(Error::Refused) {
                state.refused.insert(pair);
                *state.scans.entry(scan).or_default() += 1;
            }
            if result.is_ok() {
                c.sequence += 1;
                if let Some(e) = saved.and_then(|id| c.entries.get_mut(&id)) {
                    e.success = c.sequence;
                }
            }
        })?;
        match result {
            Ok(()) => Ok(Turn::Accepted),
            Err(Error::Refused) => Ok(Turn::Refused),
            Err(e) => Err(e),
        }
    }
}

/// The key of a vault's keyed digest. Debug formatting redacts it.
#[derive(Clone, Copy)]
pub struct DigestKey(Uuid);
impl DigestKey {
    /// The digest of `data` under this key, as [`Vault::keyed_digest`] makes it.
    pub fn digest(&self, data: &[u8]) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(b"spywake vault keyed digest");
        hash.update(self.0.as_bytes());
        hash.update(data.len().to_be_bytes());
        hash.update(data);
        hash.finalize().into()
    }
}
impl std::fmt::Debug for DigestKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DigestKey([redacted])")
    }
}

/// What one pair's turn at a camera came to.
enum Turn {
    Accepted,
    /// Refused now, or by an earlier turn.
    Refused,
    /// This scan's budget of refusals at the camera is spent: nothing was sent.
    Spent,
}
