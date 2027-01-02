//! Versioned configuration and its TOML representation.
use super::*;
use rusqlite::OptionalExtension;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use sw_api::{Deleted, EffectivePolicy, Id, Item, Page, PutBackup, PutProfiles, Setting, Version};

/// Configurable resources and their projections.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    /// Camera endpoints and overrides.
    Camera,
    /// Named overrides.
    Template,
    /// Server recording and video defaults.
    Defaults,
    /// Owned footage and index directories.
    Storage,
    /// Credential metadata.
    Credential,
    /// Camera names visible to clients.
    Catalog,
    /// Live measured state.
    Health,
    /// Recorded footage per camera.
    Footage,
    /// Named camera polygon that labels tracks and incidents.
    Zone,
    /// Named camera polygon that excludes pixels from analysis.
    Mask,
    /// Installation analysis settings, installed models and default per-camera settings.
    Analysis,
    /// Sparse per-camera overrides of camera analysis settings.
    CameraAnalysis,
    /// Notification rule. Written through `put_rule` and `delete_rule`.
    NotificationRule,
    /// Notification channel without its settings. Written through `put_channel` and `delete_channel`.
    NotificationChannel,
    /// Which events are copied elsewhere. Written through `put_backup_settings`.
    Backup,
    /// A place copies of events go to. Written through `put_backup_place` and `delete_backup_place`.
    BackupPlace,
}
/// The configuration a write makes, with what a camera write asks for beside it: its state, its own events, its sound and
/// its speaker.
pub(crate) type Written = (
    PutBackup,
    Option<sw_api::CameraState>,
    Option<sw_api::CameraEventsMode>,
    Option<sw_api::SoundMode>,
    Option<sw_api::SpeakerMode>,
);

impl ResourceKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Template => "template",
            Self::Defaults => "defaults",
            Self::Storage => "storage",
            Self::Credential => "credential",
            Self::Catalog => "catalog",
            Self::Health => "health",
            Self::Footage => "footage",
            Self::Zone => "zone",
            Self::Mask => "mask",
            Self::Analysis => "analysis",
            Self::CameraAnalysis => "camera_analysis",
            Self::NotificationRule => "notification_rule",
            Self::NotificationChannel => "notification_channel",
            Self::Backup => super::backup::SETTINGS,
            Self::BackupPlace => super::backup::PLACE,
        }
    }
    fn collection(self) -> Result<&'static str> {
        match self {
            Self::Camera => Ok("cameras"),
            Self::Template => Ok("templates"),
            Self::Storage => Ok("storage"),
            Self::Credential => Ok("credentials"),
            Self::Zone => Ok("zones"),
            Self::Mask => Ok("masks"),
            _ => Err(Error::Rule("invalid_value")),
        }
    }
}
const EDITABLE: [ResourceKind; 6] = [
    ResourceKind::Credential,
    ResourceKind::Storage,
    ResourceKind::Template,
    ResourceKind::Camera,
    ResourceKind::Zone,
    ResourceKind::Mask,
];

/// One reason a file can't be imported as it is: what PUT /configuration refuses it for.
pub(crate) struct Blocker {
    /// The code the import answers: a 409's (`images_offline`, `retired_id`, `use_remove_action`, `conflict`,
    /// `archive_unmapped`, `removal_in_progress`), or a 422's met after one of them (`invalid_value`).
    pub(crate) code: &'static str,
    /// The item's kind; a camera's analysis overrides count as the camera's.
    pub(crate) kind: ResourceKind,
    pub(crate) id: Id,
    /// The name on the server, or in the file.
    pub(crate) name: String,
    /// A fixed sentence: never text taken from the file.
    pub(crate) message: String,
}

/// Everything a configuration import would write, worked out with nothing written and no drive opened
/// ([`Authorized::plan_import`]). The import and its preview both start from it, so they agree on what a file changes.
pub(crate) struct ImportPlan {
    /// The file's `schema_version`.
    pub(crate) schema: u8,
    /// Whether the file has Viewing (schema 2's `[viewing]`), changed or not.
    pub(crate) has_viewing: bool,
    /// The server's configuration now (schema 0's members).
    pub(crate) before: PutBackup,
    /// The file's, cleaned as it would be stored, and with what it leaves out kept from the server. Its Viewing and
    /// order are taken out into `viewing` and `order`.
    pub(crate) next: PutBackup,
    /// Each camera's state now.
    pub(crate) states_before: BTreeMap<Id, sw_api::CameraState>,
    /// Listed only by a plan that collects them: the 409s, in the order the import meets them.
    pub(crate) blockers: Vec<Blocker>,
    /// Listed only by a plan that collects them: the 400s and 422s met after a 409, in the import's order.
    pub(crate) invalid: Vec<Blocker>,
    /// Items to erase, with their next version.
    pub(crate) removed: Vec<(ResourceKind, u64, Id)>,
    /// Items to write, with their next version and value (a camera's with its state).
    pub(crate) changed: Vec<(ResourceKind, u64, Id, Value)>,
    /// Camera analysis overrides to write.
    pub(crate) camera_analysis: Vec<(u64, Id, Value)>,
    /// The installation's analysis settings to write.
    pub(crate) analysis: Option<(u64, Value)>,
    /// The defaults' next version, when they change.
    pub(crate) defaults: Option<u64>,
    /// Viewing to write, when the file has it and it differs.
    pub(crate) viewing: Option<(u64, sw_api::Viewing)>,
    /// The order the file asks for, when it has one.
    pub(crate) order: Option<Vec<Id>>,
    /// Camera-events topic overrides to write, when schema 2 carried `[camera_events]`.
    pub(crate) camera_events_topics: Option<BTreeMap<String, sw_api::CameraEventTopicMapping>>,
    /// What changes of the copies of events, when schema 2 carried them.
    pub(crate) copies: super::backup::ImportedCopies,
}

/// The refusals a plan meets, in the import's order: one list of checks for the import and its preview.
/// Without `collect` (the import) the first is the answer. With it (the preview) a 409 is listed
/// and the plan goes on without the item; a 400 or 422 is answered as the import would answer it, unless a 409 came
/// first: then it is listed too, after the 409s. So the first blocker is always the import's answer.
struct Refusals {
    collect: bool,
    conflicts: Vec<Blocker>,
    invalid: Vec<Blocker>,
}

impl Refusals {
    /// A 409.
    fn conflict(&mut self, blocker: Blocker, error: impl FnOnce() -> Error) -> Result<()> {
        if !self.collect {
            return Err(error());
        }
        listed(&mut self.conflicts, blocker);
        Ok(())
    }

    /// A 400 or 422, `error`; the blocker takes its code. An error without a code (the database's) is always answered.
    fn invalid(&mut self, blocker: Blocker, error: Error) -> Result<()> {
        let Some(code) = error.code() else {
            return Err(error);
        };
        if !self.collect || self.conflicts.is_empty() {
            return Err(error);
        }
        listed(&mut self.invalid, Blocker { code, ..blocker });
        Ok(())
    }
}

/// Add a blocker once: an item met again (a camera's retired ID for its state and its analysis) is listed once.
fn listed(list: &mut Vec<Blocker>, blocker: Blocker) {
    if !list
        .iter()
        .any(|b| b.code == blocker.code && b.kind == blocker.kind && b.id == blocker.id)
    {
        list.push(blocker);
    }
}

/// A camera entry's optional references, with the table of what they name: each is kept from the server's camera
/// when the file leaves it out, provided the file still has the preset or login it names.
const CAMERA_REFERENCES: [(&str, &str); 2] = [
    ("template_id", "templates"),
    ("credential_id", "credentials"),
];

/// The tables of items: one a file leaves out keeps the server's items.
const COLLECTIONS: [&str; 6] = [
    "cameras",
    "templates",
    "storage",
    "credentials",
    "zones",
    "masks",
];

/// Omission keeps, filled in from the server's own configuration before
/// deserialization would fill a default, so an explicit value in the file always wins:
///
/// - A table of items the file leaves out (`[zones]`, `[masks]` and the others) keeps the server's items. A table it
///   has is the whole list: an item missing from it is removed (a camera never: that is a blocker), and an empty one
///   removes every item.
/// - An optional member an item leaves out keeps the server's value: a camera's `template_id`, `credential_id`,
///   `management`, `endpoints.main` and `endpoints.sub`, and a zone's `classes`. Presets, locations, logins and masks
///   have none. A camera's `template_id` or `credential_id` is kept only while the file still has the preset or login
///   it names: a file that drops a login leaves its cameras without one (TOML has no null, so this is how a file
///   takes a login off a camera, as the local import with `--replace` does).
/// - A camera's analysis overrides are one of its members: an entry `[camera_analysis]` leaves out keeps the server's.
///   An entry the file has is the camera's whole override set, and an empty one clears them; only the stills
///   cadence in it is kept when left out (below).
/// - The stills fields are optional members too, kept when left out: see [`super::stills::keep_omitted`]; so is
///   `record_classes`: see [`super::record_classes::keep_omitted`], and the defaults' `min_confidence` and
///   `strong_confidence`: see [`super::confidence::keep_omitted`], and their `detail_tiles` and `detected_by`: see
///   [`super::detail_tiles::keep_omitted`].
///
/// Viewing, the order and `[analysis]` are optional and kept when absent, and a camera's state follows
/// `state_for_enabled`, so they need nothing here. Required members stay required.
fn keep_omitted(mut table: toml::Table, before: &PutBackup) -> Result<toml::Table> {
    let server = super::record_classes::backup_toml(before)?;
    // Asked of the file as it was sent: the entries it leaves out are filled in below.
    let before_detail_tiles = super::detail_tiles::predates(&table);
    for name in COLLECTIONS {
        if !table.contains_key(name) {
            let kept = server
                .get(name)
                .cloned()
                .unwrap_or_else(|| toml::Value::Table(toml::Table::new()));
            table.insert(name.into(), kept);
        }
    }
    let item = |collection: &str, id: &str| {
        server
            .get(collection)
            .and_then(|items| items.get(id))
            .and_then(toml::Value::as_table)
    };
    // What the file names: the presets and logins it has, once tables it leaves out are kept.
    let files: BTreeMap<&str, toml::Table> = ["templates", "credentials"]
        .into_iter()
        .map(|name| {
            let items = table
                .get(name)
                .and_then(toml::Value::as_table)
                .cloned()
                .unwrap_or_default();
            (name, items)
        })
        .collect();
    if let Some(cameras) = table.get_mut("cameras").and_then(toml::Value::as_table_mut) {
        for (id, entry) in cameras.iter_mut() {
            let (Some(entry), Some(old)) = (entry.as_table_mut(), item("cameras", id)) else {
                continue;
            };
            fill(entry, old, &["management"]);
            for (member, named) in CAMERA_REFERENCES {
                let still_there = old
                    .get(member)
                    .and_then(toml::Value::as_str)
                    .is_some_and(|id| files.get(named).is_some_and(|items| items.contains_key(id)));
                if still_there {
                    fill(entry, old, &[member]);
                }
            }
            if let (Some(endpoints), Some(old)) = (
                entry
                    .get_mut("endpoints")
                    .and_then(toml::Value::as_table_mut),
                old.get("endpoints").and_then(toml::Value::as_table),
            ) {
                fill(endpoints, old, &["main", "sub"]);
            }
        }
    }
    if let Some(zones) = table.get_mut("zones").and_then(toml::Value::as_table_mut) {
        for (id, zone) in zones.iter_mut() {
            if let (Some(zone), Some(old)) = (zone.as_table_mut(), item("zones", id)) {
                fill(zone, old, &["classes", "left_objects"]);
            }
        }
    }
    if let Some(old) = server
        .get("camera_analysis")
        .and_then(toml::Value::as_table)
        .filter(|old| !old.is_empty())
    {
        let entries = table
            .entry("camera_analysis")
            .or_insert(toml::Value::Table(toml::Table::new()));
        if let Some(entries) = entries.as_table_mut() {
            for (id, overrides) in old {
                if !entries.contains_key(id) {
                    entries.insert(id.clone(), overrides.clone());
                }
            }
        }
    }
    super::stills::keep_omitted(&mut table, before);
    super::search::keep_omitted(&mut table, before);
    super::record_classes::keep_omitted(&mut table, &server);
    super::confidence::keep_omitted(&mut table, before);
    super::detail_tiles::keep_omitted(&mut table, before, &before_detail_tiles);
    Ok(table)
}

/// Give `entry` each of `members` it leaves out that `old` has.
fn fill(entry: &mut toml::Table, old: &toml::Table, members: &[&str]) {
    for member in members {
        if !entry.contains_key(*member)
            && let Some(value) = old.get(*member)
        {
            entry.insert((*member).into(), value.clone());
        }
    }
}

/// Fills in as false the switches a zone or notification rule stored before them lacks, so reads always carry them.
pub(crate) fn fill_switches(kind: &str, value: &mut Value) {
    let switches: &[&str] = match kind {
        "zone" => &["left_objects"],
        "notification_rule" => &["left_objects", "send_end"],
        _ => return,
    };
    if let Some(obj) = value.as_object_mut() {
        for switch in switches {
            obj.entry(*switch).or_insert(Value::Bool(false));
        }
    }
}

/// Leaves `left_objects` out of every zone in a schema 0 or 1 export, which never had it.
pub(crate) fn strip_zone_left_objects(table: &mut toml::Table) {
    if let Some(zones) = table.get_mut("zones").and_then(toml::Value::as_table_mut) {
        for (_, entry) in zones.iter_mut() {
            if let Some(zone) = entry.as_table_mut() {
                zone.remove("left_objects");
            }
        }
    }
}

/// Schemas 0 and 1 keep their form exactly: `left_objects` on a zone in one is malformed, naming where it is.
pub(crate) fn refuse_zone_left_objects_in_old_schema(table: &toml::Table) -> Result<()> {
    let found = table
        .get("zones")
        .and_then(toml::Value::as_table)
        .and_then(|zones| {
            zones.iter().find(|(_, entry)| {
                entry
                    .as_table()
                    .is_some_and(|z| z.contains_key("left_objects"))
            })
        })
        .map(|(id, _)| match Id::try_from(id.clone()) {
            Ok(id) => format!("zones.{}.left_objects", id.as_str()),
            Err(_) => "zones.<invalid>.left_objects".to_owned(),
        });
    match found {
        Some(field) => Err(Error::Detail {
            code: "malformed",
            message: "Zone left-object watching is in backup schema 2 only.".into(),
            field: Some(field),
        }),
        None => Ok(()),
    }
}

/// The blocker of a zone or mask the file moves to another camera, or whose polygon can't be stored.
fn kept_camera_blocker(kind: ResourceKind, id: &Id, name: &str, moved: bool) -> Blocker {
    let message = if moved {
        "It keeps its camera: to put one on another camera, give it a new ID in the file."
    } else {
        "Its polygon can't be stored: 3 to 64 points inside the picture, not crossing itself."
    };
    Blocker {
        code: "invalid_value",
        kind,
        id: id.clone(),
        name: name.to_owned(),
        message: message.into(),
    }
}

/// Why a camera with no archive mapping stops an import.
fn unmapped_message() -> &'static str {
    "This camera's footage can't be located (it has no archive mapping), so its retention can't be kept and no \
     import can be committed until its mapping is repaired."
}

pub(crate) fn next_version(current: Version) -> Result<u64> {
    u64::from(current)
        .checked_add(1)
        .filter(|v| *v <= sw_api::MAX_EXACT as u64)
        .ok_or(Error::Unavailable)
}

impl Authorized<'_> {
    pub(crate) fn collection<T: DeserializeOwned>(
        &self,
        kind: ResourceKind,
    ) -> Result<BTreeMap<Id, T>> {
        let mut all = BTreeMap::new();
        let mut q = self.tx.prepare(
            "SELECT id,value FROM control_items WHERE kind=? AND value IS NOT NULL ORDER BY id",
        )?;
        let mut rows = q.query([kind.name()])?;
        while let Some(r) = rows.next()? {
            let mut value: Value = serde_json::from_str(&r.get::<_, String>(1)?)?;
            if kind == ResourceKind::Camera {
                // The closed write object carries no state or camera_events; they are read separately.
                value = super::camera_events::without_camera_events(super::states::without_state(
                    value,
                ));
            }
            all.insert(
                r.get::<_, String>(0)?.try_into()?,
                serde_json::from_value(value)?,
            );
        }
        Ok(all)
    }

    fn installed_models(&self) -> Result<(Vec<sw_api::InstalledModel>, Vec<String>)> {
        let stored: Option<sw_api::AnalysisSettings> =
            items::value(self.tx, "analysis", self.installation.as_str())?;
        let models = stored.map(|a| a.models).unwrap_or_default();
        let ids = models
            .iter()
            .map(|m| format!("{}@{}", m.name, m.version))
            .collect();
        Ok((models, ids))
    }

    pub(crate) fn backup(&self) -> Result<PutBackup> {
        let analysis: Option<sw_api::AnalysisSettings> =
            items::value(self.tx, "analysis", self.installation.as_str())?;
        let analysis = analysis.map(|a| sw_api::PutAnalysisSettings {
            detector: a.detector,
            defaults: a.defaults,
            preview_max_bytes: Some(a.preview_max_bytes),
            timed_stills_max_bytes: Some(a.timed_stills_max_bytes),
            search: Some(a.search),
        });
        let mut camera_analysis: BTreeMap<Id, sw_api::PutCameraAnalysis> =
            self.collection(ResourceKind::CameraAnalysis)?;
        camera_analysis.retain(|_, v| !v.0.is_empty());
        Ok(PutBackup {
            schema_version: 0,
            defaults: items::value(self.tx, "defaults", self.installation.as_str())?
                .unwrap_or(super::policy::defaults(None)?),
            templates: self.collection(ResourceKind::Template)?,
            cameras: self.collection(ResourceKind::Camera)?,
            storage: self.collection(ResourceKind::Storage)?,
            credentials: self.collection(ResourceKind::Credential)?,
            zones: self.collection(ResourceKind::Zone)?,
            masks: self.collection(ResourceKind::Mask)?,
            analysis,
            camera_analysis,
            // Schema 2's members, added only by its export (`export_config_schema`).
            viewing: None,
            camera_order: None,
            camera_events: None,
            backup: None,
            backup_places: None,
        })
    }
    /// The version of the whole configuration, which every change to it moves.
    pub fn config_version(&self) -> Result<u64> {
        Ok(self
            .tx
            .prepare_cached("SELECT version FROM control_config")?
            .query_row([], |r| r.get::<_, i64>(0))? as u64)
    }
    /// Return an admin-only TOML backup at a consistent version, in schema 0.
    pub fn export_config(&self) -> Result<(Version, String)> {
        self.export_config_schema(0)
    }
    /// Read a versioned item with camera scope enforced before resolving the object.
    pub fn resource(&self, kind: ResourceKind, id: &Id) -> Result<Item<Value>> {
        if matches!(kind, ResourceKind::Zone | ResourceKind::Mask) {
            let result = self.raw_item(kind, id)?.ok_or(Error::Rule("not_found"))?;
            let camera: Id = result.value["camera_id"]
                .as_str()
                .ok_or(Error::Unavailable)?
                .to_owned()
                .try_into()?;
            self.camera_access(&camera, false, false)?;
            return Ok(result);
        }
        if matches!(kind, ResourceKind::Catalog | ResourceKind::Health) {
            self.camera_access(id, false, false)?;
        } else {
            self.admin()?;
        }
        let result = self.raw_item(kind, id)?.ok_or(Error::Rule("not_found"))?;
        if kind == ResourceKind::Catalog && result.value["retired"] == true {
            self.camera_access(id, false, true)?;
        }
        Ok(result)
    }
    pub(crate) fn raw_item(&self, kind: ResourceKind, id: &Id) -> Result<Option<Item<Value>>> {
        let row=self.tx.prepare_cached("SELECT version,value FROM control_items WHERE kind=? AND id=? AND value IS NOT NULL")?.query_row(params![kind.name(),id.as_str()],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?))).optional()?;
        row.map(|(v, s)| {
            let mut value: Value = serde_json::from_str(&s)?;
            fill_switches(kind.name(), &mut value);
            self.fill_modes(kind.name(), id.as_str(), &mut value)?;
            super::beside(self.tx, kind.name(), id.as_str(), &mut value)?;
            Ok(Item {
                id: id.clone(),
                version: (v as u64).try_into()?,
                value,
            })
        })
        .transpose()
    }
    /// Return one page at the collection's starting revision.
    pub fn resources(
        &self,
        kind: ResourceKind,
        limit: u16,
        cursor: Option<&str>,
    ) -> Result<Page<Value>> {
        if !matches!(
            kind,
            ResourceKind::Catalog | ResourceKind::Zone | ResourceKind::Mask
        ) {
            self.admin()?;
        }
        self.page(kind.name(), limit, cursor, || {
            let mut result = vec![];
            for (id, _) in self.collection::<Value>(kind)? {
                match self.resource(kind, &id) {
                    Ok(item) => result.push(serde_json::to_value(item)?),
                    Err(Error::Rule("not_found")) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(result)
        })
    }

    /// Zones or masks of one camera, or of every camera the caller may see (either grant).
    ///
    /// Only [`ResourceKind::Zone`] and [`ResourceKind::Mask`] are accepted; any other kind returns
    /// `Error::Rule("invalid_value")`. When `camera` is given, camera access follows the catalog rule:
    /// either grant (or admin) for an active camera, and the playback grant (or admin) once retired, so
    /// a live-only viewer of a retired camera gets `not_found`. An accessible camera with no matching
    /// items yields an empty page.
    pub fn camera_items(
        &self,
        kind: ResourceKind,
        camera: Option<&Id>,
        limit: u16,
        cursor: Option<&str>,
    ) -> Result<Page<serde_json::Value>> {
        if !matches!(kind, ResourceKind::Zone | ResourceKind::Mask) {
            return Err(Error::Rule("invalid_value"));
        }
        if let Some(cam) = camera {
            self.camera_access(cam, false, false)?;
            if let Some(catalog) = self.raw_item(ResourceKind::Catalog, cam)?
                && catalog.value["retired"] == true
            {
                self.camera_access(cam, false, true)?;
            }
        }
        let scope = match camera {
            Some(cam) => format!("{}:{}", kind.name(), cam.as_str()),
            None => kind.name().to_owned(),
        };
        self.page(&scope, limit, cursor, || {
            let mut result = vec![];
            for (id, val) in self.collection::<Value>(kind)? {
                if let Some(cam) = camera
                    && val["camera_id"].as_str() != Some(cam.as_str())
                {
                    continue;
                }
                match self.resource(kind, &id) {
                    Ok(item) => result.push(serde_json::to_value(item)?),
                    Err(Error::Rule("not_found")) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(result)
        })
    }

    /// The resolved per-camera analysis values, the source of each (`server` or `camera`), and the versions of the two
    /// items they came from, read in the same transaction.
    pub fn effective_analysis(&self, camera: &Id) -> Result<sw_api::EffectiveAnalysis> {
        self.admin()?;
        if self.raw_item(ResourceKind::Camera, camera)?.is_none() {
            return Err(Error::Rule("not_found"));
        }
        let analysis: sw_api::AnalysisSettings =
            items::value(self.tx, "analysis", self.installation.as_str())?
                .unwrap_or_else(super::policy::default_analysis_settings);
        let overrides =
            items::value::<sw_api::CameraAnalysis>(self.tx, "camera_analysis", camera.as_str())?
                .map(|c| c.0)
                .unwrap_or_default();
        let mut merged = serde_json::to_value(&analysis.defaults)?;
        let obj = merged.as_object_mut().ok_or(Error::Unavailable)?;
        let mut sources = BTreeMap::new();
        for key in super::policy::CAMERA_ANALYSIS_KEYS {
            sources.insert(key.to_owned(), "server".to_owned());
        }
        for (key, value) in overrides {
            if obj.contains_key(&key) {
                obj.insert(key.clone(), value);
                sources.insert(key, "camera".to_owned());
            }
        }
        let values: sw_api::CameraAnalysisValues = serde_json::from_value(merged)?;
        let version = |kind, id: &Id| {
            self.raw_item(kind, id)?
                .map(|item| item.version)
                .ok_or(Error::Unavailable)
        };
        Ok(sw_api::EffectiveAnalysis {
            camera_id: camera.clone(),
            values,
            sources,
            analysis_version: version(ResourceKind::Analysis, self.installation)?,
            camera_analysis_version: version(ResourceKind::CameraAnalysis, camera)?,
        })
    }

    /// Owner only. Writes the list into the stored `analysis` item's `models` field (a new version and a
    /// mirror transaction) when it differs from what is stored, and returns whether it did.
    ///
    /// Sorts `models` by `name`, then `version`, before comparing and storing so directory-scan order
    /// cannot trigger spurious updates. Leaves `detector.model` unchanged when the chosen model
    /// disappears from the installed list: the `analysis` resource shows the chosen model absent from
    /// `models`, keeping it on PUT or restoring a backup stays valid, and changing `detector.model` via
    /// PUT requires an installed model or `null`.
    pub fn set_installed_models(&self, mut models: Vec<sw_api::InstalledModel>) -> Result<bool> {
        if self.session.principal_id != *self.installation {
            return Err(Error::Rule("forbidden"));
        }
        models.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.version.cmp(&b.version)));
        let current = self.raw_item(ResourceKind::Analysis, self.installation)?;
        let (mut settings, version) = match &current {
            Some(item) => {
                let settings: sw_api::AnalysisSettings =
                    serde_json::from_value(item.value.clone())?;
                (settings, next_version(item.version)?)
            }
            None => (super::policy::default_analysis_settings(), 1),
        };
        if current.is_some() && settings.models == models {
            return Ok(false);
        }
        settings.models = models;
        self.save("analysis", self.installation, version, settings)?;
        Ok(true)
    }

    /// Owner only, at the server's start. Stores `ane` for a compute setting of `all`, which clients are no longer sent.
    /// On a machine with a Neural Engine also for `gpu`, the first time it is called there on this database and never
    /// again: `gpu` stored before there were Neural Engine packages to choose was no choice against it, and one made
    /// afterwards stands. Returns whether anything changed.
    pub fn settle_compute(&self, neural_engine: bool) -> Result<bool> {
        if self.session.principal_id != *self.installation {
            return Err(Error::Rule("forbidden"));
        }
        let first = neural_engine
            && self.tx.execute(
                "INSERT OR IGNORE INTO control_once(name) VALUES('neural-engine')",
                [],
            )? > 0;
        let Some(item) = self.raw_item(ResourceKind::Analysis, self.installation)? else {
            return Ok(false);
        };
        // As stored, which is what clients are sent: `all` reads as `ane`.
        let stored = item.value["detector"]["compute"].as_str();
        if stored != Some("all") && !(first && stored == Some("gpu")) {
            return Ok(false);
        }
        let mut settings: sw_api::AnalysisSettings = serde_json::from_value(item.value)?;
        settings.detector.compute = sw_api::Compute::Ane;
        self.save(
            "analysis",
            self.installation,
            next_version(item.version)?,
            settings,
        )?;
        Ok(true)
    }

    /// Owner only. Stores `to` as the chosen model if `from` still is: the server moved to that version of it by itself.
    /// Returns whether it did.
    pub fn follow_model(&self, from: &str, to: &str) -> Result<bool> {
        if self.session.principal_id != *self.installation {
            return Err(Error::Rule("forbidden"));
        }
        let Some(item) = self.raw_item(ResourceKind::Analysis, self.installation)? else {
            return Ok(false);
        };
        let mut settings: sw_api::AnalysisSettings = serde_json::from_value(item.value)?;
        if from == to || settings.detector.model.as_deref() != Some(from) {
            return Ok(false);
        }
        settings.detector.model = Some(to.to_owned());
        self.save(
            "analysis",
            self.installation,
            next_version(item.version)?,
            settings,
        )?;
        Ok(true)
    }

    /// Resolve all policy leaves and versions at one transactional cut.
    pub fn effective(&self, id: &Id) -> Result<EffectivePolicy> {
        self.admin()?;
        let backup = self.backup()?;
        let camera = backup.cameras.get(id).ok_or(Error::Rule("not_found"))?;
        let template_version = camera
            .template_id
            .as_ref()
            .map(|id| self.resource(ResourceKind::Template, id).map(|i| i.version))
            .transpose()?;
        Ok(EffectivePolicy {
            camera_version: self.resource(ResourceKind::Camera, id)?.version,
            template_version,
            defaults_version: self
                .resource(ResourceKind::Defaults, self.installation)?
                .version,
            values: super::policy::resolve(
                &backup,
                self.installation,
                camera.template_id.as_ref(),
                Some((id, camera)),
            )?,
        })
    }

    /// Conditionally write a resource. The entire resulting configuration is checked before installation. An analysis
    /// write keeps its stills fields as stored ([`Authorized::put_analysis`] writes them).
    pub fn put_resource(
        &mut self,
        kind: ResourceKind,
        id: &Id,
        condition: Condition,
        input: Value,
    ) -> Result<Item<Value>> {
        self.put_resource_with(kind, id, condition, input, AnalysisFields::default())
    }

    /// [`Authorized::put_resource`], with `fields` the `?fields=` opt-ins of an analysis write (`preview`,
    /// `record_classes`).
    pub(crate) fn put_resource_with(
        &mut self,
        kind: ResourceKind,
        id: &Id,
        condition: Condition,
        input: Value,
        fields: AnalysisFields,
    ) -> Result<Item<Value>> {
        self.admin()?;
        if matches!(
            kind,
            ResourceKind::NotificationRule
                | ResourceKind::NotificationChannel
                | ResourceKind::Backup
                | ResourceKind::BackupPlace
        ) {
            // Their own writes check what the backup's validation does not know (`put_rule`, `put_backup_place`).
            return Err(Error::Rule("invalid_value"));
        }
        if kind == ResourceKind::Analysis && id != self.installation {
            return Err(Error::Rule("not_found"));
        }
        if kind == ResourceKind::CameraAnalysis
            && self.raw_item(ResourceKind::Camera, id)?.is_none()
        {
            return Err(Error::Rule("not_found"));
        }
        let version = self.check(kind.name(), id, condition)?;
        let input = self.stills_fields(kind, id, input, fields.preview, fields.timed_stills)?;
        let input = self.record_classes_field(kind, id, input, fields.record_classes)?;
        let input = self.search_field(kind, input, fields.search)?;
        let input = self.confidence_fields(kind, input)?;
        let input = self.detail_tiles_field(kind, input)?;
        let mut current = self.backup()?;
        let before = (kind == ResourceKind::Storage).then(|| current.clone());
        let value = match kind {
            ResourceKind::Zone => {
                let mut zone: sw_api::PutZone =
                    serde_json::from_value(input).map_err(|_| Error::Rule("malformed"))?;
                let existing: Vec<(Id, sw_api::Zone)> = current
                    .zones
                    .iter()
                    .map(|(zid, z)| {
                        (
                            zid.clone(),
                            sw_api::Zone {
                                camera_id: z.camera_id.clone(),
                                name: z.name.clone(),
                                polygon: z.polygon.clone(),
                                classes: z.classes.clone(),
                                left_objects: z.left_objects,
                            },
                        )
                    })
                    .collect();
                let cameras: Vec<Id> = current.cameras.keys().cloned().collect();
                super::policy::validate_zone(id, &zone, &existing, &cameras)?;
                zone.name = zone.name.trim().to_owned();
                zone.polygon = super::policy::clean_polygon(&zone.polygon)?;
                let value = serde_json::to_value(&zone)?;
                current.zones.insert(id.clone(), zone);
                super::policy::validate(&current, self.installation)?;
                value
            }
            ResourceKind::Mask => {
                let mut mask: sw_api::PutMask =
                    serde_json::from_value(input).map_err(|_| Error::Rule("malformed"))?;
                let existing: Vec<(Id, sw_api::Mask)> = current
                    .masks
                    .iter()
                    .map(|(mid, m)| {
                        (
                            mid.clone(),
                            sw_api::Mask {
                                camera_id: m.camera_id.clone(),
                                name: m.name.clone(),
                                polygon: m.polygon.clone(),
                                applies_to: m.applies_to,
                            },
                        )
                    })
                    .collect();
                let cameras: Vec<Id> = current.cameras.keys().cloned().collect();
                super::policy::validate_mask(id, &mask, &existing, &cameras)?;
                mask.name = mask.name.trim().to_owned();
                mask.polygon = super::policy::clean_polygon(&mask.polygon)?;
                let value = serde_json::to_value(&mask)?;
                current.masks.insert(id.clone(), mask);
                super::policy::validate(&current, self.installation)?;
                value
            }
            ResourceKind::Analysis => {
                super::policy::validate_analysis_raw_keys(&input)?;
                let put: sw_api::PutAnalysisSettings =
                    serde_json::from_value(input).map_err(|_| Error::Rule("malformed"))?;
                let stored_model = current
                    .analysis
                    .as_ref()
                    .and_then(|a| a.detector.model.as_deref());
                let (stored_models, installed) = self.installed_models()?;
                if put.detector.model.as_deref() != stored_model {
                    super::policy::validate_analysis(&put, &installed)?;
                } else {
                    super::policy::validate_analysis_form(&put)?;
                }
                current.analysis = Some(put.clone());
                super::policy::validate(&current, self.installation)?;
                serde_json::to_value(sw_api::AnalysisSettings {
                    detector: put.detector,
                    models: stored_models,
                    defaults: put.defaults,
                    preview_max_bytes: put
                        .preview_max_bytes
                        .unwrap_or(sw_api::DEFAULT_PREVIEW_MAX_BYTES),
                    timed_stills_max_bytes: put
                        .timed_stills_max_bytes
                        .unwrap_or(sw_api::DEFAULT_TIMED_STILLS_MAX_BYTES),
                    search: put.search.unwrap_or_default(),
                })?
            }
            ResourceKind::CameraAnalysis => {
                let map: BTreeMap<String, Value> =
                    serde_json::from_value(input).map_err(|_| Error::Rule("malformed"))?;
                super::policy::validate_camera_analysis(&map)?;
                let value = serde_json::to_value(&map)?;
                if map.is_empty() {
                    current.camera_analysis.remove(id);
                } else {
                    current
                        .camera_analysis
                        .insert(id.clone(), sw_api::PutCameraAnalysis(map));
                }
                super::policy::validate(&current, self.installation)?;
                value
            }
            _ => {
                let (backup, requested, requested_events, requested_sound, requested_speaker) =
                    self.written_backup(kind, id, current, input)?;
                // Before the registration below writes anything into the directory.
                if let Some(before) = &before {
                    super::recording::images_unchanged(self, before, &backup)?;
                }
                let canonical = serde_json::to_value(&backup)?;
                if kind == ResourceKind::Defaults {
                    canonical["defaults"].clone()
                } else if kind == ResourceKind::Camera {
                    let mut value = canonical["cameras"][id.as_str()].clone();
                    let previous_item = self.raw_item(ResourceKind::Camera, id)?;
                    let previous = previous_item
                        .as_ref()
                        .map(|item| super::states::stored_state(&item.value));
                    let state = requested.unwrap_or_else(|| {
                        super::states::state_for_enabled(
                            previous,
                            value["enabled"].as_bool().unwrap_or(true),
                        )
                    });
                    super::states::set_state(&mut value, state);
                    let mode = requested_events.unwrap_or_else(|| {
                        previous_item
                            .as_ref()
                            .map(|item| super::camera_events::stored_mode(&item.value))
                            .unwrap_or_default()
                    });
                    super::camera_events::set_mode(&mut value, mode);
                    let mut modes = self.camera_events_modes()?;
                    modes.insert(id.clone(), mode);
                    super::camera_events::check_unique_endpoints(&backup, &modes)?;
                    let sound = requested_sound.unwrap_or_else(|| match &previous_item {
                        Some(item) => super::sound::stored(&item.value).unwrap_or_default(),
                        None => sw_api::SoundMode::Recorded,
                    });
                    super::sound::set(&mut value, sound);
                    let speaker = requested_speaker.unwrap_or_else(|| {
                        previous_item
                            .as_ref()
                            .and_then(|item| super::talk::stored(&item.value))
                            .unwrap_or_default()
                    });
                    super::talk::set(&mut value, speaker);
                    value
                } else {
                    canonical[kind.collection()?][id.as_str()].clone()
                }
            }
        };
        if kind == ResourceKind::Camera
            && let Some(current) = self.raw_item(kind, id)?
            && current.value == value
        {
            return self.resource(kind, id);
        }
        self.apply_item(kind, id, version, value)?;
        self.bump_config()?;
        self.resource(kind, id)
    }
    /// The configuration a write of `input` to the item `kind` `id` makes of `current` (any kind the backup holds
    /// but zones, masks and analysis), validated as the write validates it, with the state a camera write asks for.
    /// The write and the retention estimate both resolve a change through it.
    pub(crate) fn written_backup(
        &self,
        kind: ResourceKind,
        id: &Id,
        current: PutBackup,
        mut input: Value,
    ) -> Result<Written> {
        let (requested, requested_events, requested_sound, requested_speaker) =
            if kind == ResourceKind::Camera {
                super::text_overlays::check_list(input.get("text_overlays"), "text_overlays")?;
                (
                    super::states::take_requested_state(&mut input)?,
                    super::camera_events::take_requested_mode(&mut input)?,
                    super::sound::take_requested(&mut input)?,
                    super::talk::take_requested(&mut input)?,
                )
            } else {
                (None, None, None, None)
            };
        let mut next = serde_json::to_value(&current)?;
        if kind == ResourceKind::Defaults {
            if id != self.installation {
                return Err(Error::Rule("not_found"));
            }
            next["defaults"] = input;
        } else {
            next[kind.collection()?][id.as_str()] = input;
        }
        let mut backup: PutBackup =
            serde_json::from_value(next).map_err(|_| Error::Rule("malformed"))?;
        if kind == ResourceKind::Camera
            && let Some(camera) = backup.cameras.get_mut(id)
        {
            if let Some(expected) = camera.text_overlays_viewing_version.take()
                && self.viewing()?.version != expected
            {
                return Err(Error::Detail {
                    code: "stale_version",
                    field: Some("text_overlays_viewing_version".into()),
                    message: "The Viewing defaults changed after you copied them.".into(),
                });
            }
            super::text_overlays::camera(camera, current.cameras.get(id), "text_overlays")?;
        }
        let written = (kind == ResourceKind::Camera).then_some(id);
        super::policy::validate_writing(&backup, self.installation, written)?;
        Ok((
            backup,
            requested,
            requested_events,
            requested_sound,
            requested_speaker,
        ))
    }

    pub(crate) fn bump_config(&self) -> Result<()> {
        self.remember_retention()?;
        self.tx
            .execute("UPDATE control_config SET version=version+1", [])?;
        Ok(())
    }

    fn advance(&self, kind: ResourceKind, id: &Id) -> Result<u64> {
        let row = self.raw_item(kind, id)?;
        self.check(
            kind.name(),
            id,
            row.map(|r| Condition::Match(r.version.into()))
                .unwrap_or(Condition::Create),
        )
    }

    pub(crate) fn apply_item(
        &mut self,
        kind: ResourceKind,
        id: &Id,
        version: u64,
        data: Value,
    ) -> Result<()> {
        if kind == ResourceKind::Storage {
            super::locations::register(self, id, &data)?;
        }
        self.store_item(kind, id, version, data, true)
    }

    /// Save an item and its catalog entry; a storage location's directory is left to the caller.
    fn store_item(
        &mut self,
        kind: ResourceKind,
        id: &Id,
        version: u64,
        data: Value,
        seed_camera_analysis: bool,
    ) -> Result<()> {
        if kind == ResourceKind::Camera {
            let defaults = super::text_overlays::default_rows(&self.viewing()?.value);
            let heard = match super::sound::stored(&data) {
                Some(sound) => self.save_camera_sound(id, sound)?,
                None => false,
            };
            // What says nothing of it, a copy or an import, leaves the speaker as it is.
            let spoken = match super::talk::stored(&data) {
                Some(speaker) => self.save_camera_speaker(id, speaker)?,
                None => false,
            };
            self.publish_catalog(id, &data, &serde_json::to_value(defaults)?, heard)?;
            if spoken {
                self.tell_speaker(id)?;
            }
            if seed_camera_analysis && self.raw_item(ResourceKind::CameraAnalysis, id)?.is_none() {
                self.save(
                    "camera_analysis",
                    id,
                    self.advance(ResourceKind::CameraAnalysis, id)?,
                    json!({}),
                )?;
            }
            if !self.archive_mapped(id)? {
                self.claim_archive(id, id.as_str(), "id")?;
            }
        }
        self.save(kind.name(), id, version, data)?;
        Ok(())
    }

    /// `changed`: something changed that is kept beside the entry, so what is sent of it differs though the entry doesn't.
    fn publish_catalog(
        &self,
        id: &Id,
        camera: &Value,
        defaults: &Value,
        changed: bool,
    ) -> Result<()> {
        let mut catalog = super::states::catalog_value(camera, defaults);
        super::beside(self.tx, "catalog", id.as_str(), &mut catalog)?;
        if changed
            || self
                .raw_item(ResourceKind::Catalog, id)?
                .is_none_or(|old| old.value != catalog)
        {
            self.save(
                "catalog",
                id,
                self.advance(ResourceKind::Catalog, id)?,
                catalog,
            )?;
        }
        Ok(())
    }

    /// Update the effective rows in each following camera's catalog entry in the Viewing write's transaction.
    pub(crate) fn refresh_text_catalog(&self, viewing: &sw_api::Viewing) -> Result<()> {
        let defaults = serde_json::to_value(super::text_overlays::default_rows(viewing))?;
        let mut q = self.tx.prepare(
            "SELECT id,value FROM control_items WHERE kind='camera'
             AND json_extract(value,'$.text_overlays_follow_defaults')=1 ORDER BY id",
        )?;
        let mut rows = q.query([])?;
        while let Some(row) = rows.next()? {
            let id = row.get::<_, String>(0)?.try_into()?;
            let camera = serde_json::from_str(&row.get::<_, String>(1)?)?;
            self.publish_catalog(&id, &camera, &defaults, false)?;
        }
        Ok(())
    }

    /// Whether a camera has its archive mapping.
    fn archive_mapped(&self, id: &Id) -> Result<bool> {
        Ok(self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM control_archives WHERE camera=?)",
            [id.as_str()],
            |r| r.get(0),
        )?)
    }

    /// Remove a resource after checking references and optimistic concurrency.
    ///
    /// Singleton [`ResourceKind::Defaults`] and [`ResourceKind::Analysis`], and per-camera
    /// [`ResourceKind::CameraAnalysis`], cannot be deleted directly and return `invalid_value`.
    pub fn delete_resource(
        &mut self,
        kind: ResourceKind,
        id: &Id,
        condition: Condition,
    ) -> Result<Deleted> {
        self.admin()?;
        if matches!(condition, Condition::Create) {
            return Err(Error::Rule("malformed"));
        }
        let col = kind.collection()?;
        let version = self.check(kind.name(), id, condition)?;
        if kind == ResourceKind::Camera {
            // A camera is removed only by its own action, which deletes its footage and events (camera states 2.8).
            return Err(Error::Detail {
                code: "use_remove_action",
                message: format!(
                    "DELETE does not remove a camera: remove it with POST /v0/cameras/{}/remove, which deletes its \
                     footage and events. Nothing changed.",
                    id.as_str()
                ),
                field: None,
            });
        }
        let mut backup = self.backup()?;
        match kind {
            ResourceKind::Zone => {
                backup.zones.remove(id);
            }
            ResourceKind::Mask => {
                backup.masks.remove(id);
            }
            _ => {
                let mut next = serde_json::to_value(backup)?;
                next[col]
                    .as_object_mut()
                    .ok_or(Error::Unavailable)?
                    .remove(id.as_str());
                backup = serde_json::from_value(next)?;
            }
        }
        super::policy::validate(&backup, self.installation).map_err(|e| match e {
            Error::Rule("invalid_value") | Error::Invalid { .. } => Error::Rule("in_use"),
            e => e,
        })?;
        if kind == ResourceKind::Storage {
            super::recording::images_unchanged(self, &self.backup()?, &backup)?;
        }
        let result = self.remove_item(kind, id, version)?;
        self.bump_config()?;
        Ok(result)
    }

    fn remove_item(&mut self, kind: ResourceKind, id: &Id, version: u64) -> Result<Deleted> {
        if kind == ResourceKind::Credential {
            self.tx.execute(
                "DELETE FROM control_vault WHERE kind='credential' AND id=?",
                [id.as_str()],
            )?;
        }
        self.erase(kind.name(), id, version)
    }

    /// Replace the complete configuration as one durable mirror transaction.
    pub fn import_config(&mut self, condition: Condition, text: &str) -> Result<(Version, String)> {
        self.admin()?;
        let current = self.config_version()?;
        if !matches!(condition,Condition::Match(v) if v==current) {
            return Err(Error::Stale(Some(current)));
        }
        // Without collecting, the plan answers the first refusal as the error it always was.
        let plan = self.plan_import(text, false)?;
        // What only a drive can settle (that it is there and answers, its sentinels, writing to it) is checked here,
        // after every check the preview makes too: each new or changed location's directory, still without writing
        // to it. The preview never gets here (it never touches a drive).
        let mut locations = Vec::new();
        for (kind, _, id, data) in &plan.changed {
            if *kind == ResourceKind::Storage {
                locations.push(super::locations::prepare(self, id, data)?);
            }
        }
        // Erase zones and masks before cameras so camera deletion never double-erases them.
        for (kind, version, id) in plan.removed.into_iter().rev() {
            self.remove_item(kind, &id, version)?;
        }
        if let Some((version, viewing)) = &plan.viewing {
            self.save(
                super::viewing::VIEWING,
                self.installation,
                *version,
                viewing,
            )?;
        }
        for (kind, version, id, data) in plan.changed {
            self.store_item(kind, &id, version, data, false)?;
        }
        for (version, id, data) in plan.camera_analysis {
            self.save("camera_analysis", &id, version, data)?;
        }
        if let Some((version, data)) = plan.analysis {
            self.save("analysis", self.installation, version, data)?;
        }
        if let Some(version) = plan.defaults {
            self.save(
                "defaults",
                self.installation,
                version,
                serde_json::to_value(&plan.next.defaults)?,
            )?;
        }
        if let Some((_, viewing)) = plan.viewing {
            self.refresh_text_catalog(&viewing)?;
        }
        if let Some(order) = plan.order {
            // New cameras are in the order by now (appended as they were created); the file's order is made
            // canonical against them.
            self.import_order(&order)?;
        }
        if let Some(topics) = plan.camera_events_topics {
            self.set_camera_events_topics(&topics)?;
        }
        self.apply_copies(plan.copies)?;
        self.bump_config()?;
        let exported = self.export_config()?;
        // Only now that the whole document is accepted do storage directories receive their sentinels.
        super::locations::write_all(self, &locations)?;
        Ok(exported)
    }

    /// Work out everything importing `text` would write, writing nothing and opening no drive: the checks of the import
    /// and of its preview alike, one list in one order. Every check that needs no drive is here: parsing, the
    /// fields, the directory paths, the images location, zones and masks keeping their camera, retired IDs, cameras
    /// left out, and the archive claims. Without `collect` the first refusal is answered as the import's error, as it
    /// was before there was a preview; with it, see [`Refusals`]. What a location's drive holds is checked only by the
    /// import itself.
    pub(crate) fn plan_import(&self, text: &str, collect: bool) -> Result<ImportPlan> {
        let raw_table = super::states::backup_table(text)?;
        let schema = raw_table
            .get("schema_version")
            .and_then(toml::Value::as_integer)
            .and_then(|n| u8::try_from(n).ok())
            .unwrap_or(0);
        if let Some(raw_analysis) = raw_table.get("analysis") {
            let val = serde_json::to_value(raw_analysis).map_err(|_| Error::Rule("malformed"))?;
            super::policy::validate_analysis_raw_keys(&val)?;
        }
        if schema == 2 {
            if let Some(viewing) = raw_table.get("viewing") {
                super::text_overlays::check_viewing_input(&serde_json::to_value(viewing)?)?;
            }
            if let Some(cameras) = raw_table.get("cameras").and_then(toml::Value::as_table) {
                for (id, camera) in cameras {
                    let id = Id::try_from(id.clone())
                        .map(String::from)
                        .unwrap_or_else(|_| "<invalid>".into());
                    super::text_overlays::check_list(
                        serde_json::to_value(camera)?.get("text_overlays"),
                        &format!("cameras.{id}.text_overlays"),
                    )?;
                }
            }
        }
        let before_backup = self.backup()?;
        // Omission keeps: what the file leaves out takes the server's value before deserialization fills a default.
        let mut raw_table = keep_omitted(raw_table, &before_backup)?;
        self.keep_copied_sound(&mut raw_table)?;
        let (mut next, requested, requested_events) = super::states::parse_table(raw_table)?;
        // Resolve the same Viewing defaults for preview and application.
        let current_viewing = self.viewing()?;
        let has_viewing = next.viewing.is_some();
        let next_viewing = match next.viewing.take() {
            Some(viewing) => super::text_overlays::viewing(viewing, &current_viewing.value)?,
            None => current_viewing.value.clone(),
        };
        for (id, camera) in &mut next.cameras {
            super::text_overlays::import_camera(
                camera,
                before_backup.cameras.get(id),
                &format!("cameras.{}.text_overlays", id.as_str()),
            )?;
        }
        let viewing = (current_viewing.value != next_viewing)
            .then(|| Ok::<_, Error>((next_version(current_viewing.version)?, next_viewing)))
            .transpose()?;
        let order = next.camera_order.take();
        let camera_events_topics = match next.camera_events.take() {
            Some(cfg) => Some(super::camera_events::validate_topics(&cfg)?),
            None => None,
        };
        let copies = self.import_copies(&mut next)?;
        let states_before = self.camera_states()?;
        let modes_before = self.camera_events_modes()?;
        let sounds = self.sounds()?;
        let (stored_models, _) = self.installed_models()?;
        // An import without `[analysis]` keeps the server's, so the confidence order is checked against those.
        if next.analysis.is_none() && before_backup.analysis.is_some() {
            let mut kept = next.clone();
            kept.analysis.clone_from(&before_backup.analysis);
            super::policy::validate(&kept, self.installation)?;
        } else {
            super::policy::validate(&next, self.installation)?;
        }
        let mut refusals = Refusals {
            collect,
            conflicts: Vec::new(),
            invalid: Vec::new(),
        };
        if let Err(e) = super::recording::images_unchanged(self, &before_backup, &next) {
            let places = [
                super::recording::images_place(&before_backup),
                super::recording::images_place(&next),
            ];
            let mut ids: Vec<Id> = places.into_iter().flatten().map(|(id, _)| id).collect();
            ids.dedup();
            if !collect || ids.is_empty() {
                return Err(e);
            }
            for id in ids {
                let name = next
                    .storage
                    .get(&id)
                    .or_else(|| before_backup.storage.get(&id))
                    .map(|s| s.name.clone())
                    .unwrap_or_default();
                refusals.conflict(
                    Blocker {
                        code: "images_offline",
                        kind: ResourceKind::Storage,
                        id,
                        name,
                        message:
                            "An import never adds, moves or removes the images location: that is \
                                  `spywake analysis images move`, with the server stopped."
                                .into(),
                    },
                    || Error::Rule("images_offline"),
                )?;
            }
        }
        // A zone or mask keeps its camera, and its polygon is stored cleaned.
        for (zid, z) in &mut next.zones {
            let moved = before_backup
                .zones
                .get(zid)
                .is_some_and(|old| old.camera_id != z.camera_id);
            z.name = z.name.trim().to_owned();
            match (moved, super::policy::clean_polygon(&z.polygon)) {
                (false, Ok(polygon)) => z.polygon = polygon,
                // A move is refused as a direct write's is.
                (moved, cleaned) => refusals.invalid(
                    kept_camera_blocker(ResourceKind::Zone, zid, &z.name, moved),
                    if moved {
                        super::policy::camera_changed("zone")
                    } else {
                        cleaned.err().unwrap_or(Error::Rule("invalid_value"))
                    },
                )?,
            }
        }
        for (mid, m) in &mut next.masks {
            let moved = before_backup
                .masks
                .get(mid)
                .is_some_and(|old| old.camera_id != m.camera_id);
            m.name = m.name.trim().to_owned();
            match (moved, super::policy::clean_polygon(&m.polygon)) {
                (false, Ok(polygon)) => m.polygon = polygon,
                // A move is refused as a direct write's is.
                (moved, cleaned) => refusals.invalid(
                    kept_camera_blocker(ResourceKind::Mask, mid, &m.name, moved),
                    if moved {
                        super::policy::camera_changed("mask")
                    } else {
                        cleaned.err().unwrap_or(Error::Rule("invalid_value"))
                    },
                )?,
            }
        }
        let before = serde_json::to_value(&before_backup)?;
        let after = serde_json::to_value(&next)?;
        let empty = serde_json::Map::new();
        // Check every change before making any: versions and retired IDs in every collection, and each new or changed
        // location's directory as far as that needs no drive. Nothing is written.
        let mut removed = Vec::new();
        let mut changed = Vec::new();
        let name_in_file = |kind: ResourceKind, id: &Id| {
            after
                .get(kind.collection().unwrap_or_default())
                .and_then(|c| c.get(id.as_str()))
                .and_then(|item| item.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        // A retired ID is a blocker, so a plan that collects goes on without the item. A camera's analysis overrides
        // are the camera's.
        let advance = |refusals: &mut Refusals, kind: ResourceKind, id: &Id| match self
            .advance(kind, id)
        {
            Err(Error::Rule("retired_id")) => {
                let kind = match kind {
                    ResourceKind::CameraAnalysis => ResourceKind::Camera,
                    kind => kind,
                };
                refusals
                    .conflict(
                        Blocker {
                            code: "retired_id",
                            kind,
                            id: id.clone(),
                            name: name_in_file(kind, id),
                            message: "Its ID belonged to something removed from this server, and an ID is \
                                      never used again. Give it a new ID in the file, or leave it out."
                                .into(),
                        },
                        || Error::Rule("retired_id"),
                    )
                    .map(|()| None)
            }
            other => other.map(Some),
        };
        for kind in EDITABLE {
            let name = kind.collection()?;
            let old = before
                .get(name)
                .and_then(Value::as_object)
                .unwrap_or(&empty);
            let new = after.get(name).and_then(Value::as_object).unwrap_or(&empty);
            for id in old.keys().filter(|id| !new.contains_key(*id)) {
                let id: Id = id.clone().try_into()?;
                if let Some(version) = advance(&mut refusals, kind, &id)? {
                    removed.push((kind, version, id));
                }
            }
            for (id, data) in new {
                if old.get(id) != Some(data) {
                    let id: Id = id.clone().try_into()?;
                    if kind == ResourceKind::Storage
                        && let Err(e) = super::locations::check_directory(
                            data["directory"].as_str().unwrap_or_default(),
                        )
                    {
                        refusals.invalid(
                            Blocker {
                                code: "invalid_value",
                                kind,
                                name: name_in_file(kind, &id),
                                id,
                                message: "Its directory must be a plain absolute path, at least two folders deep, \
                                          outside the system's own folders."
                                    .into(),
                            },
                            e,
                        )?;
                        continue;
                    }
                    if let Some(version) = advance(&mut refusals, kind, &id)? {
                        changed.push((kind, version, id, data.clone()));
                    }
                }
            }
        }
        // A camera entry carries its state in schema 1 and camera_events in schema 2; otherwise PutCamera's rule
        // for `enabled` gives state and existing mode (or off) is preserved.
        let mut modes_after = modes_before.clone();
        for (cam_id, camera) in &next.cameras {
            let previous = states_before.get(cam_id).copied();
            let state = requested
                .get(cam_id)
                .copied()
                .unwrap_or_else(|| super::states::state_for_enabled(previous, camera.enabled));
            let previous_mode = modes_before.get(cam_id).copied();
            let mode = requested_events
                .get(cam_id)
                .copied()
                .or(previous_mode)
                .unwrap_or_default();
            modes_after.insert(cam_id.clone(), mode);
            // An import leaves every camera's sound as it is, and brings none.
            let sound = sounds.get(cam_id).copied().unwrap_or_default();
            if let Some(entry) = changed
                .iter_mut()
                .find(|(kind, _, id, _)| *kind == ResourceKind::Camera && id == cam_id)
            {
                super::states::set_state(&mut entry.3, state);
                super::camera_events::set_mode(&mut entry.3, mode);
                super::sound::set(&mut entry.3, sound);
            } else if (previous != Some(state) || previous_mode != Some(mode))
                && let Some(version) = advance(&mut refusals, ResourceKind::Camera, cam_id)?
            {
                let mut data = after["cameras"][cam_id.as_str()].clone();
                super::states::set_state(&mut data, state);
                super::camera_events::set_mode(&mut data, mode);
                super::sound::set(&mut data, sound);
                changed.push((ResourceKind::Camera, version, cam_id.clone(), data));
            }
        }
        super::camera_events::check_unique_endpoints(&next, &modes_after)?;
        // An import never removes a camera: one that leaves a camera out is refused whole (camera states 2.8).
        let left_out: Vec<(Id, String)> = removed
            .iter()
            .filter(|(kind, _, _)| *kind == ResourceKind::Camera)
            .map(|(_, _, id)| {
                let name = before_backup
                    .cameras
                    .get(id)
                    .map(|c| c.name.clone())
                    .unwrap_or_default();
                (id.clone(), name)
            })
            .collect();
        if !collect && !left_out.is_empty() {
            return Err(Error::Detail {
                code: "use_remove_action",
                message: format!(
                    "This import leaves out cameras the server has: {}. An import never removes a camera: remove \
                     each first with POST /v0/cameras/{{id}}/remove, which deletes its footage and events. Nothing \
                     changed.",
                    left_out
                        .iter()
                        .map(|(id, name)| format!("{name} ({})", id.as_str()))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                field: Some("cameras".into()),
            });
        }
        for (id, name) in left_out {
            refusals.conflict(
                Blocker {
                    code: "use_remove_action",
                    kind: ResourceKind::Camera,
                    id,
                    name,
                    message: "The file leaves out this camera, which this server has. An import never removes a \
                              camera: remove it first, which deletes its footage and events, or import a file \
                              that has it."
                        .into(),
                },
                || Error::Unavailable,
            )?;
        }
        removed.retain(|(kind, _, _)| *kind != ResourceKind::Camera);
        let mut camera_analysis = Vec::new();
        for cam_id in next.cameras.keys() {
            let desired = match next.camera_analysis.get(cam_id) {
                Some(overrides) => serde_json::to_value(overrides)?,
                None => json!({}),
            };
            let existing = self.raw_item(ResourceKind::CameraAnalysis, cam_id)?;
            if existing.is_none_or(|old| old.value != desired)
                && let Some(version) = advance(&mut refusals, ResourceKind::CameraAnalysis, cam_id)?
            {
                camera_analysis.push((version, cam_id.clone(), desired));
            }
        }
        let analysis = if let Some(ref next_analysis) = next.analysis {
            let next_val = serde_json::to_value(next_analysis)?;
            let prev_val = before_backup
                .analysis
                .as_ref()
                .map(serde_json::to_value)
                .transpose()?;
            if prev_val.as_ref() != Some(&next_val) {
                let stored = sw_api::AnalysisSettings {
                    detector: next_analysis.detector.clone(),
                    models: stored_models,
                    defaults: next_analysis.defaults.clone(),
                    preview_max_bytes: next_analysis
                        .preview_max_bytes
                        .unwrap_or(sw_api::DEFAULT_PREVIEW_MAX_BYTES),
                    timed_stills_max_bytes: next_analysis
                        .timed_stills_max_bytes
                        .unwrap_or(sw_api::DEFAULT_TIMED_STILLS_MAX_BYTES),
                    search: next_analysis.search.unwrap_or_default(),
                };
                Some((
                    self.advance(ResourceKind::Analysis, self.installation)?,
                    serde_json::to_value(stored)?,
                ))
            } else {
                None
            }
        } else {
            None
        };
        let defaults = if before["defaults"] != after["defaults"] {
            Some(self.advance(ResourceKind::Defaults, self.installation)?)
        } else {
            None
        };
        // The commit's archive claims, checked without making them, where the commit makes them: a new
        // camera without a mapping yet claims its ID, which must not equal, letter case aside, another camera's ID or
        // footage folder.
        for (kind, _, id, _) in &changed {
            if *kind == ResourceKind::Camera
                && !before_backup.cameras.contains_key(id)
                && !self.archive_mapped(id)?
                && let Err(e) = self.archive_free(id, id.as_str(), "id")
            {
                refusals.conflict(
                    Blocker {
                        code: "conflict",
                        kind: ResourceKind::Camera,
                        id: id.clone(),
                        name: name_in_file(ResourceKind::Camera, id),
                        message: "Its ID is already used, letter case aside, by another camera's ID or footage \
                                  folder. Give it a new ID in the file."
                            .into(),
                    },
                    || e,
                )?;
            }
        }
        // A camera with no archive mapping (a configuration from before mappings existed) has no footage folder to keep its
        // retention under, so the commit's retention update can't be made: refused here, naming the camera, before
        // the commit is tried.
        for id in self.unmapped_cameras()? {
            refusals.conflict(
                Blocker {
                    code: "archive_unmapped",
                    kind: ResourceKind::Camera,
                    name: before_backup
                        .cameras
                        .get(&id)
                        .map(|c| c.name.clone())
                        .unwrap_or_default(),
                    message: unmapped_message().into(),
                    id: id.clone(),
                },
                || Error::Detail {
                    code: "archive_unmapped",
                    message: format!("Camera {}: {}", id.as_str(), unmapped_message()),
                    field: Some(format!("cameras.{}", id.as_str())),
                },
            )?;
        }
        Ok(ImportPlan {
            schema,
            has_viewing,
            before: before_backup,
            next,
            states_before,
            blockers: refusals.conflicts,
            invalid: refusals.invalid,
            removed,
            changed,
            camera_analysis,
            analysis,
            defaults,
            viewing,
            order,
            camera_events_topics,
            copies,
        })
    }
    pub(crate) fn seed_defaults(&mut self, defaults: PutProfiles<Vec<Setting>>) -> Result<()> {
        if self
            .raw_item(ResourceKind::Defaults, self.installation)?
            .is_none()
        {
            self.save("defaults", self.installation, 1, defaults)?;
        }
        Ok(())
    }
}
