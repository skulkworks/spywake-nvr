//! Camera credential metadata. The password is never stored here: a credential refers to a private secret file the
//! caller wrote before the transaction, and the reference a write replaces is returned for removal after commit.
use super::*;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use sw_api::{Deleted, Id, Item, Version};

/// A credential's current secret reference and stored username, for an edit that keeps the password.
pub struct Stored {
    /// Private secret file reference, absent while the secret still has to be supplied.
    pub reference: Option<String>,
    /// Camera username in the metadata.
    pub username: String,
}

impl Authorized<'_> {
    /// The secret file reference of the `kind` resource `id`.
    pub(crate) fn vault_ref(&self, kind: ResourceKind, id: &Id) -> Result<Option<String>> {
        Ok(self
            .tx
            .query_row(
                "SELECT ref FROM control_vault WHERE kind=? AND id=?",
                [kind.name(), id.as_str()],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The stored reference and username of an existing credential, admin only.
    pub fn credential_secret(&self, id: &Id) -> Result<Option<Stored>> {
        self.admin()?;
        let Some(item) = self.raw_item(ResourceKind::Credential, id)? else {
            return Ok(None);
        };
        Ok(Some(Stored {
            reference: self.vault_ref(ResourceKind::Credential, id)?,
            username: item.value["username"].as_str().unwrap_or("").to_owned(),
        }))
    }

    /// Create or replace credential metadata. `secret` is a newly written secret file to install; `expected` is the
    /// reference it was derived from when the password was kept, and must still be current. Returns the item and the
    /// replaced reference, which the caller removes after commit.
    pub fn put_credential(
        &mut self,
        id: &Id,
        condition: Condition,
        name: &str,
        username: &str,
        secret: Option<&str>,
        expected: Option<&str>,
    ) -> Result<(Item<Value>, Option<String>)> {
        self.admin()?;
        super::items::valid_name(name)?;
        if username.is_empty() || username.len() > 256 || username.chars().any(char::is_control) {
            return Err(Error::Rule("invalid_value"));
        }
        let current = self.vault_ref(ResourceKind::Credential, id)?;
        if matches!(condition, Condition::Create) && secret.is_none() {
            return Err(Error::Rule("invalid_value"));
        }
        if expected.is_some() && current.as_deref() != expected {
            let version = self
                .raw_item(ResourceKind::Credential, id)?
                .map(|i| u64::from(i.version));
            return Err(Error::Stale(version));
        }
        let item = self.put_resource(
            ResourceKind::Credential,
            id,
            condition,
            json!({"name":name,"username":username}),
        )?;
        let mut replaced = None;
        if let Some(reference) = secret {
            self.tx.execute(
                "INSERT INTO control_vault VALUES('credential',?,?) ON CONFLICT(kind,id) DO UPDATE SET ref=excluded.ref",
                params![id.as_str(), reference],
            )?;
            replaced = current.filter(|c| c != reference);
        }
        Ok((item, replaced))
    }

    /// Delete a credential no camera refers to. Returns its secret reference for removal after commit.
    pub fn delete_credential(
        &mut self,
        id: &Id,
        condition: Condition,
    ) -> Result<(Deleted, Option<String>)> {
        self.admin()?;
        let reference = self.vault_ref(ResourceKind::Credential, id)?;
        let deleted = self.delete_resource(ResourceKind::Credential, id, condition)?;
        Ok((deleted, reference))
    }
}

/// One saved login as discovery's login attempts need it.
pub struct Saved {
    /// Credential ID.
    pub id: Id,
    /// Display name.
    pub name: String,
    /// Camera username.
    pub username: String,
    /// Private secret file reference, absent while the secret still has to be supplied.
    pub reference: Option<String>,
}

impl Authorized<'_> {
    /// Every saved credential with its secret reference, admin only.
    pub fn saved_credentials(&self) -> Result<Vec<Saved>> {
        self.admin()?;
        saved(self.tx)
    }

    /// The secret files a configuration import would leave without a credential, with the import itself, in this
    /// transaction. The caller removes the files after commit.
    pub fn import_config_files(
        &mut self,
        condition: Condition,
        text: &str,
    ) -> Result<((Version, String), Vec<String>)> {
        self.admin()?;
        // The logins the import really removed, read from this transaction before and after it, never from the file:
        // a file that leaves out `[credentials]` keeps the server's logins, so the file alone can't say which go.
        let before = saved(self.tx)?;
        let exported = self.import_config(condition, text)?;
        let after: std::collections::BTreeSet<String> = saved(self.tx)?
            .into_iter()
            .map(|c| c.id.as_str().to_owned())
            .collect();
        let dropped: Vec<String> = before
            .into_iter()
            .filter(|c| !after.contains(c.id.as_str()))
            .filter_map(|c| c.reference)
            .collect();
        Ok((exported, dropped))
    }

    /// The live camera an earlier add created for this discovery key, if any, with its name now.
    pub fn discovered_camera(&self, key: &str) -> Result<Option<(Id, Option<String>)>> {
        self.admin()?;
        let camera: Option<(String, Option<String>)> = self
            .tx
            .query_row(
                "SELECT d.camera,json_extract(i.value,'$.name') FROM control_discovered d JOIN control_items i ON i.kind='camera' AND i.id=d.camera AND i.value IS NOT NULL WHERE d.key=?",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        camera
            .map(|(id, name)| Ok((Id::try_from(id)?, name)))
            .transpose()
    }

    /// The recorder's names for every configured camera whose stream or management host is one of `addresses`, in
    /// order: an add to that device shares each one's login gate. Hosts given by name are not resolved.
    pub fn cameras_at(&self, addresses: &[std::net::IpAddr]) -> Result<Vec<(String, String)>> {
        self.admin()?;
        let mut names = vec![];
        for (id, value) in live_cameras(self.tx)? {
            if hosts(&value).any(|h| addresses.contains(&h)) {
                names.push((self.archive_name(&id)?, self.camera_login(&id)?));
            }
        }
        names.sort();
        Ok(names)
    }

    /// For each discovered device, given by its duplicate key and the addresses it was found at, the configured camera
    /// it already is, with that camera's name: the live camera an earlier add created for the key, else a camera whose
    /// main, sub or management host is one of the addresses, the first by name (then ID) when several are. Hosts given
    /// by name are not resolved. The cameras are read once and every key in one statement, however many devices. Each
    /// match says how it was made: by the key, the same device, or only by an address, likely but not certain.
    pub fn known_cameras(
        &self,
        devices: &[(String, Vec<std::net::IpAddr>)],
    ) -> Result<Vec<Option<(Id, String, sw_api::CameraMatch)>>> {
        self.admin()?;
        if devices.is_empty() {
            return Ok(vec![]);
        }
        let mut cameras: Vec<(Id, String, Vec<std::net::IpAddr>)> = live_cameras(self.tx)?
            .into_iter()
            .map(|(id, value)| {
                let name = value["name"].as_str().unwrap_or_default().to_owned();
                let at = hosts(&value).collect();
                (id, name, at)
            })
            .collect();
        cameras.sort_by(|a, b| (&a.1, a.0.as_str()).cmp(&(&b.1, b.0.as_str())));
        // Each camera's place in name order, by ID, and the first in name order at each address.
        let by_id: std::collections::HashMap<&str, usize> = cameras
            .iter()
            .enumerate()
            .map(|(i, (id, _, _))| (id.as_str(), i))
            .collect();
        let mut by_ip: std::collections::HashMap<std::net::IpAddr, usize> = Default::default();
        for (i, (_, _, at)) in cameras.iter().enumerate() {
            for ip in at {
                by_ip.entry(*ip).or_insert(i);
            }
        }
        let by_key = discovered_keys(self.tx)?;
        Ok(devices
            .iter()
            .map(|(key, addresses)| {
                let found = match by_key.get(key) {
                    Some(camera) => by_id
                        .get(camera.as_str())
                        .map(|i| (*i, sw_api::CameraMatch::Key)),
                    None => addresses
                        .iter()
                        .filter_map(|ip| by_ip.get(ip))
                        .min()
                        .map(|i| (*i, sw_api::CameraMatch::Address)),
                };
                found.map(|(i, by)| (cameras[i].0.clone(), cameras[i].1.clone(), by))
            })
            .collect())
    }

    /// Create a discovered camera, or return the live camera already created for the same key, so concurrent adds
    /// of one device resolve to one camera. Either way with the camera's name, from this same transaction.
    pub fn add_discovered(
        &mut self,
        key: &str,
        id: &Id,
        value: Value,
    ) -> Result<(Id, Option<String>)> {
        if let Some(existing) = self.discovered_camera(key)? {
            return Ok(existing);
        }
        self.put_resource(ResourceKind::Camera, id, Condition::Create, value)?;
        self.tx.execute(
            "INSERT INTO control_discovered VALUES(?,?) ON CONFLICT(key) DO UPDATE SET camera=excluded.camera",
            params![key, id.as_str()],
        )?;
        self.discovered_camera(key)?.ok_or(Error::Unavailable)
    }
}

/// A login entered with an add and accepted by the camera, to be saved as a new credential with the camera that uses
/// it. `reference` is the secret file the caller wrote before the transaction.
pub struct NewLogin<'a> {
    /// The new credential's ID.
    pub id: &'a Id,
    /// Its display name.
    pub name: &'a str,
    /// Camera username.
    pub username: &'a str,
    /// Private secret file reference.
    pub reference: &'a str,
}

impl Authorized<'_> {
    /// [`Self::add_discovered`] with a login the camera accepted: the login is saved as a new credential, and the
    /// camera created using it, in this one transaction, so a camera that can't be saved leaves no login either.
    /// Returns the camera and whether the login was saved: a camera an earlier add created for the same key is
    /// returned without it, and the caller removes the secret file then, as after a refusal.
    pub fn add_discovered_with(
        &mut self,
        key: &str,
        id: &Id,
        mut value: Value,
        login: NewLogin<'_>,
    ) -> Result<((Id, Option<String>), bool)> {
        if let Some(existing) = self.discovered_camera(key)? {
            return Ok((existing, false));
        }
        self.put_credential(
            login.id,
            Condition::Create,
            login.name,
            login.username,
            Some(login.reference),
            None,
        )?;
        value["credential_id"] = json!(login.id.as_str());
        Ok((self.add_discovered(key, id, value)?, true))
    }
}

/// Every live camera's ID and value, in ID order.
fn live_cameras(db: &rusqlite::Connection) -> Result<Vec<(Id, Value)>> {
    let mut q = db.prepare(
        "SELECT i.id,i.value FROM control_items i WHERE i.kind='camera' AND i.value IS NOT NULL ORDER BY i.id",
    )?;
    let rows: Vec<(String, String)> = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    rows.into_iter()
        .map(|(id, value)| Ok((id.try_into()?, serde_json::from_str(&value)?)))
        .collect()
}

/// Every discovery key whose camera is still configured, with that camera's ID, in one statement.
fn discovered_keys(db: &rusqlite::Connection) -> Result<std::collections::HashMap<String, String>> {
    let mut q = db.prepare(
        "SELECT d.key,d.camera FROM control_discovered d JOIN control_items i ON i.kind='camera' AND i.id=d.camera AND i.value IS NOT NULL",
    )?;
    let keys = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(keys)
}

/// The literal addresses of a camera's main, sub and management hosts.
fn hosts(value: &Value) -> impl Iterator<Item = std::net::IpAddr> + '_ {
    [
        &value["endpoints"]["main"],
        &value["endpoints"]["sub"],
        &value["management"]["url"],
    ]
    .into_iter()
    .filter_map(|u| u.as_str())
    .filter_map(|u| {
        // An rtsp:// URL is not a special scheme, so its IPv4 host arrives as a name.
        match url::Url::parse(u).ok()?.host()? {
            url::Host::Ipv4(ip) => Some(std::net::IpAddr::V4(ip)),
            url::Host::Ipv6(ip) => Some(std::net::IpAddr::V6(ip)),
            url::Host::Domain(name) => name.parse().ok(),
        }
    })
}

fn saved(db: &rusqlite::Connection) -> Result<Vec<Saved>> {
    let mut out = vec![];
    let mut q = db.prepare(
        "SELECT i.id,i.value,v.ref FROM control_items i LEFT JOIN control_vault v ON v.kind='credential' AND v.id=i.id WHERE i.kind='credential' AND i.value IS NOT NULL ORDER BY i.id",
    )?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let value: Value = serde_json::from_str(&r.get::<_, String>(1)?)?;
        out.push(Saved {
            id: r.get::<_, String>(0)?.try_into()?,
            name: value["name"].as_str().unwrap_or("").to_owned(),
            username: value["username"].as_str().unwrap_or("").to_owned(),
            reference: r.get(2)?,
        });
    }
    Ok(out)
}

impl Control {
    /// Every credential with its secret reference, for the server's own housekeeping of password files.
    pub fn credential_files(&self) -> Result<Vec<Saved>> {
        saved(&self.db)
    }
    /// Every secret file reference any row holds, credentials or legacy recorder cameras alike.
    pub fn secret_references(&self) -> Result<std::collections::BTreeSet<String>> {
        let mut q = self
            .db
            .prepare("SELECT ref FROM control_vault WHERE ref IS NOT NULL")?;
        let refs = q
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(refs)
    }
    /// Point a credential at a rewritten secret file, if it still refers to `old`. Returns whether it did. The
    /// recorder sees the move as a new plan: the same commit advances its action counter, which clients never see.
    pub fn repoint_credential(&mut self, id: &Id, old: &str, new: &str) -> Result<bool> {
        let tx = self.db.transaction()?;
        let moved = tx.execute(
            "UPDATE control_vault SET ref=?3 WHERE kind='credential' AND id=?1 AND ref=?2",
            rusqlite::params![id.as_str(), old, new],
        )? == 1;
        if moved {
            tx.execute("UPDATE control_runtime SET action=action+1", [])?;
        }
        tx.commit()?;
        Ok(moved)
    }
}
