//! Camera removal: one configuration transaction, after which the camera's footage
//! goes through the existing pruning and its analysis through the server's cleanup sweep. Nothing here deletes footage
//! or analysis.
use super::*;
use rusqlite::OptionalExtension;
use sw_api::{NotificationRule, Removal, RemovalFootage, Removed, RuleChanges, RuleName};

/// A removal not yet complete: the camera and its archive name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRemoval {
    /// The removed camera.
    pub camera: Id,
    /// Its archive name, whose `main` and `sub` streams are removing.
    pub stream_name: String,
    /// When it was removed.
    pub removed_us: i64,
}

impl Authorized<'_> {
    /// The camera's archive name from `control_archives`, never from its ID: 409 `archive_unmapped`
    /// for a camera without a mapping.
    fn mapped_archive(&self, id: &Id) -> Result<String> {
        self.tx
            .query_row(
                "SELECT stream_name FROM control_archives WHERE camera=?",
                [id.as_str()],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| Error::Detail {
                code: "archive_unmapped",
                message: "This camera's footage cannot be located (it has no archive mapping), so it can't be \
                          counted or removed."
                    .into(),
                field: None,
            })
    }

    /// The live notification rules that name `id`, with their versions.
    fn rules_naming(&self, id: &Id) -> Result<Vec<(Id, u64, NotificationRule)>> {
        let mut q = self.tx.prepare(
            "SELECT r.id,r.version,r.value FROM control_items r WHERE r.kind='notification_rule' \
             AND r.value IS NOT NULL AND EXISTS(SELECT 1 FROM json_each(r.value,'$.cameras') c WHERE c.value=?) \
             ORDER BY r.id",
        )?;
        let rows = q.query_map([id.as_str()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        rows.map(|row| {
            let (rule_id, version, text) = row?;
            Ok((
                rule_id.try_into()?,
                u64::try_from(version).map_err(|_| Error::Unavailable)?,
                serde_json::from_str(&text)?,
            ))
        })
        .collect()
    }

    /// The rules a removal of `id` changes: those naming it with others lose it, those naming only it are turned off.
    pub fn removal_rules(&self, id: &Id) -> Result<RuleChanges> {
        self.admin()?;
        let mut changes = RuleChanges {
            changed: vec![],
            turned_off: vec![],
        };
        for (rule_id, _, rule) in self.rules_naming(id)? {
            let entry = RuleName {
                id: rule_id,
                name: rule.name,
            };
            if rule.cameras.len() > 1 {
                changes.changed.push(entry);
            } else {
                changes.turned_off.push(entry);
            }
        }
        Ok(changes)
    }

    /// What the count route needs from the configuration: the camera's name and archive name, and the rules its
    /// removal changes. Admin only; 404 for a camera that is not configured, 409 `archive_unmapped` without a mapping.
    pub fn removal_subject(&self, id: &Id) -> Result<(String, String, RuleChanges)> {
        self.admin()?;
        let camera = self
            .raw_item(ResourceKind::Camera, id)?
            .ok_or(Error::Rule("not_found"))?;
        let name = camera.value["name"].as_str().unwrap_or_default().to_owned();
        let archive = self.mapped_archive(id)?;
        Ok((name, archive, self.removal_rules(id)?))
    }

    /// Maps a new camera to its archive name: refused with 409 `conflict` naming `field` when the
    /// camera's ID or the archive key equals, ignoring case, an archive key or a camera ID already there, live or
    /// removed (footage folders sit on volumes that ignore case), and inserted with a plain insert otherwise.
    pub(crate) fn claim_archive(&self, camera: &Id, key: &str, field: &str) -> Result<()> {
        self.archive_free(camera, key, field)?;
        self.tx.execute(
            "INSERT INTO control_archives VALUES(?,?)",
            params![camera.as_str(), key],
        )?;
        Ok(())
    }

    /// [`Authorized::claim_archive`]'s check alone, with nothing written: the import's plan makes it too.
    pub(crate) fn archive_free(&self, camera: &Id, key: &str, field: &str) -> Result<()> {
        let taken: bool = self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM control_archives WHERE lower(stream_name) IN (lower(?1),lower(?2)) \
             OR lower(camera) IN (lower(?1),lower(?2))) \
             OR EXISTS(SELECT 1 FROM control_items WHERE kind='camera' AND lower(id) IN (lower(?1),lower(?2)))",
            params![camera.as_str(), key],
            |r| r.get(0),
        )?;
        if taken {
            return Err(Error::Detail {
                code: "conflict",
                message: format!(
                    "“{key}” is already used by another camera's ID or footage folder (letter case aside): choose another."
                ),
                field: Some(field.to_owned()),
            });
        }
        Ok(())
    }

    /// Cameras without an archive mapping (possible in a configuration made before mappings existed): they cannot be
    /// counted or removed, and the server logs them at start.
    pub fn unmapped_cameras(&self) -> Result<Vec<Id>> {
        self.admin()?;
        let mut q = self.tx.prepare(
            "SELECT id FROM control_items WHERE kind='camera' AND value IS NOT NULL \
             AND id NOT IN (SELECT camera FROM control_archives) ORDER BY id",
        )?;
        let rows = q.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|row| Ok(row?.try_into()?)).collect()
    }

    /// The footage locations of the configuration, by ID with their display names: what the count and the removal's
    /// progress list, open or not.
    pub fn footage_locations(&self) -> Result<Vec<(Id, String)>> {
        self.admin()?;
        Ok(self
            .backup()?
            .storage
            .into_iter()
            .filter(|(_, s)| matches!(s.purpose, sw_api::StoragePurpose::Footage))
            .map(|(id, s)| (id, s.name))
            .collect())
    }

    /// POST /cameras/{id}/remove: one transaction in which the camera becomes its tombstone, its
    /// removal is recorded, its catalog, health, footage, active track and incident entries, zones, masks, analysis
    /// overrides and saved retention go, the rules naming it change, and its deliveries are deleted. A retried request
    /// with the same Idempotency-Key gets the first receipt, looked up before the If-Match is checked. `footage` is
    /// the `removal` entry's footage as the caller counted it just before.
    pub fn remove_camera(
        &mut self,
        id: &Id,
        condition: Condition,
        receipt: Option<Receipt<'_>>,
        footage: RemovalFootage,
    ) -> Result<Removed> {
        self.admin()?;
        if let Some(receipt) = &receipt
            && let Some(done) = self.replayed::<Removed>(receipt)?
        {
            return Ok(done);
        }
        if matches!(condition, Condition::Create) {
            return Err(Error::Rule("precondition_required"));
        }
        let version = self.check(ResourceKind::Camera.name(), id, condition)?;
        let stream_name = self.mapped_archive(id)?;
        let camera = self
            .raw_item(ResourceKind::Camera, id)?
            .ok_or(Error::Rule("not_found"))?;
        let name = camera.value["name"].as_str().unwrap_or_default().to_owned();
        let now = now_us()?;
        self.erase_camera_entries(id, &stream_name)?;
        self.change_rules(id)?;
        self.delete_deliveries(id)?;
        self.tx.execute(
            "INSERT INTO control_removals(camera,stream_name,removed_us,completed_us) VALUES(?,?,?,NULL)",
            params![id.as_str(), stream_name, now],
        )?;
        let removal = Removal {
            name,
            started_us: now.try_into()?,
            footage,
            pictures: "deleting".into(),
        };
        self.save_removal(id, &removal)?;
        let deleted = self.erase(ResourceKind::Camera.name(), id, version)?;
        self.bump_config()?;
        let removed = Removed {
            camera_id: id.clone(),
            version: deleted.version,
            removal,
        };
        if let Some(receipt) = &receipt {
            self.remember(receipt, &removed)?;
        }
        Ok(removed)
    }

    /// Erases every entry of the camera but its own item: catalog, health and footage, its active track and incident
    /// entries, zones, masks and analysis overrides, and its saved retention rows.
    pub(crate) fn erase_camera_entries(&mut self, id: &Id, stream_name: &str) -> Result<()> {
        for kind in [
            ResourceKind::Catalog,
            ResourceKind::Health,
            ResourceKind::Footage,
            ResourceKind::CameraAnalysis,
        ] {
            if let Some(item) = self.raw_item(kind, id)? {
                self.erase(kind.name(), id, next_version(item.version)?)?;
            }
        }
        for kind in ["zone", "mask", "track", "incident"] {
            let owned: Vec<(String, i64)> = {
                let mut q = self.tx.prepare(
                    "SELECT id,version FROM control_items WHERE kind=? AND value IS NOT NULL \
                     AND json_extract(value,'$.camera_id')=? ORDER BY id",
                )?;
                q.query_map(params![kind, id.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?
            };
            for (item, version) in owned {
                let version = u64::try_from(version)
                    .ok()
                    .and_then(|v| v.checked_add(1))
                    .ok_or(Error::Unavailable)?;
                self.erase(kind, &item.try_into()?, version)?;
            }
        }
        self.tx.execute(
            "DELETE FROM control_retention WHERE stream IN (?1 || '/main', ?1 || '/sub')",
            [stream_name],
        )?;
        Ok(())
    }

    /// A rule naming the camera with others loses it; a rule naming only it keeps its ID and is turned off, since an
    /// empty list means every camera.
    fn change_rules(&self, id: &Id) -> Result<()> {
        for (rule_id, version, mut rule) in self.rules_naming(id)? {
            if rule.cameras.len() > 1 {
                rule.cameras.retain(|c| c != id);
            } else {
                rule.enabled = false;
            }
            let version = version.checked_add(1).ok_or(Error::Unavailable)?;
            self.save(
                ResourceKind::NotificationRule.name(),
                &rule_id,
                version,
                serde_json::to_value(&rule)?,
            )?;
        }
        Ok(())
    }

    /// Every delivery of the camera's events, queued or finished, found by the camera its stored event carries.
    fn delete_deliveries(&self, id: &Id) -> Result<()> {
        self.tx.execute(
            "DELETE FROM control_deliveries WHERE json_extract(notification,'$.event.camera_id')=?",
            [id.as_str()],
        )?;
        self.tx.execute(
            "DELETE FROM control_delivery_holds WHERE seq NOT IN (SELECT seq FROM control_deliveries)",
            [],
        )?;
        Ok(())
    }

    /// Writes the `removal` mirror entry (admin only), the next version of any earlier one.
    pub(crate) fn save_removal(&self, id: &Id, removal: &Removal) -> Result<()> {
        let current: Option<i64> = self
            .tx
            .query_row(
                "SELECT version FROM control_items WHERE kind='removal' AND id=?",
                [id.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        let version = match current {
            Some(v) => u64::try_from(v)
                .ok()
                .and_then(|v| v.checked_add(1))
                .ok_or(Error::Unavailable)?,
            None => 1,
        };
        self.save("removal", id, version, serde_json::to_value(removal)?)?;
        Ok(())
    }

    /// The removals not yet complete, oldest first.
    pub fn pending_removals(&self) -> Result<Vec<PendingRemoval>> {
        self.admin()?;
        let mut q = self.tx.prepare(
            "SELECT camera,stream_name,removed_us FROM control_removals WHERE completed_us IS NULL \
             ORDER BY removed_us,camera",
        )?;
        let rows = q.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        rows.map(|row| {
            let (camera, stream_name, removed_us) = row?;
            Ok(PendingRemoval {
                camera: camera.try_into()?,
                stream_name,
                removed_us,
            })
        })
        .collect()
    }

    /// The removed camera's name, as its `removal` entry gives it; its ID once that entry has gone.
    pub fn removal_name(&self, camera: &Id) -> Result<String> {
        self.admin()?;
        let name: Option<Option<String>> = self
            .tx
            .query_row(
                "SELECT json_extract(value,'$.name') FROM control_items WHERE kind='removal' AND id=?",
                [camera.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(name.flatten().unwrap_or_else(|| camera.as_str().to_owned()))
    }

    /// Every removed archive name, complete or not: they stay removing for good.
    pub fn removing_streams(&self) -> Result<Vec<String>> {
        let mut q = self
            .tx
            .prepare("SELECT stream_name FROM control_removals ORDER BY stream_name")?;
        let rows = q.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The removal's progress as the server measured it: the `removal` entry's next version.
    pub fn update_removal(&self, id: &Id, footage: RemovalFootage, pictures: &str) -> Result<()> {
        self.admin()?;
        let Some(text) = self
            .tx
            .query_row(
                "SELECT value FROM control_items WHERE kind='removal' AND id=? AND value IS NOT NULL",
                [id.as_str()],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            return Ok(());
        };
        let mut removal: Removal = serde_json::from_str(&text)?;
        let before = serde_json::to_value(&removal)?;
        removal.footage = footage;
        removal.pictures = pictures.to_owned();
        if serde_json::to_value(&removal)? != before {
            self.save_removal(id, &removal)?;
        }
        Ok(())
    }

    /// The removal is complete: `completed_us` is set and the `removal` entry is erased.
    pub fn complete_removal(&mut self, id: &Id) -> Result<()> {
        self.admin()?;
        self.tx.execute(
            "UPDATE control_removals SET completed_us=? WHERE camera=? AND completed_us IS NULL",
            params![now_us()?, id.as_str()],
        )?;
        let current: Option<(i64, Option<String>)> = self
            .tx
            .query_row(
                "SELECT version,value FROM control_items WHERE kind='removal' AND id=?",
                [id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((version, Some(_))) = current {
            let version = u64::try_from(version)
                .ok()
                .and_then(|v| v.checked_add(1))
                .ok_or(Error::Unavailable)?;
            self.erase("removal", id, version)?;
        }
        Ok(())
    }
}

/// Whether `camera` is a removed camera (a tombstone), checked in the transaction that would publish or queue
/// something of it.
pub(crate) fn tombstone(tx: &rusqlite::Transaction<'_>, camera: &str) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM control_items WHERE kind='camera' AND id=? AND value IS NULL)",
        [camera],
        |r| r.get(0),
    )?)
}

/// Whether every camera of a rule is removed: such a rule cannot be turned on.
pub(crate) fn only_removed_cameras(tx: &rusqlite::Transaction<'_>, cameras: &[Id]) -> Result<bool> {
    if cameras.is_empty() {
        return Ok(false);
    }
    for camera in cameras {
        if !tombstone(tx, camera.as_str())? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn next_version(current: sw_api::Version) -> Result<u64> {
    u64::from(current)
        .checked_add(1)
        .filter(|v| *v <= sw_api::MAX_EXACT as u64)
        .ok_or(Error::Unavailable)
}
