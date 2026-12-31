//! The stills cadence and the stills space cap (capability `analysis.preview`).
//!
//! - `preview_every_us` is a camera analysis value (the defaults' and each camera's own), `preview_max_bytes` a member
//!   of the installation's analysis settings. Both are read like any other analysis value.
//! - A PUT writes them only when it opts in with `?fields=preview` ([`Authorized::put_analysis`]). Without it, a stills
//!   field the body leaves out keeps its value and one it echoes is ignored, so a client that predates them never
//!   changes them. With it, PUT /analysis must carry both, and a camera's PUT is its whole override set, so leaving
//!   `preview_every_us` out removes the camera's own value.
//! - Backup schema 2 carries them as optional members; schemas 0 and 1 never do (their export leaves them out and an
//!   import refuses them there). An import that leaves one out keeps the server's ([`keep_omitted`]).
use super::*;
use crate::items::Condition;
use serde_json::{Value, json};
use sw_api::{Item, PutBackup};

/// The stills cadence's key, in the analysis defaults and in a camera's overrides.
pub(crate) const EVERY: &str = "preview_every_us";
/// The stills space cap's key, in the installation's analysis settings.
pub(crate) const CAP: &str = "preview_max_bytes";
/// The timed stills space cap's key, in the installation's analysis settings.
pub(crate) const TIMED_CAP: &str = "timed_stills_max_bytes";
/// The timed stills cadence's policy key, in defaults, templates and camera settings.
pub(crate) const TIMED_POLICY: &str = "timed_stills";

impl Authorized<'_> {
    /// PUT /analysis (`kind` [`ResourceKind::Analysis`]) or PUT /cameras/{id}/analysis
    /// ([`ResourceKind::CameraAnalysis`]), writing the stills fields only when `fields` asks for `preview` (the
    /// `?fields=preview` opt-in), and `record_classes` only when it asks for that ([`crate::record_classes`]). Any other
    /// kind is `invalid_value`.
    pub fn put_analysis(
        &mut self,
        kind: ResourceKind,
        id: &Id,
        condition: Condition,
        input: Value,
        fields: AnalysisFields,
    ) -> Result<Item<Value>> {
        if !matches!(kind, ResourceKind::Analysis | ResourceKind::CameraAnalysis) {
            return Err(Error::Rule("invalid_value"));
        }
        self.put_resource_with(kind, id, condition, input, fields)
    }

    /// The body of an analysis PUT with its stills fields settled: as sent when `preview` (PUT /analysis must then
    /// carry both, as numbers, or it is malformed), otherwise the stored values in place of whatever was sent. Same
    /// for `timed_stills` and `timed_stills_max_bytes`. A body that is not an object is left for the write to refuse.
    pub(crate) fn stills_fields(
        &self,
        kind: ResourceKind,
        id: &Id,
        mut input: Value,
        preview: bool,
        timed_stills: bool,
    ) -> Result<Value> {
        let Some(body) = input.as_object_mut() else {
            return Ok(input);
        };
        match kind {
            ResourceKind::Analysis => {
                let stored: sw_api::AnalysisSettings =
                    items::value(self.tx, "analysis", self.installation.as_str())?
                        .unwrap_or_else(super::policy::default_analysis_settings);
                if preview {
                    // Each must be there and a number: `null` is refused like a missing field, never read as "the
                    // default".
                    let every = body
                        .get("defaults")
                        .and_then(|d| d.get(EVERY))
                        .is_some_and(Value::is_u64);
                    let cap = body.get(CAP).is_some_and(Value::is_u64);
                    if !cap || !every {
                        return Err(Error::Detail {
                            code: "malformed",
                            message: "With fields=preview, PUT /analysis carries preview_max_bytes and the defaults' \
                                      preview_every_us, each a whole number."
                                .into(),
                            field: Some(
                                if every { CAP } else { "defaults.preview_every_us" }.into(),
                            ),
                        });
                    }
                } else {
                    body.insert(CAP.into(), json!(stored.preview_max_bytes));
                    if let Some(defaults) = body.get_mut("defaults").and_then(Value::as_object_mut)
                    {
                        defaults.insert(EVERY.into(), json!(stored.defaults.preview_every_us));
                    }
                }
                if timed_stills {
                    if !body.get(TIMED_CAP).is_some_and(Value::is_u64) {
                        return Err(Error::Detail {
                            code: "malformed",
                            message: "With fields=timed_stills, PUT /analysis carries timed_stills_max_bytes as a whole \
                                      number."
                                .into(),
                            field: Some(TIMED_CAP.into()),
                        });
                    }
                } else {
                    body.insert(TIMED_CAP.into(), json!(stored.timed_stills_max_bytes));
                }
            }
            ResourceKind::CameraAnalysis if !preview => {
                body.remove(EVERY);
                let stored = items::value::<sw_api::CameraAnalysis>(
                    self.tx,
                    "camera_analysis",
                    id.as_str(),
                )?;
                if let Some(every) = stored.and_then(|c| c.0.get(EVERY).cloned()) {
                    body.insert(EVERY.into(), every);
                }
            }
            _ => {}
        }
        Ok(input)
    }
}

/// Omission keeps, for the stills fields (the end of [`crate::resources`]' `keep_omitted`): each is an
/// optional member, so one the file leaves out keeps the server's value. That is `preview_max_bytes` in an `[analysis]`
/// table, `preview_every_us` in its `defaults`, and `preview_every_us` in each `[camera_analysis.<id>]` entry the file
/// has (an entry it leaves out is kept whole before this). Nothing else changes: the analysis table's other members
/// stay required, and a camera's entry is still its whole override set, so an entry holding only the cadence clears
/// the camera's other overrides.
pub(crate) fn keep_omitted(table: &mut toml::Table, before: &PutBackup) {
    if let Some(analysis) = table
        .get_mut("analysis")
        .and_then(toml::Value::as_table_mut)
        && let Some(old) = &before.analysis
    {
        if !analysis.contains_key(CAP)
            && let Some(cap) = old
                .preview_max_bytes
                .and_then(|cap| toml::Value::try_from(cap).ok())
        {
            analysis.insert(CAP.into(), cap);
        }
        if !analysis.contains_key(TIMED_CAP)
            && let Some(cap) = old
                .timed_stills_max_bytes
                .and_then(|cap| toml::Value::try_from(cap).ok())
        {
            analysis.insert(TIMED_CAP.into(), cap);
        }
        if let Some(defaults) = analysis
            .get_mut("defaults")
            .and_then(toml::Value::as_table_mut)
            && !defaults.contains_key(EVERY)
            && let Ok(every) = toml::Value::try_from(old.defaults.preview_every_us)
        {
            defaults.insert(EVERY.into(), every);
        }
    }
    let Some(entries) = table
        .get_mut("camera_analysis")
        .and_then(toml::Value::as_table_mut)
    else {
        return;
    };
    for (camera, entry) in entries.iter_mut() {
        if let Some(entry) = entry.as_table_mut()
            && !entry.contains_key(EVERY)
            && let Some(every) = Id::try_from(camera.clone())
                .ok()
                .and_then(|id| before.camera_analysis.get(&id))
                .and_then(|o| o.0.get(EVERY))
                .and_then(|v| toml::Value::try_from(v).ok())
        {
            entry.insert(EVERY.into(), every);
        }
    }
}

/// Drops `key = "timed_stills"` entries from the `main`/`sub` arrays of a profile table.
fn strip_timed_policy(profiles: &mut toml::Table) {
    for stream in ["main", "sub"] {
        if let Some(entries) = profiles.get_mut(stream).and_then(toml::Value::as_array_mut) {
            entries.retain(|entry| {
                entry
                    .as_table()
                    .and_then(|t| t.get("key"))
                    .and_then(toml::Value::as_str)
                    != Some(TIMED_POLICY)
            });
        }
    }
}

/// Whether the `main` or `sub` array of `profiles` contains a `key = "timed_stills"` entry.
fn find_timed_policy(profiles: &toml::Table) -> Option<&'static str> {
    ["main", "sub"].into_iter().find(|&stream| {
        profiles
            .get(stream)
            .and_then(toml::Value::as_array)
            .is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry
                        .as_table()
                        .and_then(|t| t.get("key"))
                        .and_then(toml::Value::as_str)
                        == Some(TIMED_POLICY)
                })
            })
    })
}

/// Leaves the stills fields out of a schema 0 or 1 export, which never had them; a camera analysis entry that held
/// only its cadence goes too, as those exports have no entry for a camera without overrides.
pub(crate) fn strip(table: &mut toml::Table) {
    if let Some(defaults) = table
        .get_mut("defaults")
        .and_then(toml::Value::as_table_mut)
    {
        strip_timed_policy(defaults);
    }
    for section in ["templates", "cameras"] {
        if let Some(items) = table.get_mut(section).and_then(toml::Value::as_table_mut) {
            for (_, entry) in items.iter_mut() {
                if let Some(settings) = entry
                    .as_table_mut()
                    .and_then(|t| t.get_mut("settings"))
                    .and_then(toml::Value::as_table_mut)
                {
                    strip_timed_policy(settings);
                }
            }
        }
    }
    if let Some(analysis) = table
        .get_mut("analysis")
        .and_then(toml::Value::as_table_mut)
    {
        analysis.remove(CAP);
        analysis.remove(TIMED_CAP);
        if let Some(defaults) = analysis
            .get_mut("defaults")
            .and_then(toml::Value::as_table_mut)
        {
            defaults.remove(EVERY);
        }
    }
    if let Some(cameras) = table
        .get_mut("camera_analysis")
        .and_then(toml::Value::as_table_mut)
    {
        cameras.retain(|_, entry| {
            entry.as_table_mut().is_none_or(|entry| {
                entry.remove(EVERY);
                !entry.is_empty()
            })
        });
        if cameras.is_empty() {
            table.remove("camera_analysis");
        }
    }
}

/// `backup` as a schema 0 document (the CLI's configuration file is one): the stills fields, `record_classes` and zone `left_objects` left out.
pub(crate) fn schema_0(backup: &PutBackup) -> Result<toml::Table> {
    let mut table = super::record_classes::backup_toml(backup)?;
    if let Some(cameras) = table.get_mut("cameras").and_then(toml::Value::as_table_mut) {
        for (_, camera) in cameras {
            if let Some(camera) = camera.as_table_mut() {
                camera.remove("text_overlays");
                camera.remove("text_overlays_follow_defaults");
            }
        }
    }
    strip(&mut table);
    super::search::strip(&mut table);
    super::record_classes::strip(&mut table);
    super::resources::strip_zone_left_objects(&mut table);
    Ok(table)
}

/// Schemas 0 and 1 keep their form exactly: a stills field in one is malformed, naming where it is.
pub(crate) fn refuse_in_old_schema(table: &toml::Table) -> Result<()> {
    let analysis = table.get("analysis").and_then(toml::Value::as_table);
    let mut found = None;
    if analysis.is_some_and(|a| a.contains_key(CAP)) {
        found = Some(format!("analysis.{CAP}"));
    } else if analysis.is_some_and(|a| a.contains_key(TIMED_CAP)) {
        found = Some(format!("analysis.{TIMED_CAP}"));
    } else if analysis
        .and_then(|a| a.get("defaults"))
        .and_then(toml::Value::as_table)
        .is_some_and(|d| d.contains_key(EVERY))
    {
        found = Some(format!("analysis.defaults.{EVERY}"));
    } else if let Some(cameras) = table.get("camera_analysis").and_then(toml::Value::as_table) {
        found = cameras
            .iter()
            .find(|(_, entry)| entry.as_table().is_some_and(|e| e.contains_key(EVERY)))
            .map(|(id, _)| match Id::try_from(id.clone()) {
                Ok(id) => format!("camera_analysis.{}.{EVERY}", id.as_str()),
                Err(_) => format!("camera_analysis.<invalid>.{EVERY}"),
            });
    }
    if found.is_none()
        && let Some(defaults) = table.get("defaults").and_then(toml::Value::as_table)
        && let Some(stream) = find_timed_policy(defaults)
    {
        found = Some(format!("defaults.{stream}.{TIMED_POLICY}"));
    }
    if found.is_none() {
        'outer: for section in ["templates", "cameras"] {
            if let Some(items) = table.get(section).and_then(toml::Value::as_table) {
                for (id, entry) in items {
                    if let Some(settings) = entry
                        .as_table()
                        .and_then(|t| t.get("settings"))
                        .and_then(toml::Value::as_table)
                        && let Some(stream) = find_timed_policy(settings)
                    {
                        let label = match Id::try_from(id.clone()) {
                            Ok(id) => id.as_str().to_owned(),
                            Err(_) => "<invalid>".to_owned(),
                        };
                        found = Some(format!(
                            "{section}.{label}.settings.{stream}.{TIMED_POLICY}"
                        ));
                        break 'outer;
                    }
                }
            }
        }
    }
    match found {
        Some(field) => Err(Error::Detail {
            code: "malformed",
            message: "The stills settings are in backup schema 2 only.".into(),
            field: Some(field),
        }),
        None => Ok(()),
    }
}
