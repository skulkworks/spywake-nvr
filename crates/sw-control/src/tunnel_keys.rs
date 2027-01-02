//! The tunnel keys of the apps that may reach the server from away. A key belongs to one device's sign-in and goes with
//! it: removing the device, its person or the sign-in deletes the key in the same step (`schema.sql`).
//!
//! A key opens the tunnel and nothing more. Every request through it still needs the device's own sign-in.
use crate::{Authorized, Control, Error, Result, now_us};
use rusqlite::{OptionalExtension, params};
use sw_api::{Id, PeerDevice, PrincipalKind};

/// A public tunnel key.
pub type Key = [u8; 32];

/// The most keys the names service gives relay passes for, and the relay lets in, for one home.
pub const MAX_KEYS: usize = 20;

/// The keys of one device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceKeys {
    /// The app itself.
    pub app: Option<Key>,
    /// Its notification extension, which connects by itself.
    pub notifications: Option<Key>,
}

/// Every key that may use the tunnel now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Allowed {
    /// Each key with the device it belongs to.
    pub keys: Vec<(Key, Id)>,
    /// Server time in microseconds at which the first of these sign-ins ends by itself, if one does.
    pub until: Option<i64>,
}

const APP: &str = "app";
const NOTIFICATIONS: &str = "notifications";

impl Authorized<'_> {
    fn tunnel_device(&self) -> Result<&str> {
        let device = matches!(self.session.kind, PrincipalKind::Device)
            && self.session.principal_id != *self.installation;
        if !device {
            return Err(Error::Rule("forbidden"));
        }
        Ok(self.session.principal_id.as_str())
    }

    /// The calling device's own keys, or none for a caller that isn't one.
    pub fn tunnel_keys(&self) -> Result<DeviceKeys> {
        let Ok(device) = self.tunnel_device() else {
            return Ok(DeviceKeys::default());
        };
        let of = |purpose| {
            self.tx
                .query_row(
                    "SELECT key FROM control_tunnel_keys WHERE device=? AND purpose=?",
                    [device, purpose],
                    |r| r.get(0),
                )
                .optional()
        };
        Ok(DeviceKeys {
            app: of(APP)?,
            notifications: of(NOTIFICATIONS)?,
        })
    }

    /// Replace the calling device's keys with these.
    ///
    /// A key another person's device uses is refused. One held by an earlier sign-in of the same person moves here, as
    /// when somebody signs in again on the same phone.
    pub fn set_tunnel_keys(&self, app: Key, notifications: Option<Key>) -> Result<()> {
        let device = self.tunnel_device()?;
        if Some(app) == notifications {
            return Err(Error::invalid(
                "tunnel_key_twice",
                "The app and its notifications need a key each.",
                Some("notifications"),
            ));
        }
        self.tx
            .execute("DELETE FROM control_tunnel_keys WHERE device=?", [device])?;
        let keys = [(APP, Some(app)), (NOTIFICATIONS, notifications)];
        for (purpose, key) in keys.iter().filter_map(|(p, k)| Some((p, (*k)?))) {
            let holder: Option<String> = self
                .tx
                .query_row(
                    "SELECT t.user_id FROM control_tunnel_keys k JOIN control_tokens t ON t.id=k.device WHERE k.key=?",
                    [key],
                    |r| r.get(0),
                )
                .optional()?;
            if holder.is_some_and(|user| user != self.session.user_id.as_str()) {
                return Err(Error::Detail {
                    code: "tunnel_key_in_use",
                    message: "Another device uses this key. Make new ones.".into(),
                    field: Some((*purpose).to_owned()),
                });
            }
            self.tx.execute(
                "INSERT OR REPLACE INTO control_tunnel_keys(key,device,purpose) VALUES(?,?,?)",
                params![key, device, purpose],
            )?;
        }
        let count: i64 =
            self.tx
                .query_row("SELECT count(*) FROM control_tunnel_keys", [], |r| r.get(0))?;
        if count > MAX_KEYS as i64 {
            return Err(Error::Detail {
                code: "too_many_tunnel_keys",
                message:
                    "This server has as many devices for watching from away as it can. Remove one first."
                        .into(),
                field: None,
            });
        }
        Ok(())
    }

    /// Forget every device's keys, for "Reset watching from away".
    pub fn clear_tunnel_keys(&self) -> Result<()> {
        self.full_sign_in()?;
        self.tx.execute("DELETE FROM control_tunnel_keys", [])?;
        Ok(())
    }

    /// Every app signed in to this server, and whether it can come through the tunnel. Browsers aren't listed.
    pub fn tunnel_devices(&self) -> Result<Vec<PeerDevice>> {
        self.admin()?;
        self.tx
            .prepare(
                "SELECT t.id,json_extract(i.value,'$.name'),
                    EXISTS(SELECT 1 FROM control_tunnel_keys k WHERE k.device=t.id AND k.purpose='app')
                 FROM control_tokens t JOIN control_items i ON i.kind='device' AND i.id=t.id AND i.value IS NOT NULL
                 WHERE t.kind='device' AND t.cookie=0 AND (t.expires IS NULL OR t.expires>?)
                 ORDER BY t.id",
            )?
            .query_map([self.now], |r| {
                Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?))
            })?
            .map(|row| {
                let (id, name, set_up) = row?;
                Ok(PeerDevice {
                    id: id.try_into()?,
                    name,
                    set_up,
                })
            })
            .collect()
    }
}

impl Control {
    /// Every key that may use the tunnel, for the tunnel itself.
    pub fn allowed_tunnel_keys(&self) -> Result<Allowed> {
        let mut allowed = Allowed::default();
        let mut query = self.db.prepare_cached(
            "SELECT k.key,k.device,t.expires FROM control_tunnel_keys k JOIN control_tokens t ON t.id=k.device
             WHERE t.kind='device' AND (t.expires IS NULL OR t.expires>?) ORDER BY k.key",
        )?;
        let mut rows = query.query([now_us()?])?;
        while let Some(row) = rows.next()? {
            let device: String = row.get(1)?;
            allowed.keys.push((row.get(0)?, device.try_into()?));
            let ends: Option<i64> = row.get(2)?;
            allowed.until = [allowed.until, ends].into_iter().flatten().min();
        }
        Ok(allowed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Collection, Credential, analysis_tests::bootstrap_admin};
    use sw_api::{IssuedToken, Role};

    fn token(device: &IssuedToken) -> Credential<'_> {
        Credential::Token {
            value: device.token.as_ref().unwrap().expose(),
            cookie: false,
        }
    }

    /// Another device, of the owner or of a person of its own.
    fn pair(c: &mut Control, user: Option<&Id>) -> IssuedToken {
        let id = |c: &mut Control| match user {
            Some(user) => user.clone(),
            None => {
                let id = crate::id().unwrap();
                let person = sw_api::PutUser {
                    name: "Sam".into(),
                    email: None,
                    role: Role::Viewer,
                    grants: vec![],
                    can_switch_mode: None,
                    may_send_links: None,
                };
                c.authorized(Credential::Owner, "unix", |a| {
                    a.put_user(&id, crate::Condition::Create, person)
                })
                .unwrap();
                id
            }
        };
        let user = id(c);
        c.authorized(Credential::Owner, "unix", |a| {
            a.issue(
                "device",
                sw_api::PrincipalToken {
                    user_id: user,
                    name: "Phone".into(),
                    created_us: now_us()?.try_into()?,
                    expires_us: None,
                    grants: None,
                    parent_id: None,
                },
                false,
                None,
            )
        })
        .unwrap()
        .response
    }

    #[test]
    fn a_key_goes_with_its_device_and_belongs_to_one_person() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Control::open(dir.path()).unwrap();
        let first = bootstrap_admin(&mut c);
        let set = |c: &mut Control, who: &IssuedToken, app, notifications| {
            c.authorized(token(who), "test", |a| {
                a.set_tunnel_keys(app, notifications)
            })
        };
        set(&mut c, &first, [1; 32], Some([2; 32])).unwrap();
        assert_eq!(c.allowed_tunnel_keys().unwrap().keys.len(), 2);

        // The same phone after signing in again.
        let again = pair(&mut c, Some(&first.item.value.user_id));
        set(&mut c, &again, [1; 32], None).unwrap();
        let keys = c.allowed_tunnel_keys().unwrap().keys;
        assert_eq!(
            keys,
            [
                ([1; 32], again.item.id.clone()),
                ([2; 32], first.item.id.clone())
            ]
        );
        // Somebody else's key, and one key for both uses. Neither changes anything.
        let sam = pair(&mut c, None);
        let refused = set(&mut c, &sam, [1; 32], None).unwrap_err();
        assert_eq!(refused.code(), Some("tunnel_key_in_use"));
        assert!(set(&mut c, &sam, [3; 32], Some([3; 32])).is_err());
        assert_eq!(c.allowed_tunnel_keys().unwrap().keys, keys);
        let devices = c
            .read(token(&first), "test", |a| a.tunnel_devices())
            .unwrap();
        assert_eq!(devices.len(), 3);
        let set_up: Vec<_> = devices.iter().filter(|d| d.set_up).map(|d| &d.id).collect();
        assert_eq!(set_up, [&again.item.id]);

        c.authorized(token(&first), "test", |a| {
            a.revoke(Collection::Devices, &again.item.id)
        })
        .unwrap();
        assert_eq!(
            c.allowed_tunnel_keys().unwrap().keys,
            [([2; 32], first.item.id.clone())]
        );
        // A person's removal takes their keys along.
        set(&mut c, &sam, [4; 32], None).unwrap();
        c.authorized(Credential::Owner, "unix", |a| {
            a.delete_user(&sam.item.value.user_id, crate::Condition::Match(1))
        })
        .unwrap();
        assert_eq!(c.allowed_tunnel_keys().unwrap().keys.len(), 1);
    }

    #[test]
    fn twenty_keys_and_no_more() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Control::open(dir.path()).unwrap();
        let owner = bootstrap_admin(&mut c);
        for i in 0..11_u8 {
            let device = pair(&mut c, Some(&owner.item.value.user_id));
            let set = c.authorized(token(&device), "test", |a| {
                a.set_tunnel_keys([2 * i + 1; 32], Some([2 * i + 2; 32]))
            });
            let refused = set.err().and_then(|e| e.code());
            assert_eq!(refused, (i == 10).then_some("too_many_tunnel_keys"));
        }
        assert_eq!(c.allowed_tunnel_keys().unwrap().keys.len(), MAX_KEYS);
    }
}
