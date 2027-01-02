use super::*;
use rusqlite::{OptionalExtension, Transaction};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::HashSet;
use sw_api::{Deleted, Item, Page, PrincipalKind, PutGrant, PutUser, Role, User};

/// Conditional edit requested by a client.
#[derive(Clone, Copy)]
pub enum Condition {
    /// Create only when the ID has never been issued.
    Create,
    /// Replace or remove a specific version.
    Match(u64),
    /// A weak validator can never match.
    Weak,
}

/// Security administration collections.
#[derive(Clone, Copy)]
pub enum Collection {
    /// Installation accounts.
    Users,
    /// Paired devices.
    Devices,
    /// Integration keys.
    Keys,
}

impl Collection {
    pub(crate) fn kind(self) -> &'static str {
        match self {
            Self::Users => "user",
            Self::Devices => "device",
            Self::Keys => "key",
        }
    }
}

pub(crate) fn value<T: DeserializeOwned>(
    tx: &Transaction<'_>,
    kind: &str,
    id: &str,
) -> Result<Option<T>> {
    let raw: Option<String> = tx
        .prepare_cached(
            "SELECT value FROM control_items WHERE kind=? AND id=? AND value IS NOT NULL",
        )?
        .query_row(params![kind, id], |r| r.get(0))
        .optional()?;
    let Some(raw) = raw else { return Ok(None) };
    let mut value: Value = serde_json::from_str(&raw)?;
    super::beside(tx, kind, id, &mut value)?;
    Ok(Some(serde_json::from_value(value)?))
}

impl Authorized<'_> {
    pub(crate) fn check(&self, kind: &str, id: &Id, c: Condition) -> Result<u64> {
        let row = self
            .tx
            .query_row(
                "SELECT version,value IS NULL FROM control_items WHERE kind=? AND id=?",
                params![kind, id.as_str()],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, bool>(1)?)),
            )
            .optional()?;
        match (c, row) {
            (Condition::Create, None) => Ok(1),
            (Condition::Create, Some((_, true))) => Err(Error::Rule("retired_id")),
            (Condition::Match(v), Some((current, false))) if v == current => current
                .checked_add(1)
                .filter(|v| *v <= sw_api::MAX_EXACT as u64)
                .ok_or(Error::Unavailable),
            (_, row) => Err(Error::Stale(
                row.and_then(|(v, deleted)| (!deleted).then_some(v)),
            )),
        }
    }

    pub(crate) fn save<T: Serialize>(
        &self,
        kind: &str,
        id: &Id,
        version: u64,
        data: T,
    ) -> Result<Item<T>> {
        // What the item and the journal say. Sound, talk, who may hear and talk and whether copies have sound are kept beside them.
        let mut plain = serde_json::to_value(&data)?;
        let hearing = super::sound::take(kind, &mut plain);
        let talkers = super::talk::take(kind, &mut plain);
        let copied = super::backup::take(kind, &mut plain);
        let text = serde_json::to_string(&plain)?;
        let mut created = false;
        if kind == "camera" {
            let before = value::<Value>(self.tx, kind, id.as_str())?;
            let disabled =
                |v: &Value| crate::states::stored_state(v) == sw_api::CameraState::Disabled;
            created = before.is_none();
            if before.is_some_and(|b| disabled(&b) != disabled(&plain)) {
                self.next_lifecycle(id)?;
            }
        }
        self.tx.execute("INSERT INTO control_items VALUES(?,?,?,?) ON CONFLICT(kind,id) DO UPDATE SET version=excluded.version,value=excluded.value",params![kind,id.as_str(),version as i64,text])?;
        self.save_hearing(kind, id, &hearing)?;
        self.save_talkers(kind, id, &talkers)?;
        self.save_copied_sound(id, copied)?;
        if created {
            // A new camera goes to the end of the order; no other camera write touches it.
            self.sync_order()?;
        }
        self.changes.borrow_mut().push(json!({"op":"upsert","entry":{"id":id,"version":version,"resource":{"kind":kind,"data":plain}}}));
        Ok(Item {
            id: id.clone(),
            version: version.try_into()?,
            value: data,
        })
    }
    pub(crate) fn erase(&mut self, kind: &str, id: &Id, version: u64) -> Result<Deleted> {
        let old = if matches!(
            kind,
            "device" | "zone" | "mask" | "track" | "incident" | "talking"
        ) {
            value::<Value>(self.tx, kind, id.as_str())?
        } else {
            None
        };
        let owner = if kind == "device" {
            old.as_ref()
                .and_then(|d| d["user_id"].as_str().map(str::to_owned))
        } else {
            None
        };
        // Camera-owned items carry their camera so the viewer projection passes the removal to that camera's viewers.
        let camera = if matches!(kind, "zone" | "mask" | "track" | "incident" | "talking") {
            old.as_ref()
                .and_then(|d| d["camera_id"].as_str().map(str::to_owned))
        } else {
            None
        };
        if kind == "camera" {
            self.next_lifecycle(id)?;
        }
        self.tx.execute(
            "UPDATE control_items SET version=?,value=NULL WHERE kind=? AND id=?",
            params![version as i64, kind, id.as_str()],
        )?;
        self.changes
            .borrow_mut()
            .push(json!({"op":"remove","kind":kind,"id":id,"_owner":owner,"_camera":camera}));
        if kind == "camera" {
            // A removed camera leaves the order.
            self.sync_order()?;
        }
        Ok(Deleted {
            id: id.clone(),
            version: version.try_into()?,
        })
    }

    /// Move the camera's lifecycle generation: a change into or out of Disabled, or its removal.
    /// Active and Hidden serve video alike, so a change between them leaves it.
    fn next_lifecycle(&self, camera: &Id) -> Result<()> {
        self.tx.execute(
            "INSERT INTO control_lifecycle VALUES(?,1) ON CONFLICT(camera) DO UPDATE SET generation=generation+1",
            [camera.as_str()],
        )?;
        Ok(())
    }

    pub(crate) fn grants(&self, grants: &[PutGrant]) -> Result<()> {
        let mut unique = HashSet::new();
        for g in grants {
            if !unique.insert(&g.camera_id)
                || !self.tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM control_items WHERE kind='camera' AND id=?)",
                    [g.camera_id.as_str()],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Err(Error::Rule("invalid_value"));
            }
        }
        Ok(())
    }
    fn preserve_admin(&self, id: &Id) -> Result<()> {
        if self.tx.query_row("SELECT count(*)=0 FROM control_items WHERE kind='user' AND id<>? AND json_extract(value,'$.role')='admin'",[id.as_str()],|r|r.get::<_,bool>(0))? {
            return Err(Error::Rule("last_admin"));
        }
        Ok(())
    }

    /// Create or replace an account, validating all grants before commit. An account that is no longer an admin's
    /// loses the browser sessions its apps opened.
    pub fn put_user(&mut self, id: &Id, c: Condition, user: PutUser) -> Result<Item<User>> {
        self.full_sign_in()?;
        let version = self.check("user", id, c)?;
        valid_name(&user.name)?;
        self.grants(&user.grants)?;
        let (can_switch_mode, may_send_links) = (user.can_switch_mode, user.may_send_links);
        let mut next: User = serde_json::from_value(serde_json::to_value(user)?)?;
        if !matches!(next.role, Role::Admin) {
            self.preserve_admin(id)?;
            self.end_opened(id)?;
        }
        let old: Option<User> = value(self.tx, "user", id.as_str())?;
        let previous = old.as_ref().and_then(|user| user.email.as_ref());
        next.email = match next.email.as_deref() {
            Some(email) => super::accounts::validate_email(email)?,
            None => previous.cloned(),
        };
        if next.email.as_ref() != previous {
            if let Some(email) = &next.email
                && self.tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM control_items WHERE kind='user' AND id<>? AND lower(json_extract(value,'$.email'))=?)",
                    params![id.as_str(), email], |r| r.get::<_, bool>(0),
                )?
            {
                return Err(Error::invalid("email_in_use", "That email address is already in use.", Some("email")));
            }
            super::accounts::clear_pending(self.tx, id.as_str())?;
        }
        // An older client that saves a person says nothing about these two, and leaves them as they are.
        next.may_send_links =
            may_send_links.unwrap_or(old.as_ref().is_some_and(|old| old.may_send_links));
        let could_switch = old.as_ref().is_some_and(|old| old.can_switch_mode);
        next.can_switch_mode = can_switch_mode.unwrap_or(could_switch);
        if next.can_switch_mode != could_switch {
            self.tell_mode()?;
        }
        // What GET /session says of them: whoever is connected reads it again.
        let rights = |user: &User| json!([user.role, user.grants, user.may_send_links]);
        if old.is_none_or(|old| rights(&old) != rights(&next)) {
            self.tx.execute(
                "INSERT OR REPLACE INTO control_views VALUES(?,?)",
                params![id.as_str(), super::id()?.as_str()],
            )?;
        }
        self.save("user", id, version, next)
    }
    /// Permanently retire an account and revoke its invitations, keys and devices atomically.
    pub fn delete_user(&mut self, id: &Id, c: Condition) -> Result<Deleted> {
        self.full_sign_in()?;
        if matches!(c, Condition::Create) {
            return Err(Error::Rule("malformed"));
        }
        let version = self.check("user", id, c)?;
        self.preserve_admin(id)?;
        // First, so that no session is still there to be revoked a second time with its device below.
        self.end_opened(id)?;
        let principals = self
            .tx
            .prepare("SELECT kind,id FROM control_tokens WHERE user_id=? ORDER BY kind,id")?
            .query_map([id.as_str()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (kind, id) in principals {
            self.revoke_inner(&kind, &id.try_into()?)?;
        }
        self.tx
            .execute("DELETE FROM control_invites WHERE user_id=?", [id.as_str()])?;
        self.tx.execute(
            "DELETE FROM control_passwords WHERE user_id=?",
            [id.as_str()],
        )?;
        super::accounts::clear_pending(self.tx, id.as_str())?;
        self.erase("user", id, version)
    }
    /// Read one account after checking administration rights.
    pub fn user(&self, id: &Id) -> Result<Item<User>> {
        self.admin()?;
        let v:i64=self.tx.query_row("SELECT version FROM control_items WHERE kind='user' AND id=? AND value IS NOT NULL",[id.as_str()],|r|r.get(0)).optional()?.ok_or(Error::Rule("not_found"))?;
        Ok(Item {
            id: id.clone(),
            version: (v as u64).try_into()?,
            value: value(self.tx, "user", id.as_str())?.ok_or(Error::Rule("not_found"))?,
        })
    }
    /// End the browser sessions an account's apps opened.
    pub(crate) fn end_opened(&mut self, user: &Id) -> Result<()> {
        self.revoke_opened("t.user_id=?", user.as_str())
    }

    /// Revoke the app-opened sessions that match `filter`, a condition with one parameter on a session's token (`t`)
    /// and parent (`o`).
    pub(crate) fn revoke_opened(
        &mut self,
        filter: &str,
        value: impl rusqlite::ToSql,
    ) -> Result<()> {
        let opened = self
            .tx
            .prepare(&format!(
                "SELECT t.id FROM control_tokens t JOIN control_opened_sessions o ON o.id=t.id WHERE {filter} ORDER BY t.id"
            ))?
            .query_map([value], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in opened {
            self.revoke_inner("device", &id.try_into()?)?;
        }
        Ok(())
    }

    /// Revoke a device or key, after the browser sessions opened from it.
    pub(crate) fn revoke_inner(&mut self, kind: &str, id: &Id) -> Result<Deleted> {
        self.revoke_opened("o.parent=?", id.as_str())?;
        let version = self
            .tx
            .query_row(
                "SELECT version FROM control_items WHERE kind=? AND id=? AND value IS NOT NULL",
                params![kind, id.as_str()],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .ok_or(Error::Rule("not_found"))?;
        self.tx.execute(
            "DELETE FROM control_tokens WHERE kind=? AND id=?",
            params![kind, id.as_str()],
        )?;
        self.erase(kind, id, version as u64 + 1)
    }
    /// Revoke a device or key, including its current session.
    pub fn revoke(&mut self, collection: Collection, id: &Id) -> Result<Deleted> {
        let kind = collection.kind();
        if matches!(self.session.kind, PrincipalKind::Key)
            || matches!(collection, Collection::Users)
        {
            return Err(Error::Rule("forbidden"));
        }
        if self.admin().is_err() {
            if kind != "device" {
                return Err(Error::Rule("forbidden"));
            }
            if !self.tx.query_row("SELECT EXISTS(SELECT 1 FROM control_tokens WHERE id=? AND user_id=? AND kind='device')",params![id.as_str(),self.session.user_id.as_str()],|r|r.get::<_,bool>(0))?{return Err(Error::Rule("not_found"));}
        }
        self.revoke_inner(kind, id)
    }
    /// Revoke the calling device, or end the calling visit.
    pub fn logout(&mut self) -> Result<()> {
        let id = self.session.principal_id.clone();
        if let Some(visits) = &self.visits {
            visits.end(&id);
            return Ok(());
        }
        self.revoke(Collection::Devices, &id).map(|_| ())
    }
    /// Read a stable, ordered page with only the principal's permitted metadata.
    pub fn list(
        &self,
        collection: Collection,
        limit: u16,
        cursor: Option<&str>,
    ) -> Result<Page<Value>> {
        let kind = collection.kind();
        let own = self.admin().is_err();
        if own && (kind != "device" || matches!(self.session.kind, PrincipalKind::Key)) {
            return Err(Error::Rule("forbidden"));
        }
        self.page(kind,limit,cursor,||{
            let mut q=self.tx.prepare("SELECT id,version,value FROM control_items WHERE kind=? AND value IS NOT NULL AND (?=0 OR json_extract(value,'$.user_id')=?) ORDER BY id")?;
            let mut rows=q.query(params![kind,own,self.session.user_id.as_str()])?;
            let mut result=vec![];
            while let Some(r)=rows.next()?{
                let id:String=r.get(0)?;
                let mut value:Value=serde_json::from_str(&r.get::<_,String>(2)?)?;
                super::beside(self.tx,kind,&id,&mut value)?;
                result.push(json!({"id":id,"version":r.get::<_,i64>(1)?,"value":value}));
            }
            Ok(result)
        })
    }

    pub(crate) fn page(
        &self,
        kind: &str,
        limit: u16,
        cursor: Option<&str>,
        collect: impl FnOnce() -> Result<Vec<Value>>,
    ) -> Result<Page<Value>> {
        if !(1..=200).contains(&limit) {
            return Err(Error::Rule("invalid_value"));
        }
        let owner = self.session.principal_id.as_str();
        let generation = String::from(self.generation()?);
        let query = format!("{kind}/{limit}");
        if self.keep_pages && !self.visiting() {
            self.tx
                .execute("DELETE FROM control_pages WHERE expires<=?", [self.now])?;
        }
        let (data, identity, index) = if let Some(cursor) = cursor {
            let (id, offset) = cursor
                .split_once('.')
                .ok_or(Error::Rule("invalid_cursor"))?;
            let index = offset
                .parse::<usize>()
                .map_err(|_| Error::Rule("invalid_cursor"))?;
            let kept: Option<(String, String, String)> = match &self.visits {
                Some(visits) => visits.kept(id, owner, self.now, |k| {
                    (k.generation.clone(), k.query.clone(), k.data.clone())
                }),
                None => self
                    .tx
                    .query_row(
                        "SELECT generation,query,data FROM control_pages WHERE id=? AND principal=? AND expires>?",
                        params![id, owner, self.now],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?,
            };
            let (stored, previous, text) = kept.ok_or(Error::Rule("expired"))?;
            if stored != generation {
                return Err(Error::Rule("expired"));
            }
            if previous != query {
                return Err(Error::Rule("invalid_cursor"));
            }
            (serde_json::from_str(&text)?, id.to_owned(), index)
        } else {
            (collect()?, id()?.as_str().to_owned(), 0)
        };
        if index > data.len() {
            return Err(Error::Rule("invalid_cursor"));
        }
        let end = index.saturating_add(limit as usize).min(data.len());
        let next_cursor = if end < data.len() {
            let expires = self.now + 300_000_000;
            if cursor.is_none()
                && self.keep_pages
                && let Some(visits) = &self.visits
            {
                // A visit writes nothing: its pages are held with it.
                let kept = super::visits::Kept {
                    id: identity.clone(),
                    owner: owner.into(),
                    generation,
                    query,
                    expires,
                    data: serde_json::to_string(&data)?,
                    revision: None,
                };
                visits.keep(kept, self.now);
            } else if cursor.is_none() && self.keep_pages {
                if self.tx.query_row(
                    "SELECT count(*)>=64 OR coalesce(sum(principal=?),0)>=8 FROM control_pages",
                    [owner],
                    |r| r.get::<_, bool>(0),
                )? {
                    return Err(Error::Rule("rate_limited"));
                }
                self.tx.execute(
                    "INSERT INTO control_pages VALUES(?,?,?,?,?,?)",
                    params![
                        identity,
                        owner,
                        generation,
                        query,
                        expires,
                        serde_json::to_string(&data)?
                    ],
                )?;
            }
            Some(format!("{identity}.{end}"))
        } else {
            None
        };
        Ok(Page {
            items: data[index..end].to_vec(),
            next_cursor,
        })
    }
}

pub(crate) fn valid_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.len() > 256 {
        Err(Error::Rule("invalid_value"))
    } else {
        Ok(())
    }
}
