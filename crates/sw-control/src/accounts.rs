//! Private password, email-link and sign-in challenge operations for device accounts.
use crate::{
    Authorized, Control, Error, Id, Issued, Result, access, id, items, mac, now_us,
    pairing::DeviceIssuer, random, secret,
};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior::Immediate, params,
};
use subtle::ConstantTimeEq;
use sw_api::{CompletePassword, Delivery, Secret, User, VerifySignIn};

mod local_ticket;
pub(crate) use local_ticket::{Asked, LocalTickets};

const SECOND: i64 = 1_000_000;
const MINUTE: i64 = 60 * SECOND;
const PAUSE: i64 = 15 * MINUTE;
const BAD: Error = Error::Rule("unauthenticated");
const NO_SENDER: Error = Error::Rule("account_email_unavailable");
// Same Argon2id parameters and lengths as a stored password. Used even for accounts with no password.
const DUMMY: &str = "$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// Setup and reset links have distinct lifetimes.
#[derive(Clone, Copy)]
pub enum LinkPurpose {
    /// A seven-day link requested by an admin.
    Setup,
    /// A one-hour link requested from the sign-in page.
    Reset,
}
impl LinkPurpose {
    fn value(self) -> (&'static str, i64) {
        match self {
            Self::Setup => ("setup", 7 * 24 * 60 * MINUTE),
            Self::Reset => ("reset", 60 * MINUTE),
        }
    }
}

/// A verified address and the selected receiver. Used only for sending email.
pub struct Recipient {
    /// Owning person's email.
    pub email: String,
    /// Selected email receiver.
    pub channel: Id,
}

/// A password setup or reset link, delivered only by email.
pub struct PasswordLink {
    /// Destination and sender configuration.
    pub to: Recipient,
    /// One-time secret.
    pub token: Secret,
}

/// What followed a correct password.
pub enum SignIn {
    /// The device was issued from home.
    Home(SignedIn),
    /// The device is waiting for a six-digit code, delivered only by email.
    Away {
        /// Destination and sender configuration.
        to: Recipient,
        /// Opaque challenge ID returned to the client.
        challenge: Id,
        /// The code for the email.
        code: Secret,
    },
}

/// Fresh device and the optional destination for its sign-in notice.
pub struct SignedIn {
    /// Device credentials delivered as for an invitation, with no replay receipt.
    pub issued: Issued,
    /// Where the notice goes, when account email is configured.
    pub notice: Option<Recipient>,
}

fn normalize(email: &str) -> String {
    email.trim().to_ascii_lowercase()
}

pub(crate) fn validate_email(email: &str) -> Result<Option<String>> {
    let email = normalize(email);
    if email.is_empty() {
        return Ok(None);
    }
    if email.len() > 254 || !email.is_ascii() || !sw_notify::valid_recipient(&email) {
        return Err(Error::invalid(
            "invalid_email",
            "Enter a valid email address.",
            Some("email"),
        ));
    }
    Ok(Some(email))
}

fn hash(password: &Secret) -> Result<String> {
    if password.expose().chars().count() < 10 {
        return Err(Error::invalid(
            "short_password",
            "Use at least 10 characters.",
            Some("password"),
        ));
    }
    let salt = SaltString::encode_b64(&random::<16>()?).map_err(|_| Error::Unavailable)?;
    Argon2::default()
        .hash_password(password.expose().as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| Error::Unavailable)
}

pub(crate) fn clear_pending(tx: &Transaction<'_>, user: &str) -> Result<()> {
    tx.execute("DELETE FROM control_password_links WHERE user_id=?", [user])?;
    tx.execute("DELETE FROM control_sign_in_codes WHERE user_id=?", [user])?;
    Ok(())
}

fn set_password(
    tx: &Transaction<'_>,
    key: &[u8],
    user: &str,
    email: Option<&str>,
    password: &Secret,
) -> Result<()> {
    if let Some(email) = email {
        tx.execute(
            "DELETE FROM control_target_attempts WHERE bucket=?",
            [target(key, b"password-attempt", email)?],
        )?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO control_passwords VALUES(?,?)",
        params![user, hash(password)?],
    )?;
    clear_pending(tx, user)
}

fn sender(conn: &Connection) -> Result<Option<Id>> {
    conn.query_row(
        "SELECT i.id FROM control_account_email a JOIN control_items i ON i.id=a.channel_id
         WHERE i.kind='notification_channel' AND json_extract(i.value,'$.type')='email'",
        [],
        |row| row.get::<_, String>(0),
    )
    .optional()?
    .map(TryInto::try_into)
    .transpose()
    .map_err(Into::into)
}

fn recipient(conn: &Connection, email: String) -> Result<Option<Recipient>> {
    Ok(sender(conn)?.map(|channel| Recipient { email, channel }))
}

fn link(
    tx: &Transaction<'_>,
    key: &[u8],
    user: &str,
    to: Recipient,
    purpose: LinkPurpose,
    now: i64,
) -> Result<PasswordLink> {
    let (purpose, duration) = purpose.value();
    let token = secret()?;
    let verifier = mac(key, &[b"password-link", token.as_bytes()])?;
    tx.execute(
        "INSERT INTO control_password_links VALUES(?,?,?,?)",
        params![user, purpose, verifier.as_slice(), now + duration],
    )?;
    tx.execute(
        "DELETE FROM control_password_links WHERE rowid IN (
            SELECT rowid FROM control_password_links WHERE user_id=? AND purpose=? ORDER BY rowid DESC LIMIT -1 OFFSET 3
         )",
        params![user, purpose],
    )?;
    Ok(PasswordLink {
        to,
        token: token.into(),
    })
}

fn account(conn: &Connection, email: &str) -> Result<Option<(String, Option<String>)>> {
    Ok(conn.query_row(
        "SELECT i.id,p.hash FROM control_items i LEFT JOIN control_passwords p ON p.user_id=i.id
         WHERE i.kind='user' AND lower(json_extract(i.value,'$.email'))=? AND json_extract(i.value,'$.email') IS NOT NULL",
        [email], |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()?)
}

fn target(key: &[u8], purpose: &[u8], email: &str) -> Result<String> {
    let verifier = mac(key, &[purpose, email.as_bytes()])?;
    Ok(format!("account:{}", URL_SAFE_NO_PAD.encode(verifier)))
}

fn check_rate(tx: &Connection, buckets: &[(&str, i32)], now: i64) -> Result<()> {
    match access::retry_at(tx, buckets, now)? {
        Some(end) => Err(Error::Throttled(((end - now + SECOND - 1) / SECOND) as u64)),
        None => Ok(()),
    }
}

fn failed(
    tx: Transaction<'_>,
    src: (&str, i32),
    target: Option<(&str, i32)>,
    now: i64,
) -> Result<Error> {
    access::fail(&tx, &[src], now)?;
    if let Some(target) = target {
        access::count_failures(&tx, &[target], now, PAUSE, true)?;
    }
    let answer = check_rate(
        &tx,
        &[Some(src), target]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>(),
        now,
    );
    tx.commit()?;
    Ok(answer.err().unwrap_or(BAD))
}

fn code() -> Result<String> {
    // Reject the incomplete range to give every six-digit code equal probability.
    loop {
        let value = u32::from_le_bytes(random::<4>()?);
        if value < 4_294_000_000 {
            return Ok(format!("{:06}", value % 1_000_000));
        }
    }
}

impl Authorized<'_> {
    /// Select the email receiver used for account emails.
    pub fn set_account_email_sender(&self, channel: Option<Id>) -> Result<()> {
        self.full_sign_in()?;
        if let Some(id) = channel {
            if !self.tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM control_items WHERE kind='notification_channel' AND id=?
                 AND json_extract(value,'$.type')='email')", [id.as_str()], |r| r.get::<_, bool>(0),
            )? {
                return Err(Error::Rule("invalid_value"));
            }
            self.tx.execute(
                "INSERT OR REPLACE INTO control_account_email VALUES(1,?)",
                [id.as_str()],
            )?;
        } else {
            self.tx.execute("DELETE FROM control_account_email", [])?;
        }
        Ok(())
    }

    /// Require administration to remove a notification channel, and a full sign-in for the one that sends account
    /// emails, because no password link could be sent without it.
    pub(crate) fn channel_change(&self, channel: &Id) -> Result<()> {
        self.admin()?;
        let sends_account_email: bool = self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM control_account_email WHERE channel_id=?)",
            [channel.as_str()],
            |r| r.get(0),
        )?;
        if sends_account_email {
            self.full_sign_in()?;
        }
        Ok(())
    }

    /// Read the currently selected account email receiver.
    pub fn account_email_sender(&self) -> Result<Option<Id>> {
        self.admin()?;
        sender(self.tx)
    }

    /// Change a person's password. Devices that signed in themselves stay; browser sessions opened from an app end.
    pub fn set_password(&mut self, user: &Id, password: &Secret) -> Result<()> {
        self.full_sign_in()?;
        let person = self.user(user)?;
        set_password(
            self.tx,
            self.digest_key,
            user.as_str(),
            person.value.email.as_deref(),
            password,
        )?;
        self.end_opened(user)
    }

    /// Make a one-use setup link for delivery to the person's email.
    pub fn setup_password(&self, user: &Id) -> Result<PasswordLink> {
        self.full_sign_in()?;
        let email = self
            .user(user)?
            .value
            .email
            .ok_or(Error::Rule("account_email_missing"))?;
        let to = recipient(self.tx, email)?.ok_or(NO_SENDER)?;
        link(
            self.tx,
            self.digest_key,
            user.as_str(),
            to,
            LinkPurpose::Setup,
            self.now,
        )
    }
}

/// A private snapshot of the login verifier and the buckets that govern it.
pub struct PasswordCheck {
    email: String,
    source: String,
    target: String,
    row: Option<(String, Option<String>)>,
    matched: bool,
}

impl PasswordCheck {
    /// Verify on a blocking worker, without holding a database connection.
    pub fn verify(mut self, password: &Secret) -> Result<Self> {
        let stored = self.row.as_ref().and_then(|row| row.1.as_deref());
        let phc = PasswordHash::new(stored.unwrap_or(DUMMY)).map_err(|_| Error::Unavailable)?;
        let matched = Argon2::default()
            .verify_password(password.expose().as_bytes(), &phc)
            .is_ok();
        self.matched = matched && stored.is_some();
        Ok(self)
    }
}

impl Control {
    /// Check the existing password or reset-link source bucket without acquiring the writer.
    pub fn check_account_source(&self, source: &str, reset: bool) -> Result<()> {
        let (prefix, limit) = if reset {
            ("reset-link", 10)
        } else {
            ("password", 20)
        };
        check_rate(
            &self.db,
            &[(&format!("{prefix}:{source}"), limit)],
            now_us()?,
        )
    }

    /// Read the current verifier and check whether this attempt may proceed.
    pub fn start_password_sign_in(&self, email: &str, source: &str) -> Result<PasswordCheck> {
        let email = normalize(email);
        let source = format!("password:{source}");
        let target = target(&self.digest_key, b"password-attempt", &email)?;
        check_rate(&self.db, &[(&source, 20), (&target, 10)], now_us()?)?;
        let row = account(&self.db, &email)?;
        Ok(PasswordCheck {
            email,
            source,
            target,
            row,
            matched: false,
        })
    }

    /// Every administrator with an email address, for a notice about the server itself. Nobody without account email.
    pub fn account_admins(&self) -> Result<Vec<Recipient>> {
        let Some(channel) = sender(&self.db)? else {
            return Ok(vec![]);
        };
        let mut found = self.db.prepare(
            "SELECT json_extract(value,'$.email') FROM control_items
             WHERE kind='user' AND json_extract(value,'$.role')='admin' AND json_extract(value,'$.email') IS NOT NULL ORDER BY id",
        )?;
        let found = found.query_map([], |row| row.get::<_, String>(0))?;
        found
            .map(|email| {
                Ok(Recipient {
                    email: email?,
                    channel: channel.clone(),
                })
            })
            .collect()
    }

    /// Recheck a verified attempt and issue a device or make an emailed challenge.
    pub fn password_sign_in(
        &mut self,
        check: PasswordCheck,
        name: String,
        delivery: Delivery,
        home: bool,
        can_mail: bool,
    ) -> Result<SignIn> {
        let PasswordCheck {
            email,
            source,
            target: password_target,
            row,
            matched,
        } = check;
        let issuer = DeviceIssuer::from_fields(&self.digest_key, &self.installation, &self.drive);
        let tx = self.db.transaction_with_behavior(Immediate)?;
        let now = now_us()?;
        let src = (source.as_str(), 20);
        let dst = (password_target.as_str(), 10);
        check_rate(&tx, &[src, dst], now)?;
        if account(&tx, &email)? != row {
            return Err(BAD);
        }
        let Some((user, _)) = row.filter(|_| matched) else {
            return Err(failed(tx, src, Some(dst), now)?);
        };
        items::valid_name(&name)?;
        let notice = recipient(&tx, email)?.filter(|_| can_mail);
        if !home {
            let to = notice.ok_or(NO_SENDER)?;
            let origin = format!("code-issue:{source}");
            let account = target(&self.digest_key, b"code-issue", &user)?;
            let issuance = [(origin.as_str(), 10), (account.as_str(), 5)];
            check_rate(&tx, &issuance, now)?;
            access::count_failures(&tx, &issuance, now, 60 * MINUTE, false)?;
            let challenge = id()?;
            let code = code()?;
            let verifier = mac(
                &self.digest_key,
                &[
                    b"sign-in-code",
                    challenge.as_str().as_bytes(),
                    code.as_bytes(),
                ],
            )?;
            tx.execute(
                "INSERT INTO control_sign_in_codes VALUES(?,?,?,?,0,?,?)",
                params![
                    user,
                    challenge.as_str(),
                    verifier.as_slice(),
                    now + 10 * MINUTE,
                    name,
                    matches!(delivery, Delivery::Cookie)
                ],
            )?;
            tx.execute(
                "DELETE FROM control_sign_in_codes WHERE rowid IN (
                    SELECT rowid FROM control_sign_in_codes WHERE user_id=? ORDER BY rowid DESC LIMIT -1 OFFSET 3
                 )", [&user],
            )?;
            tx.commit()?;
            return Ok(SignIn::Away {
                to,
                challenge,
                code: code.into(),
            });
        }
        let (issued, revision) = issuer.issue(&tx, user.try_into()?, name, delivery, now)?;
        tx.execute(
            "DELETE FROM control_target_attempts WHERE bucket=?",
            [&password_target],
        )?;
        tx.commit()?;
        if let Some(revision) = revision {
            self.journal.advance(revision);
        }
        Ok(SignIn::Home(SignedIn { issued, notice }))
    }

    /// Consume an emailed sign-in challenge and issue the device once.
    pub fn verify_sign_in(
        &mut self,
        input: VerifySignIn,
        source: &str,
        has_origin: bool,
    ) -> Result<SignedIn> {
        let now = now_us()?;
        let issuer = DeviceIssuer::from_fields(&self.digest_key, &self.installation, &self.drive);
        let tx = self.db.transaction_with_behavior(Immediate)?;
        let source = format!("password:{source}");
        let src = (source.as_str(), 20);
        check_rate(&tx, &[src], now)?;
        let Some((user, verifier, expires, attempts, name, cookie)) = tx.query_row(
            "SELECT user_id,verifier,expires,attempts,name,cookie FROM control_sign_in_codes WHERE challenge=?", [input.challenge.as_str()],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, i64>(2)?, r.get::<_, u8>(3)?, r.get::<_, String>(4)?, r.get::<_, bool>(5)?)),
        ).optional()? else {
            return Err(failed(tx, src, None, now)?);
        };
        if cookie && !has_origin {
            return Err(Error::Rule("forbidden"));
        }
        let person = items::value::<User>(&tx, "user", &user)?;
        let email = person.and_then(|person| person.email).ok_or(BAD)?;
        let target = target(&self.digest_key, b"password-attempt", &email)?;
        let dst = (target.as_str(), 10);
        check_rate(&tx, &[dst], now)?;
        if expires <= now || attempts >= 5 {
            return Err(failed(tx, src, None, now)?);
        }
        let actual = mac(
            &self.digest_key,
            &[
                b"sign-in-code",
                input.challenge.as_str().as_bytes(),
                input.code.expose().as_bytes(),
            ],
        )?;
        if !bool::from(actual.as_slice().ct_eq(&verifier)) {
            tx.execute(
                "UPDATE control_sign_in_codes SET attempts=attempts+1 WHERE challenge=?",
                [input.challenge.as_str()],
            )?;
            return Err(failed(tx, src, Some(dst), now)?);
        }
        let notice = recipient(&tx, email)?;
        tx.execute(
            "DELETE FROM control_sign_in_codes WHERE challenge=?",
            [input.challenge.as_str()],
        )?;
        let delivery = if cookie {
            Delivery::Cookie
        } else {
            Delivery::Bearer
        };
        let (issued, revision) = issuer.issue(&tx, user.try_into()?, name, delivery, now)?;
        tx.execute(
            "DELETE FROM control_target_attempts WHERE bucket=?",
            [&target],
        )?;
        tx.commit()?;
        if let Some(revision) = revision {
            self.journal.advance(revision);
        }
        Ok(SignedIn { issued, notice })
    }

    /// Request a link without exposing whether there is a matching person.
    pub fn reset_password(&mut self, email: &str, source: &str) -> Result<Option<PasswordLink>> {
        let now = now_us()?;
        let tx = self.db.transaction_with_behavior(Immediate)?;
        let email = normalize(email);
        let source = format!("reset-link:{source}");
        let target = target(&self.digest_key, b"reset-link", &email)?;
        let buckets = [(source.as_str(), 10), (target.as_str(), 3)];
        check_rate(&tx, &buckets, now)?;
        access::fail(&tx, &buckets, now)?;
        let mail = match (account(&tx, &email)?, recipient(&tx, email)?) {
            (Some((user, _)), Some(to)) => Some(link(
                &tx,
                &self.digest_key,
                &user,
                to,
                LinkPurpose::Reset,
                now,
            )?),
            _ => None,
        };
        tx.commit()?;
        Ok(mail)
    }

    /// Spend an email link, change the password and sign this browser in atomically.
    pub fn complete_password(&mut self, input: CompletePassword, source: &str) -> Result<SignedIn> {
        let now = now_us()?;
        let issuer = DeviceIssuer::from_fields(&self.digest_key, &self.installation, &self.drive);
        let tx = self.db.transaction_with_behavior(Immediate)?;
        let bucket = format!("password:{source}");
        let src = (bucket.as_str(), 20);
        check_rate(&tx, &[src], now)?;
        let verifier = mac(
            &self.digest_key,
            &[b"password-link", input.token.expose().as_bytes()],
        )?;
        let Some(user): Option<String> = tx
            .query_row(
                "SELECT user_id FROM control_password_links WHERE verifier=? AND expires>?",
                params![verifier.as_slice(), now],
                |r| r.get(0),
            )
            .optional()?
        else {
            return Err(failed(tx, src, None, now)?);
        };
        let email = items::value::<User>(&tx, "user", &user)?
            .and_then(|person| person.email)
            .ok_or(BAD)?;
        items::valid_name(&input.name)?;
        set_password(&tx, &self.digest_key, &user, Some(&email), &input.password)?;
        let notice = recipient(&tx, email)?;
        let user: Id = user.try_into()?;
        let mut a = issuer.open(&tx, user.clone(), now);
        a.end_opened(&user)?;
        let issued = a.issue_device(user, input.name, Delivery::Cookie, None)?;
        let revision = a.finish()?;
        tx.commit()?;
        if let Some(revision) = revision {
            self.journal.advance(revision);
        }
        Ok(SignedIn { issued, notice })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Condition, Credential};
    use serde_json::json;
    use sw_api::{PutUser, Role};

    const EMAIL: &str = "person@example.test";
    const PASSWORD: &str = "fixture password";
    const NEXT: &str = "another fixture password";

    fn person(email: &str) -> PutUser {
        PutUser {
            email: Some(email.to_owned()),
            name: "Household member".into(),
            role: Role::Admin,
            grants: vec![],
            can_switch_mode: None,
            may_send_links: None,
        }
    }

    fn setup(control: &mut Control, with_mail: bool) -> Id {
        let user = id().unwrap();
        control
            .authorized(Credential::Owner, "unix", |a| {
                a.put_user(&user, Condition::Create, person(EMAIL))?;
                a.set_password(&user, &PASSWORD.to_owned().into())?;
                if with_mail {
                    let channel = id()?;
                    a.save(
                        "notification_channel",
                        &channel,
                        1,
                        json!({"type": "email"}),
                    )?;
                    a.set_account_email_sender(Some(channel))?;
                }
                Ok(())
            })
            .unwrap();
        user
    }

    use sw_api::PasswordSignIn;

    fn sign_in(
        c: &mut Control,
        input: PasswordSignIn,
        source: &str,
        home: bool,
        can_mail: bool,
    ) -> Result<SignIn> {
        let check = c
            .start_password_sign_in(&input.email, source)?
            .verify(&input.password)?;
        c.password_sign_in(check, input.name, input.delivery, home, can_mail)
    }

    fn input(email: &str, password: &str) -> PasswordSignIn {
        PasswordSignIn {
            email: email.into(),
            password: password.to_owned().into(),
            name: "Fixture phone".into(),
            delivery: Delivery::Bearer,
        }
    }

    #[test]
    fn account_email_is_unique_and_passwords_are_private() {
        let root = tempfile::tempdir().unwrap();
        let mut c = Control::open(root.path()).unwrap();
        let user = setup(&mut c, false);
        let duplicate = c
            .authorized(Credential::Owner, "unix", |a| {
                a.put_user(&id()?, Condition::Create, person("PERSON@example.test"))
            })
            .unwrap_err();
        assert_eq!(duplicate.reason(), Some("email_in_use"));
        let short = c
            .authorized(Credential::Owner, "unix", |a| {
                a.set_password(&user, &"123456789".to_owned().into())
            })
            .unwrap_err();
        assert_eq!(short.reason(), Some("short_password"));
        assert!(!format!("{:?}", input(EMAIL, PASSWORD)).contains(PASSWORD));
        let phc: String =
            c.db.query_row("SELECT hash FROM control_passwords", [], |r| r.get(0))
                .unwrap();
        assert!(phc.starts_with("$argon2id$"));
        assert!(!phc.contains(PASSWORD));
        let view = c
            .authorized(Credential::Owner, "unix", |a| a.user(&user))
            .unwrap();
        assert_eq!(view.value.email.as_deref(), Some(EMAIL));
        let read = serde_json::to_string(&view).unwrap();
        for secret in [phc.as_str(), PASSWORD] {
            assert!(!read.contains(secret));
            for (table, column) in [
                ("control_journal", "changes"),
                ("control_items", "value"),
                ("control_outcomes", "body"),
            ] {
                let matched: i64 =
                    c.db.query_row(
                        &format!("SELECT COUNT(*) FROM {table} WHERE instr({column},?)>0"),
                        [secret],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(matched, 0);
            }
        }
    }

    #[test]
    fn account_password_attempts_pause_for_fifteen_minutes() {
        let root = tempfile::tempdir().unwrap();
        let mut c = Control::open(root.path()).unwrap();
        setup(&mut c, false);
        assert!(matches!(
            sign_in(
                &mut c,
                input("unknown@example.test", "wrong"),
                "192.0.2.1",
                true,
                true
            ),
            Err(Error::Rule("unauthenticated"))
        ));
        for n in 0..10 {
            let result = sign_in(
                &mut c,
                input(EMAIL, "wrong"),
                &format!("192.0.2.{}", n + 2),
                true,
                true,
            );
            if n == 9 {
                assert!(matches!(result, Err(Error::Throttled(900))));
            } else {
                assert!(matches!(result, Err(Error::Rule("unauthenticated"))));
            }
        }
        assert!(matches!(
            sign_in(&mut c, input(EMAIL, PASSWORD), "192.0.2.20", true, true),
            Err(Error::Throttled(899..=900))
        ));
        c.db.execute(
            "UPDATE control_target_attempts SET reset_at=?",
            [now_us().unwrap()],
        )
        .unwrap();
        assert!(matches!(
            sign_in(&mut c, input(EMAIL, PASSWORD), "192.0.2.20", true, true),
            Ok(SignIn::Home(_))
        ));
    }

    #[test]
    fn account_code_expires_and_stops_after_five_failures() {
        let root = tempfile::tempdir().unwrap();
        let mut c = Control::open(root.path()).unwrap();
        setup(&mut c, true);
        let source = "192.0.2.45";
        for expired in [false, true] {
            let SignIn::Away {
                challenge, code, ..
            } = sign_in(&mut c, input(EMAIL, PASSWORD), source, false, true).unwrap()
            else {
                panic!("wanted an away challenge");
            };
            let expires: i64 =
                c.db.query_row("SELECT expires FROM control_sign_in_codes", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert!((9 * MINUTE..=10 * MINUTE).contains(&(expires - now_us().unwrap())));
            if expired {
                c.db.execute("UPDATE control_sign_in_codes SET expires=0", [])
                    .unwrap();
            } else {
                for _ in 0..5 {
                    assert!(matches!(
                        c.verify_sign_in(
                            VerifySignIn {
                                challenge: challenge.clone(),
                                code: "wrong".to_owned().into()
                            },
                            source,
                            false
                        ),
                        Err(Error::Rule("unauthenticated"))
                    ));
                }
            }
            assert!(matches!(
                c.verify_sign_in(VerifySignIn { challenge, code }, source, false),
                Err(Error::Rule("unauthenticated"))
            ));
        }
        let key = format!("password:{source}");
        let now = now_us().unwrap();
        c.db.execute(
            "UPDATE control_source_attempts SET attempts=20,reset_at=? WHERE bucket=?",
            params![now + MINUTE, key],
        )
        .unwrap();
        assert!(matches!(
            sign_in(&mut c, input(EMAIL, PASSWORD), source, true, true),
            Err(Error::Throttled(59..=60))
        ));
    }

    #[test]
    fn account_password_links_expire_and_are_invalidated_by_password_changes() {
        let root = tempfile::tempdir().unwrap();
        let mut c = Control::open(root.path()).unwrap();
        let user = setup(&mut c, true);
        let setup_link = |c: &mut Control| {
            c.authorized(Credential::Owner, "unix", |a| a.setup_password(&user))
                .unwrap()
        };
        let reset_link = |c: &mut Control| c.reset_password(EMAIL, "192.0.2.1").unwrap().unwrap();
        let complete = |token| CompletePassword {
            token,
            password: NEXT.to_owned().into(),
            name: "Browser".into(),
        };

        let setup = setup_link(&mut c);
        let reset = reset_link(&mut c);
        for (kind, duration) in [LinkPurpose::Setup.value(), LinkPurpose::Reset.value()] {
            let expiry: i64 =
                c.db.query_row(
                    "SELECT expires FROM control_password_links WHERE purpose=?",
                    [kind],
                    |r| r.get(0),
                )
                .unwrap();
            assert!((duration - SECOND..=duration).contains(&(expiry - now_us().unwrap())));
        }
        c.db.execute(
            "UPDATE control_password_links SET expires=0 WHERE purpose='setup'",
            [],
        )
        .unwrap();
        assert!(matches!(
            c.complete_password(complete(setup.token), "192.0.2.1"),
            Err(Error::Rule("unauthenticated"))
        ));
        let setup = setup_link(&mut c);
        let receipt_count: i64 =
            c.db.query_row("SELECT COUNT(*) FROM control_receipts", [], |r| r.get(0))
                .unwrap();
        assert_eq!(receipt_count, 0);

        let browser = c
            .complete_password(complete(reset.token.clone()), "192.0.2.1")
            .unwrap();
        assert!(browser.issued.cookie.is_some());
        for used in [reset.token, setup.token] {
            assert!(matches!(
                c.complete_password(complete(used), "192.0.2.1"),
                Err(Error::Rule("unauthenticated"))
            ));
        }
        let setup = setup_link(&mut c);
        let reset = reset_link(&mut c);
        c.authorized(Credential::Owner, "unix", |a| {
            a.set_password(&user, &PASSWORD.to_owned().into())
        })
        .unwrap();
        for used in [reset.token, setup.token] {
            assert!(matches!(
                c.complete_password(complete(used), "192.0.2.1"),
                Err(Error::Rule("unauthenticated"))
            ));
        }
        c.read(
            Credential::Token {
                value: browser.issued.cookie.unwrap().expose(),
                cookie: true,
            },
            "browser",
            |a| {
                assert_eq!(a.session().user_id, user);
                Ok(())
            },
        )
        .unwrap();
    }
    #[test]
    fn review245_reset_and_setup_links_can_coexist() {
        for setup_link in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut c = Control::open(root.path()).unwrap();
            let user = setup(&mut c, true);
            let issue = |c: &mut Control| {
                if setup_link {
                    c.authorized(Credential::Owner, "unix", |a| a.setup_password(&user))
                        .unwrap()
                } else {
                    c.reset_password(EMAIL, "192.0.2.1").unwrap().unwrap()
                }
            };
            let first = issue(&mut c);
            let second = issue(&mut c);
            let third = issue(&mut c);
            let complete = |link: PasswordLink| CompletePassword {
                token: link.token,
                password: NEXT.to_owned().into(),
                name: "Browser".into(),
            };
            assert!(c.complete_password(complete(first), "192.0.2.1").is_ok());
            for pending in [second, third] {
                assert!(matches!(
                    c.complete_password(complete(pending), "192.0.2.1"),
                    Err(Error::Rule("unauthenticated"))
                ));
            }
        }
    }

    #[test]
    fn review245_verified_password_changes_clear_the_account_pause() {
        for reset in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut c = Control::open(root.path()).unwrap();
            let user = setup(&mut c, true);
            let bucket = target(&c.digest_key, b"password-attempt", EMAIL).unwrap();
            c.db.execute(
                "INSERT INTO control_target_attempts VALUES(?,10,10,?)",
                params![bucket, now_us().unwrap() + PAUSE],
            )
            .unwrap();
            assert!(matches!(
                c.start_password_sign_in(EMAIL, "192.0.2.1"),
                Err(Error::Throttled(_))
            ));
            if reset {
                let link = c.reset_password(EMAIL, "192.0.2.1").unwrap().unwrap();
                c.complete_password(
                    CompletePassword {
                        token: link.token,
                        password: NEXT.to_owned().into(),
                        name: "Browser".into(),
                    },
                    "192.0.2.1",
                )
                .unwrap();
            } else {
                c.authorized(Credential::Owner, "unix", |a| {
                    a.set_password(&user, &NEXT.to_owned().into())
                })
                .unwrap();
            }
            assert!(matches!(
                sign_in(&mut c, input(EMAIL, NEXT), "192.0.2.1", true, true),
                Ok(SignIn::Home(_))
            ));
        }
    }

    #[test]
    fn review245_away_codes_are_independent_and_issuance_is_limited() {
        let root = tempfile::tempdir().unwrap();
        let mut c = Control::open(root.path()).unwrap();
        setup(&mut c, true);
        let issue = |c: &mut Control, name: &str, source: &str| {
            let mut request = input(EMAIL, PASSWORD);
            request.name = name.to_owned();
            sign_in(c, request, source, false, true)
        };
        c.db.execute(
            "INSERT INTO control_source_attempts VALUES(?,10,10,?)",
            params![
                "code-issue:password:192.0.2.9",
                now_us().unwrap() + 60 * MINUTE,
            ],
        )
        .unwrap();
        assert!(matches!(
            issue(&mut c, "Blocked", "192.0.2.9"),
            Err(Error::Throttled(3590..=3600))
        ));
        let SignIn::Away {
            challenge, code, ..
        } = issue(&mut c, "Tablet", "192.0.2.1").unwrap()
        else {
            panic!("expected challenge")
        };
        let SignIn::Away {
            challenge: other,
            code: other_code,
            ..
        } = issue(&mut c, "Phone", "192.0.2.2").unwrap()
        else {
            panic!("expected challenge")
        };
        for (challenge, code, name) in [(challenge, code, "Tablet"), (other, other_code, "Phone")] {
            let signed = c
                .verify_sign_in(VerifySignIn { challenge, code }, "192.0.2.1", false)
                .unwrap();
            assert_eq!(signed.issued.response.item.value.name, name);
        }
        for n in 3..6 {
            assert!(matches!(
                issue(&mut c, "New device", &format!("192.0.2.{n}")),
                Ok(SignIn::Away { .. })
            ));
        }
        assert!(matches!(
            issue(&mut c, "New device", "192.0.2.6"),
            Err(Error::Throttled(3590..=3600))
        ));
    }
}
