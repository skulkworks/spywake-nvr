//! Camera states (Active, Hidden, Disabled) and the lifecycle check every path that serves a camera's data makes.
//!
//! The state is stored in the camera's item value beside `enabled`, and `enabled` always equals `state != disabled`.
//! A full replacement (PUT /cameras/{id}) may carry it, read as a schema-1 backup entry is: `state` decides and
//! `enabled`, when also given, must agree; without `enabled` it follows `state`. A replacement without it, and a schema-0 backup, go by `enabled`: `false` makes the camera
//! Disabled, and `true` makes a Disabled camera Active and keeps Hidden or Active otherwise.
use super::*;
use crate::items::Condition;
use crate::resources::ResourceKind;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use sw_api::{CameraState, Item, Version};

/// What a camera is now, for every read, media lane and export of its data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifecycle {
    /// Configured and shown in the live grid.
    Active,
    /// Configured and left out of the live grid; otherwise exactly as Active.
    Hidden,
    /// Configured with ingest off: its video is refused with `camera_disabled`, its events and coverage are served.
    Disabled,
    /// A tombstone: every read answers as for an unknown camera.
    Removed,
    /// No camera has ever had this ID.
    Unknown,
}

/// The state a stored camera value holds; a value written before states existed has it from `enabled`.
pub(crate) fn stored_state(value: &Value) -> CameraState {
    value
        .get("state")
        .and_then(Value::as_str)
        .and_then(CameraState::parse)
        .unwrap_or(if value["enabled"] == false {
            CameraState::Disabled
        } else {
            CameraState::Active
        })
}

/// A stored camera value as the closed write object (PutCamera) reads it: without its state, which is read separately.
pub(crate) fn without_state(mut value: Value) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.remove("state");
    }
    value
}

/// Write `state` into a camera value, with `enabled` agreeing.
pub(crate) fn set_state(value: &mut Value, state: CameraState) {
    value["enabled"] = json!(state != CameraState::Disabled);
    value["state"] = json!(state.as_str());
}

/// The state a camera written without one takes: PutCamera's rule for `enabled`, also used by a schema-0 import.
pub(crate) fn state_for_enabled(previous: Option<CameraState>, enabled: bool) -> CameraState {
    match (enabled, previous) {
        (false, _) => CameraState::Disabled,
        (true, Some(CameraState::Hidden)) => CameraState::Hidden,
        (true, _) => CameraState::Active,
    }
}

/// The state a full replacement (PUT /cameras/{id}) asks for, taken out of its body, which then reads as the
/// stored write object. Read as a schema-1 backup entry is: `active`, `hidden` or `disabled`, with `enabled`
/// agreeing; `removed` is refused, since removal only goes through POST /cameras/{id}/remove. 400 malformed naming
/// `state` otherwise. None when the body has no `state`.
pub(crate) fn take_requested_state(input: &mut Value) -> Result<Option<CameraState>> {
    let Some(raw) = input.as_object_mut().and_then(|o| o.remove("state")) else {
        return Ok(None);
    };
    let malformed = |message: String| Error::Detail {
        code: "malformed",
        message,
        field: Some("state".to_owned()),
    };
    let state = match raw.as_str() {
        Some("removed") => {
            return Err(malformed(
                "a camera is not removed by a PUT: remove it with POST /v0/cameras/{id}/remove, which deletes its \
                 footage and events"
                    .to_owned(),
            ));
        }
        Some(name) => CameraState::parse(name),
        None => None,
    }
    .ok_or_else(|| malformed("state must be active, hidden or disabled".to_owned()))?;
    match input.get("enabled") {
        Some(Value::Bool(enabled)) if *enabled != (state != CameraState::Disabled) => {
            return Err(malformed(format!(
                "state {} disagrees with enabled {enabled}",
                state.as_str()
            )));
        }
        // `state` without `enabled`: `enabled` follows it.
        None => {
            if let Some(object) = input.as_object_mut() {
                object.insert(
                    "enabled".into(),
                    Value::Bool(state != CameraState::Disabled),
                );
            }
        }
        _ => {}
    }
    Ok(Some(state))
}

/// Requested states by camera, from a schema-1 backup's camera entries that carry `state`.
pub(crate) type Requested = BTreeMap<Id, CameraState>;

/// Parse a backup document's TOML. Schemas 0 and 1 keep their form exactly: the stills fields and
/// `record_classes`, members of schema 2 only, are malformed in them.
pub(crate) fn backup_table(text: &str) -> Result<toml::Table> {
    let table: toml::Table = toml::from_str(text).map_err(|_| Error::Rule("malformed"))?;
    super::sound::refuse_in_backup(&table)?;
    super::talk::refuse_in_backup(&table)?;
    if table
        .get("schema_version")
        .and_then(toml::Value::as_integer)
        != Some(2)
    {
        super::stills::refuse_in_old_schema(&table)?;
        super::search::refuse_in_old_schema(&table)?;
        super::record_classes::refuse_in_old_schema(&table)?;
        super::camera_events::refuse_in_old_schema(&table)?;
        super::backup::refuse_in_old_schema(&table)?;
        if table
            .get("cameras")
            .and_then(toml::Value::as_table)
            .is_some_and(|cameras| {
                cameras.values().any(|camera| {
                    ["text_overlays", "text_overlays_follow_defaults"]
                        .iter()
                        .any(|key| camera.get(key).is_some())
                })
            })
        {
            return Err(Error::Rule("malformed"));
        }
        super::resources::refuse_zone_left_objects_in_old_schema(&table)?;
    }
    Ok(table)
}

/// Read a backup document of any schema. Schema 0 is read as it always was (a `state`, `viewing` or `camera_order`
/// key is malformed there). Schema 1 is schema 0 with an optional `state` in each camera entry: it is taken out and
/// returned, and an entry whose `state` and `enabled` disagree rejects the whole document with 400 malformed, naming
/// the camera. Schema 2 is schema 1 with the optional `viewing` and `camera_order`, which stay in the backup. The
/// document is one already read by [`backup_table`].
pub(crate) fn parse_table(
    mut table: toml::Table,
) -> Result<(
    sw_api::PutBackup,
    Requested,
    BTreeMap<Id, sw_api::CameraEventsMode>,
)> {
    let mut requested = Requested::new();
    let schema = table
        .get("schema_version")
        .and_then(toml::Value::as_integer);
    if schema != Some(2) && (table.contains_key("viewing") || table.contains_key("camera_order")) {
        // Schemas 0 and 1 keep their form exactly.
        return Err(Error::Rule("malformed"));
    }
    let schema_1 = matches!(schema, Some(1 | 2));
    if !schema_1
        && table
            .get("cameras")
            .and_then(toml::Value::as_table)
            .is_some_and(|cameras| {
                cameras.values().any(|entry| {
                    entry
                        .as_table()
                        .is_some_and(|entry| entry.contains_key("state"))
                })
            })
    {
        // Schema 0 keeps its form exactly: no camera entry carries `state`.
        return Err(Error::Rule("malformed"));
    }
    if schema_1 {
        table.insert("schema_version".into(), toml::Value::Integer(0));
        if let Some(cameras) = table.get_mut("cameras").and_then(toml::Value::as_table_mut) {
            for (id, entry) in cameras.iter_mut() {
                let Some(entry) = entry.as_table_mut() else {
                    continue;
                };
                let Some(raw) = entry.remove("state") else {
                    continue;
                };
                // Fixed sentences, and the camera's key in the field only once it is a valid ID: never text from the
                // file in prose.
                let key = Id::try_from(id.clone())
                    .map(String::from)
                    .unwrap_or_else(|_| "<invalid>".into());
                let field = Some(format!("cameras.{key}.state"));
                let state =
                    raw.as_str()
                        .and_then(CameraState::parse)
                        .ok_or_else(|| Error::Detail {
                            code: "malformed",
                            message: "A camera's state must be active, hidden or disabled.".into(),
                            field: field.clone(),
                        })?;
                if let Some(enabled) = entry.get("enabled").and_then(toml::Value::as_bool)
                    && enabled != (state != CameraState::Disabled)
                {
                    return Err(Error::Detail {
                        code: "malformed",
                        message: format!(
                            "A camera's state {} disagrees with its enabled {enabled}.",
                            state.as_str()
                        ),
                        field,
                    });
                }
                // `state` without `enabled`: `enabled` follows it, as in a camera PUT.
                if !entry.contains_key("enabled") {
                    entry.insert(
                        "enabled".into(),
                        toml::Value::Boolean(state != CameraState::Disabled),
                    );
                }
                requested.insert(
                    Id::try_from(id.clone()).map_err(|_| Error::Rule("malformed"))?,
                    state,
                );
            }
        }
    }
    let requested_events = if schema == Some(2) {
        super::camera_events::take_backup_modes(&mut table)?
    } else {
        BTreeMap::new()
    };
    let backup = super::record_classes::backup_from_toml(table)?;
    Ok((backup, requested, requested_events))
}

/// The `state` filter of GET /catalog and GET /cameras, normalized: known values, in order, repeats dropped; an
/// unknown value is 422 invalid_value. None when absent (every state).
pub fn state_filter(raw: Option<&str>) -> Result<Option<Vec<CameraState>>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let mut states = raw
        .split(',')
        .map(|name| CameraState::parse(name.trim()).ok_or(Error::Rule("invalid_value")))
        .collect::<Result<Vec<_>>>()?;
    states.sort();
    states.dedup();
    Ok(Some(states))
}

/// The catalog entry of a configured camera.
pub(crate) fn catalog_value(camera: &Value, defaults: &Value) -> Value {
    let state = stored_state(camera);
    let text = camera.get("text_overlays").unwrap_or(defaults);
    json!({"name": camera["name"], "enabled": state != CameraState::Disabled, "retired": false, "state": state.as_str(), "text_overlays": text})
}

impl Authorized<'_> {
    /// The lifecycle of a camera, read in this transaction (so in the same snapshot as the caller's grants).
    pub fn camera_lifecycle(&self, id: &Id) -> Result<Lifecycle> {
        let row: Option<Option<String>> = self
            .tx
            .query_row(
                "SELECT value FROM control_items WHERE kind='camera' AND id=?",
                [id.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(match row {
            None => Lifecycle::Unknown,
            Some(None) => Lifecycle::Removed,
            Some(Some(text)) => match stored_state(&serde_json::from_str(&text)?) {
                CameraState::Active => Lifecycle::Active,
                CameraState::Hidden => Lifecycle::Hidden,
                CameraState::Disabled => Lifecycle::Disabled,
            },
        })
    }

    /// The lifecycle check for video (media lanes and exports), after the caller's grant check: a removed or unknown
    /// camera is `not_found`, a disabled one `camera_disabled`.
    pub fn camera_video(&self, id: &Id) -> Result<()> {
        match self.camera_lifecycle(id)? {
            Lifecycle::Active | Lifecycle::Hidden => Ok(()),
            Lifecycle::Disabled => Err(Error::Rule("camera_disabled")),
            Lifecycle::Removed | Lifecycle::Unknown => Err(Error::Rule("not_found")),
        }
    }

    /// The camera's lifecycle generation: it moves with every change into or out of Disabled and
    /// with its removal. A media lane or export records it when it opens.
    pub fn lifecycle_generation(&self, id: &Id) -> Result<u64> {
        let generation: Option<i64> = self
            .tx
            .query_row(
                "SELECT generation FROM control_lifecycle WHERE camera=?",
                [id.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        u64::try_from(generation.unwrap_or(0)).map_err(|_| Error::Unavailable)
    }

    /// The lifecycle check for video opened under `generation`: [`Self::camera_video`], and `camera_disabled` when the
    /// generation moved since, though the camera is Active or Hidden again by now (it was disabled in between).
    pub fn camera_video_since(&self, id: &Id, generation: u64) -> Result<()> {
        self.camera_video(id)?;
        if self.lifecycle_generation(id)? != generation {
            return Err(Error::Rule("camera_disabled"));
        }
        Ok(())
    }

    /// Whether `id` is a removed camera: a tombstone.
    pub(crate) fn removed(&self, id: &Id) -> Result<bool> {
        Ok(self
            .tx
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM control_items WHERE kind='camera' AND id=? AND value IS NULL)")?
            .query_row([id.as_str()], |r| r.get(0))?)
    }

    /// Every removed camera (a tombstone), for an admin's reads of rows the analysis sweep has not purged yet.
    pub fn removed_cameras(&self) -> Result<Vec<Id>> {
        self.admin()?;
        let mut q = self.tx.prepare(
            "SELECT id FROM control_items WHERE kind='camera' AND value IS NULL ORDER BY id",
        )?;
        let rows = q.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|r| Ok(r?.try_into()?)).collect()
    }

    /// The state of every configured camera.
    pub(crate) fn camera_states(&self) -> Result<BTreeMap<Id, CameraState>> {
        let mut q = self.tx.prepare(
            "SELECT id,value FROM control_items WHERE kind='camera' AND value IS NOT NULL ORDER BY id",
        )?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.map(|r| {
            let (id, text) = r?;
            Ok((id.try_into()?, stored_state(&serde_json::from_str(&text)?)))
        })
        .collect()
    }

    /// GET /catalog or GET /cameras with the optional `state` filter, which is bound into the page cursor: a cursor
    /// reused with another filter is 400 invalid_cursor.
    pub fn camera_list(
        &self,
        kind: ResourceKind,
        filter: Option<&str>,
        limit: u16,
        cursor: Option<&str>,
    ) -> Result<sw_api::Page<Value>> {
        if !matches!(kind, ResourceKind::Catalog | ResourceKind::Camera) {
            return Err(Error::Rule("invalid_value"));
        }
        if kind == ResourceKind::Camera {
            self.admin()?;
        }
        let states = state_filter(filter)?;
        let scope = match &states {
            None => kind.name().to_owned(),
            Some(states) => format!(
                "{}?state={}",
                kind.name(),
                states
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        };
        self.page(&scope, limit, cursor, || {
            let mut result = vec![];
            // A camera's state is read from its item; `collection` gives cameras as the write object, without it.
            let camera_states = self.camera_states()?;
            for (id, value) in self.collection::<Value>(kind)? {
                let state = camera_states
                    .get(&id)
                    .copied()
                    .unwrap_or_else(|| stored_state(&value));
                if states
                    .as_ref()
                    .is_some_and(|states| !states.contains(&state))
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

    /// An admin-only TOML backup at a consistent version, in schema 0 (no states), schema 1 (with each camera's
    /// state) or schema 2 (schema 1 with Viewing, the whole camera order and the stills fields).
    pub fn export_config_schema(&self, schema: u8) -> Result<(Version, String)> {
        self.admin()?;
        let version = self.config_version()?.try_into()?;
        let mut backup = self.backup()?;
        if schema == 2 {
            backup.viewing = Some(self.viewing()?.value.into());
            backup.camera_order = Some(self.full_order()?);
            self.export_copies(&mut backup)?;
            let topics = self.camera_events_topics()?;
            if !topics.is_empty() {
                backup.camera_events = Some(sw_api::PutCameraEventsConfig {
                    topics: topics
                        .into_iter()
                        .map(|(k, v)| {
                            let converted = match v {
                                sw_api::CameraEventTopicMapping::Kind(kind) => {
                                    sw_api::PutCameraEventTopicMapping::Kind(kind)
                                }
                                sw_api::CameraEventTopicMapping::Rule(r) => {
                                    sw_api::PutCameraEventTopicMapping::Rule(
                                        sw_api::PutCameraEventTopicRule {
                                            kind: r.kind,
                                            item: r.item,
                                        },
                                    )
                                }
                            };
                            (k, converted)
                        })
                        .collect(),
                });
            }
        }
        if schema < 2 {
            for camera in backup.cameras.values_mut() {
                camera.text_overlays = None;
                camera.text_overlays_follow_defaults = None;
            }
        }
        let mut table = super::record_classes::backup_toml(&backup)?;
        if schema < 2 {
            // The stills fields, `record_classes` and zone `left_objects` are members of schema 2 only.
            super::stills::strip(&mut table);
            super::search::strip(&mut table);
            super::record_classes::strip(&mut table);
            super::resources::strip_zone_left_objects(&mut table);
        }
        let text = match schema {
            0 => toml::to_string_pretty(&table),
            1 | 2 => {
                let states = self.camera_states()?;
                let modes = if schema == 2 {
                    Some(self.camera_events_modes()?)
                } else {
                    None
                };
                table.insert("schema_version".into(), toml::Value::Integer(schema.into()));
                if schema == 2 {
                    // Every table of items, empty ones included: an import keeps the server's items for a table the
                    // file leaves out, so a schema 2 file always says what it holds.
                    for name in ["zones", "masks"] {
                        if !table.contains_key(name) {
                            table.insert(name.into(), toml::Value::Table(toml::Table::new()));
                        }
                    }
                }
                if let Some(cameras) = table.get_mut("cameras").and_then(toml::Value::as_table_mut)
                {
                    for (id, entry) in cameras.iter_mut() {
                        let parsed = Id::try_from(id.clone()).ok();
                        let state = parsed
                            .as_ref()
                            .and_then(|id| states.get(id).copied())
                            .unwrap_or_default();
                        if let Some(entry) = entry.as_table_mut() {
                            entry
                                .insert("state".into(), toml::Value::String(state.as_str().into()));
                            if let Some(modes) = &modes {
                                let mode = parsed
                                    .as_ref()
                                    .and_then(|id| modes.get(id).copied())
                                    .unwrap_or_default();
                                entry.insert(
                                    "camera_events".into(),
                                    toml::Value::String(mode.as_str().into()),
                                );
                            }
                        }
                    }
                }
                toml::to_string_pretty(&table)
            }
            _ => return Err(Error::Rule("invalid_value")),
        }
        .map_err(|_| Error::Unavailable)?;
        Ok((version, text))
    }

    /// PUT /cameras/{id}/state: admin only, with the camera's strong ETag. A state the camera already has changes
    /// nothing and answers the current item at its version.
    pub fn put_camera_state(
        &mut self,
        id: &Id,
        condition: Condition,
        state: CameraState,
    ) -> Result<Item<Value>> {
        self.admin()?;
        if matches!(condition, Condition::Create) {
            return Err(Error::Rule("precondition_required"));
        }
        let version = self.check(ResourceKind::Camera.name(), id, condition)?;
        let current = self
            .raw_item(ResourceKind::Camera, id)?
            .ok_or(Error::Stale(None))?;
        if stored_state(&current.value) == state {
            return Ok(current);
        }
        let mut value = current.value;
        set_state(&mut value, state);
        let mut backup = self.backup()?;
        if let Some(camera) = backup.cameras.get_mut(id) {
            camera.enabled = state != CameraState::Disabled;
        }
        super::policy::validate(&backup, self.installation)?;
        self.apply_item(ResourceKind::Camera, id, version, value)?;
        self.bump_config()?;
        self.resource(ResourceKind::Camera, id)
    }
}
