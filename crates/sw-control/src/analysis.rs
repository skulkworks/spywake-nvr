//! Active analysis mirror entries (tracks and incidents).
use super::*;
use rusqlite::OptionalExtension;
use serde::Serialize;
use serde_json::json;
use std::collections::BTreeMap;
use sw_api::{Id, Incident, Track};

/// One change to the active analysis entries in the control mirror.
#[derive(Clone, Debug, PartialEq)]
pub enum AnalysisChange {
    /// Upsert the active entry (kind `"track"`, `id` = track id) with version `previous + 1`.
    TrackUpsert {
        /// Persistent track ID.
        id: Id,
        /// Current track state.
        track: Track,
    },
    /// Publish the terminal track upsert, then delete the `control_items` row, in the same transaction.
    TrackEnd {
        /// Persistent track ID.
        id: Id,
        /// Terminal track state.
        track: Track,
    },
    /// Upsert the active entry (kind `"incident"`, `id` = incident id) with version `previous + 1`.
    IncidentUpsert {
        /// Persistent incident ID.
        id: Id,
        /// Current incident state.
        incident: Incident,
    },
    /// Publish the terminal incident upsert, then delete the `control_items` row, in the same transaction.
    IncidentEnd {
        /// Persistent incident ID.
        id: Id,
        /// Terminal incident state.
        incident: Incident,
    },
}

fn next_version(current: u64) -> Result<u64> {
    current
        .checked_add(1)
        .filter(|v| *v <= sw_api::MAX_EXACT as u64)
        .ok_or(Error::Unavailable)
}

impl Authorized<'_> {
    fn active_row(&self, kind: &str, id: &Id) -> Result<Option<(u64, String)>> {
        let row: Option<(i64, Option<String>)> = self
            .tx
            .query_row(
                "SELECT version, json_extract(value, '$.camera_id') FROM control_items WHERE kind=? AND id=? AND value IS NOT NULL",
                params![kind, id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.map(|(version, camera)| {
            let version = u64::try_from(version).map_err(|_| Error::Unavailable)?;
            let camera = camera.ok_or(Error::Unavailable)?;
            Ok((version, camera))
        })
        .transpose()
    }

    fn upsert_analysis<T: Serialize>(
        &self,
        kind: &str,
        id: &Id,
        camera_id: &Id,
        data: &T,
    ) -> Result<()> {
        let version = match self.active_row(kind, id)? {
            Some((prev, stored_camera)) => {
                if stored_camera != camera_id.as_str() {
                    return Err(Error::Rule("invalid_value"));
                }
                next_version(prev)?
            }
            None => 1,
        };
        self.save(kind, id, version, data)?;
        Ok(())
    }

    fn end_analysis<T: Serialize>(
        &self,
        kind: &str,
        id: &Id,
        camera_id: &Id,
        data: &T,
    ) -> Result<()> {
        let data = serde_json::to_value(data)?;
        let later = !data["found_later"].is_null();
        let remove_camera = if let Some((prev, stored_camera)) = self.active_row(kind, id)? {
            if stored_camera != camera_id.as_str() {
                return Err(Error::Rule("invalid_value"));
            }
            let version = next_version(prev)?;
            self.save(kind, id, version, &data)?;
            self.tx.execute(
                "DELETE FROM control_items WHERE kind=? AND id=?",
                params![kind, id.as_str()],
            )?;
            stored_camera
        } else {
            self.changes.borrow_mut().push(json!({
                "op": "upsert",
                "entry": {
                    "id": id,
                    "version": 1u64,
                    "resource": {
                        "kind": kind,
                        "data": data,
                    }
                }
            }));
            camera_id.as_str().to_owned()
        };
        self.changes.borrow_mut().push(json!({
            "op": "remove",
            "kind": kind,
            "id": id,
            "_camera": remove_camera,
            "_later": later,
        }));
        Ok(())
    }

    fn active_kind<T: serde::de::DeserializeOwned>(&self, kind: &str) -> Result<Vec<(Id, T)>> {
        let mut q = self.tx.prepare(
            "SELECT id, value FROM control_items WHERE kind=? AND value IS NOT NULL ORDER BY id",
        )?;
        let rows = q.query_map([kind], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.map(|r| {
            let (id, raw) = r?;
            Ok((id.try_into()?, serde_json::from_str(&raw)?))
        })
        .collect()
    }

    /// Requires the admin role (as [`Self::publish_health`] does); the server calls this with its
    /// [`Credential::Owner`] credential. Applies the changes in order.
    ///
    /// An empty batch writes no journal entry. Entries are not checked against the `camera`
    /// configuration table so ending active entries after a camera is removed still succeeds. When
    /// an active row already exists for an id, an upsert or end whose `camera_id` differs from the
    /// stored row's `camera_id` fails the call with `Error::Rule("invalid_value")`. Ending an id
    /// with no active row writes no `control_items` row and publishes a version-1 terminal upsert
    /// followed by its removal carrying `_camera`.
    pub fn publish_analysis(&mut self, changes: Vec<AnalysisChange>) -> Result<()> {
        self.admin()?;
        for change in changes {
            // A removed camera's entries were erased at its removal: nothing of it is published after the commit,
            // terminal changes included.
            let camera = match &change {
                AnalysisChange::TrackUpsert { track, .. }
                | AnalysisChange::TrackEnd { track, .. } => &track.camera_id,
                AnalysisChange::IncidentUpsert { incident, .. }
                | AnalysisChange::IncidentEnd { incident, .. } => &incident.camera_id,
            };
            if super::removal::tombstone(self.tx, camera.as_str())? {
                continue;
            }
            match change {
                AnalysisChange::TrackUpsert { id, track } => {
                    self.upsert_analysis("track", &id, &track.camera_id, &track)?;
                }
                AnalysisChange::TrackEnd { id, track } => {
                    self.end_analysis("track", &id, &track.camera_id, &track)?;
                }
                AnalysisChange::IncidentUpsert { id, incident } => {
                    self.upsert_analysis("incident", &id, &incident.camera_id, &incident)?;
                }
                AnalysisChange::IncidentEnd { id, incident } => {
                    self.end_analysis("incident", &id, &incident.camera_id, &incident)?;
                }
            }
        }
        Ok(())
    }

    /// Requires the admin role (as [`Self::publish_health`] does); the server calls this with its
    /// [`Credential::Owner`] credential. Returns every active track and incident entry, each
    /// ordered by id.
    #[allow(clippy::type_complexity)]
    pub fn active_analysis(&self) -> Result<(Vec<(Id, Track)>, Vec<(Id, Incident)>)> {
        self.admin()?;
        Ok((self.active_kind("track")?, self.active_kind("incident")?))
    }

    /// Requires the admin role (as [`Self::publish_health`] does); the server calls this with its
    /// [`Credential::Owner`] credential. The end the journal published for each `(camera, incident)`
    /// in `wanted`: its last upsert of kind `incident` with that id, that camera and an `end_us`,
    /// found newest revision first by the incident's identity, never by the journal's times (a
    /// clock step does not hide it), within what the journal keeps (a day, and its
    /// byte cap). What clients were already told about an incident whose entry is gone, for the
    /// restart's recovery. An incident with no such upsert (still active, never published, or
    /// pruned from the journal) is left out. A row that does not mention the id is never decoded.
    pub fn published_incident_ends(&self, wanted: &[(Id, Id)]) -> Result<Vec<(Id, Incident)>> {
        self.admin()?;
        let mut query = self.tx.prepare(
            "SELECT changes FROM control_journal WHERE instr(changes, ?1) > 0 ORDER BY revision DESC",
        )?;
        let mut found = Vec::new();
        for (camera, id) in wanted {
            let mut rows = query.query([id.as_str()])?;
            'rows: while let Some(row) = rows.next()? {
                let changes: Vec<serde_json::Value> =
                    serde_json::from_str(&row.get::<_, String>(0)?)?;
                for change in changes.iter().rev() {
                    let entry = &change["entry"];
                    let data = &entry["resource"]["data"];
                    if change["op"] == "upsert"
                        && entry["resource"]["kind"] == "incident"
                        && entry["id"] == id.as_str()
                        && data["camera_id"] == camera.as_str()
                        && !data["end_us"].is_null()
                    {
                        found.push((id.clone(), serde_json::from_value(data.clone())?));
                        break 'rows;
                    }
                }
            }
        }
        Ok(found)
    }

    /// Requires the admin role (as [`Self::publish_health`] does); the server calls this with its
    /// [`Credential::Owner`] credential. Ends every active entry in one transaction.
    ///
    /// An entry found in `terminal_tracks` or `terminal_incidents` (the analysis store's recovered
    /// rows, converted by the server) gets that value when its `camera_id` matches the active
    /// row's; if an id appears more than once in either list, the last supplied value is used, and
    /// a supplied value whose `camera_id` differs from the active row's is ignored. Any other
    /// active track gets its own last value with `end_us = Some(last_us)` and `end_reason =
    /// Some("server_restart")`, and any other active incident gets its own last value with `end_us
    /// = Some(activity_end_us)`. Terminal values for ids with no active entry are ignored. When
    /// nothing is active, nothing is written.
    pub fn reconcile_analysis(
        &mut self,
        terminal_tracks: Vec<(Id, Track)>,
        terminal_incidents: Vec<(Id, Incident)>,
    ) -> Result<()> {
        self.admin()?;
        let (active_tracks, active_incidents) = self.active_analysis()?;
        if active_tracks.is_empty() && active_incidents.is_empty() {
            return Ok(());
        }
        let mut terminal_tracks: BTreeMap<Id, Track> = terminal_tracks.into_iter().collect();
        let mut terminal_incidents: BTreeMap<Id, Incident> =
            terminal_incidents.into_iter().collect();
        let mut changes =
            Vec::with_capacity(active_tracks.len().saturating_add(active_incidents.len()));
        for (id, mut track) in active_tracks {
            let track = match terminal_tracks
                .remove(&id)
                .filter(|supplied| supplied.camera_id == track.camera_id)
            {
                Some(supplied) => supplied,
                None => {
                    track.end_us = Some(track.last_us);
                    track.end_reason = Some("server_restart".to_owned());
                    track
                }
            };
            changes.push(AnalysisChange::TrackEnd { id, track });
        }
        for (id, mut incident) in active_incidents {
            if incident.kind == "camera" {
                continue;
            }
            let incident = match terminal_incidents
                .remove(&id)
                .filter(|supplied| supplied.camera_id == incident.camera_id)
            {
                Some(supplied) => supplied,
                None => {
                    incident.end_us = Some(incident.activity_end_us);
                    incident
                }
            };
            changes.push(AnalysisChange::IncidentEnd { id, incident });
        }
        if changes.is_empty() {
            return Ok(());
        }
        self.publish_analysis(changes)
    }

    /// Requires the admin role. Ends every active `camera`-kind incident left in the control mirror
    /// from before a server restart, leaving analysis (`object`/`motion`) incidents alone.
    pub fn reconcile_camera_incidents(
        &mut self,
        terminal_incidents: Vec<(Id, Incident)>,
    ) -> Result<()> {
        self.admin()?;
        let active_incidents: Vec<(Id, Incident)> = self.active_kind("incident")?;
        let mut terminal_incidents: BTreeMap<Id, Incident> =
            terminal_incidents.into_iter().collect();
        let mut changes = Vec::new();
        for (id, mut incident) in active_incidents {
            if incident.kind != "camera" {
                continue;
            }
            let incident = match terminal_incidents
                .remove(&id)
                .filter(|supplied| supplied.camera_id == incident.camera_id)
            {
                Some(supplied) => supplied,
                None => {
                    incident.end_us = Some(incident.activity_end_us);
                    incident
                }
            };
            changes.push(AnalysisChange::IncidentEnd { id, incident });
        }
        if changes.is_empty() {
            return Ok(());
        }
        self.publish_analysis(changes)
    }

    /// Requires the admin role. Publishes a terminal `camera` incident close to the control mirror
    /// idempotently: if the active entry is gone and the mirror journal already carries a terminal
    /// end for `(incident.camera_id, id)`, this is a no-op so retries never emit a duplicate
    /// terminal entry.
    pub fn publish_camera_incident_end(&mut self, id: Id, incident: Incident) -> Result<()> {
        self.admin()?;
        if super::removal::tombstone(self.tx, incident.camera_id.as_str())? {
            return Ok(());
        }
        if self.active_row("incident", &id)?.is_none()
            && !self
                .published_incident_ends(&[(incident.camera_id.clone(), id.clone())])?
                .is_empty()
        {
            return Ok(());
        }
        self.publish_analysis(vec![AnalysisChange::IncidentEnd { id, incident }])
    }
}
