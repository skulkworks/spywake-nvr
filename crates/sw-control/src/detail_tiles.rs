//! Close-up looks at the main stream (`detail_tiles`) and who detects (`detected_by`), camera analysis values (the
//! defaults' and each camera's own) that are 0, off, and `spywake` when absent. Each follows the confidence settings' rules ([`crate::confidence`]): a PUT /analysis or an
//! import whose defaults leave it out keeps the server's value, so a client or a backup that predates it never changes
//! it; one that sends it writes it, with no opt-in; a camera's PUT stays its whole override set, so a client changing one
//! override sends back the others it read, this one included.
use super::*;
use serde_json::{Value, json};
use sw_api::PutBackup;

/// Their keys, in the analysis defaults and in a camera's overrides.
const KEYS: [&str; 2] = ["detail_tiles", "detected_by"];

/// The value `defaults` have for one of [`KEYS`].
fn stored(defaults: &sw_api::CameraAnalysisValues, key: &str) -> Value {
    match key {
        "detail_tiles" => json!(defaults.detail_tiles),
        _ => json!(defaults.detected_by),
    }
}

impl Authorized<'_> {
    /// The body of a PUT /analysis with [`KEYS`] settled: defaults that leave one out take the stored value. Any
    /// other body is left as it is.
    pub(crate) fn detail_tiles_field(&self, kind: ResourceKind, mut input: Value) -> Result<Value> {
        if kind != ResourceKind::Analysis {
            return Ok(input);
        }
        let Some(defaults) = input.get_mut("defaults").and_then(Value::as_object_mut) else {
            return Ok(input);
        };
        if KEYS.iter().any(|key| !defaults.contains_key(*key)) {
            let settings: sw_api::AnalysisSettings =
                items::value(self.tx, "analysis", self.installation.as_str())?
                    .unwrap_or_else(super::policy::default_analysis_settings);
            for key in KEYS {
                defaults
                    .entry(key)
                    .or_insert_with(|| stored(&settings.defaults, key));
            }
        }
        Ok(input)
    }
}

/// Which of [`KEYS`] `file`, a backup as it was sent, was made before: it has the analysis defaults, which every server
/// that knows one writes it in, and has it nowhere. A file with no defaults was put together by hand, and an entry in it
/// is the camera's whole override set, as for any other override.
pub(crate) fn predates(file: &toml::Table) -> Vec<&'static str> {
    let defaults = file.get("analysis").and_then(|a| a.get("defaults"));
    let entries = file.get("camera_analysis").and_then(toml::Value::as_table);
    KEYS.into_iter()
        .filter(|key| {
            let has = |t: &toml::Value| t.get(key).is_some();
            defaults.is_some_and(|d| !has(d)) && !entries.is_some_and(|e| e.values().any(has))
        })
        .collect()
}

/// Omission keeps (the end of [`crate::resources`]' `keep_omitted`): an `[analysis]` table whose `defaults` leave one out
/// keeps the server's. In a file from before it existed (`predates`, asked of the file before the server's own entries
/// are put in it) each `[camera_analysis.<id>]` entry keeps the camera's own as well. In any other, an entry without it is
/// a camera with no value of its own.
pub(crate) fn keep_omitted(table: &mut toml::Table, before: &PutBackup, predates: &[&str]) {
    if let Some(entries) = table
        .get_mut("camera_analysis")
        .and_then(toml::Value::as_table_mut)
    {
        for (camera, entry) in entries.iter_mut() {
            let own = Id::try_from(camera.clone())
                .ok()
                .and_then(|id| before.camera_analysis.get(&id));
            let (Some(entry), Some(own)) = (entry.as_table_mut(), own) else {
                continue;
            };
            for key in predates {
                if let Some(value) = own.0.get(*key).and_then(|v| toml::Value::try_from(v).ok()) {
                    entry.insert((*key).into(), value);
                }
            }
        }
    }
    if let Some(old) = &before.analysis
        && let Some(defaults) = table
            .get_mut("analysis")
            .and_then(toml::Value::as_table_mut)
            .and_then(|a| a.get_mut("defaults"))
            .and_then(toml::Value::as_table_mut)
    {
        for key in KEYS {
            if !defaults.contains_key(key)
                && let Ok(value) = toml::Value::try_from(stored(&old.defaults, key))
            {
                defaults.insert(key.into(), value);
            }
        }
    }
}
