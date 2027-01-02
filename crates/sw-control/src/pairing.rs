use super::*;
use rusqlite::OptionalExtension;
use sw_api::{Delivery, Grant, IssuedToken, PrincipalToken, PutUser, Redeem, Role, Secret};

/// Identity and exact input of a secret-issuing POST.
pub struct Receipt<'a> {
    /// Canonical client-selected action key.
    pub key: &'a Id,
    /// Exact HTTP request method.
    pub method: &'a str,
    /// Exact request target.
    pub target: &'a str,
    /// Exact Content-Type header.
    pub content_type: &'a str,
    /// Exact body bytes before decoding.
    pub body: &'a [u8],
}

/// One-time delivery of a token in exactly one channel.
pub struct Issued {
    /// Public result including a bearer only when requested.
    pub response: IssuedToken,
    /// Protected cookie value for browser redemption.
    pub cookie: Option<Secret>,
}

fn reserve(
    tx: &rusqlite::Transaction<'_>,
    key: &[u8],
    principal: &str,
    receipt: &Receipt<'_>,
    now: i64,
) -> Result<()> {
    use subtle::ConstantTimeEq;
    let digest = mac(
        key,
        &[
            receipt.method.as_bytes(),
            receipt.target.as_bytes(),
            receipt.content_type.as_bytes(),
            receipt.body,
        ],
    )?;
    tx.execute(
        "DELETE FROM control_receipts WHERE created<=?",
        [now - 86_400_000_000],
    )?;
    let stored: Option<Vec<u8>> = tx
        .query_row(
            "SELECT digest FROM control_receipts WHERE principal=? AND key=?",
            params![principal, receipt.key.as_str()],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(old) = stored {
        return Err(Error::Rule(if bool::from(old.ct_eq(&digest)) {
            "already_issued"
        } else {
            "idempotency_mismatch"
        }));
    }
    // At most 256 bytes per fixed-size logical receipt including identifiers and timestamp.
    if tx.query_row(
        "SELECT count(*)>=2048 FROM control_receipts WHERE principal=?",
        [principal],
        |r| r.get::<_, bool>(0),
    )? || tx.query_row("SELECT count(*)>=262144 FROM control_receipts", [], |r| {
        r.get::<_, bool>(0)
    })? {
        return Err(Error::Rule("rate_limited"));
    }
    tx.execute(
        "INSERT INTO control_receipts(principal,key,digest,created,token) VALUES(?,?,?,?,?)",
        params![
            principal,
            receipt.key.as_str(),
            digest.as_slice(),
            now,
            super::random::<16>()?.as_slice()
        ],
    )?;
    Ok(())
}

/// Maximum number of unredeemed owner invitations created by `owner_invite` kept at once.
const MAX_LOCAL_INVITES: i64 = 8;

/// The label a credential's verifier is made with. A session opened from an app has one that an older server doesn't
/// know, so that server never takes its cookie for an ordinary browser's.
pub(crate) fn token_label(opened: bool) -> &'static [u8] {
    if opened { b"opened-token" } else { b"token" }
}

/// What the secret of a session begins with that was made for a cookie bound to one host.
const HOST_ONLY: &str = "host-";

/// Whether a session was made for a cookie bound to one host. Such a one counts in no other cookie, since any site under
/// the same domain could have set that.
pub fn for_host_cookie(token: &str) -> bool {
    token
        .split_once('.')
        .is_some_and(|(_, secret)| secret.starts_with(HOST_ONLY))
}

impl Authorized<'_> {
    fn invite(&self, user: &Id) -> Result<(Secret, i64)> {
        self.invite_for(user, 300_000_000)
    }
    fn invite_for(&self, user: &Id, ttl_us: i64) -> Result<(Secret, i64)> {
        let code = secret()?;
        let verifier = mac(self.digest_key, &[b"pair", code.as_bytes()])?;
        let expires = self.now + ttl_us;
        self.tx.execute(
            "DELETE FROM control_invites WHERE expires<?",
            [self.now - 86_400_000_000],
        )?;
        self.tx.execute(
            "INSERT INTO control_invites(verifier,user_id,expires) VALUES(?,?,?)",
            params![verifier.as_slice(), user.as_str(), expires],
        )?;
        Ok((code.into(), expires))
    }
    /// Issue a new single-use pairing invitation for the installation owner, valid for `minutes` (1 to 60).
    /// Only available to an OS-authenticated local owner after initial setup. At most eight unredeemed
    /// invitations made this way are kept at once; creating a ninth removes the oldest.
    pub fn owner_invite(&self, minutes: u32) -> Result<(Secret, i64)> {
        if self.session.principal_id != *self.installation {
            return Err(Error::Rule("forbidden"));
        }
        if !(1..=60).contains(&minutes) {
            return Err(Error::Rule("invalid_value"));
        }
        let owner: Option<String> =
            self.tx
                .query_row("SELECT owner FROM control_identity", [], |r| r.get(0))?;
        let owner: Id = owner.ok_or(Error::Rule("not_found"))?.try_into()?;
        self.user(&owner)?;
        let (code, expires) = self.invite_for(&owner, i64::from(minutes) * 60_000_000)?;
        let verifier = mac(self.digest_key, &[b"pair", code.expose().as_bytes()])?;
        self.tx.execute(
            "INSERT INTO control_local_invites(verifier) VALUES(?)",
            [verifier.as_slice()],
        )?;
        self.tx.execute(
            "DELETE FROM control_local_invites WHERE verifier NOT IN (SELECT verifier FROM control_invites WHERE redeemed=0 AND expires>?)",
            [self.now],
        )?;
        self.tx.execute(
            "DELETE FROM control_invites WHERE verifier IN (SELECT verifier FROM control_local_invites ORDER BY id DESC LIMIT -1 OFFSET ?)",
            [MAX_LOCAL_INVITES],
        )?;
        self.tx.execute(
            "DELETE FROM control_local_invites WHERE verifier NOT IN (SELECT verifier FROM control_invites WHERE redeemed=0 AND expires>?)",
            [self.now],
        )?;
        Ok((code, expires))
    }
    /// Issue the initial installation invitation only for an OS-authenticated owner.
    /// A lost invitation can be replaced locally until the first device redeems it.
    pub fn bootstrap(&mut self) -> Result<(Secret, i64)> {
        if self.session.principal_id != *self.installation {
            return Err(Error::Rule("forbidden"));
        }
        let existing: Option<String> =
            self.tx
                .query_row("SELECT owner FROM control_identity", [], |r| r.get(0))?;
        let user = if let Some(owner) = existing {
            if self.tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM control_items WHERE kind='device')",
                [],
                |r| r.get::<_, bool>(0),
            )? {
                return Err(Error::Rule("already_issued"));
            }
            self.tx
                .execute("DELETE FROM control_invites WHERE user_id=?", [&owner])?;
            owner.try_into()?
        } else {
            let user = id()?;
            self.put_user(
                &user,
                Condition::Create,
                PutUser {
                    email: None,
                    name: "Owner".into(),
                    role: Role::Admin,
                    grants: vec![],
                    can_switch_mode: None,
                    may_send_links: None,
                },
            )?;
            self.tx
                .execute("UPDATE control_identity SET owner=?", [user.as_str()])?;
            user
        };
        self.invite(&user)
    }
    /// How many invitations of the last day were used, and whether anybody has ever signed in. The Mac server app shows
    /// an invitation and sees from this that it was used.
    pub fn invitations(&self) -> Result<(i64, bool)> {
        Ok(self.tx.query_row(
            "SELECT (SELECT count(*) FROM control_invites WHERE redeemed=1),
                    EXISTS(SELECT 1 FROM control_items WHERE kind='device')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }
    /// Issue a five-minute, single-use pairing invitation.
    pub fn pair(&self, user: &Id, receipt: Receipt<'_>) -> Result<(Secret, i64)> {
        self.full_sign_in()?;
        self.user(user).map_err(|error| match error {
            Error::Rule("not_found") => Error::Rule("invalid_value"),
            other => other,
        })?;
        reserve(
            self.tx,
            self.digest_key,
            self.session.principal_id.as_str(),
            &receipt,
            self.now,
        )?;
        self.invite(user)
    }

    pub(crate) fn issue(
        &mut self,
        kind: &str,
        metadata: PrincipalToken,
        cookie: bool,
        parent: Option<&Id>,
    ) -> Result<Issued> {
        let token_id = id()?;
        let bound = if cookie { HOST_ONLY } else { "" };
        let token = format!("{}.{bound}{}", token_id.as_str(), secret()?);
        let verifier = mac(
            self.digest_key,
            &[token_label(parent.is_some()), token.as_bytes()],
        )?;
        self.tx.execute(
            "INSERT INTO control_tokens VALUES(?,?,?,?,?,?,?,?)",
            params![
                token_id.as_str(),
                verifier.as_slice(),
                token_id.as_str(),
                kind,
                metadata.user_id.as_str(),
                metadata.expires_us.map(i64::from),
                cookie.then_some(self.now),
                cookie
            ],
        )?;
        if let Some(parent) = parent {
            self.tx.execute(
                "INSERT INTO control_opened_sessions VALUES(?,?)",
                [token_id.as_str(), parent.as_str()],
            )?;
        }
        let item = self.save(kind, &token_id, 1, metadata)?;
        let (body, header) = if cookie {
            (None, Some(token.into()))
        } else {
            (Some(token.into()), None)
        };
        Ok(Issued {
            response: IssuedToken { item, token: body },
            cookie: header,
        })
    }
    /// Issue a scoped integration key for an existing user.
    pub fn key(&mut self, input: sw_api::IssueKey, receipt: Receipt<'_>) -> Result<IssuedToken> {
        self.full_sign_in()?;
        items::valid_name(&input.name)?;
        self.grants(&input.grants)?;
        if input.grants.iter().any(|g| g.talk) {
            return Err(Error::Detail {
                code: "invalid_value",
                message: "A key can't be allowed to talk through a camera.".into(),
                field: Some("grants".into()),
            });
        }
        if input.expires_us.is_some_and(|t| i64::from(t) <= self.now)
            || items::value::<sw_api::User>(self.tx, "user", input.user_id.as_str())?.is_none()
        {
            return Err(Error::Rule("invalid_value"));
        }
        reserve(
            self.tx,
            self.digest_key,
            self.session.principal_id.as_str(),
            &receipt,
            self.now,
        )?;
        let grants = input
            .grants
            .into_iter()
            .map(|g| Grant {
                camera_id: g.camera_id,
                live: g.live,
                playback: g.playback,
                sound: g.sound,
                talk: false,
            })
            .collect();
        Ok(self
            .issue(
                "key",
                PrincipalToken {
                    user_id: input.user_id,
                    name: input.name,
                    created_us: self.now.try_into()?,
                    expires_us: input.expires_us,
                    grants: Some(grants),
                    parent_id: None,
                },
                false,
                None,
            )?
            .response)
    }
}

/// Redemptions the installation performs per minute across all sources.
const REDEEM_PER_MINUTE: i32 = 120;

impl Control {
    /// Consume an invitation and issue a device atomically. The caller must enforce TLS and browser origin before invoking this operation.
    pub fn redeem(&mut self, input: Redeem, receipt: Receipt<'_>, source: &str) -> Result<Issued> {
        use subtle::ConstantTimeEq;
        let now = now_us()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let hash = mac(&self.digest_key, &[b"pair", input.code.expose().as_bytes()])?;
        let principal = URL_SAFE_NO_PAD.encode(hash);
        let src = format!("redeem:{source}");
        let invitation = format!("invite:{principal}");
        let mut buckets = vec![(src.as_str(), 5)];
        let known = tx
            .query_row(
                "SELECT 1 FROM control_invites WHERE verifier=?",
                [hash.as_slice()],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if known {
            buckets.push((invitation.as_str(), 5));
        }
        access::throttle(&tx, &buckets, now)?;
        // The overall ceiling bounds redemption work per minute; it is kept in memory, apart from every table.
        self.redemptions
            .lock()
            .map_err(|_| Error::Unavailable)?
            .admit(REDEEM_PER_MINUTE, now)?;
        access::fail(&tx, &buckets, now)?;
        tx.commit()?;
        let issuer = DeviceIssuer::from_fields(&self.digest_key, &self.installation, &self.drive);
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = tx
            .query_row(
                "SELECT verifier,user_id,expires,redeemed FROM control_invites WHERE verifier=?",
                [hash.as_slice()],
                |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, bool>(3)?,
                    ))
                },
            )
            .optional()?;
        let verified = hash
            .as_slice()
            .ct_eq(row.as_ref().map(|r| r.0.as_slice()).unwrap_or(&[0; 32]));
        let Some((_, user, _, used)) = row.filter(|r| bool::from(verified) && (r.2 > now || r.3))
        else {
            return Err(Error::Rule("unauthenticated"));
        };
        items::valid_name(&input.name)?;
        reserve(&tx, &self.digest_key, &principal, &receipt, now)?;
        if used {
            return Err(Error::Rule("already_issued"));
        }
        let user: Id = user.try_into()?;
        let (issued, revision) = issuer.issue(&tx, user, input.name, input.delivery, now)?;
        tx.execute(
            "UPDATE control_invites SET redeemed=1 WHERE verifier=?",
            [hash.as_slice()],
        )?;
        tx.commit()?;
        if let Some(revision) = revision {
            self.journal.advance(revision);
        }
        Ok(issued)
    }
}

/// How long a browser session opened from an app lasts.
const OPENED: i64 = 12 * 3_600_000_000;

pub(crate) struct DeviceIssuer<'a> {
    digest_key: &'a [u8],
    installation: &'a Id,
    drive: &'a std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl<'a> DeviceIssuer<'a> {
    pub(crate) fn from_fields(
        digest_key: &'a [u8],
        installation: &'a Id,
        drive: &'a std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self {
            digest_key,
            installation,
            drive,
        }
    }

    pub(crate) fn issue(
        &self,
        tx: &rusqlite::Transaction<'_>,
        user: Id,
        name: String,
        delivery: Delivery,
        now: i64,
    ) -> Result<(Issued, Option<i64>)> {
        let mut a = self.open(tx, user.clone(), now);
        let issued = a.issue_device(user, name, delivery, None)?;
        let revision = a.finish()?;
        Ok((issued, revision))
    }

    /// The authority a sign-in works with in its own transaction. The caller finishes it before the commit.
    pub(crate) fn open<'t>(
        &self,
        tx: &'t rusqlite::Transaction<'t>,
        user: Id,
        now: i64,
    ) -> Authorized<'t>
    where
        'a: 't,
    {
        Authorized {
            tx,
            digest_key: self.digest_key,
            installation: self.installation,
            drive: self.drive,
            now,
            session: sw_api::Session {
                principal_id: self.installation.clone(),
                user_id: user,
                kind: sw_api::PrincipalKind::Device,
                role: Role::Viewer,
                grants: vec![],
                may_send_links: false,
            },
            changes: std::cell::RefCell::new(vec![]),
            expires: None,
            keep_pages: true,
            opened: false,
            visits: None,
            images_move: std::cell::Cell::default(),
            staging: super::locations::Staging::Off,
        }
    }
}

impl Authorized<'_> {
    /// Issue a device. A browser session opened from an app names the device it belongs to and lasts [`OPENED`].
    pub(crate) fn issue_device(
        &mut self,
        user: Id,
        name: String,
        delivery: Delivery,
        parent: Option<Id>,
    ) -> Result<Issued> {
        let cookie = matches!(delivery, Delivery::Cookie);
        let lasts = match &parent {
            Some(_) => Some(OPENED),
            None => cookie.then_some(30 * 86_400_000_000),
        };
        let expires = lasts.map(|us| (self.now + us).try_into()).transpose()?;
        self.issue(
            "device",
            PrincipalToken {
                user_id: user,
                name,
                created_us: self.now.try_into()?,
                expires_us: expires,
                grants: None,
                parent_id: parent.clone(),
            },
            cookie,
            parent.as_ref(),
        )
    }
}

impl Authorized<'_> {
    /// Commit a recorder action and its original, non-secret status receipt together.
    pub fn recorder_action(
        &self,
        command: sw_api::RecorderCommand,
        receipt: Receipt<'_>,
        mut status: sw_api::Status,
    ) -> Result<sw_api::Status> {
        use sw_api::RecorderAction;
        self.admin()?;
        let principal = self.session.principal_id.as_str();
        match reserve(self.tx, self.digest_key, principal, &receipt, self.now) {
            Ok(()) => {}
            Err(Error::Rule("already_issued")) => {
                let raw: String = self.tx.query_row(
                    "SELECT body FROM control_outcomes WHERE principal=? AND key=?",
                    params![principal, receipt.key.as_str()],
                    |r| r.get(0),
                )?;
                return Ok(serde_json::from_str(&raw)?);
            }
            Err(e) => return Err(e),
        }
        let running = !matches!(command.action, RecorderAction::Stop);
        let prior: bool = self
            .tx
            .query_row("SELECT running FROM control_runtime", [], |r| r.get(0))?;
        if running != prior || matches!(command.action, RecorderAction::Restart) {
            self.tx.execute(
                "UPDATE control_runtime SET running=?,action=action+1",
                [running],
            )?;
            status.components.insert(
                "recorder".into(),
                if running { "starting" } else { "stopping" }.into(),
            );
        }
        let body = serde_json::to_string(&status)?;
        let (own,all):(i64,i64)=self.tx.query_row("SELECT coalesce(sum(CASE WHEN principal=? THEN length(CAST(body AS BLOB)) ELSE 0 END),0),coalesce(sum(length(CAST(body AS BLOB))),0) FROM control_outcomes",[principal],|r|Ok((r.get(0)?,r.get(1)?)))?;
        let (own_keys, all_keys): (i64, i64) = self.tx.query_row(
            "SELECT coalesce(sum(principal=?),0),count(*) FROM control_receipts",
            [principal],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if own + own_keys * 256 + body.len() as i64 > 8 * 1024 * 1024
            || all + all_keys * 256 + body.len() as i64 > 64 * 1024 * 1024
        {
            return Err(Error::Rule("rate_limited"));
        }
        self.tx.execute(
            "INSERT INTO control_outcomes VALUES(?,?,?)",
            params![principal, receipt.key.as_str(), body],
        )?;
        Ok(status)
    }
}

impl Authorized<'_> {
    /// Reserve an action's idempotency key. Returns the stored outcome when the key was already used for this exact
    /// request; `None` means the action runs now and its outcome is then kept with [`Self::remember`].
    pub fn replayed<T: serde::de::DeserializeOwned>(
        &self,
        receipt: &Receipt<'_>,
    ) -> Result<Option<T>> {
        let principal = self.session.principal_id.as_str();
        match reserve(self.tx, self.digest_key, principal, receipt, self.now) {
            Ok(()) => Ok(None),
            Err(Error::Rule("already_issued")) => {
                let raw: Option<String> = self
                    .tx
                    .query_row(
                        "SELECT body FROM control_outcomes WHERE principal=? AND key=?",
                        params![principal, receipt.key.as_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                // A reserved key without an outcome belongs to an action that never finished.
                let raw = raw.ok_or(Error::Rule("conflict"))?;
                Ok(Some(serde_json::from_str(&raw)?))
            }
            Err(e) => Err(e),
        }
    }

    /// The reservation of `key` for this principal as it stands in this transaction: the one [`Self::replayed`] just
    /// made, which the work's settle then names. `conflict` when the key is not reserved.
    pub fn reservation(&self, key: &Id) -> Result<Reservation> {
        let principal = &self.session.principal_id;
        // A receipt from before the token column has none, and cannot be named.
        let token: Option<[u8; 16]> = self
            .tx
            .query_row(
                "SELECT token FROM control_receipts WHERE principal=? AND key=? AND token IS NOT NULL",
                params![principal.as_str(), key.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(Reservation {
            principal: principal.clone(),
            key: key.clone(),
            token: token.ok_or(Error::Rule("conflict"))?,
        })
    }

    /// Whether an action with `key` has already finished and kept its outcome, so that [`Self::replayed`] would
    /// answer with it now (or refuse a different request with the same key). Reserves nothing, so a read transaction
    /// may ask: an import preview asks before it starts its retention estimate.
    pub fn settled(&self, key: &Id) -> Result<bool> {
        Ok(self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM control_outcomes o JOIN control_receipts r ON r.principal=o.principal \
             AND r.key=o.key WHERE o.principal=?1 AND o.key=?2 AND r.created>?3)",
            params![
                self.session.principal_id.as_str(),
                key.as_str(),
                self.now - 86_400_000_000
            ],
            |r| r.get(0),
        )?)
    }

    /// Keep an action's outcome for replay, within the same storage limits as every other receipt.
    pub fn remember<T: serde::Serialize>(&self, receipt: &Receipt<'_>, outcome: &T) -> Result<()> {
        store_outcome(
            self.tx,
            self.session.principal_id.as_str(),
            receipt.key.as_str(),
            &serde_json::to_string(outcome)?,
        )
    }
}

/// One reservation of an idempotency key: the principal it was reserved for, the key, and the random token its receipt
/// was given. A key whose receipt expires can be reserved again by a new request; the token tells the two apart
/// whatever the clock did, so a settle that runs late acts only on its own reservation ([`Control::settle_receipt`],
/// [`Control::keep_receipt`]). Only [`Authorized::reservation`] makes one.
#[derive(Clone, Debug)]
pub struct Reservation {
    /// The principal that was authorized when the key was reserved.
    pub principal: Id,
    /// The client's idempotency key.
    pub key: Id,
    /// The receipt's token: 16 random bytes made when the key was reserved.
    token: [u8; 16],
}

/// What [`Control::settle_receipt`] or [`Control::keep_receipt`] did with a reservation.
#[derive(Debug)]
pub enum Settled {
    /// The outcome is stored, so the key replays it.
    Kept,
    /// There was no outcome, and the key is released.
    Released,
    /// The outcome was refused (the storage limits, or it could not be written as JSON). [`Control::settle_receipt`]
    /// has released the key; [`Control::keep_receipt`] has left it reserved, so it answers conflict.
    Refused(Error),
    /// The reservation is gone: its receipt expired, and the key may have been reserved again by another request since.
    /// Nothing was changed, and the outcome is dropped.
    Lost,
}

fn store_outcome(
    tx: &rusqlite::Transaction<'_>,
    principal: &str,
    key: &str,
    body: &str,
) -> Result<()> {
    let (own,all):(i64,i64)=tx.query_row("SELECT coalesce(sum(CASE WHEN principal=? THEN length(CAST(body AS BLOB)) ELSE 0 END),0),coalesce(sum(length(CAST(body AS BLOB))),0) FROM control_outcomes",[principal],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let (own_keys, all_keys): (i64, i64) = tx.query_row(
        "SELECT coalesce(sum(principal=?),0),count(*) FROM control_receipts",
        [principal],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if own + own_keys * 256 + body.len() as i64 > 8 * 1024 * 1024
        || all + all_keys * 256 + body.len() as i64 > 64 * 1024 * 1024
    {
        return Err(Error::Rule("rate_limited"));
    }
    tx.execute(
        "INSERT INTO control_outcomes VALUES(?,?,?)",
        params![principal, key, body],
    )?;
    Ok(())
}

/// Settle `r` in `tx` with `outcome`: [`Settled::Lost`] when `r` is no longer the key's reservation, [`Settled::Kept`]
/// when the key already has its outcome or `outcome` is stored, [`Settled::Released`] when there is no outcome (the
/// caller releases the key), and [`Settled::Refused`] when the storage limits refuse the outcome or it could not be
/// written as JSON. An `Err` means the transaction failed, so nothing was decided.
fn decide<T: serde::Serialize>(
    tx: &rusqlite::Transaction<'_>,
    r: &Reservation,
    outcome: Option<&T>,
) -> Result<Settled> {
    let (principal, key) = (r.principal.as_str(), r.key.as_str());
    if !owns(tx, r)? {
        return Ok(Settled::Lost);
    }
    let kept: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM control_outcomes WHERE principal=?1 AND key=?2)",
        params![principal, key],
        |row| row.get(0),
    )?;
    Ok(match outcome.map(serde_json::to_string) {
        _ if kept => Settled::Kept,
        None => Settled::Released,
        Some(Err(_)) => Settled::Refused(Error::Unavailable),
        Some(Ok(body)) => match store_outcome(tx, principal, key, &body) {
            Ok(()) => Settled::Kept,
            Err(e @ (Error::Rule(_) | Error::Detail { .. })) => Settled::Refused(e),
            Err(e) => return Err(e),
        },
    })
}

/// Whether `r` is still its key's reservation.
fn owns(tx: &rusqlite::Transaction<'_>, r: &Reservation) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM control_receipts WHERE principal=?1 AND key=?2 AND token=?3)",
        params![r.principal.as_str(), r.key.as_str(), r.token.as_slice()],
        |row| row.get(0),
    )?)
}

impl Control {
    /// Settle a reservation in one transaction: with an outcome, store it for replay, or, when the storage limits
    /// refuse it (or it cannot be written as JSON), release the key instead; without one, release the key. A key that
    /// already has its outcome is kept, and a reservation that is gone is left alone ([`Settled::Lost`]). An `Err`
    /// means nothing was decided (the transaction could not run or commit), so the caller still owns the cleanup and
    /// tries again. For work that changed nothing outside the database, so running it again with the same key does no
    /// harm.
    #[cfg(test)]
    pub fn settle_receipt<T: serde::Serialize>(
        &mut self,
        r: &Reservation,
        outcome: Option<&T>,
    ) -> Result<Settled> {
        self.settle_receipt_while(r, outcome, || true)
    }
    /// [`Self::settle_receipt`], with `outcome` good only while `good` says it still is. `good` is asked inside the
    /// transaction, once it holds the write lock, so time spent waiting for the lock counts against the answer. When
    /// it no longer is (a plan that expired while the writer was busy), the key is released and any answer already
    /// stored for it dropped ([`Settled::Released`]); a reservation that is gone is still left alone.
    pub fn settle_receipt_while<T: serde::Serialize>(
        &mut self,
        r: &Reservation,
        outcome: Option<&T>,
        good: impl FnOnce() -> bool,
    ) -> Result<Settled> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let settled = if good() {
            decide(&tx, r, outcome)?
        } else if owns(&tx, r)? {
            Settled::Released
        } else {
            Settled::Lost
        };
        if matches!(settled, Settled::Released | Settled::Refused(_)) {
            tx.execute(
                "DELETE FROM control_receipts WHERE principal=?1 AND key=?2 AND token=?3",
                params![r.principal.as_str(), r.key.as_str(), r.token.as_slice()],
            )?;
        }
        tx.commit()?;
        Ok(settled)
    }
    /// Keep the outcome of an action that already did something outside the database (sent a notification, created
    /// a camera), for the principal that was authorized when its key was reserved, so a credential that expires
    /// meanwhile does not lose it. Unlike [`Self::settle_receipt`], a refused outcome leaves the key reserved: released,
    /// a retry with it would run the action again. A reservation that is gone is left alone ([`Settled::Lost`]). An
    /// `Err` means nothing was decided, and the caller tries again.
    pub fn keep_receipt<T: serde::Serialize>(
        &mut self,
        r: &Reservation,
        outcome: &T,
    ) -> Result<Settled> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let settled = decide(&tx, r, Some(outcome))?;
        tx.commit()?;
        Ok(settled)
    }
}
