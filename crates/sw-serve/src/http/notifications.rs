//! Notification channel writes and tests. A channel's settings are written to their own private file before the
//! database transaction. The transaction stores the readable details and the file's reference. A replaced file is
//! removed after commit, and a file whose write failed is removed at once, as for camera passwords (`credentials.rs`).
use super::{credentials::discard, *};
use sw_api::{
    ChannelSettings, ChannelTest, ChannelTestResult, ChannelType, PutNotificationChannel,
};
use sw_control::notifications::{
    ChannelWrite, channel_view, keep_email_credential, keep_mqtt_password,
};

/// PUT or DELETE /v0/notification-channels/{id}, in a task of its own, so a client that goes away cannot leave a
/// written or replaced settings file behind.
pub(super) async fn write(
    s: Arc<Shared>,
    proof: Proof,
    input: Input,
    raw: &str,
) -> Result<Response> {
    let raw = raw.to_owned();
    tokio::spawn(async move { apply(&s, proof, input, &raw).await })
        .await
        .map_err(|_| Error::Unavailable)?
}

async fn apply(s: &Arc<Shared>, proof: Proof, input: Input, raw: &str) -> Result<Response> {
    let id = path_id(s, &proof, raw).await?;
    if input.method == Method::DELETE {
        // The precondition is checked after the credential, so one without a credential learns nothing from it.
        let condition = precondition(&input.headers);
        // The removal is ordered with the channel's deliveries: from before the commit no request through it starts,
        // and once it is committed one in flight is dropped and the sender goes. Only an admin's request holds them up.
        let removal = s
            .channel_removal
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let guard = match removal {
            Some(removal) => {
                let checking = proof.clone();
                s.read(move |c| checking.read_only(c, |a| a.admin()))
                    .await?;
                Some(removal(id.clone()).await)
            }
            None => None,
        };
        let (deleted, reference) = s
            .database(move |c| proof.authorize(c, |a| a.delete_channel(&id, condition?)))
            .await?;
        if let Some(guard) = guard {
            guard.removed();
        }
        // The event sockets read the journal again, as for every other write.
        s.recorder.changed();
        discard(s, reference, "notification channel").await;
        return Ok(Json(deleted).into_response());
    }
    let condition = precondition(&input.headers)?;
    let mut put: PutNotificationChannel = input.json()?;
    let secrets = s.secrets.clone();
    let (item, replaced, unused) = s
        .database(move |c| {
            let mut written = None;
            let mut same_login = None;
            let install = if let Some(settings) = &mut put.settings {
                let reference =
                    proof.read_only(c, |a| a.channel_write_reference(&id, condition))?;
                let old = reference
                    .as_deref()
                    .and_then(|r| secrets.get_channel(r).ok());
                let stored = old
                    .as_deref()
                    .and_then(|text| serde_json::from_str::<ChannelSettings>(text).ok())
                    .unwrap_or_default();
                if let (Some(mqtt), Some(old_mqtt)) = (&mut settings.mqtt, &stored.mqtt) {
                    keep_mqtt_password(mqtt, old_mqtt);
                }
                if put.channel_type == ChannelType::Email
                    && let Some(email) = &mut settings.email
                    && let Some(old_email) = &stored.email
                    && keep_email_credential(email, old_email)
                {
                    same_login = reference.clone();
                }
                let view = channel_view(put.channel_type, settings)?;
                let text = serde_json::to_string(settings).map_err(|_| Error::Unavailable)?;
                let reference = match reference {
                    Some(r) if old.as_deref() == Some(text.as_str()) => r,
                    _ => {
                        let r = secrets.put_channel(&text)?;
                        written = Some(r.clone());
                        r
                    }
                };
                Some((reference, view))
            } else {
                None
            };
            let result = proof.authorize(c, |a| {
                a.put_channel(
                    &id,
                    condition,
                    ChannelWrite {
                        name: &put.name,
                        channel_type: put.channel_type,
                        settings: install.as_ref().map(|(r, v)| (r.as_str(), v.clone())),
                        same_email_login_as: same_login.as_deref(),
                    },
                )
            });
            match result {
                Ok((item, replaced)) => Ok((Ok(item), replaced, None)),
                Err(error) => Ok((Err(error), None, written)),
            }
        })
        .await?;
    discard(s, unused, "notification channel").await;
    let item = item?;
    s.recorder.changed();
    discard(s, replaced, "notification channel").await;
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

/// POST /v0/notification-channels/{id}/test: one test notification through the channel, at once. It runs in a task of
/// its own, so a client that goes away cannot leave its key reserved without an outcome: the key is reserved before the
/// send and the outcome kept after it, so a repeat answers the first outcome without sending again (even once the
/// channel is gone); a send that could not start releases the key. Both are retried until the writer takes them.
/// An outcome refused for good (the storage limits) is still answered, and its key stays reserved, answering conflict.
pub(super) async fn test(
    s: Arc<Shared>,
    proof: Proof,
    input: Input,
    raw: &str,
) -> Result<Response> {
    let raw = raw.to_owned();
    tokio::spawn(async move { run_test(s, proof, input, &raw).await })
        .await
        .map_err(|_| Error::Unavailable)?
}

async fn run_test(s: Arc<Shared>, proof: Proof, input: Input, raw: &str) -> Result<Response> {
    let id = path_id(&s, &proof, raw).await?;
    let key = input.key()?;
    let _: ChannelTest = input.json()?;
    let (channel, reserved) = (id.clone(), key.clone());
    // The reservation the send's outcome settles, or the outcome a repeat replays.
    let started = s
        .database(move |c| {
            proof.authorize(c, |a| {
                a.admin()?;
                if let Some(earlier) = a.replayed(&input.receipt(&reserved)?)? {
                    return Ok(Err(earlier));
                }
                // A new send needs a live channel; refusing here also drops the reservation with the transaction.
                if !a.channel_exists(&channel)? {
                    return Err(Error::Rule("not_found"));
                }
                Ok(Ok(a.reservation(&reserved)?))
            })
        })
        .await?;
    let reservation = match started {
        Ok(reservation) => reservation,
        Err(earlier) => return Ok(Json::<ChannelTestResult>(earlier).into_response()),
    };
    let hook = s
        .notify_test
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let outcome = match hook {
        Some(send) => send(id).await,
        None => Err(Error::Unavailable),
    };
    match outcome {
        Ok(crate::ChannelTestRun {
            result,
            attempted: true,
        }) => {
            // A send was attempted: its outcome is kept for the key, and the test is never sent again for it.
            super::receipts::keep(&s, "a notification test", &reservation, result.clone()).await;
            Ok(Json(result).into_response())
        }
        // Stopped before a send (its settings could not be loaded): answered as it is, and the key released.
        Ok(crate::ChannelTestRun {
            result,
            attempted: false,
        }) => {
            super::receipts::release(&s, "a notification test that could not start", &reservation)
                .await;
            Ok(Json(result).into_response())
        }
        Err(e) => {
            super::receipts::release(&s, "a notification test that could not start", &reservation)
                .await;
            Err(e)
        }
    }
}
