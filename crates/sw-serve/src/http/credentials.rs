//! Credential writes. The password is written to its own private file before the database transaction and is never
//! returned, journalled, logged or put in an error: the transaction stores only the name, the username and the file's
//! reference. A replaced file is removed after commit; a file whose write failed is removed at once.
use super::*;
use sw_api::PutCredential;

/// Longest accepted password.
pub(super) const MAX_PASSWORD: usize = 1024;

pub(super) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| Error::Unavailable)?
}

/// Remove secret files the database no longer refers to. A failure leaves an unreferenced private file, never a
/// dangling reference.
pub(super) async fn discard(s: &Arc<Shared>, reference: Option<String>, what: &str) {
    if let Some(r) = reference {
        let secrets = s.secrets.clone();
        if blocking(move || secrets.remove(&r)).await.is_err() {
            eprintln!("an unused {what} file could not be removed");
        }
    }
}

/// PUT or DELETE /v0/credentials/{id}. The work runs in a task of its own, so a client that goes away cannot leave a
/// written or replaced password file behind, or the camera vault's copy out of step.
pub(super) async fn write(
    s: Arc<Shared>,
    proof: Proof,
    input: Input,
    raw: &str,
) -> Result<Response> {
    let raw = raw.to_owned();
    tokio::spawn(async move {
        let result = apply(&s, proof, input, &raw).await;
        if result.is_ok() {
            super::setup::follow(&s).await;
        }
        result
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

async fn apply(s: &Arc<Shared>, proof: Proof, input: Input, raw: &str) -> Result<Response> {
    let Ok(id) = Id::try_from(raw.to_owned()) else {
        // Answered only after the credential is checked, as for every other malformed request.
        s.read(move |c| proof.read_only(c, |a| a.admin())).await?;
        return Err(Error::Rule("malformed"));
    };
    if input.method == Method::DELETE {
        // The precondition is checked after the credential, so one without a credential learns nothing from it.
        let condition = precondition(&input.headers);
        let (deleted, reference) = s
            .database(move |c| {
                proof.authorize(c, |a| {
                    a.admin()?;
                    a.delete_credential(&id, condition?)
                })
            })
            .await?;
        s.recorder.changed();
        discard(s, reference, "credential").await;
        return Ok(Json(deleted).into_response());
    }
    let condition = precondition(&input.headers)?;
    let put: PutCredential = input.json()?;
    if put
        .password
        .as_ref()
        .is_some_and(|p| p.expose().len() > MAX_PASSWORD)
    {
        return Err(Error::Rule("invalid_value"));
    }
    let secrets = s.secrets.clone();
    // The secret file holds the username with the password, so an edit that keeps the password but changes the
    // username writes a new file from the stored password.
    let (written, expected) = match put.password {
        Some(password) => {
            let username = put.username.clone();
            let r = blocking(move || secrets.put(&username, password.expose())).await?;
            (Some(r), None)
        }
        None if matches!(condition, Condition::Create) => return Err(Error::Rule("invalid_value")),
        None => {
            let (read, which) = (proof.clone(), id.clone());
            let stored = s
                .read(move |c| read.read_only(c, |a| a.credential_secret(&which)))
                .await?;
            match stored {
                Some(sw_control::credentials::Stored {
                    reference: Some(reference),
                    username,
                }) if username != put.username => {
                    let user = put.username.clone();
                    let from = reference.clone();
                    let r = blocking(move || {
                        let (_, password) = secrets.get(&from)?;
                        secrets.put(&user, &password)
                    })
                    .await?;
                    (Some(r), Some(reference))
                }
                _ => (None, None),
            }
        }
    };
    let install = written.clone();
    let result = s
        .database(move |c| {
            proof.authorize(c, |a| {
                a.put_credential(
                    &id,
                    condition,
                    &put.name,
                    &put.username,
                    install.as_deref(),
                    expected.as_deref(),
                )
            })
        })
        .await;
    let (item, replaced) = match result {
        Ok(done) => done,
        Err(e) => {
            discard(s, written, "credential").await;
            return Err(e);
        }
    };
    s.recorder.changed();
    discard(s, replaced, "credential").await;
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
