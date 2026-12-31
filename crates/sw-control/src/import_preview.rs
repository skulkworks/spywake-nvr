//! The import preview: what a settings file would change, from the import's own plan, with nothing written and no
//! drive opened.
use super::resources::ImportPlan;
use super::*;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use sw_api::{
    ImportBlocker, ImportBlockerCode, ImportChangeKind, ImportChanges, ImportItemChange,
    ImportItemKind, ImportPart, ImportPassword, ImportPreview, ImportSection, ImportWarning,
    ImportWarningCode, Section,
};

/// What the storage-removal guard on PUT /configuration finds, from a read-only look at the open archives, for a
/// footage location a file drops. The archives are the API's, so the API looks.
pub enum Dropping {
    /// Nothing stops the location going.
    Free,
    /// It still holds footage of a camera being removed: PUT refuses the file with this error, 409
    /// `removal_in_progress`.
    Holds(Error),
    /// The look can't settle it (the location is being checked, or its figures are only a lower bound): PUT checks
    /// again when the file is imported.
    Unsettled,
}

impl Authorized<'_> {
    /// POST /config/import-preview: check `text` against the configuration at `condition` (the ETag the person is
    /// looking at) as PUT /configuration would, and answer what it would change. It writes no configuration and opens
    /// no drive: what a location's drive holds is checked by the import itself. A stale ETag gives 412, and a file
    /// whose first refusal is a 400 or 422 gives the same error the import does; 409s are listed as blockers instead,
    /// the first being the import's answer. `dropping` looks at each footage location the file drops, as the
    /// storage-removal guard does. The same key and `If-Match` replay the first answer; the same key with another file
    /// or another `If-Match` is `idempotency_mismatch`. `retention` is the retention estimate of the change the file
    /// makes, from [`Authorized::import_retention_scope`] at the same version, and goes into the answer as it is.
    pub fn import_preview(
        &mut self,
        condition: Condition,
        text: &str,
        receipt: Receipt<'_>,
        mut dropping: impl FnMut(&Authorized<'_>, &Id) -> Result<Dropping>,
        retention: Option<sw_api::RetentionEstimate>,
    ) -> Result<ImportPreview> {
        self.admin()?;
        // If-Match is required here: a preview is always of one configuration version, and the receipt is bound to it.
        let asked = match condition {
            Condition::Match(v) => format!("\"{v}\""),
            Condition::Weak => "W/".into(),
            Condition::Create => return Err(Error::Rule("precondition_required")),
        };
        let target = format!("{} If-Match: {asked}", receipt.target);
        let receipt = Receipt {
            target: &target,
            ..receipt
        };
        if let Some(done) = self.replayed(&receipt)? {
            return Ok(done);
        }
        let current = self.config_version()?;
        if !matches!(condition, Condition::Match(v) if v == current) {
            return Err(Error::Stale(Some(current)));
        }
        let mut plan = self.plan_import(text, true)?;
        // Last, as on PUT: the storage-removal guard on each footage location the file drops.
        let mut unsettled = Vec::new();
        let footage = |backup: &sw_api::PutBackup| -> BTreeSet<Id> {
            backup
                .storage
                .iter()
                .filter(|(_, s)| matches!(s.purpose, sw_api::StoragePurpose::Footage))
                .map(|(id, _)| id.clone())
                .collect()
        };
        for id in footage(&plan.before).difference(&footage(&plan.next)) {
            let name = plan.before.storage[id].name.clone();
            match dropping(self, id)? {
                Dropping::Free => {}
                Dropping::Holds(error) => plan.blockers.push(super::resources::Blocker {
                    code: "removal_in_progress",
                    kind: ResourceKind::Storage,
                    id: id.clone(),
                    name,
                    message: match error {
                        Error::Detail { message, .. } => message,
                        _ => "This location still holds footage of a camera being removed.".into(),
                    },
                }),
                Dropping::Unsettled => unsettled.push(id.clone()),
            }
        }
        let mut warnings = warnings(&plan);
        warnings.extend(unsettled.into_iter().map(|id| ImportWarning {
            code: ImportWarningCode::CheckedWhenImported,
            field: format!("storage.{}", id.as_str()),
            message: "A camera is being removed and this location is being checked, so whether it still holds that \
                      camera's footage is settled when the file is imported, which refuses it if it does."
                .into(),
        }));
        let preview = ImportPreview {
            configuration_version: current.try_into()?,
            schema_version: plan.schema,
            blockers: blockers(&plan),
            warnings,
            changes: self.changes(&plan)?,
            passwords: self.passwords(&plan)?,
            retention,
        };
        self.remember(&receipt, &preview)?;
        Ok(preview)
    }

    fn changes(&self, plan: &ImportPlan) -> Result<ImportChanges> {
        let (before, next) = (&plan.before, &plan.next);
        let blocked = blocked(plan);
        let zones = items(&before.zones, &next.zones, &blocked, "zone", zone_parts)?;
        let masks = items(&before.masks, &next.masks, &blocked, "mask", mask_parts)?;
        let mut zones = with_cameras(zones, &before.zones, &next.zones, |z| &z.camera_id);
        let mut masks = with_cameras(masks, &before.masks, &next.masks, |m| &m.camera_id);
        let touched = |list: &[ImportItemChange], camera: &Id| {
            list.iter().any(|c| c.camera_id.as_ref() == Some(camera))
        };
        let analysed: BTreeSet<&Id> = plan.camera_analysis.iter().map(|(_, id, _)| id).collect();
        let states: BTreeMap<&Id, sw_api::CameraState> = plan
            .changed
            .iter()
            .filter(|(kind, ..)| *kind == ResourceKind::Camera)
            .map(|(_, _, id, value)| (id, super::states::stored_state(value)))
            .collect();
        let mut cameras = items(
            &before.cameras,
            &next.cameras,
            &blocked,
            "camera",
            |old, new| {
                let mut parts = vec![];
                part(&mut parts, ImportPart::Name, &old.name, &new.name)?;
                part(
                    &mut parts,
                    ImportPart::TextOverlays,
                    &(&old.text_overlays_follow_defaults, &old.text_overlays),
                    &(&new.text_overlays_follow_defaults, &new.text_overlays),
                )?;
                part(
                    &mut parts,
                    ImportPart::Connection,
                    (&old.endpoints, &old.management),
                    (&new.endpoints, &new.management),
                )?;
                part(
                    &mut parts,
                    ImportPart::Login,
                    &old.credential_id,
                    &new.credential_id,
                )?;
                part(
                    &mut parts,
                    ImportPart::Preset,
                    &old.template_id,
                    &new.template_id,
                )?;
                settings_parts(&mut parts, &old.settings, &new.settings)?;
                Ok(parts)
            },
        )?;
        // A camera's state, detection, zones and masks are not in its entry: a camera whose only change is one of them
        // is listed too.
        let extra = |id: &Id| {
            let mut parts = vec![];
            if states
                .get(id)
                .is_some_and(|state| plan.states_before.get(id) != Some(state))
            {
                parts.push(ImportPart::State);
            }
            if analysed.contains(id) {
                parts.push(ImportPart::Detection);
            }
            if touched(&zones, id) {
                parts.push(ImportPart::Zones);
            }
            if touched(&masks, id) {
                parts.push(ImportPart::Masks);
            }
            parts
        };
        for (id, camera) in &next.cameras {
            if !before.cameras.contains_key(id) || blocked.contains(&("camera", id)) {
                continue;
            }
            let parts = extra(id);
            match cameras.iter_mut().find(|c| &c.id == id) {
                Some(change) => {
                    change.parts.extend(parts);
                    change.parts.sort();
                }
                None if !parts.is_empty() => cameras.push(ImportItemChange {
                    id: id.clone(),
                    name: camera.name.clone(),
                    change: ImportChangeKind::Changed,
                    parts,
                    camera_id: None,
                }),
                None => {}
            }
        }
        cameras.sort_by(|a, b| a.id.cmp(&b.id));
        zones.sort_by(|a, b| a.id.cmp(&b.id));
        masks.sort_by(|a, b| a.id.cmp(&b.id));
        let presets = items(
            &before.templates,
            &next.templates,
            &blocked,
            "template",
            |old, new| {
                let mut parts = vec![];
                part(&mut parts, ImportPart::Name, &old.name, &new.name)?;
                settings_parts(&mut parts, &old.settings, &new.settings)?;
                Ok(parts)
            },
        )?;
        let locations = items(
            &before.storage,
            &next.storage,
            &blocked,
            "storage",
            |old, new| {
                let mut parts = vec![];
                part(&mut parts, ImportPart::Name, &old.name, &new.name)?;
                part(
                    &mut parts,
                    ImportPart::Directory,
                    &old.directory,
                    &new.directory,
                )?;
                part(&mut parts, ImportPart::Purpose, &old.purpose, &new.purpose)?;
                part(
                    &mut parts,
                    ImportPart::Reserve,
                    &old.reserve_bytes,
                    &new.reserve_bytes,
                )?;
                Ok(parts)
            },
        )?;
        let logins = items(
            &before.credentials,
            &next.credentials,
            &blocked,
            "credential",
            |old, new| {
                let mut parts = vec![];
                part(&mut parts, ImportPart::Name, &old.name, &new.name)?;
                part(
                    &mut parts,
                    ImportPart::Username,
                    &old.username,
                    &new.username,
                )?;
                Ok(parts)
            },
        )?;
        let mut defaults = vec![];
        settings_parts(&mut defaults, &before.defaults, &next.defaults)?;
        let mut kept = vec![];
        let mut detection = vec![];
        match (&before.analysis, &next.analysis) {
            (_, None) => kept.push(ImportSection::Detection),
            (Some(old), Some(new)) => {
                part(
                    &mut detection,
                    ImportPart::Model,
                    &old.detector.model,
                    &new.detector.model,
                )?;
                part(
                    &mut detection,
                    ImportPart::Compute,
                    &old.detector.compute,
                    &new.detector.compute,
                )?;
                part(
                    &mut detection,
                    ImportPart::Defaults,
                    &old.defaults,
                    &new.defaults,
                )?;
                part(
                    &mut detection,
                    ImportPart::StillsSpace,
                    &(&old.preview_max_bytes, &old.timed_stills_max_bytes),
                    &(&new.preview_max_bytes, &new.timed_stills_max_bytes),
                )?;
                part(&mut detection, ImportPart::Search, &old.search, &new.search)?;
            }
            (None, Some(_)) => {
                detection = vec![
                    ImportPart::Model,
                    ImportPart::Compute,
                    ImportPart::Defaults,
                    ImportPart::StillsSpace,
                    ImportPart::Search,
                ]
            }
        }
        if !plan.has_viewing {
            kept.push(ImportSection::Viewing);
        }
        let camera_order = match &plan.order {
            None => {
                kept.push(ImportSection::CameraOrder);
                false
            }
            Some(asked) => {
                // The order a file without one would leave (new cameras appended as they are created, in ID order)
                // against the order this file makes.
                let now = self.full_order()?;
                let live: BTreeSet<Id> = next.cameras.keys().cloned().collect();
                let appended = super::viewing::canonical(&now, &[], &live);
                super::viewing::canonical(asked, &appended, &live) != appended
            }
        };
        kept.extend([ImportSection::Notifications, ImportSection::People]);
        Ok(ImportChanges {
            cameras,
            presets,
            defaults,
            detection,
            viewing: plan.viewing.is_some(),
            camera_order,
            locations,
            logins,
            zones,
            masks,
            backup: plan.copies.changes(),
            kept,
        })
    }

    /// Every login in the file with no saved password on this server: new to it, or never given one here.
    fn passwords(&self, plan: &ImportPlan) -> Result<Vec<ImportPassword>> {
        let saved: BTreeMap<Id, bool> = self
            .saved_credentials()?
            .into_iter()
            .map(|c| (c.id, c.reference.is_some()))
            .collect();
        let blocked = blocked(plan);
        Ok(plan
            .next
            .credentials
            .iter()
            .filter(|(id, _)| {
                !blocked.contains(&("credential", *id)) && saved.get(*id) != Some(&true)
            })
            .map(|(id, login)| ImportPassword {
                credential_id: id.clone(),
                name: login.name.clone(),
                username: login.username.clone(),
                new: !plan.before.credentials.contains_key(id),
                camera_ids: plan
                    .next
                    .cameras
                    .iter()
                    .filter(|(_, c)| c.credential_id.as_ref() == Some(id))
                    .map(|(camera, _)| camera.clone())
                    .collect(),
            })
            .collect())
    }
}

/// Every item with a blocker, by kind and ID: what the preview leaves out of its changes and passwords.
fn blocked(plan: &ImportPlan) -> BTreeSet<(&'static str, &Id)> {
    plan.blockers
        .iter()
        .chain(&plan.invalid)
        .map(|b| (b.kind.name(), &b.id))
        .collect()
}

/// The blockers in the import's order: its 409s, then the 422s it would meet after them.
fn blockers(plan: &ImportPlan) -> Vec<ImportBlocker> {
    plan.blockers
        .iter()
        .chain(&plan.invalid)
        .map(|b| ImportBlocker {
            code: match b.code {
                "use_remove_action" => ImportBlockerCode::UseRemoveAction,
                "images_offline" => ImportBlockerCode::ImagesOffline,
                "conflict" => ImportBlockerCode::Conflict,
                "archive_unmapped" => ImportBlockerCode::ArchiveUnmapped,
                "removal_in_progress" => ImportBlockerCode::RemovalInProgress,
                "retired_id" => ImportBlockerCode::RetiredId,
                _ => ImportBlockerCode::InvalidValue,
            },
            kind: match b.kind {
                ResourceKind::Template => ImportItemKind::Preset,
                ResourceKind::Storage => ImportItemKind::Location,
                ResourceKind::Credential => ImportItemKind::Login,
                ResourceKind::Zone => ImportItemKind::Zone,
                ResourceKind::Mask => ImportItemKind::Mask,
                _ => ImportItemKind::Camera,
            },
            id: b.id.clone(),
            name: b.name.clone(),
            message: b.message.clone(),
        })
        .collect()
}

fn warnings(plan: &ImportPlan) -> Vec<ImportWarning> {
    let mut warnings: Vec<ImportWarning> = Vec::new();
    // Every registration the import attempts: each location it writes, new or with any member changed.
    let blocked = blocked(plan);
    for (kind, _, id, _) in &plan.changed {
        if *kind == ResourceKind::Storage && !blocked.contains(&("storage", id)) {
            warnings.push(ImportWarning {
                code: ImportWarningCode::CheckedWhenImported,
                field: format!("storage.{}.directory", id.as_str()),
                message: "This location's directory is checked when the file is imported: it must be there and \
                          answer, and be empty or already this location's."
                    .into(),
            });
        }
    }
    warnings
}

/// Add `part` when the two differ.
fn part<T: Serialize>(parts: &mut Vec<ImportPart>, part: ImportPart, old: T, new: T) -> Result<()> {
    if serde_json::to_value(old)? != serde_json::to_value(new)? {
        parts.push(part);
    }
    Ok(())
}

/// The recording, retention and video sections that differ between two layers, in either stream.
fn settings_parts(
    parts: &mut Vec<ImportPart>,
    old: &sw_api::PutProfiles<Vec<sw_api::Setting>>,
    new: &sw_api::PutProfiles<Vec<sw_api::Setting>>,
) -> Result<()> {
    let layer = |settings: &[sw_api::Setting], keys: &[&str]| -> Result<BTreeMap<String, Value>> {
        let mut found = BTreeMap::new();
        for setting in settings {
            let value = serde_json::to_value(setting)?;
            let key = value["key"].as_str().unwrap_or_default().to_owned();
            if keys.contains(&key.as_str()) {
                found.insert(key, value["value"].clone());
            }
        }
        Ok(found)
    };
    for (section, name) in [
        (Section::Recording, ImportPart::Recording),
        (Section::Retention, ImportPart::Retention),
        (Section::Video, ImportPart::Video),
    ] {
        let keys = super::copy::keys(&section);
        if layer(&old.main, keys)? != layer(&new.main, keys)?
            || layer(&old.sub, keys)? != layer(&new.sub, keys)?
        {
            parts.push(name);
        }
    }
    Ok(())
}

fn zone_parts(old: &sw_api::PutZone, new: &sw_api::PutZone) -> Result<Vec<ImportPart>> {
    let mut parts = vec![];
    part(&mut parts, ImportPart::Name, &old.name, &new.name)?;
    part(&mut parts, ImportPart::Polygon, &old.polygon, &new.polygon)?;
    part(&mut parts, ImportPart::Classes, &old.classes, &new.classes)?;
    part(
        &mut parts,
        ImportPart::LeftObjects,
        &old.left_objects,
        &new.left_objects,
    )?;
    Ok(parts)
}

fn mask_parts(old: &sw_api::PutMask, new: &sw_api::PutMask) -> Result<Vec<ImportPart>> {
    let mut parts = vec![];
    part(&mut parts, ImportPart::Name, &old.name, &new.name)?;
    part(&mut parts, ImportPart::Polygon, &old.polygon, &new.polygon)?;
    part(
        &mut parts,
        ImportPart::AppliesTo,
        &old.applies_to,
        &new.applies_to,
    )?;
    Ok(parts)
}

/// Something with a name, as every item of a settings file has.
trait Named {
    fn name(&self) -> &str;
}
macro_rules! named {
    ($($t:ty),*) => {$(impl Named for $t { fn name(&self) -> &str { &self.name } })*};
}
named!(
    sw_api::PutCamera,
    sw_api::PutTemplate,
    sw_api::PutStorage,
    sw_api::BackupCredential,
    sw_api::PutZone,
    sw_api::PutMask
);

/// The items added, changed (with what changed) and removed between two collections, leaving out those with a blocker.
fn items<T: Named>(
    before: &BTreeMap<Id, T>,
    next: &BTreeMap<Id, T>,
    blocked: &BTreeSet<(&'static str, &Id)>,
    kind: &'static str,
    parts: impl Fn(&T, &T) -> Result<Vec<ImportPart>>,
) -> Result<Vec<ImportItemChange>> {
    let mut changes = vec![];
    for (id, new) in next {
        if blocked.contains(&(kind, id)) {
            continue;
        }
        let (change, parts) = match before.get(id) {
            None => (ImportChangeKind::Added, vec![]),
            Some(old) => {
                let parts = parts(old, new)?;
                if parts.is_empty() {
                    continue;
                }
                (ImportChangeKind::Changed, parts)
            }
        };
        changes.push(ImportItemChange {
            id: id.clone(),
            name: new.name().to_owned(),
            change,
            parts,
            camera_id: None,
        });
    }
    for (id, old) in before {
        if !next.contains_key(id) && !blocked.contains(&(kind, id)) {
            changes.push(ImportItemChange {
                id: id.clone(),
                name: old.name().to_owned(),
                change: ImportChangeKind::Removed,
                parts: vec![],
                camera_id: None,
            });
        }
    }
    Ok(changes)
}

/// Give each zone or mask change its camera.
fn with_cameras<T>(
    mut changes: Vec<ImportItemChange>,
    before: &BTreeMap<Id, T>,
    next: &BTreeMap<Id, T>,
    camera: impl Fn(&T) -> &Id,
) -> Vec<ImportItemChange> {
    for change in &mut changes {
        change.camera_id = next
            .get(&change.id)
            .or_else(|| before.get(&change.id))
            .map(|item| camera(item).clone());
    }
    changes
}
