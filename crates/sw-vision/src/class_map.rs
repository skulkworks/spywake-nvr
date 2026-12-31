//! Model label-to-class mapping; the built-in Spywake class table lives in `sw-geom` and is re-exported here.

use crate::{RawDetection, VisionError};
use std::collections::{BTreeMap, BTreeSet};
use sw_geom::{ClassCode, Rect, UNKNOWN, is_builtin_class};
pub use sw_geom::{ClassEntry, builtin_classes};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawClassMap {
    labels: BTreeMap<String, LabelValue>,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum LabelValue {
    Code(i64),
    Keyword(String),
}

/// Maps model-specific label indices to Spywake [`ClassCode`] values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassMap {
    labels: BTreeMap<u32, ClassCode>,
}

fn line_number_at(text: &str, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(text.len());
    text.as_bytes().get(..clamped).map_or(1, |prefix| {
        prefix
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
            .saturating_add(1)
    })
}

impl ClassMap {
    /// Parses the `[labels]` table of a class map; every mapped code must be a non-zero code in
    /// [`builtin_classes`].
    ///
    /// Keys in `[labels]` must be ASCII decimal `u32` values without duplicates after parsing.
    /// Values must be either a non-zero integer code present in [`builtin_classes`] or the string
    /// `"ignore"`, which leaves the label unmapped. Code `0` (`unknown`) is refused; use `"ignore"`
    /// for labels the model cannot map. Unknown top-level tables or fields, missing `[labels]`,
    /// invalid label keys, unknown codes, or other string values return [`VisionError::BadPackage`].
    pub fn from_toml(text: &str) -> Result<ClassMap, VisionError> {
        let parsed: RawClassMap = toml::from_str(text).map_err(|err| {
            let line = err
                .span()
                .map_or(1, |span| line_number_at(text, span.start));
            VisionError::BadPackage(format!("invalid classes.toml at line {line}"))
        })?;

        let mut seen = BTreeSet::new();
        let mut labels = BTreeMap::new();
        for (key, value) in parsed.labels {
            if key.is_empty() || !key.bytes().all(|b| b.is_ascii_digit()) {
                return Err(VisionError::BadPackage(
                    "invalid label index in classes.toml".to_string(),
                ));
            }
            let label = key.parse::<u32>().map_err(|_| {
                VisionError::BadPackage("label index out of range in classes.toml".to_string())
            })?;
            if !seen.insert(label) {
                return Err(VisionError::BadPackage(format!(
                    "duplicate label index {label}"
                )));
            }
            match value {
                LabelValue::Keyword(word) if word == "ignore" => {}
                LabelValue::Keyword(_) => {
                    return Err(VisionError::BadPackage(format!(
                        "unknown label value for label {label}"
                    )));
                }
                LabelValue::Code(n) => {
                    let code = ClassCode::try_from(n).map_err(|_| {
                        VisionError::BadPackage(format!("unknown class code {n} for label {label}"))
                    })?;
                    if code == UNKNOWN {
                        return Err(VisionError::BadPackage(format!(
                            "class code 0 is not allowed for label {label}; use \"ignore\""
                        )));
                    }
                    if !is_builtin_class(code) {
                        return Err(VisionError::BadPackage(format!(
                            "unknown class code {code} for label {label}"
                        )));
                    }
                    labels.insert(label, code);
                }
            }
        }

        Ok(ClassMap { labels })
    }

    /// Returns the Spywake class code for `label`, or `None` if ignored or unmapped.
    pub fn map(&self, label: u32) -> Option<ClassCode> {
        self.labels.get(&label).copied()
    }

    /// Drops detections below `min_confidence` and unmapped labels, preserving input order.
    ///
    /// Detections with `confidence >= min_confidence` are kept; detections with non-finite
    /// confidence (such as `NaN` or infinity) are dropped, and a `NaN` `min_confidence` drops all
    /// detections.
    pub fn apply(&self, raw: &[RawDetection], min_confidence: f32) -> Vec<(Rect, f32, ClassCode)> {
        let mut out = Vec::new();
        for det in raw {
            if !det.confidence.is_finite()
                || det.confidence < min_confidence
                || min_confidence.is_nan()
            {
                continue;
            }
            if let Some(code) = self.map(det.label) {
                out.push((det.rect, det.confidence, code));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_toml_supports_ignore_and_empty_labels() {
        let map = ClassMap::from_toml("[labels]\n1 = 1\n62 = \"ignore\"\n").unwrap();
        assert_eq!(map.map(1), Some(1));
        assert_eq!(map.map(62), None);

        let empty = ClassMap::from_toml("[labels]\n").unwrap();
        assert_eq!(empty.map(1), None);
    }

    #[test]
    fn from_toml_rejects_bad_inputs() {
        for bad in [
            "",
            "[other]\n1 = 1\n",
            "[labels]\n1 = 1\nextra = true\n",
            "[labels]\n\"+1\" = 1\n",
            "[labels]\n\"-1\" = 1\n",
            "[labels]\nabc = 1\n",
            "[labels]\n1 = \"drop\"\n",
            "[labels]\n1 = -1\n",
            "[labels]\n1 = 70000\n",
            "[labels]\n1 = 1\n01 = 2\n",
        ] {
            assert!(
                matches!(ClassMap::from_toml(bad), Err(VisionError::BadPackage(_))),
                "expected BadPackage for {bad:?}"
            );
        }
    }

    #[test]
    fn apply_handles_boundary_and_non_finite_confidence() {
        let map = ClassMap::from_toml("[labels]\n1 = 1\n").unwrap();
        let rect = Rect::new(0.1, 0.1, 0.2, 0.2).unwrap();
        let raw = vec![
            RawDetection {
                rect,
                confidence: 0.5,
                label: 1,
            },
            RawDetection {
                rect,
                confidence: f32::NAN,
                label: 1,
            },
            RawDetection {
                rect,
                confidence: f32::INFINITY,
                label: 1,
            },
        ];
        assert_eq!(map.apply(&raw, 0.5), vec![(rect, 0.5, 1)]);
        assert!(map.apply(&raw, f32::NAN).is_empty());
    }
}
