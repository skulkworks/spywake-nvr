//! Which recognised things start a recording (capability `analysis.record_classes`).
//!
//! - `record_classes` is a camera analysis value (the defaults' and each camera's own): null for anything recognised
//!   (the default, and the only behaviour before it), or a list of class codes, which [`super::policy`] validates.
//! - A PUT writes it only when it opts in with `?fields=record_classes` ([`AnalysisFields`]), as the stills fields do
//!   with `?fields=preview`. Without it, a `record_classes` the body leaves out keeps its value and one it echoes is
//!   ignored, so a client that predates it never changes it. With it, PUT /analysis must carry the defaults' (null or a
//!   list), and a camera's PUT is its whole override set, so leaving it out removes the camera's own value.
//! - TOML has no null, so a backup writes null as `"any"`, in `[analysis.defaults]` and in a camera's entry
//!   ([`backup_toml`], [`backup_from_toml`]). Backup schema 2 carries it; schemas 0 and 1 never do (their export leaves
//!   it out and an import refuses it there). An import that leaves it out keeps the server's ([`keep_omitted`]).
use super::*;
use serde_json::{Value, json};
use sw_api::PutBackup;

/// The value's key, in the analysis defaults and in a camera's overrides.
pub(crate) const RECORD: &str = "record_classes";
/// How a backup writes null (anything recognised), which TOML cannot hold.
const ANY: &str = "any";

/// The fields an analysis PUT asks to write (`?fields=`, capabilities analysis.preview and analysis.record_classes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnalysisFields {
    /// `preview`: the stills cadence and the stills space cap ([`crate::stills`]).
    pub preview: bool,
    /// `record_classes`: which recognised things start a recording.
    pub record_classes: bool,
    /// `timed_stills`: the timed stills space cap ([`crate::stills`]).
    pub timed_stills: bool,
    /// `search`: whether events can be searched in words ([`crate::search`]).
    pub search: bool,
}

impl AnalysisFields {
    /// The query's `fields`: absent asks for none; otherwise `preview` and `record_classes` separated by commas, in any
    /// order. Anything else (an unknown name, an empty one) is malformed.
    pub fn parse(fields: Option<&str>) -> Result<AnalysisFields> {
        let mut asked = AnalysisFields::default();
        let Some(fields) = fields else {
            return Ok(asked);
        };
        for name in fields.split(',') {
            match name {
                "preview" => asked.preview = true,
                RECORD => asked.record_classes = true,
                "timed_stills" => asked.timed_stills = true,
                super::search::KEY => asked.search = true,
                _ => return Err(Error::Rule("malformed")),
            }
        }
        Ok(asked)
    }
}

impl Authorized<'_> {
    /// The body of an analysis PUT with `record_classes` settled: as sent when `opted` (PUT /analysis must then carry
    /// the defaults', null or a list, or it is malformed), otherwise the stored value in place of whatever was sent. A
    /// body that is not an object is left for the write to refuse.
    pub(crate) fn record_classes_field(
        &self,
        kind: ResourceKind,
        id: &Id,
        mut input: Value,
        opted: bool,
    ) -> Result<Value> {
        let Some(body) = input.as_object_mut() else {
            return Ok(input);
        };
        match kind {
            ResourceKind::Analysis if opted => {
                let sent = body
                    .get("defaults")
                    .and_then(|d| d.get(RECORD))
                    .is_some_and(|v| v.is_null() || v.is_array());
                if !sent {
                    return Err(Error::Detail {
                        code: "malformed",
                        message: "With fields=record_classes, PUT /analysis carries the defaults' record_classes, \
                                  null or a list."
                            .into(),
                        field: Some(format!("defaults.{RECORD}")),
                    });
                }
                if let Some(record) = body.get_mut("defaults").and_then(|d| d.get_mut(RECORD)) {
                    fold_value(record);
                }
            }
            ResourceKind::Analysis => {
                let stored: sw_api::AnalysisSettings =
                    items::value(self.tx, "analysis", self.installation.as_str())?
                        .unwrap_or_else(super::policy::default_analysis_settings);
                if let Some(defaults) = body.get_mut("defaults").and_then(Value::as_object_mut) {
                    defaults.insert(RECORD.into(), json!(stored.defaults.record_classes));
                }
            }
            ResourceKind::CameraAnalysis if !opted => {
                body.remove(RECORD);
                let stored = items::value::<sw_api::CameraAnalysis>(
                    self.tx,
                    "camera_analysis",
                    id.as_str(),
                )?;
                if let Some(record) = stored.and_then(|c| c.0.get(RECORD).cloned()) {
                    body.insert(RECORD.into(), record);
                }
            }
            ResourceKind::CameraAnalysis => {
                if let Some(record) = body.get_mut(RECORD) {
                    fold_value(record);
                }
            }
            _ => {}
        }
        Ok(input)
    }
}

/// `codes` with every part of a listed top-level class dropped: a kind (302 beside 3) or the class
/// with no kind (300 beside 3), which the class already covers, so the list a server keeps says each thing once. The
/// order of the rest is kept. Normalised rather than refused: the list means the same either way, and an older client
/// or a hand-written file may send it. Only a list that is valid as it was sent is folded (its length, known codes, no
/// repeats); any other is left as it is, for validation to refuse.
pub(crate) fn fold(codes: &mut Vec<u16>) {
    if !super::policy::valid_record_classes(codes) {
        return;
    }
    let listed = codes.clone();
    codes.retain(|&code| {
        let part =
            code >= 100 && (sw_geom::is_builtin_class(code) || super::policy::is_no_kind(code));
        !(part && listed.contains(&sw_geom::parent(code)))
    });
}

/// [`fold`] on a JSON value that is a list of codes; anything else is left for validation.
fn fold_value(record: &mut Value) {
    if let Ok(mut codes) = serde_json::from_value::<Vec<u16>>(record.clone()) {
        fold(&mut codes);
        *record = json!(codes);
    }
}

/// `backup` as TOML, with a null `record_classes` written `"any"`: in the analysis defaults (which TOML would leave
/// out) and in each camera's overrides (which TOML cannot write). Every backup goes to TOML through this.
pub(crate) fn backup_toml(backup: &PutBackup) -> Result<toml::Table> {
    let mut backup = backup.clone();
    for overrides in backup.camera_analysis.values_mut() {
        if let Some(record) = overrides.0.get_mut(RECORD)
            && record.is_null()
        {
            *record = Value::String(ANY.into());
        }
    }
    let mut table = toml::Table::try_from(&backup).map_err(|_| Error::Unavailable)?;
    if let Some(defaults) = table
        .get_mut("analysis")
        .and_then(toml::Value::as_table_mut)
        .and_then(|a| a.get_mut("defaults"))
        .and_then(toml::Value::as_table_mut)
        && !defaults.contains_key(RECORD)
    {
        defaults.insert(RECORD.into(), toml::Value::String(ANY.into()));
    }
    Ok(table)
}

/// A backup from its TOML, `"any"` read as null where [`backup_toml`] writes it. Any other string stays as it is, for
/// validation to refuse.
pub(crate) fn backup_from_toml(mut table: toml::Table) -> Result<PutBackup> {
    if let Some(defaults) = table
        .get_mut("analysis")
        .and_then(toml::Value::as_table_mut)
        .and_then(|a| a.get_mut("defaults"))
        .and_then(toml::Value::as_table_mut)
        && defaults.get(RECORD).and_then(toml::Value::as_str) == Some(ANY)
    {
        defaults.remove(RECORD);
    }
    let mut backup: PutBackup = table.try_into().map_err(|_| Error::Rule("malformed"))?;
    for overrides in backup.camera_analysis.values_mut() {
        if let Some(record) = overrides.0.get_mut(RECORD) {
            if record.as_str() == Some(ANY) {
                *record = Value::Null;
            }
            fold_value(record);
        }
    }
    if let Some(codes) = backup
        .analysis
        .as_mut()
        .and_then(|a| a.defaults.record_classes.as_mut())
    {
        fold(codes);
    }
    Ok(backup)
}

/// Omission keeps, for `record_classes` (the end of [`crate::resources`]' `keep_omitted`): one an `[analysis]` table's
/// `defaults` leave out, or a `[camera_analysis.<id>]` entry the file has leaves out, keeps the server's (`server`, the
/// server's backup as [`backup_toml`] writes it). An entry the file leaves out is kept whole before this.
pub(crate) fn keep_omitted(table: &mut toml::Table, server: &toml::Table) {
    let defaults = |t: &toml::Table| {
        t.get("analysis")
            .and_then(|a| a.get("defaults"))
            .and_then(|d| d.get(RECORD))
            .cloned()
    };
    if let Some(old) = defaults(server)
        && let Some(new) = table
            .get_mut("analysis")
            .and_then(toml::Value::as_table_mut)
            .and_then(|a| a.get_mut("defaults"))
            .and_then(toml::Value::as_table_mut)
        && !new.contains_key(RECORD)
    {
        new.insert(RECORD.into(), old);
    }
    let Some(entries) = table
        .get_mut("camera_analysis")
        .and_then(toml::Value::as_table_mut)
    else {
        return;
    };
    for (camera, entry) in entries.iter_mut() {
        if let Some(entry) = entry.as_table_mut()
            && !entry.contains_key(RECORD)
            && let Some(old) = server
                .get("camera_analysis")
                .and_then(|c| c.get(camera))
                .and_then(|e| e.get(RECORD))
        {
            entry.insert(RECORD.into(), old.clone());
        }
    }
}

/// Leaves `record_classes` out of a schema 0 or 1 export, which never had it; a camera analysis entry that held only it
/// goes too, as those exports have no entry for a camera without overrides.
pub(crate) fn strip(table: &mut toml::Table) {
    if let Some(defaults) = table
        .get_mut("analysis")
        .and_then(toml::Value::as_table_mut)
        .and_then(|a| a.get_mut("defaults"))
        .and_then(toml::Value::as_table_mut)
    {
        defaults.remove(RECORD);
    }
    if let Some(cameras) = table
        .get_mut("camera_analysis")
        .and_then(toml::Value::as_table_mut)
    {
        cameras.retain(|_, entry| {
            entry.as_table_mut().is_none_or(|entry| {
                entry.remove(RECORD);
                !entry.is_empty()
            })
        });
        if cameras.is_empty() {
            table.remove("camera_analysis");
        }
    }
}

/// Schemas 0 and 1 keep their form exactly: `record_classes` in one is malformed, naming where it is.
pub(crate) fn refuse_in_old_schema(table: &toml::Table) -> Result<()> {
    let in_defaults = table
        .get("analysis")
        .and_then(|a| a.get("defaults"))
        .and_then(toml::Value::as_table)
        .is_some_and(|d| d.contains_key(RECORD));
    let field = if in_defaults {
        Some(format!("analysis.defaults.{RECORD}"))
    } else {
        table
            .get("camera_analysis")
            .and_then(toml::Value::as_table)
            .and_then(|cameras| {
                cameras
                    .iter()
                    .find(|(_, entry)| entry.as_table().is_some_and(|e| e.contains_key(RECORD)))
            })
            .map(|(id, _)| match Id::try_from(id.clone()) {
                Ok(id) => format!("camera_analysis.{}.{RECORD}", id.as_str()),
                Err(_) => format!("camera_analysis.<invalid>.{RECORD}"),
            })
    };
    match field {
        Some(field) => Err(Error::Detail {
            code: "malformed",
            message: "Which recognised things start a recording is in backup schema 2 only.".into(),
            field: Some(field),
        }),
        None => Ok(()),
    }
}
