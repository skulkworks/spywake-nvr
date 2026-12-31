//! Copies of events (capabilities `backup.v1` and `backup.online.v1`): writes of the places they go to, whose folder is
//! looked at before anything is stored, trying online storage out before it is saved, trying a place again at once, and the
//! backup key. Their reads, and what is copied, are ordinary resources (`resources.rs`).
//!
//! A storage key goes into its own private file before the write, as a notification channel's settings do, and neither it nor
//! the backup key is in a receipt, an error or the log.
use super::{credentials::discard, *};
use sw_api::{
    BackupKey, BackupKeyMade, BackupPlace, BackupPlaceSettings, BackupPlaceStatus, BackupPlaceTest,
    ConfirmBackupKey, PutBackupPlace, Secret, TestBackupPlace, TryBackupPlace,
};

/// The longest storage key.
const MAX_SECRET: usize = 1024;

/// The part of the server that makes the copies. It is installed with [`crate::Server::set_backups`].
pub trait Backups: Send + Sync {
    /// Looks at a place's folder before it is stored: that the server may use it, and that it isn't on the disk copies are
    /// meant to survive. `moved` when the place had another folder. Waits for the disk, but only so long.
    fn check(&self, id: &Id, directory: &str, moved: bool) -> Result<()>;
    /// Tries a place at once instead of at its next turn, with a `new_folder` in place of one that is gone, and gives its
    /// status so far.
    fn try_again(&self, id: &Id, new_folder: bool) -> Result<BackupPlaceStatus>;
    /// Tries online storage out: adds files, reads, locks and deletes them, and measures the line. Waits for the store, but
    /// only so long. What the store refuses is in the answer.
    fn test(&self, store: &BackupPlaceSettings, secret: &Secret) -> Result<BackupPlaceTest>;
    /// Makes a backup key. Nothing is locked to it before it is confirmed, and only its other half is kept.
    fn new_key(&self) -> Result<BackupKey>;
    /// Locks online copies to the key made last from now on, if `last` are its last letters.
    fn confirm_key(&self, last: &Secret) -> Result<BackupKeyMade>;
}

/// A new storage key as somebody pasted it.
fn typed(secret: Option<Secret>) -> Result<Option<String>> {
    let Some(secret) = secret else {
        return Ok(None);
    };
    let text = secret.expose().trim();
    if text.is_empty() || text.len() > MAX_SECRET || !text.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::Detail {
            code: "invalid_value",
            message: "This isn't a storage key.".into(),
            field: Some("secret_access_key".into()),
        });
    }
    Ok(Some(text.to_owned()))
}

/// POST /v0/backup-key and POST /v0/backup-key/confirm.
pub(super) async fn key(s: &Arc<Shared>, proof: Proof, input: Input) -> Result<Response> {
    // With a full sign-in: what is locked to the key stays so after the session that made it.
    s.read(move |c| proof.read_only(c, |a| a.full_sign_in()))
        .await?;
    let host = backups(s)?;
    input.key()?;
    let last = match input.uri.path() {
        "/v0/backup-key" => None,
        _ => Some(input.json::<ConfirmBackupKey>()?.last),
    };
    super::credentials::blocking(move || {
        Ok(match last {
            None => (StatusCode::CREATED, Json(host.new_key()?)).into_response(),
            Some(last) => Json(host.confirm_key(&last)?).into_response(),
        })
    })
    .await
}

/// POST /v0/backup-places/{id}/test.
async fn test(s: &Arc<Shared>, proof: Proof, input: Input, raw: &str) -> Result<Response> {
    let id = path_id(s, &proof, raw).await?;
    let asked: TestBackupPlace = input.json()?;
    input.key()?;
    let host = backups(s)?;
    let secret = typed(asked.secret_access_key)?;
    let (settings, given) = (asked.settings, secret.is_some());
    let (store, kept) = s
        .read(move |c| proof.read_only(c, |a| a.test_backup_place(&id, settings, given)))
        .await?;
    let secrets = s.secrets.clone();
    let shown = super::credentials::blocking(move || {
        let secret = match (secret, kept) {
            (Some(secret), _) => secret,
            (None, Some(kept)) => secrets.get_backup(&kept)?,
            (None, None) => return Err(Error::Unavailable),
        };
        host.test(&store, &secret.into())
    })
    .await?;
    Ok(Json(shown).into_response())
}

fn backups(s: &Shared) -> Result<Arc<dyn Backups>> {
    s.backups
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(Error::Rule("unsupported_feature"))
}

/// PUT and DELETE /v0/backup-places/{id}, and POST /v0/backup-places/{id}/try. A task of its own, so a client that goes
/// away doesn't stop it halfway.
pub(super) async fn write(
    s: Arc<Shared>,
    proof: Proof,
    input: Input,
    raw: &str,
) -> Result<Response> {
    let raw = raw.to_owned();
    tokio::spawn(async move {
        match input.method {
            Method::PUT => put(&s, proof, input, &raw).await,
            Method::POST => match raw.split_once('/') {
                Some((id, "try")) => try_again(&s, proof, input, id).await,
                Some((id, "test")) => test(&s, proof, input, id).await,
                _ => Err(Error::Rule("not_found")),
            },
            _ => {
                let id = path_id(&s, &proof, &raw).await?;
                let (deleted, reference) = s
                    .database(move |c| {
                        proof.authorize(c, |a| {
                            a.delete_backup_place(&id, precondition(&input.headers)?)
                        })
                    })
                    .await?;
                s.recorder.changed();
                discard(&s, reference, "storage key").await;
                Ok(Json(deleted).into_response())
            }
        }
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

async fn put(s: &Arc<Shared>, proof: Proof, input: Input, raw: &str) -> Result<Response> {
    let id = path_id(s, &proof, raw).await?;
    let condition = precondition(&input.headers)?;
    let put: PutBackupPlace = input.json()?;
    let host = backups(s)?;
    let secret = typed(put.secret_access_key)?;
    let place = BackupPlace {
        name: put.name,
        enabled: put.enabled,
        kind: put.kind,
        settings: put.settings,
    };
    let (place, before) = {
        let (proof, id, given) = (proof.clone(), id.clone(), secret.is_some());
        s.read(move |c| proof.read_only(c, |a| a.check_backup_place(&id, condition, place, given)))
            .await?
    };
    // A place that stays where it is can be renamed or switched off with its disk away.
    let was = before.and_then(|b| b.settings.directory);
    if place.settings.directory != was
        && let Some(directory) = place.settings.directory.clone()
    {
        let id = id.clone();
        tokio::task::spawn_blocking(move || host.check(&id, &directory, was.is_some()))
            .await
            .map_err(|_| Error::Unavailable)??;
    }
    let secrets = s.secrets.clone();
    let written = match secret {
        Some(secret) => {
            let write = move || secrets.put_backup(&secret);
            Some(super::credentials::blocking(write).await?)
        }
        None => None,
    };
    let install = written.clone();
    let stored = s
        .database(move |c| {
            proof.authorize(c, |a| {
                a.put_backup_place(&id, condition, place, install.as_deref())
            })
        })
        .await;
    let (item, replaced) = match stored {
        Ok(stored) => stored,
        Err(error) => {
            discard(s, written, "storage key").await;
            return Err(error);
        }
    };
    s.recorder.changed();
    discard(s, replaced, "storage key").await;
    let status = if matches!(condition, Condition::Create) {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        [("x-resource-version", u64::from(item.version).to_string())],
        Json(item),
    )
        .into_response())
}

async fn try_again(s: &Arc<Shared>, proof: Proof, input: Input, raw: &str) -> Result<Response> {
    let id = path_id(s, &proof, raw).await?;
    let key = input.key()?;
    let asked: TryBackupPlace = input.json()?;
    let host = backups(s)?;
    let status = s
        .database(move |c| {
            proof.authorize(c, |a| {
                a.admin()?;
                let receipt = input.receipt(&key)?;
                if let Some(earlier) = a.replayed::<BackupPlaceStatus>(&receipt)? {
                    return Ok(earlier);
                }
                if !a.backup_places()?.contains_key(&id) {
                    return Err(Error::Rule("not_found"));
                }
                let status = host.try_again(&id, asked.new_folder)?;
                a.remember(&receipt, &status)?;
                Ok(status)
            })
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(status)).into_response())
}
