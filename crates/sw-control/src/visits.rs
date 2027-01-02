//! Visits to a demo server: a day's viewer session for anybody, handed out without an account.
//!
//! **Nothing about a visit is stored.** Visits are held in memory, so however many there are the database doesn't grow,
//! and a restart ends them all. A visit is no device in the lists of People either: its token is its own kind, known by
//! [`PREFIX`], and is never looked up among the devices' and keys'.
//!
//! What a visit may see is worked out at each request: every camera there is, live, recorded and heard, and none to talk
//! through. What it may ask for is the transport's to say (`sw-serve`, visits.rs); here, a visit can't commit a change.
use super::*;
use std::collections::{HashMap, VecDeque};
use subtle::ConstantTimeEq;
use sw_api::{Grant, PrincipalKind, Role, Secret, Session};

/// How long a visit lasts, in microseconds of server time: a day.
pub const VISIT_US: i64 = 86_400_000_000;
/// What a visit's token begins with, and no other token: theirs begin with an ID.
const PREFIX: &str = "visit-";

/// Whether this is the token of a visit, a good one or not.
pub fn is_visit(token: &str) -> bool {
    token.starts_with(PREFIX)
}

/// One visit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visit {
    /// Its own ID, which stands where a device's does.
    pub id: Id,
    /// When it began, on the server's clock.
    pub created_us: i64,
    /// When it ends by itself.
    pub expires_us: i64,
}

/// The pages of one list or snapshot, kept while a visit reads on: for a visit, what `control_pages` is for a device.
pub(crate) struct Kept {
    pub id: String,
    pub owner: String,
    pub generation: String,
    pub query: String,
    pub expires: i64,
    pub data: String,
    /// The snapshot's revision, once it is known to be one.
    pub revision: Option<i64>,
}
/// Lists that one visit may be reading, and all visits together. The oldest makes room, so nobody waits for another.
const KEPT_EACH: usize = 4;
const KEPT_ALL: usize = 256;

struct Held {
    visit: Visit,
    verifier: [u8; 32],
    cookie: bool,
}

/// The visits going on, shared by every connection to the database. Empty and closed unless the server was started as a
/// demo.
#[derive(Clone, Default)]
pub struct Visits(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    open: bool,
    held: HashMap<String, Held>,
    kept: VecDeque<Kept>,
}

fn verifier(token: &str) -> Result<[u8; 32]> {
    // The token is 256 random bits, so its digest needs no secret of its own.
    mac(b"visit", &[token.as_bytes()])
}

impl Visits {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Let visits be handed out. Only the server's start option comes here.
    pub fn open(&self) {
        self.state().open = true;
    }

    /// Whether this server is a demo. On any other a visit's token is a bad one like any.
    pub(crate) fn is_open(&self) -> bool {
        self.state().open
    }

    /// Keep the pages of a list for the visit that reads it.
    pub(crate) fn keep(&self, new: Kept, now: i64) {
        let kept = &mut self.state().kept;
        kept.retain(|k| k.expires > now);
        let own = |k: &Kept| k.owner == new.owner;
        if kept.iter().filter(|k| own(k)).count() >= KEPT_EACH
            && let Some(oldest) = kept.iter().position(own)
        {
            kept.remove(oldest);
        }
        if kept.len() >= KEPT_ALL {
            kept.pop_front();
        }
        kept.push_back(new);
    }

    /// Look at, or add to, what is kept under this ID for this visit.
    pub(crate) fn kept<T>(
        &self,
        id: &str,
        owner: &str,
        now: i64,
        look: impl FnOnce(&mut Kept) -> T,
    ) -> Option<T> {
        let mut state = self.state();
        let mut own = state.kept.iter_mut();
        own.find(|k| k.id == id && k.owner == owner && k.expires > now)
            .map(look)
    }

    /// Begin a visit and give its token, once. `not_found` on a server that isn't a demo.
    pub fn begin(&self, cookie: bool) -> Result<(Visit, Secret)> {
        let now = now_us()?;
        let visit = Visit {
            id: id()?,
            created_us: now,
            expires_us: now + VISIT_US,
        };
        let token = format!("{PREFIX}{}.{}", visit.id.as_str(), secret()?);
        let mut state = self.state();
        if !state.open {
            return Err(Error::Rule("not_found"));
        }
        state.held.retain(|_, held| held.visit.expires_us > now);
        state.held.insert(
            visit.id.as_str().to_owned(),
            Held {
                visit: visit.clone(),
                verifier: verifier(&token)?,
                cookie,
            },
        );
        Ok((visit, token.into()))
    }

    /// The visit this token belongs to, while it lasts, presented the way it was handed out.
    pub fn find(&self, token: &str, cookie: bool) -> Option<Visit> {
        let (id, _) = token.strip_prefix(PREFIX)?.split_once('.')?;
        let (now, given) = (now_us().ok()?, verifier(token).ok()?);
        let state = self.state();
        let held = state.held.get(id)?;
        let good = bool::from(held.verifier.ct_eq(&given))
            && held.cookie == cookie
            && held.visit.expires_us > now;
        good.then(|| held.visit.clone())
    }

    /// End a visit now.
    pub fn end(&self, id: &Id) {
        let mut state = self.state();
        state.held.remove(id.as_str());
        state.kept.retain(|k| k.owner != id.as_str());
    }

    /// How many are held, those that have run out since the last one began included.
    pub fn count(&self) -> usize {
        self.state().held.len()
    }
}

/// What a visit is to the rest of the server: a viewer's device that sees every camera.
pub(crate) fn session(
    tx: &rusqlite::Transaction<'_>,
    digest_key: &[u8],
    visit: &Visit,
) -> Result<Session> {
    let cameras = tx
        .prepare_cached(
            "SELECT id FROM control_items WHERE kind='camera' AND value IS NOT NULL ORDER BY id",
        )?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let grants = cameras
        .into_iter()
        .map(|camera| {
            Ok(Grant {
                camera_id: camera.try_into()?,
                live: true,
                playback: true,
                sound: true,
                talk: false,
            })
        })
        .collect::<Result<_>>()?;
    // Nobody's account: the same for all visits, and in no list.
    let hash = mac(digest_key, &[b"visitor"])?;
    let mut nobody = [0; 16];
    nobody.copy_from_slice(&hash[..16]);
    Ok(Session {
        principal_id: visit.id.clone(),
        user_id: uuid(nobody)?,
        kind: PrincipalKind::Device,
        role: Role::Viewer,
        grants,
        may_send_links: false,
    })
}

impl Control {
    /// The visits to this server, shared by every connection of this process.
    pub fn visits(&self) -> Visits {
        self.visits.clone()
    }
}

impl Authorized<'_> {
    /// Whether the caller is on a visit to a demo.
    pub fn visiting(&self) -> bool {
        self.visits.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::items::Collection;

    fn opened() -> (tempfile::TempDir, Control) {
        let data = tempfile::tempdir().unwrap();
        let mut control = Control::open(data.path()).unwrap();
        control
            .authorized(Credential::Owner, "unix", |a| a.bootstrap())
            .unwrap();
        control.visits().open();
        (data, control)
    }

    fn as_visit<T>(
        control: &mut Control,
        token: &Secret,
        operation: impl FnOnce(&mut Authorized<'_>) -> Result<T>,
    ) -> Result<T> {
        let value = token.expose();
        control.authorized(
            Credential::Token {
                value,
                cookie: false,
            },
            "192.0.2.1",
            operation,
        )
    }

    #[test]
    fn a_server_that_is_no_demo_hands_out_nothing() {
        let data = tempfile::tempdir().unwrap();
        let control = Control::open(data.path()).unwrap();
        assert!(matches!(
            control.visits().begin(false),
            Err(Error::Rule("not_found"))
        ));
    }

    #[test]
    fn a_visit_is_a_viewer_that_leaves_nothing_in_the_database() {
        let (data, mut control) = opened();
        let rows = |data: &std::path::Path| -> Vec<i64> {
            let db = Connection::open(data.join("config.db")).unwrap();
            let tables: Vec<String> = db
                .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            tables
                .iter()
                .map(|t| {
                    db.query_row(&format!("SELECT count(*) FROM \"{t}\""), [], |r| r.get(0))
                        .unwrap()
                })
                .collect()
        };
        let before = rows(data.path());
        for _ in 0..50 {
            let (visit, token) = control.visits().begin(false).unwrap();
            let session = as_visit(&mut control, &token, |a| {
                a.snapshot(200, None)?;
                // Page after page, and lists begun again and again.
                for _ in 0..KEPT_EACH + 1 {
                    let first = a.snapshot(1, None)?;
                    let next = first.next_cursor.as_deref();
                    let second = a.snapshot(1, next)?;
                    assert_eq!(second.revision, first.revision);
                    assert_eq!((first.items.len(), second.items.len()), (1, 1));
                }
                assert!(a.visiting());
                Ok(a.session().clone())
            })
            .unwrap();
            assert!(matches!(session.role, Role::Viewer));
            assert_eq!(session.principal_id, visit.id);
        }
        assert_eq!(control.visits().count(), 50);
        assert_eq!(control.visits().state().kept.len(), 50 * KEPT_EACH);
        assert_eq!(before, rows(data.path()));
    }

    #[test]
    fn a_visit_ends_after_a_day_or_when_it_is_left() {
        let (_data, mut control) = opened();
        let visits = control.visits();
        let (visit, token) = visits.begin(false).unwrap();
        // The wrong way in, and somebody else's secret.
        assert_eq!(visits.find(token.expose(), true), None);
        assert_eq!(visits.find(&format!("{}x", token.expose()), false), None);
        assert_eq!(visits.find(token.expose(), false), Some(visit.clone()));
        as_visit(&mut control, &token, |a| {
            assert_eq!(a.expires_us(), Some(visit.expires_us));
            a.logout()
        })
        .unwrap();
        assert!(matches!(
            as_visit(&mut control, &token, |_| Ok(())),
            Err(Error::Rule("unauthenticated"))
        ));
        // One that has run out is refused, and gone once the next begins.
        let (old, token) = visits.begin(false).unwrap();
        visits
            .state()
            .held
            .get_mut(old.id.as_str())
            .unwrap()
            .visit
            .expires_us = now_us().unwrap() - 1;
        assert_eq!(visits.find(token.expose(), false), None);
        visits.begin(false).unwrap();
        assert_eq!(visits.count(), 1);
    }

    #[test]
    fn a_change_made_on_a_visit_is_never_committed() {
        let (_data, mut control) = opened();
        let (_, token) = control.visits().begin(false).unwrap();
        // Past every check there is: a write that forgot to ask who is calling.
        let done = as_visit(&mut control, &token, |a| {
            a.save(
                "zone",
                &id()?,
                1,
                serde_json::json!({"name": "Mine", "camera_id": null}),
            )
            .map(|_| ())
        });
        assert!(matches!(done, Err(Error::Rule("forbidden"))));
        let kept = control
            .authorized(Credential::Owner, "unix", |a| {
                a.resources(ResourceKind::Zone, 50, None)
            })
            .unwrap();
        assert!(kept.items.is_empty());
        // No list of devices has a visit in it.
        let devices = control
            .authorized(Credential::Owner, "unix", |a| {
                a.list(Collection::Devices, 50, None)
            })
            .unwrap();
        assert!(devices.items.is_empty());
    }
}
