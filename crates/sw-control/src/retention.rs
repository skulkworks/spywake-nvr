//! The retention estimate's side in the configuration: what a proposed change alters of each
//! camera stream's limits on each footage location, resolved as the recording plan resolves them, and the apply that
//! makes the change through the write it stands for once nothing the person decided on has moved.
//!
//! A stream's limits on a location are those the server applies there: the limits saved for every location the stream
//! has recorded to ([`Authorized::remember_retention`]), and its effective limits at the location it records to now. A
//! change is resolved by the write's own code ([`Authorized::written_backup`], [`Authorized::copied`], or the import's
//! plan), so the estimate and the write never disagree about what the change is.
use super::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use sw_api::{Item, PutBackup, RetentionChange};
use sw_media::StreamKind;

/// A stream's age and byte limits, zero for none (`max_age_us`, `max_bytes`).
pub type StreamLimits = (u64, u64);

/// One stream of a camera on one footage location: its limits as they are and as the change makes them, `(0, 0)`
/// where it has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocatedLimits {
    /// The footage location.
    pub location: Id,
    /// The stream.
    pub kind: StreamKind,
    /// Its limits there now.
    pub current: StreamLimits,
    /// Its limits there after the change.
    pub proposed: StreamLimits,
}

/// A camera whose retention a change alters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopedCamera {
    /// The camera.
    pub camera: Id,
    /// Its archive name, which its footage is stored under.
    pub archive: String,
    /// Its streams' limits on every location where either the current or the changed configuration sets them, by
    /// location and then main before sub.
    pub limits: Vec<LocatedLimits>,
    /// The streams whose limits change on some location, main before sub.
    pub changed: Vec<StreamKind>,
}

/// What a change alters of the cameras' retention: each camera whose streams' limits change on some location, or
/// that has limits on a footage location the change drops, by ID, and the footage locations the change leaves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RetentionScope {
    /// The cameras.
    pub cameras: Vec<ScopedCamera>,
    /// The footage locations of the configuration the change leaves, by ID. Footage on a location the change drops
    /// is no longer the server's: its clean-up and the analysis floor leave it out.
    pub proposed: Vec<Id>,
    /// Those of them the change adds, or moves to another directory: what footage they will hold is not known until
    /// the server opens them.
    pub unsettled: Vec<Id>,
    /// The footage locations the change drops, adds or moves to another directory, by ID.
    pub relocated: Vec<Id>,
}

/// The footage locations of `backup`, by ID, with their directories.
fn footage(backup: &PutBackup) -> BTreeMap<&Id, &str> {
    backup
        .storage
        .iter()
        .filter(|(_, s)| matches!(s.purpose, sw_api::StoragePurpose::Footage))
        .map(|(id, s)| (id, s.directory.as_str()))
        .collect()
}

/// A proposed change as POST /retention-previews read it: what it alters, the items it writes with the versions the
/// person decided on, and the values it writes, all of which its apply checks again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetentionPlan {
    /// What it alters.
    pub scope: RetentionScope,
    /// The items it writes (for a copy, the source too), by kind and ID, with their versions, 0 for defaults never
    /// written.
    pub written: Vec<(&'static str, Id, u64)>,
    /// Each item it writes, by kind and ID, with the value the write leaves it with, resolved: for a copy each
    /// target's settings with the source's values, as they resolve now, in every section copied.
    pub values: Vec<(&'static str, Id, Value)>,
}

impl RetentionPlan {
    /// What the change decides, which its apply checks again: the items it writes with their versions and the values
    /// it writes, each changed stream's limits on the locations where they change, and the footage locations it
    /// drops, adds or moves. The rest of the scope (every location's limits, the full list of locations) is for
    /// working out the floors: a footage location registered meanwhile that the change doesn't touch leaves this as
    /// it was.
    fn decided(&self) -> impl PartialEq + '_ {
        let changes: Vec<_> = self
            .scope
            .cameras
            .iter()
            .map(|c| {
                let altered: Vec<&LocatedLimits> = c
                    .limits
                    .iter()
                    .filter(|l| l.current != l.proposed && c.changed.contains(&l.kind))
                    .collect();
                (&c.camera, &c.changed, altered)
            })
            .collect();
        (&self.written, &self.values, changes, &self.scope.relocated)
    }
}

/// The write's condition for a version the change was made against, 0 for an item never written.
fn condition(version: u64) -> Condition {
    match version {
        0 => Condition::Create,
        v => Condition::Match(v),
    }
}

/// The configuration before and after a change, the items it names with their versions, and the items it writes.
struct Resolved {
    before: PutBackup,
    next: PutBackup,
    written: Vec<(&'static str, Id, u64)>,
    writes: Vec<(&'static str, Id)>,
}

/// The value of the item `kind` `id` in `backup`, as the backup holds it.
fn value_in(backup: &PutBackup, kind: &'static str, id: &Id) -> Result<Value> {
    let value = if kind == ResourceKind::Defaults.name() {
        serde_json::to_value(&backup.defaults)
    } else if kind == ResourceKind::Template.name() {
        serde_json::to_value(backup.templates.get(id).ok_or(Error::Unavailable)?)
    } else {
        serde_json::to_value(backup.cameras.get(id).ok_or(Error::Unavailable)?)
    };
    Ok(value?)
}

impl Authorized<'_> {
    /// Each stream's limits on each footage location of `backup`, keyed by location and archive stream
    /// (`name/main`), as the server applies them with `backup` in force: the saved limits, and over them each stream's
    /// effective ones at its location in `backup`. A camera without an archive mapping yet has no footage and is left
    /// out, and so is a location `backup` doesn't have.
    fn applied_limits(&self, backup: &PutBackup) -> Result<BTreeMap<(Id, String), StreamLimits>> {
        let locations = footage(backup);
        let mut limits = BTreeMap::new();
        for saved in self.saved_retention()? {
            limits.insert((saved.location, saved.stream.to_string()), saved.limits);
        }
        for effective in self.effective_retention(backup, true)? {
            limits.insert(
                (effective.location, effective.stream.to_string()),
                effective.limits,
            );
        }
        limits.retain(|(location, _), _| locations.contains_key(location));
        Ok(limits)
    }

    /// What changing the configuration from `before` to `next` alters of the cameras' retention. A camera is in scope
    /// when a stream's limits change on a location both have or `next` adds, or when it has limits on a location
    /// `next` drops, adds or moves to another directory; only the former are its streams that change.
    pub fn retention_scope(&self, before: &PutBackup, next: &PutBackup) -> Result<RetentionScope> {
        let (now, after) = (self.applied_limits(before)?, self.applied_limits(next)?);
        let (was, will) = (footage(before), footage(next));
        let mut archives = BTreeMap::new();
        for id in before.cameras.keys().chain(next.cameras.keys()) {
            match self.archive_name(id) {
                Ok(name) => {
                    archives.insert(name, id.clone());
                }
                Err(Error::Rule("not_found")) => {}
                Err(e) => return Err(e),
            }
        }
        let stream_of = |stream: &str| -> Option<(String, StreamKind)> {
            let (name, kind) = stream.rsplit_once('/')?;
            let kind = match kind {
                "main" => StreamKind::Main,
                "sub" => StreamKind::Sub,
                _ => return None,
            };
            Some((name.to_owned(), kind))
        };
        let keys: BTreeSet<&(Id, String)> = now.keys().chain(after.keys()).collect();
        // The footage locations the change drops, adds or moves to another directory: a camera with limits on one is
        // in scope whatever its limits.
        let relocated: BTreeSet<&Id> = was
            .keys()
            .chain(will.keys())
            .filter(|id| was.get(*id) != will.get(*id))
            .copied()
            .collect();
        let mut cameras: BTreeMap<Id, ScopedCamera> = BTreeMap::new();
        for key in &keys {
            let differs = now.get(*key) != after.get(*key);
            if !differs && !relocated.contains(&key.0) {
                continue;
            }
            let Some((name, kind)) = stream_of(&key.1) else {
                continue;
            };
            // A stream no configured camera records any more (one removed) keeps its saved limits either way.
            let Some(camera) = archives.get(&name) else {
                continue;
            };
            let entry = cameras
                .entry(camera.clone())
                .or_insert_with(|| ScopedCamera {
                    camera: camera.clone(),
                    archive: name.clone(),
                    limits: vec![],
                    changed: vec![],
                });
            if differs && will.contains_key(&key.0) && !entry.changed.contains(&kind) {
                entry.changed.push(kind);
            }
        }
        for c in cameras.values_mut() {
            c.changed.sort_by_key(|k| matches!(k, StreamKind::Sub));
            for key in &keys {
                match stream_of(&key.1) {
                    Some((name, kind)) if name == c.archive => c.limits.push(LocatedLimits {
                        location: key.0.clone(),
                        kind,
                        current: now.get(*key).copied().unwrap_or((0, 0)),
                        proposed: after.get(*key).copied().unwrap_or((0, 0)),
                    }),
                    _ => {}
                }
            }
            c.limits.sort_by(|a, b| {
                (&a.location, matches!(a.kind, StreamKind::Sub))
                    .cmp(&(&b.location, matches!(b.kind, StreamKind::Sub)))
            });
        }
        Ok(RetentionScope {
            cameras: cameras.into_values().collect(),
            proposed: will.keys().map(|id| (*id).clone()).collect(),
            unsettled: will
                .iter()
                .filter(|(id, directory)| was.get(*id) != Some(*directory))
                .map(|(id, _)| (*id).clone())
                .collect(),
            relocated: relocated.iter().map(|id| (*id).clone()).collect(),
        })
    }

    /// The configuration now and with `change`, checked as its write checks it: a version that moved gives 412
    /// `stale_version`, and anything the write would refuse gives the write's error.
    fn resolve(&self, change: &RetentionChange) -> Result<Resolved> {
        self.admin()?;
        let before = self.backup()?;
        let put = |kind: ResourceKind, id: &Id, version: Option<sw_api::Version>, value: &Value| {
            let version = version.map_or(0, u64::from);
            self.check(kind.name(), id, condition(version))?;
            let (next, ..) = self.written_backup(kind, id, before.clone(), value.clone())?;
            Ok::<_, Error>((
                next,
                vec![(kind.name(), id.clone(), version)],
                vec![(kind.name(), id.clone())],
            ))
        };
        let (next, written, writes) = match change {
            RetentionChange::Defaults { version, value } => {
                put(ResourceKind::Defaults, self.installation, *version, value)?
            }
            RetentionChange::Preset { id, version, value } => {
                put(ResourceKind::Template, id, Some(*version), value)?
            }
            RetentionChange::Camera { id, version, value } => {
                put(ResourceKind::Camera, id, Some(*version), value)?
            }
            RetentionChange::Copy { value } => {
                let (next, _) = self.copied(value)?;
                let written = std::iter::once(&value.source)
                    .chain(&value.targets)
                    .map(|t| ("camera", t.camera_id.clone(), u64::from(t.version)))
                    .collect();
                let writes = value
                    .targets
                    .iter()
                    .map(|t| ("camera", t.camera_id.clone()))
                    .collect();
                (next, written, writes)
            }
        };
        Ok(Resolved {
            before,
            next,
            written,
            writes,
        })
    }

    /// POST /retention-previews: reads `change` against the configuration now, with nothing written, and answers what
    /// it alters of the cameras' retention. A version that moved since the person's edit began gives 412, and a change
    /// its write would refuse gives that write's error.
    pub fn retention_plan(&self, change: &RetentionChange) -> Result<RetentionPlan> {
        let resolved = self.resolve(change)?;
        let values = resolved
            .writes
            .iter()
            .map(|(kind, id)| Ok((*kind, id.clone(), value_in(&resolved.next, kind, id)?)))
            .collect::<Result<_>>()?;
        Ok(RetentionPlan {
            scope: self.retention_scope(&resolved.before, &resolved.next)?,
            written: resolved.written,
            values,
        })
    }

    /// POST /retention-previews/{id}/apply: makes `change`, which `plan` previewed, through the write it stands for
    /// (PUT /defaults, /templates/{id} or /cameras/{id}, or the copy), with the mirror, versions and audit as that
    /// write has them. Refused with 409 `stale_preview` when what the person decided on has moved since: an item the
    /// change writes (for a copy, the source too) has another version, the change now writes other values (a copy's
    /// source following a preset that changed) or alters the retention differently, or something it needs has gone
    /// (a preset it selects deleted, a copy's source removed), which the write would refuse. The same key replays the first outcome, the items written, even once the preview is gone;
    /// otherwise a preview that is gone (`None`: expired, or the server restarted) is 404 `not_found`.
    pub fn retention_apply(
        &mut self,
        preview: Option<(&RetentionChange, &RetentionPlan)>,
        receipt: Receipt<'_>,
    ) -> Result<Vec<Item<Value>>> {
        self.admin()?;
        if let Some(done) = self.replayed(&receipt)? {
            return Ok(done);
        }
        // Refused here, the key's reservation goes with the transaction.
        let (change, plan) = preview.ok_or(Error::Rule("not_found"))?;
        let stale = Error::Rule("stale_preview");
        // The change was accepted when previewed, against the configuration then: a refusal now comes from something
        // it depends on having moved since.
        let fresh = match self.retention_plan(change) {
            Ok(fresh) => fresh,
            Err(
                Error::Stale(_) | Error::Rule(_) | Error::Detail { .. } | Error::Invalid { .. },
            ) => {
                return Err(stale);
            }
            Err(e) => return Err(e),
        };
        if fresh.decided() != plan.decided() {
            return Err(stale);
        }
        let put = |a: &mut Self, kind: ResourceKind, id: &Id, version: u64, value: &Value| {
            a.put_resource(kind, id, condition(version), value.clone())
        };
        let items = match change {
            RetentionChange::Defaults { version, value } => {
                let installation = self.installation.clone();
                let version = version.map_or(0, u64::from);
                vec![put(
                    self,
                    ResourceKind::Defaults,
                    &installation,
                    version,
                    value,
                )?]
            }
            RetentionChange::Preset { id, version, value } => {
                vec![put(
                    self,
                    ResourceKind::Template,
                    id,
                    (*version).into(),
                    value,
                )?]
            }
            RetentionChange::Camera { id, version, value } => {
                vec![put(
                    self,
                    ResourceKind::Camera,
                    id,
                    (*version).into(),
                    value,
                )?]
            }
            RetentionChange::Copy { value } => self.copy_now(value)?,
        };
        self.remember(&receipt, &items)?;
        Ok(items)
    }

    /// The retention scope of importing `text` against the configuration at `condition`, for POST
    /// /config/import-preview, read with the import's own plan and nothing written: `None` when the preview will
    /// refuse the file itself (a stale ETag, or a first refusal that is an error), which it then answers.
    pub fn import_retention_scope(
        &self,
        condition: Condition,
        text: &str,
    ) -> Result<Option<RetentionScope>> {
        self.admin()?;
        if !matches!(condition, Condition::Match(v) if v == self.config_version()?) {
            return Ok(None);
        }
        match self.plan_import(text, true) {
            Ok(plan) => Ok(Some(self.retention_scope(&plan.before, &plan.next)?)),
            Err(_) => Ok(None),
        }
    }
}
