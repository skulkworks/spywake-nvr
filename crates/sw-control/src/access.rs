use super::locations::{CheckedDrives, DriveChecks};
use super::*;
use rusqlite::{OptionalExtension, Transaction};
use subtle::ConstantTimeEq;
use sw_api::{Grant, PrincipalKind, PrincipalToken, Role, Session, User};

/// What the first step of a write that may register storage locations found ([`Control::plan_staged`]).
pub enum Prepared<T> {
    /// It had no drive to check, and was committed with this answer.
    Done(T),
    /// Its drive checks, to run with nothing held before the write's last step.
    Checks(DriveChecks),
}

/// Proof presented by a network transport.
#[derive(Clone, Copy)]
pub enum Credential<'a> {
    /// The OS verified that the peer owns the recorder's private Unix socket.
    Owner,
    /// High-entropy secret received over an authenticated TLS channel.
    Token {
        /// Exact secret presented.
        value: &'a str,
        /// Whether it arrived in the browser cookie.
        cookie: bool,
    },
}

/// Authority checked in the same database transaction as the requested operation.
pub struct Authorized<'a> {
    pub(crate) tx: &'a Transaction<'a>,
    pub(crate) digest_key: &'a [u8],
    pub(crate) now: i64,
    pub(crate) installation: &'a Id,
    /// Set while this connection's work on a storage directory runs (see `locations::on_drive`).
    pub(crate) drive: &'a std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(crate) session: Session,
    pub(crate) changes: std::cell::RefCell<Vec<serde_json::Value>>,
    pub(crate) expires: Option<i64>,
    pub(crate) keep_pages: bool,
    /// Whether an app opened this browser session (see [`Authorized::full_sign_in`]).
    pub(crate) opened: bool,
    /// Set for a visit to a demo server (visits.rs): the visits it is one of.
    pub(crate) visits: Option<super::visits::Visits>,
    /// Set only inside [`Authorized::move_images_location`]: the offline move may change the `images` location, which
    /// the API and the configuration import never may.
    pub(crate) images_move: std::cell::Cell<ImagesMove>,
    /// Whether storage directories are checked here or were checked before the transaction opened (see
    /// [`Control::authorized_staged`]).
    pub(crate) staging: super::locations::Staging<'a>,
}

/// Whether the current write is the offline move's change of the `images` location, and whether that move adopts the
/// directory the pictures are already in (see [`Authorized::move_images_location`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ImagesMove {
    /// Any other write: the `images` location cannot change.
    #[default]
    No,
    /// The move, into an empty directory.
    Move,
    /// The move into the directory the pictures are in already: it is registered although it is not empty.
    Adopt,
}

impl Authorized<'_> {
    /// Principal and current effective rights.
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Require administration by an owner or device.
    pub fn admin(&self) -> Result<()> {
        if matches!(self.session.role, Role::Admin) {
            Ok(())
        } else {
            Err(Error::Rule("forbidden"))
        }
    }
    /// Require administration by someone who signed in themselves. A browser session opened from an app may do the
    /// rest of an administrator's work, but nothing that would outlast it.
    pub fn full_sign_in(&self) -> Result<()> {
        self.admin()?;
        if self.opened {
            return Err(Error::Rule("full_sign_in_required"));
        }
        Ok(())
    }
    /// Server time in microseconds at which this credential stops authorizing unless activity extends it. None never expires by time.
    pub fn expires_us(&self) -> Option<i64> {
        self.expires
    }
    /// Stable installation identifier.
    pub fn installation(&self) -> &Id {
        self.installation
    }

    /// Answer paged collection reads without writing or deleting `control_pages` or
    /// `control_page_cuts` rows and without counting against kept-page limits. Used for HTTP
    /// `HEAD` on paged collections so it stays read-only while producing the same fixed-length
    /// cursor and headers as `GET`.
    pub fn without_keeping_pages(&mut self) {
        self.keep_pages = false;
    }

    /// Write the transaction's journal entry, if it changed anything. Returns the entry's revision.
    pub(crate) fn finish(self) -> Result<Option<i64>> {
        self.sync_mode_rules()?;
        let mut revision = None;
        let visiting = self.visiting();
        let changes = self.changes.into_inner();
        // The transport refuses a visit's writes before they get here. One that it missed is undone.
        if visiting && !changes.is_empty() {
            return Err(Error::Rule("forbidden"));
        }
        if !changes.is_empty() {
            self.tx.execute(
                "INSERT INTO control_journal(created,changes) VALUES(?,?)",
                params![self.now, serde_json::to_string(&changes)?],
            )?;
            revision = Some(self.tx.last_insert_rowid());
            self.tx.execute(
                "DELETE FROM control_journal WHERE created<=?",
                [self.now - 86_400_000_000],
            )?;
            while self
                .tx
                .query_row("SELECT bytes>268435456 FROM control_history", [], |r| {
                    r.get::<_, bool>(0)
                })?
            {
                self.tx.execute("DELETE FROM control_journal WHERE revision=(SELECT min(revision) FROM control_journal)",[])?;
            }
        }
        Ok(revision)
    }
}

const MINUTE: i64 = 60_000_000;
const DAY: i64 = 1440 * MINUTE;
/// Most failure buckets kept at once in each of the source and target tables.
pub(crate) const ATTEMPT_ROWS: i64 = 8192;

/// The table holding a bucket: invitations and accounts are targets, everything else is a source address.
fn attempts_table(bucket: &str) -> &'static str {
    if bucket.starts_with("invite:") || bucket.starts_with("account:") {
        "control_target_attempts"
    } else {
        "control_source_attempts"
    }
}

/// Refuse when any of these buckets has reached its limit. Reads only: buckets of other sources never refuse this one.
pub(crate) fn throttle(tx: &Transaction<'_>, buckets: &[(&str, i32)], now: i64) -> Result<()> {
    if retry_at(tx, buckets, now)?.is_some() {
        return Err(Error::Rule("rate_limited"));
    }
    Ok(())
}

/// When all the requested buckets will admit another attempt.
pub(crate) fn retry_at(
    tx: &rusqlite::Connection,
    buckets: &[(&str, i32)],
    now: i64,
) -> Result<Option<i64>> {
    let mut retry = None;
    for (key, max) in buckets {
        let next: Option<i64> = tx
            .query_row(
                &format!(
                    "SELECT reset_at FROM {} WHERE bucket=? AND attempts>=? AND reset_at>?",
                    attempts_table(key)
                ),
                params![key, max, now],
                |r| r.get(0),
            )
            .optional()?;
        retry = retry.max(next);
    }
    Ok(retry)
}

/// Count one failure in each bucket. A table at [`ATTEMPT_ROWS`] makes room only by evicting the bucket nearest
/// expiry that is still below its limit; when every row is throttling, the new failure is not recorded there.
pub(crate) fn fail(tx: &Transaction<'_>, buckets: &[(&str, i32)], now: i64) -> Result<()> {
    count_failures(tx, buckets, now, MINUTE, false)
}

/// Count one failure with an explicit window and, when desired, give a full window at the limit.
pub(crate) fn count_failures(
    tx: &Transaction<'_>,
    buckets: &[(&str, i32)],
    now: i64,
    window: i64,
    pause_at_limit: bool,
) -> Result<()> {
    for table in ["control_source_attempts", "control_target_attempts"] {
        tx.execute(&format!("DELETE FROM {table} WHERE reset_at<=?"), [now])?;
    }
    for (key, max) in buckets {
        let table = attempts_table(key);
        let counted = tx.execute(
            &format!("UPDATE {table} SET attempts=attempts+1, reset_at=CASE WHEN ? AND attempts+1=max_attempts THEN ? ELSE reset_at END WHERE bucket=?"),
            params![pause_at_limit, now + window, key],
        )?;
        if counted > 0 {
            continue;
        }
        let rows: i64 = tx.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
        if rows >= ATTEMPT_ROWS
            && tx.execute(
                &format!(
                    "DELETE FROM {table} WHERE bucket=(SELECT bucket FROM {table} WHERE attempts<max_attempts ORDER BY reset_at LIMIT 1)"
                ),
                [],
            )? == 0
        {
            continue;
        }
        tx.execute(
            &format!("INSERT INTO {table} VALUES(?,1,?,?)"),
            params![key, max, now + window],
        )?;
    }
    Ok(())
}

/// A one-minute counter kept in memory, for ceilings across the whole installation. Losing it at a restart is acceptable.
#[derive(Default)]
pub(crate) struct Ceiling {
    count: i32,
    reset_at: i64,
}
impl Ceiling {
    /// Count one attempt, or refuse when `max` attempts were already counted this minute.
    pub(crate) fn admit(&mut self, max: i32, now: i64) -> Result<()> {
        if self.reset_at <= now {
            *self = Self {
                count: 0,
                reset_at: now + MINUTE,
            };
        }
        if self.count >= max {
            return Err(Error::Rule("rate_limited"));
        }
        self.count += 1;
        Ok(())
    }
}

/// Outcome of checking a presented secret. The check reads only; the caller records failures and activity.
enum Checked {
    /// The secret authorizes this session until `deadline`. `touch` names a browser token whose idle clock should restart.
    Valid {
        session: Session,
        deadline: Option<i64>,
        touch: Option<String>,
        /// Whether an app opened this browser session.
        opened: bool,
    },
    /// The secret was refused; count one failure in each bucket.
    Refused(Vec<(String, i32)>),
}

fn token_session(
    tx: &Transaction<'_>,
    key: &[u8],
    value: &str,
    cookie: bool,
    source: &str,
    now: i64,
    activity: bool,
) -> Result<Checked> {
    // A recheck of an admitted socket (`activity` false) is not a guess: it neither consults nor feeds the attempts table.
    let guess = activity;
    let mut buckets = vec![source_bucket(source)];
    if guess {
        throttle(tx, &borrowed(&buckets), now)?;
    }
    let (prefix, _) = value.split_once('.').unwrap_or(("", ""));
    let token=tx.prepare_cached("SELECT t.verifier,t.id,t.kind,t.user_id,t.expires,t.idle_since,t.cookie,o.parent FROM control_tokens t LEFT JOIN control_opened_sessions o ON o.id=t.id WHERE t.id=?")?.query_row([prefix],|r| Ok((r.get::<_,Vec<u8>>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,Option<i64>>(4)?,r.get::<_,Option<i64>>(5)?,r.get::<_,bool>(6)?,r.get::<_,Option<String>>(7)?))).optional()?;
    let opened = token.as_ref().is_some_and(|row| row.7.is_some());
    let expected = mac(key, &[pairing::token_label(opened), value.as_bytes()])?;
    if let Some(row) = &token {
        buckets.push((format!("account:{}", row.3), 10));
    }
    let valid = expected
        .as_slice()
        .ct_eq(token.as_ref().map(|r| r.0.as_slice()).unwrap_or(&[0; 32]));
    let Some((_, id, kind, user_id, expires, idle, browser, parent)) =
        token.filter(|_| bool::from(valid))
    else {
        // Failures against an account are counted and answered with 429 once it is throttled, but a valid secret is never refused for them.
        if !guess {
            return Ok(Checked::Refused(vec![]));
        }
        throttle(tx, &borrowed(&buckets), now)?;
        return Ok(Checked::Refused(buckets));
    };
    if cookie != browser
        || expires.is_some_and(|t| t <= now)
        || idle.is_some_and(|t| t + 7 * DAY <= now)
    {
        return Ok(Checked::Refused(if guess { buckets } else { vec![] }));
    }
    let Some(user) = items::value::<User>(tx, "user", &user_id)? else {
        return Ok(Checked::Refused(vec![]));
    };
    let Some(metadata) = items::value::<PrincipalToken>(tx, &kind, &id)? else {
        return Ok(Checked::Refused(vec![]));
    };
    // An app-opened session lasts only as long as the device that opened it does, and only for an admin.
    let ends = match &parent {
        None => None,
        Some(parent) if matches!(user.role, Role::Admin) => {
            match live_parent(tx, parent, &user_id, now)? {
                Some(ends) => ends,
                None => return Ok(Checked::Refused(vec![])),
            }
        }
        Some(_) => return Ok(Checked::Refused(vec![])),
    };
    // Only what the person's client starts counts as activity, and the idle clock restarts at most once a minute.
    let mut idle = idle;
    let touch = (browser && activity && idle.is_none_or(|t| now - t >= MINUTE)).then(|| id.clone());
    if touch.is_some() {
        idle = Some(now);
    }
    let deadline = expires
        .into_iter()
        .chain(ends)
        .chain(idle.map(|t| t + 7 * DAY))
        .min();
    // A person's own device; an integration key never has it.
    let may_send_links = kind != "key" && (user.may_send_links || matches!(user.role, Role::Admin));
    let (kind, role, grants) = if kind == "key" {
        let mut grants = metadata.grants.unwrap_or_default();
        if matches!(user.role, Role::Viewer) {
            grants = grants
                .into_iter()
                .filter_map(|g| {
                    let u = user.grants.iter().find(|u| u.camera_id == g.camera_id)?;
                    let live = u.live && g.live;
                    let playback = u.playback && g.playback;
                    (live || playback).then_some(Grant {
                        live,
                        playback,
                        sound: u.sound && g.sound,
                        // A key never talks.
                        talk: false,
                        ..g
                    })
                })
                .collect();
        }
        (PrincipalKind::Key, Role::Viewer, grants)
    } else {
        let grants = if matches!(user.role, Role::Admin) {
            vec![]
        } else {
            user.grants
        };
        (PrincipalKind::Device, user.role, grants)
    };
    Ok(Checked::Valid {
        session: Session {
            principal_id: id.try_into()?,
            user_id: user_id.try_into()?,
            kind,
            role,
            grants,
            may_send_links,
        },
        deadline,
        touch,
        opened,
    })
}

/// Whether a device may have a browser session open from its app: a live, unexpired device of this account that
/// presents its secret as a bearer. Gives the device's own expiry, if it has one.
pub(crate) fn live_parent(
    tx: &Transaction<'_>,
    device: &str,
    user: &str,
    now: i64,
) -> Result<Option<Option<i64>>> {
    Ok(tx
        .query_row(
            "SELECT t.expires FROM control_tokens t JOIN control_items i ON i.kind=t.kind AND i.id=t.id
             WHERE t.id=? AND t.kind='device' AND t.user_id=? AND t.cookie=0 AND i.value IS NOT NULL
             AND (t.expires IS NULL OR t.expires>?)",
            params![device, user, now],
            |r| r.get(0),
        )
        .optional()?)
}

/// The account a browser's cookie is signed in to, if it is.
pub(crate) fn browser_user(
    tx: &Transaction<'_>,
    key: &[u8],
    cookie: &str,
    source: &str,
    now: i64,
) -> Result<Option<Id>> {
    Ok(
        match token_session(tx, key, cookie, true, source, now, false)? {
            Checked::Valid { session, .. } if matches!(session.kind, PrincipalKind::Device) => {
                Some(session.user_id)
            }
            _ => None,
        },
    )
}

/// The bucket counting the credentials refused from one source address.
pub(crate) fn source_bucket(source: &str) -> (String, i32) {
    (format!("auth:{source}"), 10)
}

pub(crate) fn borrowed(buckets: &[(String, i32)]) -> Vec<(&str, i32)> {
    buckets.iter().map(|(k, n)| (k.as_str(), *n)).collect()
}

fn touch(tx: &Transaction<'_>, id: &str, now: i64) -> Result<()> {
    tx.execute(
        "UPDATE control_tokens SET idle_since=? WHERE id=?",
        params![now, id],
    )?;
    Ok(())
}

/// The longest a best-effort write (a session's activity, a refused credential's count) waits for the write lock.
const BRIEF_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

impl Control {
    /// Authenticate and run a control operation that may write, atomically with its mirror updates, in a write transaction.
    pub fn authorized<T>(
        &mut self,
        credential: Credential<'_>,
        source: &str,
        operation: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<T> {
        self.run(credential, source, true, true, operation)
    }

    /// Like [`Control::authorized`] for a write that may register storage locations, without holding the write
    /// transaction while their drive is checked: [`Control::plan_staged`], then
    /// [`DriveChecks::run`], then [`Control::finish_staged`], on this connection throughout. The API runs the three
    /// steps itself so that it holds its shared writer only for the first and the last.
    #[cfg(test)]
    pub fn authorized_staged<T>(
        &mut self,
        credential: Credential<'_>,
        source: &str,
        mut operation: impl FnMut(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<T> {
        match self.plan_staged(credential, source, &mut operation)? {
            Prepared::Done(value) => Ok(value),
            Prepared::Checks(checks) => {
                let checked = checks.run()?;
                self.finish_staged(credential, source, checked, operation)
            }
        }
    }

    /// The first step of a write that may register storage locations. The operation runs in a transaction that is
    /// rolled back, which records the directories it would check and the sentinels it would write. When there are
    /// none, that run is committed as it is and its answer returned. Otherwise the checks are returned, to be run with
    /// [`DriveChecks::run`] with no transaction open and nothing else held, and passed to [`Control::finish_staged`].
    pub fn plan_staged<T>(
        &mut self,
        credential: Credential<'_>,
        source: &str,
        operation: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<Prepared<T>> {
        let planning = std::cell::RefCell::new(Vec::new());
        let first = self.run_staged(
            credential,
            source,
            true,
            true,
            super::locations::Staging::Planning(&planning),
            operation,
        )?;
        let planned = planning.into_inner();
        if planned.is_empty() {
            return first.map(Prepared::Done).ok_or(Error::Unavailable);
        }
        Ok(Prepared::Checks(DriveChecks::new(
            planned,
            self.drive.clone(),
        )))
    }

    /// The last step of a write that may register storage locations: the operation runs again in a new transaction,
    /// taking what the checks found. Each location must still have the record it was checked against, or the write is
    /// refused with 409 `conflict` and changes nothing; a version that no longer matches is refused first, with 412
    /// `stale_version`, as for any write. Unless the write commits, the staging job removes the sentinels it wrote.
    pub fn finish_staged<T>(
        &mut self,
        credential: Credential<'_>,
        source: &str,
        checked: CheckedDrives,
        operation: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<T> {
        let result = self.run_staged(
            credential,
            source,
            true,
            true,
            super::locations::Staging::Staged(checked.staged()),
            operation,
        );
        if matches!(result, Ok(Some(_))) {
            checked.committed();
        }
        result?.ok_or(Error::Unavailable)
    }

    /// Authenticate and run an operation that only reads, in a read transaction, so it neither waits for nor blocks a writer on another connection.
    /// A refused secret or a browser session's activity is recorded afterwards in its own short write transaction.
    pub fn read<T>(
        &mut self,
        credential: Credential<'_>,
        source: &str,
        operation: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<T> {
        self.run(credential, source, false, true, operation)
    }

    /// Like [`Control::read`] for the server's own rechecks of an open socket. It never counts as the person's activity, so it never restarts a browser session's idle clock.
    pub fn recheck<T>(
        &mut self,
        credential: Credential<'_>,
        source: &str,
        operation: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<T> {
        self.run(credential, source, false, false, operation)
    }

    fn run<T>(
        &mut self,
        credential: Credential<'_>,
        source: &str,
        write: bool,
        activity: bool,
        operation: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<T> {
        self.run_staged(
            credential,
            source,
            write,
            activity,
            super::locations::Staging::Off,
            operation,
        )?
        .ok_or(Error::Unavailable)
    }

    /// [`Control::run`] with the storage registrations' `staging`. `None` when a planning run found directories to
    /// check: it is rolled back.
    fn run_staged<T>(
        &mut self,
        credential: Credential<'_>,
        source: &str,
        write: bool,
        activity: bool,
        staging: super::locations::Staging<'_>,
        operation: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<Option<T>> {
        let (mut operation, mut answer) = (Some(operation), None);
        let kept = self.transact(credential, source, write, activity, staging, &mut |a| {
            if let Some(operation) = operation.take() {
                answer = Some(operation(a)?);
            }
            Ok(())
        })?;
        Ok(answer.filter(|_| kept))
    }

    /// [`Control::run_staged`] itself, compiled once for every caller. Returns whether the transaction was committed.
    fn transact(
        &mut self,
        credential: Credential<'_>,
        source: &str,
        write: bool,
        activity: bool,
        staging: super::locations::Staging<'_>,
        operation: &mut dyn FnMut(&mut Authorized<'_>) -> Result<()>,
    ) -> Result<bool> {
        let now = now_us()?;
        let tx = self.db.transaction_with_behavior(if write {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })?;
        let mut visits = None;
        let (session, expires, touched, opened) = match credential {
            // A visit's token is its own kind. A wrong one is no guess at a person's, so it isn't counted as one.
            Credential::Token { value, cookie }
                if super::visits::is_visit(value) && self.visits.is_open() =>
            {
                let visit = self
                    .visits
                    .find(value, cookie)
                    .ok_or(Error::Rule("unauthenticated"))?;
                visits = Some(self.visits.clone());
                (
                    super::visits::session(&tx, &self.digest_key, &visit)?,
                    Some(visit.expires_us),
                    None,
                    false,
                )
            }
            Credential::Owner => (
                Session {
                    principal_id: self.installation.clone(),
                    user_id: self.installation.clone(),
                    kind: PrincipalKind::Device,
                    role: Role::Admin,
                    grants: vec![],
                    may_send_links: true,
                },
                None,
                None,
                false,
            ),
            Credential::Token { value, cookie } => {
                match token_session(&tx, &self.digest_key, value, cookie, source, now, activity)? {
                    Checked::Valid {
                        session,
                        deadline,
                        touch,
                        opened,
                    } => (session, deadline, touch, opened),
                    Checked::Refused(buckets) if buckets.is_empty() => {
                        return Err(Error::Rule("unauthenticated"));
                    }
                    Checked::Refused(buckets) => {
                        if write {
                            fail(&tx, &borrowed(&buckets), now)?;
                            tx.commit()?;
                        } else {
                            drop(tx);
                            self.count_refused(&buckets, now);
                        }
                        return Err(Error::Rule("unauthenticated"));
                    }
                }
            }
        };
        if write && let Some(id) = &touched {
            touch(&tx, id, now)?;
        }
        let mut a = Authorized {
            tx: &tx,
            now,
            digest_key: &self.digest_key,
            installation: &self.installation,
            drive: &self.drive,
            session,
            changes: std::cell::RefCell::new(vec![]),
            expires,
            keep_pages: true,
            opened,
            visits,
            images_move: std::cell::Cell::default(),
            staging,
        };
        operation(&mut a)?;
        if let super::locations::Staging::Planning(planned) = a.staging
            && !planned.borrow().is_empty()
        {
            // Dropped unfinished: the transaction rolls back, and the operation runs again once the drive is checked.
            return Ok(false);
        }
        let revision = a.finish()?;
        tx.commit()?;
        if let Some(revision) = revision {
            self.journal.advance(revision);
        }
        if !write && let Some(id) = touched {
            // Best effort: a busy moment only delays the idle clock's restart to the next request.
            let _ = self.briefly(|db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                touch(&tx, &id, now)?;
                Ok(tx.commit()?)
            });
        }
        Ok(true)
    }

    /// Count a refused credential in its own short write, which waits only briefly for another writer.
    pub(crate) fn count_refused(&mut self, buckets: &[(String, i32)], now: i64) {
        let counted = self.briefly(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            fail(&tx, &borrowed(buckets), now)?;
            Ok(tx.commit()?)
        });
        if let Err(error) = counted {
            eprintln!("a refused credential could not be counted at a busy moment: {error}");
        }
    }

    /// Run a best-effort write that waits at most `BRIEF_WAIT` for another connection's write lock, so it never holds
    /// this connection for seconds.
    fn briefly<T>(&mut self, write: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        self.db.busy_timeout(BRIEF_WAIT)?;
        let result = write(&mut self.db);
        self.db.busy_timeout(self.busy)?;
        result
    }

    /// Wait at most this long for another connection's write lock before failing an operation.
    pub fn busy_timeout(&mut self, wait: std::time::Duration) -> Result<()> {
        self.db.busy_timeout(wait)?;
        self.busy = wait;
        Ok(())
    }

    /// Whether anything in the database may have changed: differs from an earlier answer of this connection's once any
    /// connection, another process's included, has committed a change since. It reads no table.
    pub fn stamp(&self) -> Result<(i64, u64)> {
        let others = self
            .db
            .prepare_cached("PRAGMA data_version")?
            .query_row([], |r| r.get(0))?;
        Ok((others, self.db.total_changes()))
    }
}

impl Authorized<'_> {
    /// Read staged successor keys after authentication.
    pub fn pins(&self) -> Result<Vec<sw_api::SpkiSha256>> {
        let values = self
            .tx
            .prepare("SELECT hash FROM control_pins ORDER BY hash")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        values.into_iter().map(|s| Ok(s.try_into()?)).collect()
    }
    /// Replace the entire staged pin set through owner-local administration.
    pub fn stage_pins(&self, pins: &[sw_api::SpkiSha256]) -> Result<()> {
        if self.session.principal_id != *self.installation {
            return Err(Error::Rule("forbidden"));
        }
        if pins.len() > 4
            || pins.iter().collect::<std::collections::HashSet<_>>().len() != pins.len()
        {
            return Err(Error::Rule("invalid_value"));
        }
        self.tx.execute("DELETE FROM control_pins", [])?;
        for pin in pins {
            self.tx.execute(
                "INSERT INTO control_pins VALUES(?)",
                [String::from(pin.clone())],
            )?;
        }
        Ok(())
    }
}
