//! Apple registrations and durable delivery state. Only routing metadata and ciphertext enter SQLite.

mod hpke;

use crate::{
    Authorized, Control, Error, Result, access, items, now_us, random, secrets::private_dir,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};
use subtle::ConstantTimeEq;
pub use sw_api::ApplePushEnvironment as Environment;
use sw_api::{
    ApplePushRegistration, ApplePushTap, Id, PrincipalKind, RegisterApplePush, Role, User,
};
use uuid::Uuid;

const LIFETIME: i64 = 300;
const DAY: i64 = 86_400;
const TOPIC: &str = "com.spywake.app";

/// Joins a delivery `d` to its registration `r` while that is current, and to its device's token `t` while that is
/// valid at `?1` (Unix microseconds).
const CURRENT: &str = "JOIN control_apple_registrations r ON r.generation=d.generation
     JOIN control_tokens t ON t.id=r.device AND (t.expires IS NULL OR t.expires>?1)";

/// Installation-local encryption credentials, outside configuration exports and the control database.
pub struct Keys {
    bytes: [u8; 64],
}

impl Keys {
    /// Open or atomically create the installation's push credentials.
    pub fn open(data: &Path) -> Result<Self> {
        let dir = data.join("apple-push");
        private_dir(&dir)?;
        let path = dir.join("keys-v1");
        let load = || -> std::io::Result<Self> {
            let mut file = OpenOptions::new()
                .read(true)
                .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
                .open(&path)?;
            let metadata = file.metadata()?;
            if !metadata.is_file()
                || metadata.permissions().mode() & 0o777 != 0o600
                || metadata.len() != 64
            {
                return Err(std::io::Error::other("invalid push credentials"));
            }
            let mut bytes = [0; 64];
            file.read_exact(&mut bytes)?;
            Ok(Self { bytes })
        };
        match load() {
            Ok(keys) => return Ok(keys),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(Error::Unavailable),
        }

        let keys = Self { bytes: random()? };
        let mut file = tempfile::NamedTempFile::new_in(&dir).map_err(|_| Error::Unavailable)?;
        file.write_all(&keys.bytes)
            .and_then(|_| file.as_file().sync_all())
            .map_err(|_| Error::Unavailable)?;
        match file.persist_noclobber(&path) {
            Ok(_) => {
                File::open(dir)
                    .and_then(|dir| dir.sync_all())
                    .map_err(|_| Error::Unavailable)?;
                Ok(keys)
            }
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                load().map_err(|_| Error::Unavailable)
            }
            Err(_) => Err(Error::Unavailable),
        }
    }

    fn sender(&self) -> Result<hpke::Key> {
        hpke::Key::new(
            self.bytes[..32]
                .try_into()
                .map_err(|_| Error::Unavailable)?,
        )
    }

    fn vault(&self) -> Result<LessSafeKey> {
        UnboundKey::new(&AES_256_GCM, &self.bytes[32..])
            .map(LessSafeKey::new)
            .map_err(|_| Error::Unavailable)
    }

    fn fingerprint(&self, environment: &str, topic: &str, token: &str) -> Result<[u8; 32]> {
        let key = crate::mac(&self.bytes[32..], &[b"apple-push-fingerprint-key-v1"])?;
        crate::mac(
            &key,
            &[environment.as_bytes(), topic.as_bytes(), token.as_bytes()],
        )
    }

    /// The ticket for the picture of `delivery`, sent to the registration `generation`.
    pub fn picture_ticket(&self, delivery: &str, generation: &str) -> Result<String> {
        let key = crate::mac(&self.bytes[32..], &[b"apple-push-picture-key-v1"])?;
        let ticket = crate::mac(&key, &[delivery.as_bytes(), generation.as_bytes()])?;
        Ok(URL_SAFE_NO_PAD.encode(&ticket[..16]))
    }

    fn seal_token(&self, generation: &str, token: &str) -> Result<Vec<u8>> {
        let nonce = random::<12>()?;
        let mut payload = token.as_bytes().to_vec();
        self.vault()?
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(generation),
                &mut payload,
            )
            .map_err(|_| Error::Unavailable)?;
        Ok([nonce.as_slice(), &payload].concat())
    }

    fn open_token(&self, generation: &str, sealed: &[u8]) -> Result<String> {
        let (nonce, payload) = sealed.split_at_checked(12).ok_or(Error::Unavailable)?;
        let mut payload = payload.to_vec();
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| Error::Unavailable)?;
        let token = self
            .vault()?
            .open_in_place(nonce, Aad::from(generation), &mut payload)
            .map_err(|_| Error::Unavailable)?;
        String::from_utf8(token.to_vec()).map_err(|_| Error::Unavailable)
    }
}

impl Authorized<'_> {
    fn apple_device(&self) -> Result<&str> {
        if !matches!(self.session.kind, PrincipalKind::Device) {
            return Err(Error::Rule("forbidden"));
        }
        Ok(self.session.principal_id.as_str())
    }

    /// Register or refresh the calling native device, rotating generations on any destination or key change.
    pub fn register_apple(
        &self,
        keys: &Keys,
        environment: Environment,
        input: RegisterApplePush,
        relay_ready: bool,
    ) -> Result<ApplePushRegistration> {
        let device = self.apple_device()?;
        let environment = environment.as_str();
        let mut buffer = [0; 33];
        let decoded = STANDARD
            .decode_slice(input.public_key, &mut buffer)
            .map_err(|_| Error::Rule("invalid_value"))?;
        if input.topic != TOPIC
            || !(32..=200).contains(&input.token.expose().len())
            || !input.token.expose().len().is_multiple_of(2)
            || !input.token.expose().bytes().all(|b| b.is_ascii_hexdigit())
            || parse_uuid(input.key_id.as_str())?.is_nil()
            || decoded != 32
        {
            return Err(Error::Rule("invalid_value"));
        }
        let public = &buffer[..decoded];
        let token = input.token.expose().to_ascii_lowercase();
        let key_id = input.key_id.as_str();
        let old = self.tx.query_row(
            "SELECT generation,sealed_token,key_id,public_key FROM control_apple_registrations WHERE device=? AND environment=?",
            params![device,environment],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?,r.get::<_, String>(2)?,r.get::<_, Vec<u8>>(3)?)),
        ).optional()?;
        let sender = keys.sender()?;
        let sender_key = STANDARD.encode(sender.public());
        self.tx.execute(
            "UPDATE control_apple_recovery SET sender_key=? WHERE sender_key IS NULL",
            [&sender_key],
        )?;
        let sender_recovered = self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM control_apple_recovery WHERE sender_key=?)",
            [&sender_key],
            |r| r.get(0),
        )?;
        let fingerprint = keys.fingerprint(environment, &input.topic, &token)?;
        self.tx.execute(
            "DELETE FROM control_apple_registrations WHERE fingerprint=? AND device<>?",
            params![fingerprint.as_slice(), device],
        )?;
        if let Some((generation, sealed, old_id, old_public)) = old
            && old_id == key_id
            && old_public == public
            && keys.open_token(&generation, &sealed)? == token
        {
            self.tx.execute(
                "UPDATE control_apple_registrations SET fingerprint=? WHERE generation=?",
                params![fingerprint.as_slice(), generation],
            )?;
            return Ok(ApplePushRegistration {
                generation: generation.try_into()?,
                sender_key,
                relay_ready,
                sender_recovered,
            });
        }
        // HPKE rejects recipient keys which do not contribute to the key agreement.
        sender.seal(public, Vec::new(), &[])?;
        self.delete_apple(environment)?;
        let generation = Uuid::new_v4();
        let generation_text = generation.to_string();
        let sealed = keys.seal_token(&generation_text, &token)?;
        self.tx.execute(
            "INSERT INTO control_apple_registrations(device,environment,generation,topic,sealed_token,key_id,public_key,fingerprint)
             VALUES(?,?,?,?,?,?,?,?)",
            params![device,environment,generation_text,input.topic,sealed,key_id,public,fingerprint.as_slice()],
        )?;
        Ok(ApplePushRegistration {
            generation: generation_text.try_into()?,
            sender_key,
            relay_ready,
            sender_recovered,
        })
    }

    /// Remove the calling device's registration and cancel that generation's pending deliveries.
    pub fn disable_apple(&self, environment: Environment) -> Result<()> {
        self.delete_apple(environment.as_str())
    }

    fn delete_apple(&self, environment: &str) -> Result<()> {
        self.tx.execute(
            "DELETE FROM control_apple_registrations WHERE device=? AND environment=?",
            params![self.apple_device()?, environment],
        )?;
        Ok(())
    }

    /// Resolve an opaque reference, including a delivery accepted before the server received its relay receipt.
    pub fn apple_tap(&self, id: Uuid) -> Result<ApplePushTap> {
        let (camera, incident): (String, String) = self
            .tx
            .query_row(
                "SELECT d.camera,d.incident FROM control_apple_deliveries d
             JOIN control_apple_registrations r ON r.generation=d.generation
             WHERE d.id=? AND r.device=? AND d.handed_off>0 AND d.expires>?",
                params![
                    id.to_string(),
                    self.apple_device()?,
                    self.now / 1_000_000 - 7 * DAY
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or(Error::Rule("not_found"))?;
        let camera_id = Id::try_from(camera)?;
        self.camera_access(&camera_id, false, true)?;
        Ok(ApplePushTap {
            camera_id,
            incident_id: incident.try_into()?,
        })
    }
}

/// Private server-to-device event contents.
#[derive(Serialize)]
pub struct Event<'a> {
    /// Camera ID.
    pub camera_id: &'a str,
    /// Display name.
    pub camera_name: &'a str,
    /// Detected class, or the incident kind.
    pub class: &'a str,
    /// Human-readable event description.
    pub description: &'a str,
    /// Incident ID.
    pub incident_id: &'a str,
    /// Incident start in Unix microseconds.
    pub start_us: i64,
    /// Start or end.
    pub phase: &'a str,
    /// For a start sent because a zone was reached later in the event, when that was. It is queued beside the start another
    /// rule sent, not taken for it.
    #[serde(skip)]
    pub reached_us: Option<i64>,
    /// The picture other receivers get with this event. The device is sent a ticket for it instead.
    #[serde(skip)]
    pub picture: Option<Picture>,
}

/// A stored snapshot, or its subject crop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Picture {
    /// Snapshot ID.
    pub snapshot: Uuid,
    /// Whether it is the subject crop rather than the full still.
    pub subject: bool,
}

/// What is sealed for one delivery.
#[derive(Serialize)]
struct Envelope<'a> {
    #[serde(flatten)]
    event: &'a Event<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    picture: Option<String>,
}

/// A due delivery with authorization and its current registration verified.
pub struct Due {
    /// The stable delivery and tap identifier.
    pub id: Uuid,
    /// Generation verified for this attempt.
    pub generation: String,
    /// Number of previous attempts.
    pub attempts: u32,
    /// Absolute expiry in Unix seconds.
    pub expires: i64,
    /// APNs build environment.
    pub environment: Environment,
    /// APNs topic.
    pub topic: String,
    /// APNs token, decrypted solely for the relay request.
    pub token: String,
    /// Encrypted APNs payload.
    pub blob: Vec<u8>,
}

/// Result to record for a relay attempt.
pub enum Outcome {
    /// APNs accepted the delivery.
    Accepted,
    /// APNs refused this registration.
    InvalidToken,
    /// The relay or provider is temporarily unavailable.
    Transient(Option<u64>),
    /// The relay has asked to be retried after this many seconds.
    RateLimited(u64),
    /// The relay sends only for a server with Spywake+. The registration stays, and so does every other alert.
    NeedsPlus,
    /// Configuration needs attention.
    Configuration,
}

fn parse_uuid(value: &str) -> Result<Uuid> {
    Uuid::parse_str(value).map_err(|_| Error::Unavailable)
}

fn camera_allowed(db: &Transaction, account: &str, camera: &str) -> Result<bool> {
    let exists = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM control_items WHERE kind='camera' AND id=? AND value IS NOT NULL)",
        [camera], |r| r.get::<_, bool>(0),
    )?;
    let user = items::value::<User>(db, "user", account)?;
    Ok(exists
        && user.is_some_and(|u| {
            matches!(u.role, Role::Admin)
                || u.grants
                    .iter()
                    .any(|g| g.camera_id.as_str() == camera && g.playback)
        }))
}

impl Control {
    /// Reconcile push credentials with registrations recovered from an installation backup.
    pub fn restore_apple(&mut self, data: &Path) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows = {
            let mut query = tx.prepare(
                "SELECT generation,environment,topic,sealed_token,fingerprint FROM control_apple_registrations ORDER BY rowid DESC",
            )?;
            query
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Vec<u8>>(3)?,
                        r.get::<_, Option<Vec<u8>>>(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if rows.is_empty() {
            return Ok(());
        }
        let keys = Keys::open(data).ok();
        let credentials = keys.as_ref().and_then(|keys| {
            rows.iter()
                .map(|(generation, env, topic, sealed, _)| {
                    let token = keys.open_token(generation, sealed).ok()?;
                    keys.fingerprint(env, topic, &token).ok()
                })
                .collect::<Option<Vec<_>>>()
        });
        if let Some(fingerprints) = credentials {
            let mut seen = std::collections::HashSet::new();
            for ((generation, _, _, _, old), fingerprint) in rows.iter().zip(fingerprints) {
                if !seen.insert(fingerprint) {
                    tx.execute(
                        "DELETE FROM control_apple_registrations WHERE generation=?",
                        [generation],
                    )?;
                } else if old.is_none() {
                    // A registration with a fingerprint can already have claimed this destination.
                    tx.execute(
                        "DELETE FROM control_apple_registrations WHERE fingerprint=?",
                        [fingerprint.as_slice()],
                    )?;
                    tx.execute(
                        "UPDATE control_apple_registrations SET fingerprint=? WHERE generation=?",
                        params![fingerprint.as_slice(), generation],
                    )?;
                }
            }
            tx.commit()?;
            return Ok(());
        }
        tx.execute("DELETE FROM control_apple_registrations", [])?;
        let sender = keys
            .as_ref()
            .and_then(|keys| Some(keys.sender().ok()?.public()))
            .map(|key| STANDARD.encode(key));
        tx.execute(
            "INSERT OR REPLACE INTO control_apple_recovery VALUES(1,?)",
            [sender],
        )?;
        if keys.is_none() && private_dir(&data.join("apple-push")).is_ok() {
            let _ = std::fs::remove_file(data.join("apple-push/keys-v1"));
        }
        tx.commit()?;
        Ok(())
    }

    /// Admit a rule match for eligible registrations, reusing the receipt across overlapping rules.
    pub fn queue_apple(
        &mut self,
        keys: &Keys,
        rule: &str,
        recipients: &sw_api::AppleDevices,
        event: &Event<'_>,
    ) -> Result<()> {
        if recipients.account_ids.is_empty() || (event.phase == "end" && !recipients.send_end) {
            return Ok(());
        }
        let now = now_us()? / 1_000_000;
        let expires = now + LIFETIME;
        // One delivery per registration, incident and this; everything but `end` is a start.
        let phase = match event.reached_us {
            Some(at) => format!("start-{at}"),
            None => event.phase.to_owned(),
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sender = keys.sender()?;
        let mut find = tx.prepare(
            "SELECT r.generation,r.key_id,r.public_key FROM control_apple_registrations r
             JOIN control_tokens t ON t.id=r.device WHERE t.user_id=? AND (t.expires IS NULL OR t.expires>?)",
        )?;
        for account in &recipients.account_ids {
            if !camera_allowed(&tx, account.as_str(), event.camera_id)? {
                continue;
            }
            let rows = find.query_map(params![account.as_str(), now * 1_000_000], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                ))
            })?;
            for row in rows {
                let (generation, key_id, public) = row?;
                if event.phase == "end" && !tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM control_apple_deliveries s JOIN control_apple_rules rr ON rr.delivery=s.id
                             WHERE s.generation=? AND s.incident=? AND s.phase<>'end'
                             AND s.outcome IN ('accepted','pending') AND rr.rule=?)",
                            params![generation,event.incident_id,rule], |r| r.get::<_, bool>(0),
                        )? { continue; }
                let found: Option<String> = tx.query_row(
                    "SELECT id FROM control_apple_deliveries WHERE generation=? AND incident=? AND phase=?",
                    params![generation,event.incident_id,phase], |r| r.get(0),
                ).optional()?;
                let delivery = match found {
                    Some(id) => id,
                    None => {
                        if tx.query_row(
                            "SELECT count(*)>=200 FROM control_apple_deliveries WHERE generation=? AND outcome='pending'",
                            [&generation], |r| r.get::<_, bool>(0),
                        )? { continue; }
                        let id = Uuid::new_v4();
                        let id_text = id.to_string();
                        let picture = event
                            .picture
                            .map(|_| keys.picture_ticket(&id_text, &generation))
                            .transpose()?;
                        let plain = serde_json::to_vec(&Envelope { event, picture })?;
                        let mut header = vec![1];
                        header.extend(expires.to_be_bytes());
                        header.extend(parse_uuid(&key_id)?.as_bytes());
                        header.extend(id.as_bytes());
                        let blob = sender.seal(&public, header, &plain)?;
                        if blob.len() > 1050 {
                            return Err(Error::Rule("invalid_value"));
                        }
                        tx.execute(
                            "INSERT INTO control_apple_deliveries(id,generation,camera,incident,phase,expires,next_at,snapshot,subject,blob)
                             VALUES(?,?,?,?,?,?,?,?,?,?)",
                            params![id_text,generation,event.camera_id,event.incident_id,phase,expires,now,
                                event.picture.map(|p| p.snapshot.to_string()),event.picture.is_some_and(|p| p.subject),blob],
                        )?;
                        id_text
                    }
                };
                tx.execute(
                    "INSERT OR IGNORE INTO control_apple_rules VALUES(?,?)",
                    params![delivery, rule],
                )?;
            }
        }
        drop(find);
        tx.commit()?;
        Ok(())
    }

    /// Trim old outcomes and their rule references.
    pub fn prune_apple(&self, now_us: i64) -> Result<()> {
        self.db.execute(
            "DELETE FROM control_apple_deliveries WHERE expires<=?",
            [now_us / 1_000_000 - 7 * DAY],
        )?;
        Ok(())
    }

    /// The Unix second the first pending Apple delivery is due, `None` with none pending. This avoids loading
    /// credentials for an idle queue.
    pub fn apple_due_at(&self) -> Result<Option<i64>> {
        Ok(self.db.query_row(
            "SELECT min(next_at) FROM control_apple_deliveries WHERE outcome='pending'",
            [],
            |r| r.get(0),
        )?)
    }

    /// Choose a sendable delivery, expiring old ones and checking the device session and camera grant again.
    pub fn next_apple(&mut self, keys: &Keys, handing_off: bool) -> Result<Option<Due>> {
        let now = now_us()? / 1_000_000;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE control_apple_deliveries SET outcome='expired', blob=X''
             WHERE outcome='pending' AND expires<=?",
            [now],
        )?;
        tx.execute(
            "UPDATE control_apple_deliveries AS d SET outcome='start_not_delivered', blob=X''
             WHERE d.outcome='pending' AND d.phase='end' AND NOT EXISTS (
                 SELECT 1 FROM control_apple_deliveries s WHERE s.generation=d.generation AND s.incident=d.incident
                 AND s.phase<>'end' AND s.outcome IN ('accepted','pending')
             )", [],
        )?;
        let due = loop {
            let row = tx.query_row(
                &format!("SELECT d.id,d.generation,d.camera,d.attempts,d.expires,r.environment,r.topic,r.sealed_token,d.blob,t.user_id
                 FROM control_apple_deliveries d {CURRENT}
                 WHERE d.outcome='pending' AND d.next_at<=?2
                 AND (d.phase<>'end' OR EXISTS (
                     SELECT 1 FROM control_apple_deliveries s WHERE s.generation=d.generation AND s.incident=d.incident
                     AND s.phase<>'end' AND s.outcome='accepted'
                 ))
                 ORDER BY d.next_at,d.id LIMIT 1"),
                params![now*1_000_000,now],
                |r| Ok((r.get::<_, String>(0)?,r.get::<_, String>(1)?,r.get::<_, String>(2)?,r.get(3)?,r.get(4)?,
                    r.get::<_, String>(5)?,r.get(6)?,r.get::<_, Vec<u8>>(7)?,r.get(8)?,r.get::<_, String>(9)?)),
            ).optional()?;
            let Some((
                id,
                generation,
                camera,
                attempts,
                expires,
                environment,
                topic,
                sealed,
                blob,
                account,
            )) = row
            else {
                break None;
            };
            if !camera_allowed(&tx, &account, &camera)? {
                tx.execute("UPDATE control_apple_deliveries SET outcome='grant_removed',blob=X'' WHERE id=?", [&id])?;
                continue;
            }
            let environment = match environment.as_str() {
                "development" => Environment::Development,
                "production" => Environment::Production,
                _ => return Err(Error::Unavailable),
            };
            let Ok(token) = keys.open_token(&generation, &sealed) else {
                tx.execute("UPDATE control_apple_deliveries SET outcome='credentials_unavailable',blob=X'' WHERE id=?", [&id])?;
                continue;
            };
            if handing_off {
                tx.execute(
                    "UPDATE control_apple_deliveries SET handed_off=? WHERE id=? AND handed_off=0",
                    params![now, id],
                )?;
            }
            break Some(Due {
                id: parse_uuid(&id)?,
                generation,
                attempts,
                expires,
                environment,
                topic,
                token,
                blob,
            });
        };
        tx.commit()?;
        Ok(due)
    }

    /// The stored picture that `ticket` opens for `delivery`. The ticket stands in for a session, so whatever it opens
    /// is checked as a new attempt to send would be, at every read. Every refusal is `not_found`; one without this
    /// delivery's ticket counts against `source` as any other refused credential does.
    pub fn apple_picture<'k>(
        &mut self,
        keys: impl FnOnce() -> Result<&'k Keys>,
        delivery: &str,
        ticket: &str,
        source: &str,
    ) -> Result<Picture> {
        let now = now_us()?;
        let buckets = [access::source_bucket(source)];
        let tx = self.db.transaction()?;
        access::throttle(&tx, &access::borrowed(&buckets), now)?;
        let generation: Option<String> = tx
            .query_row(
                "SELECT generation FROM control_apple_deliveries WHERE id=?",
                [delivery],
                |r| r.get(0),
            )
            .optional()?;
        // Credentials that can't be read refuse the ticket like any other, so the answer says nothing about them.
        let expected = generation
            .and_then(|generation| keys().ok()?.picture_ticket(delivery, &generation).ok());
        if !expected.is_some_and(|t| t.as_bytes().ct_eq(ticket.as_bytes()).into()) {
            drop(tx);
            self.count_refused(&buckets, now);
            return Err(Error::Rule("not_found"));
        }
        let (camera, snapshot, subject, account): (String, String, bool, String) = tx
            .query_row(
                &format!(
                    "SELECT d.camera,d.snapshot,d.subject,t.user_id FROM control_apple_deliveries d {CURRENT}
                     WHERE d.id=?2 AND d.handed_off>0 AND d.expires>?3 AND d.snapshot IS NOT NULL"
                ),
                params![now, delivery, now / 1_000_000],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .ok_or(Error::Rule("not_found"))?;
        if !camera_allowed(&tx, &account, &camera)? {
            return Err(Error::Rule("not_found"));
        }
        Ok(Picture {
            snapshot: parse_uuid(&snapshot)?,
            subject,
        })
    }

    /// Record an attempt, without allowing an old outcome to affect the new registration.
    pub fn finish_apple(&mut self, due: &Due, outcome: Outcome) -> Result<()> {
        let time = now_us()?;
        let now = time / 1_000_000;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (status, after) = match outcome {
            Outcome::Accepted => ("accepted", None),
            Outcome::InvalidToken => ("invalid_token", None),
            Outcome::NeedsPlus => ("needs_plus", None),
            Outcome::Configuration => ("configuration_failure", None),
            Outcome::Transient(delay) => ("transient_failure", Some(delay.unwrap_or(0))),
            Outcome::RateLimited(seconds) => ("rate_limited", Some(seconds)),
        };
        let retry = after.and_then(|delay| {
            let request = i64::try_from(delay).ok()?;
            let at =
                (time + 999_999) / 1_000_000 + request.min(LIFETIME).max(1 << due.attempts.min(6));
            (at < due.expires).then_some(at)
        });
        tx.execute(
            "UPDATE control_apple_deliveries SET outcome=?,last_outcome=?,next_at=?,attempts=attempts+1,
             blob=CASE WHEN ? THEN blob ELSE X'' END WHERE id=? AND generation=? AND outcome='pending'",
            params![if retry.is_some() { "pending" } else { status }, status, retry.unwrap_or(now), retry.is_some(), due.id.to_string(), due.generation],
        )?;
        if matches!(outcome, Outcome::InvalidToken) {
            tx.execute(
                "DELETE FROM control_apple_registrations WHERE generation=?",
                [&due.generation],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
