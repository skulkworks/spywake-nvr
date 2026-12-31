//! Whether events can be searched in words (`search` in the installation's analysis settings).
//!
//! It follows the stills fields' rules ([`crate::stills`]): PUT /analysis writes it only with `?fields=search`, and must
//! then carry it; without, it is kept whatever the body says. Backup schema 2 carries it as an optional member, which an
//! import that leaves it out keeps; schemas 0 and 1 never do.
use super::*;
use serde_json::{Value, json};
use sw_api::PutBackup;

/// Its key in the analysis settings, and the name that opts in to writing it.
pub(crate) const KEY: &str = "search";

impl Authorized<'_> {
    /// The body of a PUT /analysis with `search` settled: as sent when `opted`, otherwise the stored value.
    pub(crate) fn search_field(
        &self,
        kind: ResourceKind,
        mut input: Value,
        opted: bool,
    ) -> Result<Value> {
        let (ResourceKind::Analysis, Some(body)) = (kind, input.as_object_mut()) else {
            return Ok(input);
        };
        if !opted {
            let stored: sw_api::AnalysisSettings =
                items::value(self.tx, "analysis", self.installation.as_str())?
                    .unwrap_or_else(super::policy::default_analysis_settings);
            body.insert(KEY.into(), json!(stored.search));
        } else if !body
            .get(KEY)
            .is_some_and(|s| s.get("enabled").is_some_and(Value::is_boolean))
        {
            return Err(Error::Detail {
                code: "malformed",
                message:
                    "With fields=search, PUT /analysis carries search with enabled, true or false."
                        .into(),
                field: Some("search.enabled".into()),
            });
        }
        Ok(input)
    }

    /// Owner only, at the server's start on a Mac: the first time on this database, turns search off where there is no
    /// Neural Engine, which it is on by itself for. A choice made afterwards stands. Returns whether anything changed.
    pub fn settle_search(&self, neural_engine: bool) -> Result<bool> {
        if self.session.principal_id != *self.installation {
            return Err(Error::Rule("forbidden"));
        }
        let Some(item) = self.raw_item(ResourceKind::Analysis, self.installation)? else {
            return Ok(false);
        };
        let first = self.tx.execute(
            "INSERT OR IGNORE INTO control_once(name) VALUES('search')",
            [],
        )? > 0;
        if !first || neural_engine {
            return Ok(false);
        }
        let mut settings: sw_api::AnalysisSettings = serde_json::from_value(item.value)?;
        settings.search.enabled = false;
        self.save(
            "analysis",
            self.installation,
            super::resources::next_version(item.version)?,
            settings,
        )?;
        Ok(true)
    }
}

/// Omission keeps: an `[analysis]` table that leaves it out keeps the server's.
pub(crate) fn keep_omitted(table: &mut toml::Table, before: &PutBackup) {
    if let Some(analysis) = table
        .get_mut("analysis")
        .and_then(toml::Value::as_table_mut)
        && !analysis.contains_key(KEY)
        && let Some(search) = before
            .analysis
            .as_ref()
            .and_then(|a| a.search)
            .and_then(|s| toml::Value::try_from(s).ok())
    {
        analysis.insert(KEY.into(), search);
    }
}

/// Leaves it out of a schema 0 or 1 export.
pub(crate) fn strip(table: &mut toml::Table) {
    if let Some(analysis) = table
        .get_mut("analysis")
        .and_then(toml::Value::as_table_mut)
    {
        analysis.remove(KEY);
    }
}

/// Schemas 0 and 1 don't have it: there it is malformed.
pub(crate) fn refuse_in_old_schema(table: &toml::Table) -> Result<()> {
    let analysis = table.get("analysis").and_then(toml::Value::as_table);
    if analysis.is_some_and(|a| a.contains_key(KEY)) {
        return Err(Error::Detail {
            code: "malformed",
            message: "The search setting is in backup schema 2 only.".into(),
            field: Some("analysis.search".into()),
        });
    }
    Ok(())
}
