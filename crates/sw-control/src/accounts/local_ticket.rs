//! The server's writer keeps two small, in-memory queues of sign-in ticket verifiers: one for tickets the owner asks
//! for over the private socket, and one for tickets apps ask for.
use super::*;
use crate::Credential;
use std::collections::VecDeque;
use sw_api::{PrincipalKind, Role};

const LIMIT: usize = 4;
/// Most tickets waiting for all the installation's apps at once.
const APP_LIMIT: usize = 32;
/// Tickets one device may ask for in a minute.
const APP_PER_MINUTE: usize = 10;
/// Starts an app's ticket. A dot is never part of an owner's ticket, so each kind counts against its own limit.
const APP_PREFIX: &str = "app.";

struct Ticket {
    verifier: [u8; 32],
    user: Id,
    expires: i64,
    /// None for an owner's ticket.
    app: Option<App>,
}

/// What an app's ticket was asked with. Redeeming it compares all of it with the database, so a change to the account
/// needs to tell the pool nothing.
struct App {
    device: Id,
    origin: String,
    standing: Standing,
}

/// An account's item version and password hash: a change to either ends the tickets waiting for it.
type Standing = (i64, Option<String>);

fn standing(conn: &Connection, user: &Id) -> Result<Option<Standing>> {
    Ok(conn
        .query_row(
            "SELECT i.version,p.hash FROM control_items i LEFT JOIN control_passwords p ON p.user_id=i.id
             WHERE i.kind='user' AND i.id=? AND i.value IS NOT NULL",
            [user.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

#[derive(Default)]
pub(crate) struct LocalTickets(VecDeque<Ticket>);

/// The devices that asked for a ticket in the last minute, and when. Kept in memory, because the attempts table counts
/// nothing more once every row in it is at its limit.
#[derive(Default)]
pub(crate) struct Asked(VecDeque<(Id, i64)>);

impl Asked {
    fn count(&mut self, device: &Id, now: i64) -> Result<()> {
        self.0.retain(|(_, at)| at + MINUTE > now);
        let mut times = self.0.iter().filter(|(id, _)| id == device);
        if let Some((_, first)) = times.next()
            && times.count() + 1 >= APP_PER_MINUTE
        {
            return Err(Error::Throttled(
                ((first + MINUTE - now + SECOND - 1) / SECOND) as u64,
            ));
        }
        self.0.push_back((device.clone(), now));
        Ok(())
    }
}

fn from_app(token: &str) -> bool {
    token.starts_with(APP_PREFIX)
}

fn verifier(key: &[u8], token: &str) -> Result<[u8; 32]> {
    let label: &[u8] = if from_app(token) {
        b"app-sign-in-ticket"
    } else {
        b"local-sign-in-ticket"
    };
    mac(key, &[label, token.as_bytes()])
}

impl LocalTickets {
    fn mint(&mut self, key: &[u8], user: Id, now: i64) -> Result<Secret> {
        let token = secret()?;
        let verifier = verifier(key, &token)?;
        self.0.retain(|entry| entry.expires > now);
        if self.0.len() == LIMIT {
            self.0.pop_front();
        }
        self.0.push_back(Ticket {
            verifier,
            user,
            expires: now + MINUTE,
            app: None,
        });
        Ok(token.into())
    }

    /// Mint a ticket for a device's app, in place of the last one it asked for. Another device's is never dropped.
    fn mint_app(&mut self, key: &[u8], user: Id, app: App, now: i64) -> Result<Secret> {
        let token = format!("{APP_PREFIX}{}", secret()?);
        let verifier = verifier(key, &token)?;
        self.0.retain(|entry| {
            entry.expires > now
                && entry
                    .app
                    .as_ref()
                    .is_none_or(|waiting| waiting.device != app.device)
        });
        if self.0.len() >= APP_LIMIT {
            return Err(Error::Rule("rate_limited"));
        }
        self.0.push_back(Ticket {
            verifier,
            user,
            expires: now + MINUTE,
            app: Some(app),
        });
        Ok(token.into())
    }

    fn find(&mut self, key: &[u8], token: &Secret, now: i64) -> Result<Option<usize>> {
        self.0.retain(|entry| entry.expires > now);
        let verifier = verifier(key, token.expose())?;
        Ok(self
            .0
            .iter()
            .position(|entry| entry.verifier.ct_eq(&verifier).into()))
    }

    /// Take a ticket out, so it works once whatever comes of it.
    fn take(&mut self, key: &[u8], token: &Secret, now: i64) -> Result<Option<Ticket>> {
        let found = self.find(key, token, now)?;
        Ok(found.and_then(|index| self.0.remove(index)))
    }
}

impl Control {
    /// Mint a browser ticket after the Unix listener verifies the caller is the OS owner.
    /// The answer includes the account ID and whether it is the setup account.
    pub fn mint_local_ticket(&mut self) -> Result<(Secret, Id, bool)> {
        // User rows keep their original rowid through edits. Retired users have a null value.
        let (user, setup_owner): (String, bool) = self
            .db
            .query_row(
                "SELECT i.id, coalesce(i.id=c.owner,0)
             FROM control_items i CROSS JOIN control_identity c
             WHERE i.kind='user' AND json_extract(i.value,'$.role')='admin'
             ORDER BY coalesce(i.id=c.owner,0) DESC, i.rowid LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or(Error::Detail {
                code: "not_found",
                message: "No admin account is available. Run `spywake setup` first.".into(),
                field: None,
            })?;
        let user: Id = user.try_into()?;
        let token = self
            .local_tickets
            .mint(&self.digest_key, user.clone(), now_us()?)?;
        Ok((token, user, setup_owner))
    }

    /// Mint a ticket that signs a browser in from an app. Only for the bearer secret of an admin's device: the kind,
    /// the role and how the secret arrived are each named here, because the owner's socket also has an admin's role.
    /// Returns the ticket, which works only at `origin`, and when it expires.
    pub fn mint_browser_ticket(
        &mut self,
        credential: Credential<'_>,
        source: &str,
        origin: &str,
    ) -> Result<(Secret, i64)> {
        if !matches!(credential, Credential::Token { cookie: false, .. }) {
            return Err(Error::Rule("forbidden"));
        }
        let (user, device, standing, now) = self.authorized(credential, source, |a| {
            if !matches!(a.session.kind, PrincipalKind::Device)
                || !matches!(a.session.role, Role::Admin)
            {
                return Err(Error::Rule("forbidden"));
            }
            let device = a.session.principal_id.clone();
            a.revoke_opened("t.expires<=?", a.now)?;
            let user = a.session.user_id.clone();
            let standing = standing(a.tx, &user)?.ok_or(BAD)?;
            Ok((user, device, standing, a.now))
        })?;
        self.app_asked.count(&device, now)?;
        let app = App {
            device,
            origin: origin.to_owned(),
            standing,
        };
        let ticket = self
            .app_tickets
            .mint_app(&self.digest_key, user, app, now)?;
        Ok((ticket, now + MINUTE))
    }

    /// End every browser session an app opened. For the server's start, so none outlives the process that knows of it,
    /// and an old database put back brings none with it.
    pub fn clear_opened_sessions(&mut self) -> Result<()> {
        self.authorized(Credential::Owner, "unix", |a| a.revoke_opened("?", true))
    }

    /// Redeem a ticket from the owner's socket or from an app. An unusable one is charged to the source's limit for
    /// its kind: the password limit for an owner's ticket, one of its own for an app's.
    /// An existing browser session for this account is kept, returning None after consuming the ticket.
    pub fn redeem_local_ticket(
        &mut self,
        token: Secret,
        name: String,
        source: &str,
        cookie: Option<&str>,
        origin: &str,
    ) -> Result<Option<SignedIn>> {
        let issuer = DeviceIssuer::from_fields(&self.digest_key, &self.installation, &self.drive);
        let tx = self.db.transaction_with_behavior(Immediate)?;
        let now = now_us()?;
        let app_ticket = from_app(token.expose());
        let limit = if app_ticket { "app-ticket" } else { "password" };
        let bucket = format!("{limit}:{source}");
        let src = (bucket.as_str(), 20);
        check_rate(&tx, &[src], now)?;
        items::valid_name(&name)?;
        let ticket = if app_ticket {
            self.app_tickets.take(&self.digest_key, &token, now)?
        } else {
            self.local_tickets.take(&self.digest_key, &token, now)?
        };
        let Some(Ticket { user, app, .. }) = ticket else {
            return Err(failed(tx, src, None, now)?);
        };
        let Some(person) = items::value::<User>(&tx, "user", user.as_str())?
            .filter(|person| matches!(person.role, Role::Admin))
        else {
            return Err(failed(tx, src, None, now)?);
        };
        let parent = match app {
            None => None,
            Some(app)
                if app.origin == origin
                    && standing(&tx, &user)?.as_ref() == Some(&app.standing)
                    && access::live_parent(&tx, app.device.as_str(), user.as_str(), now)?
                        .is_some() =>
            {
                Some(app.device)
            }
            Some(_) => return Err(failed(tx, src, None, now)?),
        };
        let current = match cookie {
            Some(cookie) => access::browser_user(&tx, &self.digest_key, cookie, source, now)?,
            None => None,
        };
        if current.as_ref() == Some(&user) {
            tx.commit()?;
            return Ok(None);
        }
        if current.is_some() && parent.is_some() {
            return Err(Error::Rule("signed_in_as_another"));
        }
        let notice = match person.email {
            Some(email) => recipient(&tx, email)?,
            None => None,
        };
        let mut a = issuer.open(&tx, user.clone(), now);
        let issued = a.issue_device(user, name, Delivery::Cookie, parent)?;
        let revision = a.finish()?;
        tx.commit()?;
        if let Some(revision) = revision {
            self.journal.advance(revision);
        }
        Ok(Some(SignedIn { issued, notice }))
    }
}

#[cfg(test)]
mod app_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Condition, Credential};
    use sw_api::PutUser;

    const ORIGIN: &str = "https://server.example.test";

    #[test]
    fn local_ticket_expires_at_sixty_seconds_and_evicts_in_mint_order() {
        let mut tickets = LocalTickets::default();
        let user = id().unwrap();
        let now = 1_000_000;
        let key = [7; 32];
        let oldest = tickets.mint(&key, user.clone(), now).unwrap();
        let next = tickets.mint(&key, user.clone(), now).unwrap();
        for _ in 0..LIMIT - 1 {
            tickets.mint(&key, user.clone(), now).unwrap();
        }
        assert_eq!(tickets.0.len(), LIMIT);
        assert_eq!(tickets.find(&key, &oldest, now).unwrap(), None);
        assert_eq!(
            tickets.find(&key, &next, now + MINUTE - 1).unwrap(),
            Some(0)
        );
        assert_eq!(tickets.find(&key, &next, now + MINUTE).unwrap(), None);
        assert!(tickets.0.is_empty());
    }

    #[test]
    fn local_ticket_falls_back_to_oldest_admin_and_rechecks_the_role() {
        let root = tempfile::tempdir().unwrap();
        let mut c = Control::open(root.path()).unwrap();
        c.authorized(Credential::Owner, "unix", |a| a.bootstrap())
            .unwrap();
        let (original, setup, true) = c.mint_local_ticket().unwrap() else {
            panic!("expected the setup account")
        };
        let older: Id = "ffffffff-ffff-4fff-8fff-ffffffffffff"
            .to_owned()
            .try_into()
            .unwrap();
        let newer: Id = "00000000-0000-4000-8000-000000000001"
            .to_owned()
            .try_into()
            .unwrap();
        let person = |role| PutUser {
            name: "Fixture account".into(),
            role,
            email: None,
            grants: vec![],
            can_switch_mode: None,
            may_send_links: None,
        };
        c.authorized(Credential::Owner, "unix", |a| {
            a.put_user(&older, Condition::Create, person(Role::Admin))?;
            a.put_user(&newer, Condition::Create, person(Role::Admin))?;
            a.put_user(&setup, Condition::Match(1), person(Role::Viewer))?;
            a.put_user(&older, Condition::Match(1), person(Role::Admin))?;
            Ok(())
        })
        .unwrap();

        assert!(matches!(
            c.redeem_local_ticket(
                original,
                "Fixture browser".into(),
                "192.0.2.1",
                None,
                ORIGIN
            ),
            Err(Error::Rule("unauthenticated"))
        ));
        let (_, selected, setup_owner) = c.mint_local_ticket().unwrap();
        assert_eq!(selected, older);
        assert!(!setup_owner);
    }

    #[test]
    fn failed_local_tickets_share_the_password_source_limit() {
        let root = tempfile::tempdir().unwrap();
        let mut c = Control::open(root.path()).unwrap();
        let source = "192.0.2.1";
        for _ in 0..19 {
            assert!(matches!(
                c.redeem_local_ticket(
                    "A".repeat(43).into(),
                    "Fixture browser".into(),
                    source,
                    None,
                    ORIGIN,
                ),
                Err(Error::Rule("unauthenticated"))
            ));
        }
        assert!(matches!(
            c.redeem_local_ticket(
                "A".repeat(43).into(),
                "Fixture browser".into(),
                source,
                None,
                ORIGIN,
            ),
            Err(Error::Throttled(_))
        ));
        assert!(matches!(
            c.start_password_sign_in("fixture@example.test", source, Place::Home),
            Err(Error::Throttled(_))
        ));
    }
}
