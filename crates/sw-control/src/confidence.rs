//! The minimum confidence and the confidence to start a box (`min_confidence`, `strong_confidence`), camera analysis
//! values (the defaults' and each camera's own) that default when absent.
//!
//! - A write or an import that leaves one out in the defaults keeps the server's value, as it does for the stills
//!   cadence ([`crate::stills`]) and `record_classes` ([`crate::record_classes`]): a client or a backup that predates
//!   them never changes them. One that is sent is written, with no `?fields=` opt-in, since the values are plain
//!   numbers with a default and a client that sends them knows what they are. A camera's overrides stay the camera's
//!   whole override set, so a camera's PUT or entry without them has none of its own.
//! - `strong_confidence` may not be below `min_confidence`: [`check_order`], used by every validator.
use super::*;
use serde_json::{Value, json};
use sw_api::{CameraAnalysisValues, PutBackup};

/// The minimum confidence's key, in the analysis defaults and in a camera's overrides.
pub(crate) const MIN: &str = "min_confidence";
/// The confidence to start a box's key, in the analysis defaults and in a camera's overrides.
pub(crate) const STRONG: &str = "strong_confidence";

impl Authorized<'_> {
    /// The body of a PUT /analysis with the confidence settings settled: a defaults member the body leaves out takes
    /// the stored value. Anything else (another kind, a body that is not an object) is left as it is.
    pub(crate) fn confidence_fields(&self, kind: ResourceKind, mut input: Value) -> Result<Value> {
        if kind != ResourceKind::Analysis {
            return Ok(input);
        }
        let Some(defaults) = input.get_mut("defaults").and_then(Value::as_object_mut) else {
            return Ok(input);
        };
        if defaults.contains_key(MIN) && defaults.contains_key(STRONG) {
            return Ok(input);
        }
        let stored: sw_api::AnalysisSettings =
            items::value(self.tx, "analysis", self.installation.as_str())?
                .unwrap_or_else(super::policy::default_analysis_settings);
        defaults
            .entry(MIN)
            .or_insert_with(|| json!(stored.defaults.min_confidence));
        defaults
            .entry(STRONG)
            .or_insert_with(|| json!(stored.defaults.strong_confidence));
        Ok(input)
    }
}

/// Omission keeps, for the confidence settings (the end of [`crate::resources`]' `keep_omitted`): one an `[analysis]`
/// table's `defaults` leave out keeps the server's, so a backup made before they existed leaves them as they are.
pub(crate) fn keep_omitted(table: &mut toml::Table, before: &PutBackup) {
    let Some(old) = &before.analysis else {
        return;
    };
    let Some(defaults) = table
        .get_mut("analysis")
        .and_then(toml::Value::as_table_mut)
        .and_then(|a| a.get_mut("defaults"))
        .and_then(toml::Value::as_table_mut)
    else {
        return;
    };
    for (key, kept) in [
        (MIN, old.defaults.min_confidence),
        (STRONG, old.defaults.strong_confidence),
    ] {
        if !defaults.contains_key(key) {
            defaults.insert(key.into(), toml::Value::Float(kept));
        }
    }
}

/// `Ok` when `strong` is not below `min`, otherwise the `confidence_order` refusal naming `what` (who has the pair),
/// at `field`.
pub(crate) fn check_order(min: f64, strong: f64, what: &str, field: &str) -> Result<()> {
    if strong < min {
        return Err(Error::invalid(
            "confidence_order",
            format!(
                "{what}: the confidence to start a box ({strong}) is below the minimum confidence ({min}). It must be at least the minimum."
            ),
            Some(field),
        ));
    }
    Ok(())
}

/// The order on one set of values, as the defaults hold them.
pub(crate) fn check_defaults(values: &CameraAnalysisValues) -> Result<()> {
    check_order(
        values.min_confidence,
        values.strong_confidence,
        "The defaults",
        "defaults.strong_confidence",
    )
}
