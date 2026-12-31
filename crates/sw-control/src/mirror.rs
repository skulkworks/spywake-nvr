//! A snapshot and its replay use the same projection inside one control transaction.
use super::*;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use sw_api::{Event, PrincipalKind, Role, Snapshot};

/// The newest revision a client can no longer resume from. The `+` has the transactions past retention, of which there
/// are next to none, found by their time: without it SQLite walks the whole day's journal back from its end.
const FLOOR: &str = "SELECT max(floor,coalesce((SELECT max(+revision) FROM control_journal WHERE created<=?),0)) FROM control_history";

impl Authorized<'_> {
    pub(crate) fn generation(&self) -> Result<Id> {
        let view: String = self
            .tx
            .prepare_cached("SELECT generation FROM control_views WHERE user_id=?")?
            .query_row([self.session.user_id.as_str()], |r| r.get(0))
            .optional()?
            .unwrap_or_else(|| self.installation.as_str().into());
        // A visit has no account whose rights could change: what it sees changes with the cameras there are.
        let cameras = if self.visiting() {
            serde_json::to_vec(&self.session.grants)?
        } else {
            vec![]
        };
        let hash = mac(
            self.digest_key,
            &[
                b"view",
                view.as_bytes(),
                self.session.principal_id.as_str().as_bytes(),
                &cameras,
            ][..if self.visiting() { 4 } else { 3 }],
        )?;
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&hash[..16]);
        super::uuid(bytes)
    }
    pub(crate) fn revision(&self) -> Result<u64> {
        Ok(self
            .tx
            .prepare_cached(
                "SELECT coalesce((SELECT seq FROM sqlite_sequence WHERE name='control_journal'),0)",
            )?
            .query_row([], |r| r.get::<_, i64>(0))? as u64)
    }
    /// Check a camera operation against the principal's latest grants. Conceal every unreadable camera ID.
    pub fn camera_access(&self, id: &Id, live: bool, playback: bool) -> Result<()> {
        // A removed camera is unknown to every read, for every caller, from the removal's commit.
        if self.removed(id)? {
            return Err(Error::Rule("not_found"));
        }
        if matches!(self.session.role, Role::Admin)
            || self.session.grants.iter().any(|g| {
                g.camera_id == *id
                    && (g.live || g.playback)
                    && (!live || g.live)
                    && (!playback || g.playback)
            })
        {
            Ok(())
        } else {
            Err(Error::Rule("not_found"))
        }
    }

    fn visible(
        &self,
        kind: &str,
        id: &str,
        owner: Option<&str>,
        camera: Option<&str>,
        retired: bool,
    ) -> bool {
        if matches!(self.session.role, Role::Admin) {
            return true;
        }
        match kind {
            // Neither is part of a visit to a demo, and both name people.
            super::modes::MODE | super::talk::TALKING if self.visiting() => false,
            "catalog" | "health" => self
                .session
                .grants
                .iter()
                .any(|g| g.camera_id.as_str() == id && (g.playback || (!retired && g.live))),
            "footage" => self
                .session
                .grants
                .iter()
                .any(|g| g.camera_id.as_str() == id && g.playback),
            "zone" | "mask" | "track" | "incident" => camera.is_some_and(|cam| {
                self.session
                    .grants
                    .iter()
                    .any(|g| g.camera_id.as_str() == cam && (g.live || g.playback))
            }),
            "device" => {
                matches!(self.session.kind, PrincipalKind::Device)
                    && owner == Some(self.session.user_id.as_str())
            }
            // Every principal receives a projection of Viewing and the camera order.
            "viewing" | "camera_order" => true,
            // Everybody signed in sees the mode; an integration key isn't told when people are out.
            super::modes::MODE => matches!(self.session.kind, PrincipalKind::Device),
            // Who is talking through a camera, for the people who may see it live.
            super::talk::TALKING => {
                matches!(self.session.kind, PrincipalKind::Device)
                    && self
                        .session
                        .grants
                        .iter()
                        .any(|g| g.camera_id.as_str() == id && g.live)
            }
            _ => false,
        }
    }

    /// Read one authorization-filtered snapshot page at a fixed commit revision.
    pub fn snapshot(&self, limit: u16, cursor: Option<&str>) -> Result<Snapshot> {
        let generation = self.generation()?;
        // The page is read first so a cursor from another collection is refused as invalid_cursor before its missing cut could look expired.
        let page=self.page("snapshot",limit,cursor,||{
            // A removed camera's entries are never listed, as /catalog lists none of them.
            let mut q=self.tx.prepare("SELECT kind,id,version,value FROM control_items WHERE value IS NOT NULL AND (? OR kind IN ('catalog','health','footage','device','zone','mask','track','incident','viewing','camera_order','mode','talking')) \
                AND NOT (kind IN ('catalog','health','footage','camera_analysis') AND id IN (SELECT id FROM control_items WHERE kind='camera' AND value IS NULL)) \
                AND NOT (kind IN ('zone','mask','track','incident','talking') AND json_extract(value,'$.camera_id') IN (SELECT id FROM control_items WHERE kind='camera' AND value IS NULL)) \
                ORDER BY kind,id")?;
            let mut rows=q.query([matches!(self.session.role,Role::Admin)])?;
            let mut items=Vec::new();
            while let Some(row)=rows.next()?{
                let kind:String=row.get(0)?;
                let id:String=row.get(1)?;
                if kind==super::viewing::ORDER{
                    // Never the stored order: this principal's projection, computed now.
                    items.push(self.order_entry()?);
                    continue;
                }
                if kind==super::modes::MODE{
                    if self.visible(&kind,&id,None,None,false){
                        items.push(self.mode_entry()?);
                    }
                    continue;
                }
                let mut data:Value=serde_json::from_str(&row.get::<_,String>(3)?)?;
                if kind==super::viewing::VIEWING{
                    self.project_viewing(&mut data);
                }
                super::resources::fill_switches(&kind,&mut data);
                self.fill_modes(&kind,&id,&mut data)?;
                super::beside(self.tx,&kind,&id,&mut data)?;
                if self.visible(&kind,&id,data["user_id"].as_str(),data["camera_id"].as_str(),data["retired"]==true){
                    items.push(json!({"id":id,"version":row.get::<_,i64>(2)?,"resource":{"kind":kind,"data":data}}));
                }
            }
            Ok(items)
        })?;
        let revision = if let Some(cursor) = cursor {
            let (token, _) = cursor
                .split_once('.')
                .ok_or(Error::Rule("invalid_cursor"))?;
            let owner = self.session.principal_id.as_str();
            let kept = match &self.visits {
                Some(visits) => visits
                    .kept(token, owner, self.now, |k| k.revision)
                    .flatten(),
                None => self
                    .tx
                    .query_row(
                        "SELECT revision FROM control_page_cuts WHERE id=? AND principal=?",
                        params![token, owner],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?,
            };
            kept.ok_or(Error::Rule("expired"))? as u64
        } else {
            self.revision()?
        };
        if self.keep_pages
            && cursor.is_none()
            && let Some((token, _)) = page.next_cursor.as_deref().and_then(|s| s.split_once('.'))
        {
            let (owner, revision) = (self.session.principal_id.as_str(), revision as i64);
            if let Some(visits) = &self.visits {
                visits.kept(token, owner, self.now, |k| k.revision = Some(revision));
            } else {
                self.tx.execute(
                    "INSERT INTO control_page_cuts VALUES(?,?,?)",
                    params![token, owner, revision],
                )?;
            }
        }
        Ok(Snapshot {
            generation,
            revision: revision.try_into()?,
            items: page
                .items
                .into_iter()
                .map(serde_json::from_value)
                .collect::<serde_json::Result<_>>()?,
            next_cursor: page.next_cursor,
        })
    }

    /// Read the next journal transaction this principal can see, chained to `sent` (the last revision delivered to the client) and scanning after `scanned`.
    /// Transactions with nothing visible are skipped without a message, so a restricted viewer learns nothing about changes outside its view.
    /// Returns the event to send, if any, and the revision scanned up to; call again while the second value advances.
    /// Skipped history is acknowledged only by `checkpoint`, on its own schedule.
    pub fn next_event(
        &self,
        generation: &Id,
        sent: u64,
        scanned: u64,
    ) -> Result<(Option<Event>, u64)> {
        let reset = |reason: &str| {
            Ok((
                Some(Event::Reset {
                    reason: reason.into(),
                }),
                scanned,
            ))
        };
        if &self.generation()? != generation {
            return reset("generation_changed");
        }
        if sent > self.revision()? {
            return reset("cursor_ahead");
        }
        let floor: i64 = self
            .tx
            .prepare_cached(FLOOR)?
            .query_row([self.now - 86_400_000_000], |r| r.get(0))?;
        if sent < floor as u64 {
            return reset("cursor_expired");
        }
        let scanned = scanned.max(sent);
        let mut query = self.tx.prepare_cached("SELECT revision,changes FROM control_journal WHERE revision>? ORDER BY revision LIMIT 64")?;
        let mut rows = query.query([scanned as i64])?;
        let mut position = scanned;
        let mut pending = rows
            .next()?
            .map(|r| -> Result<(i64, String)> { Ok((r.get(0)?, r.get(1)?)) })
            .transpose()?;
        while let Some((first_rev, first_raw)) = pending.take() {
            let mut rev = first_rev;
            let mut batch: Vec<Value> = serde_json::from_str(&first_raw)?;
            // A configuration or state change is an ordering barrier. Aggregate only consecutive
            // metric samples, bounded to avoid a long read transaction during catch-up.
            let mut next = rows
                .next()?
                .map(|r| -> Result<(i64, String)> { Ok((r.get(0)?, r.get(1)?)) })
                .transpose()?;
            if batch.iter().all(|v| v["_metrics"] == true) {
                let mut bytes = 0;
                let mut latest = std::collections::BTreeMap::new();
                loop {
                    for value in batch {
                        let entry = &value["entry"];
                        let key = (
                            entry["resource"]["kind"]
                                .as_str()
                                .ok_or(Error::Unavailable)?
                                .to_owned(),
                            entry["id"].as_str().ok_or(Error::Unavailable)?.to_owned(),
                        );
                        latest.insert(key, value);
                    }
                    let Some((next_rev, raw)) = next.take() else {
                        break;
                    };
                    bytes += raw.len();
                    let following: Vec<Value> = serde_json::from_str(&raw)?;
                    if bytes > 1_048_576 {
                        next = Some((next_rev, raw));
                        break;
                    }
                    if !following.is_empty() && self.visible_changes(following.clone())?.is_empty()
                    {
                        // A transaction this principal can't see (a reorder among cameras it can't see, a concealed
                        // camera's change) is not a barrier for it: the batch reads on past it.
                        batch = Vec::new();
                    } else if following.iter().all(|v| v["_metrics"] == true) {
                        batch = following;
                    } else {
                        next = Some((next_rev, raw));
                        break;
                    }
                    rev = next_rev;
                    next = rows
                        .next()?
                        .map(|r| -> Result<(i64, String)> { Ok((r.get(0)?, r.get(1)?)) })
                        .transpose()?;
                }
                batch = latest.into_values().collect();
            }
            let changes = self.visible_changes(batch)?;
            position = rev as u64;
            if !changes.is_empty() {
                return Ok((
                    Some(Event::Transaction {
                        generation: generation.clone(),
                        previous: sent.try_into()?,
                        revision: position.try_into()?,
                        changes,
                    }),
                    position,
                ));
            }
            pending = next;
        }
        drop(rows);
        Ok((None, position))
    }

    /// The empty checkpoint for a slot (see `checkpoint_slot`): when history this socket skipped, everything after
    /// `sent` up to `scanned`, includes transactions committed at or before the slot, one transaction with no changes
    /// moves the client's cursor to the newest of them, before retention would expire it. What it carries depends only
    /// on the slot, never on when a change the viewer cannot see happened. A changed generation gives nothing here;
    /// the next `next_event` resets.
    pub fn checkpoint(
        &self,
        generation: &Id,
        sent: u64,
        scanned: u64,
        slot: i64,
    ) -> Result<Option<Event>> {
        if &self.generation()? != generation || scanned <= sent {
            return Ok(None);
        }
        let revision: Option<i64> = self.tx.query_row(
            "SELECT max(revision) FROM control_journal WHERE revision>? AND revision<=? AND created<=?",
            params![sent as i64, scanned as i64, slot],
            |r| r.get(0),
        )?;
        Ok(match revision {
            Some(revision) if revision as u64 > sent => Some(Event::Transaction {
                generation: generation.clone(),
                previous: sent.try_into()?,
                revision: (revision as u64).try_into()?,
                changes: vec![],
            }),
            _ => None,
        })
    }

    fn visible_changes(&self, batch: Vec<Value>) -> Result<Vec<sw_api::Change>> {
        let mut changes = Vec::new();
        let mut order_sent = false;
        let mut mode_sent = false;
        for mut change in batch {
            let remove = change["op"] == "remove";
            if !remove && change["entry"]["resource"]["kind"] == super::viewing::ORDER {
                // Sent only when it moved this principal's projection, and then as the current projection: the item
                // is state, not history, and a change among cameras this principal can't see sends nothing.
                if !order_sent && self.order_change_visible(&change) {
                    order_sent = true;
                    changes.push(serde_json::from_value(
                        json!({"op":"upsert","entry":self.order_entry()?}),
                    )?);
                }
                continue;
            }
            if !remove && change["entry"]["resource"]["kind"] == super::modes::MODE {
                // As it is now, for this principal: the item is state, not history.
                if !mode_sent && self.visible(super::modes::MODE, "", None, None, false) {
                    mode_sent = true;
                    changes.push(serde_json::from_value(
                        json!({"op":"upsert","entry":self.mode_entry()?}),
                    )?);
                }
                continue;
            }
            let (kind, id, owner, camera, retired) = if remove {
                (
                    &change["kind"],
                    &change["id"],
                    &change["_owner"],
                    &change["_camera"],
                    false,
                )
            } else {
                let e = &change["entry"];
                let r = &e["resource"];
                (
                    &r["kind"],
                    &e["id"],
                    &r["data"]["user_id"],
                    &r["data"]["camera_id"],
                    r["data"]["retired"] == true,
                )
            };
            // An event found later is of the past from the start: it takes playback, as the past does everywhere, where one
            // that is going on is there for live view too.
            let later = if remove {
                change["_later"] == true
            } else {
                !change["entry"]["resource"]["data"]["found_later"].is_null()
            };
            if later
                && !self.visible(
                    "footage",
                    camera.as_str().ok_or(Error::Unavailable)?,
                    None,
                    None,
                    false,
                )
            {
                continue;
            }
            if self.visible(
                kind.as_str().ok_or(Error::Unavailable)?,
                id.as_str().ok_or(Error::Unavailable)?,
                owner.as_str(),
                camera.as_str(),
                retired,
            ) {
                if !remove && kind == super::viewing::VIEWING {
                    self.project_viewing(&mut change["entry"]["resource"]["data"]);
                } else if !remove {
                    let kind = kind.as_str().ok_or(Error::Unavailable)?.to_owned();
                    let id = id.as_str().ok_or(Error::Unavailable)?.to_owned();
                    let data = &mut change["entry"]["resource"]["data"];
                    self.fill_modes(&kind, &id, data)?;
                    super::beside(self.tx, &kind, &id, data)?;
                }
                changes.push(serde_json::from_value(change)?);
            // On retirement a live-only viewer loses its previous catalog entry.
            } else if kind == "catalog"
                && retired
                && self
                    .session
                    .grants
                    .iter()
                    .any(|g| Some(g.camera_id.as_str()) == id.as_str() && g.live)
            {
                change = json!({"op":"remove","kind":"catalog","id":id});
                changes.push(serde_json::from_value(change)?);
            }
        }
        Ok(changes)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn what_retention_dropped_is_found_without_reading_the_whole_journal() {
        let data = tempfile::tempdir().unwrap();
        let control = crate::Control::open(data.path()).unwrap();
        let plan: Vec<String> = control
            .db
            .prepare(&format!("EXPLAIN QUERY PLAN {}", super::FLOOR))
            .unwrap()
            .query_map([0], |r| r.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|step| step.contains("control_journal_time (created<?)")),
            "{plan:?}"
        );
    }
}
