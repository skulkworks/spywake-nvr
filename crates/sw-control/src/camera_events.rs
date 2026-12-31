//! Camera-reported ONVIF event settings (`camera_events` per camera and `[camera_events.topics]` overrides,
//! capability `incidents.camera_events`).
//!
//! - Each camera carries `camera_events: off | observe | incidents | hint` (default `off`) inside its camera item beside
//!   `state`. A `PUT /cameras/{id}` may carry it; omitting it keeps the camera's stored value (`off` for a new camera).
//! - Optional `[camera_events.topics]` overrides live in `control_camera_events` and are carried in backup schema 2
//!   only; schemas 0 and 1 strip them on export and refuse them on import.
use super::*;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use sw_api::{
    CameraEventTopicMapping, CameraEventTopicRule, CameraEventsMode, Id,
    PutCameraEventTopicMapping, PutCameraEventsConfig,
};

/// Valid target kinds for `[camera_events.topics]` entries.
const VALID_KINDS: &[&str] = &[
    "motion",
    "person",
    "vehicle",
    "line_crossing",
    "intrusion",
    "ignore",
];

/// Resolved camera-events subscription configuration for one camera.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraEventsTarget {
    /// Public camera identity.
    pub camera: Id,
    /// Archive / CLI stream key.
    pub archive_name: String,
    /// Whether the camera is enabled (`state != disabled`).
    pub enabled: bool,
    /// Configured camera-events mode.
    pub mode: CameraEventsMode,
    /// Device management URL, when configured.
    pub management_url: Option<String>,
    /// Selected management driver, when configured.
    pub management_driver: Option<String>,
    /// Opaque local vault reference for the camera's login, when configured and present.
    pub credential: Option<String>,
    /// Both stream endpoint identities and the vault reference bound to the shared camera login gate.
    pub auth_config: String,
    /// True when the camera references a credential whose secret is missing from the vault.
    pub missing_login: bool,
}

/// Complete camera-events configuration snapshot for the running server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraEventsPlan {
    /// Configuration version at this snapshot.
    pub version: u64,
    /// Whether runtime tasks should be active.
    pub running: bool,
    /// Configured topic overrides (`[camera_events.topics]`).
    pub topics: BTreeMap<String, CameraEventTopicMapping>,
    /// All configured cameras and their camera-events settings.
    pub cameras: Vec<CameraEventsTarget>,
}

/// The `camera_events` mode a stored camera value holds, defaulting to `off`.
pub(crate) fn stored_mode(value: &Value) -> CameraEventsMode {
    value
        .get("camera_events")
        .and_then(Value::as_str)
        .and_then(CameraEventsMode::parse)
        .unwrap_or(CameraEventsMode::Off)
}

/// A stored camera value without `camera_events`, for `PutBackup` / schema 0 & 1 handling.
pub(crate) fn without_camera_events(mut value: Value) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.remove("camera_events");
    }
    value
}

/// Writes `camera_events` into a camera JSON value.
pub(crate) fn set_mode(value: &mut Value, mode: CameraEventsMode) {
    value["camera_events"] = json!(mode.as_str());
}

/// Takes and validates an optional `camera_events` field from a `PUT /cameras/{id}` body.
pub(crate) fn take_requested_mode(input: &mut Value) -> Result<Option<CameraEventsMode>> {
    let Some(raw) = input
        .as_object_mut()
        .and_then(|o| o.remove("camera_events"))
    else {
        return Ok(None);
    };
    let mode = raw
        .as_str()
        .and_then(CameraEventsMode::parse)
        .ok_or_else(|| Error::Detail {
            code: "malformed",
            message: "camera_events must be off, observe, incidents or hint".to_owned(),
            field: Some("camera_events".to_owned()),
        })?;
    Ok(Some(mode))
}

/// Refuses `camera_events` (top-level or on any camera) in schema 0 and schema 1 backups.
pub(crate) fn refuse_in_old_schema(table: &toml::Table) -> Result<()> {
    if table.contains_key("camera_events") {
        return Err(Error::Rule("malformed"));
    }
    if table
        .get("cameras")
        .and_then(toml::Value::as_table)
        .is_some_and(|cameras| {
            cameras.values().any(|entry| {
                entry
                    .as_table()
                    .is_some_and(|entry| entry.contains_key("camera_events"))
            })
        })
    {
        return Err(Error::Rule("malformed"));
    }
    Ok(())
}

/// Extracts and validates optional `camera_events` fields from each camera entry in a schema 2 backup.
pub(crate) fn take_backup_modes(table: &mut toml::Table) -> Result<BTreeMap<Id, CameraEventsMode>> {
    let mut requested = BTreeMap::new();
    let Some(cameras) = table.get_mut("cameras").and_then(toml::Value::as_table_mut) else {
        return Ok(requested);
    };
    for (id, entry) in cameras.iter_mut() {
        let Some(entry) = entry.as_table_mut() else {
            continue;
        };
        let Some(raw) = entry.remove("camera_events") else {
            continue;
        };
        let key = Id::try_from(id.clone())
            .map(String::from)
            .unwrap_or_else(|_| "<invalid>".into());
        let field = Some(format!("cameras.{key}.camera_events"));
        let mode = raw
            .as_str()
            .and_then(CameraEventsMode::parse)
            .ok_or_else(|| Error::Detail {
                code: "malformed",
                message: "A camera's camera_events must be off, observe, incidents or hint.".into(),
                field,
            })?;
        requested.insert(
            Id::try_from(id.clone()).map_err(|_| Error::Rule("malformed"))?,
            mode,
        );
    }
    Ok(requested)
}

/// Validates `[camera_events.topics]` overrides from a schema 2 backup import.
pub(crate) fn validate_topics(
    cfg: &PutCameraEventsConfig,
) -> Result<BTreeMap<String, CameraEventTopicMapping>> {
    let mut out = BTreeMap::new();
    for (topic, mapping) in &cfg.topics {
        let trimmed = topic.trim();
        if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(|c| c.is_control()) {
            return Err(Error::Detail {
                code: "invalid_value",
                message: "Topic keys must be 1 to 256 printable characters.".into(),
                field: Some("camera_events.topics".into()),
            });
        }
        let (kind, item) = match mapping {
            PutCameraEventTopicMapping::Kind(k) => (k.as_str(), None),
            PutCameraEventTopicMapping::Rule(r) => (r.kind.as_str(), r.item.as_deref()),
        };
        if !VALID_KINDS.contains(&kind) {
            return Err(Error::Detail {
                code: "invalid_value",
                message: "Topic kinds must be motion, person, vehicle, line_crossing, intrusion or ignore.".into(),
                field: Some("camera_events.topics".into()),
            });
        }
        let item_clean = match item {
            Some(name) => {
                let n = name.trim();
                if n.is_empty() || n.len() > 64 || n.chars().any(|c| c.is_control()) {
                    return Err(Error::Detail {
                        code: "invalid_value",
                        message: "Topic item names must be 1 to 64 printable characters.".into(),
                        field: Some("camera_events.topics".into()),
                    });
                }
                Some(n.to_owned())
            }
            None => None,
        };
        let converted = match item_clean {
            None => CameraEventTopicMapping::Kind(kind.to_owned()),
            Some(item_name) => CameraEventTopicMapping::Rule(CameraEventTopicRule {
                kind: kind.to_owned(),
                item: Some(item_name),
            }),
        };
        out.insert(trimmed.to_owned(), converted);
    }
    Ok(out)
}

/// Canonical ONVIF events endpoint key (`host:port`, lowercased host, default HTTP/HTTPS port).
pub fn events_endpoint_key(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let port = url.port_or_known_default()?;
    Some(format!("{host}:{port}"))
}

/// Refuses enabling `camera_events` on two cameras that share the same ONVIF endpoint (host and port).
pub(crate) fn check_unique_endpoints(
    backup: &sw_api::PutBackup,
    modes: &BTreeMap<Id, CameraEventsMode>,
) -> Result<()> {
    let mut seen: BTreeMap<String, Id> = BTreeMap::new();
    for (cam_id, cam) in &backup.cameras {
        if modes.get(cam_id).copied().unwrap_or_default() == CameraEventsMode::Off {
            continue;
        }
        let Some(mgmt) = &cam.management else {
            continue;
        };
        if mgmt.driver != "onvif" {
            continue;
        }
        let Some(key) = events_endpoint_key(&mgmt.url) else {
            continue;
        };
        if seen.insert(key, cam_id.clone()).is_some() {
            return Err(Error::Detail {
                code: "events_endpoint_taken",
                message: "Another camera already has camera events turned on for this ONVIF endpoint (host and port).".to_owned(),
                field: Some("camera_events".to_owned()),
            });
        }
    }
    Ok(())
}

impl Authorized<'_> {
    /// The `camera_events` mode of every configured camera.
    pub(crate) fn camera_events_modes(&self) -> Result<BTreeMap<Id, CameraEventsMode>> {
        let mut q = self.tx.prepare(
            "SELECT id,value FROM control_items WHERE kind='camera' AND value IS NOT NULL ORDER BY id",
        )?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.map(|r| {
            let (id, text) = r?;
            Ok((id.try_into()?, stored_mode(&serde_json::from_str(&text)?)))
        })
        .collect()
    }

    /// Reads the stored `[camera_events.topics]` overrides.
    pub fn camera_events_topics(&self) -> Result<BTreeMap<String, CameraEventTopicMapping>> {
        let raw: Option<String> = self
            .tx
            .query_row(
                "SELECT topics FROM control_camera_events WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        match raw {
            Some(text) => Ok(serde_json::from_str(&text)?),
            None => Ok(BTreeMap::new()),
        }
    }

    /// Replaces the stored `[camera_events.topics]` overrides.
    pub(crate) fn set_camera_events_topics(
        &self,
        topics: &BTreeMap<String, CameraEventTopicMapping>,
    ) -> Result<()> {
        let encoded = serde_json::to_string(topics)?;
        self.tx.execute(
            "INSERT INTO control_camera_events(singleton, topics) VALUES(1, ?) \
             ON CONFLICT(singleton) DO UPDATE SET topics=excluded.topics",
            [encoded],
        )?;
        Ok(())
    }

    /// Reads the persistent write-ahead PullPoint `lease_until_ms` for an ONVIF `endpoint` key (`0` if none).
    pub fn camera_events_lease_until(&self, endpoint: &str) -> Result<i64> {
        self.admin()?;
        Ok(self
            .tx
            .query_row(
                "SELECT lease_until_ms FROM control_camera_events_gate WHERE endpoint=?1",
                [endpoint],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }

    /// Write-ahead: reserve a possible live PullPoint lease for an ONVIF `endpoint` key until at
    /// least `until_ms` (Unix epoch milliseconds) BEFORE sending `CreatePullPointSubscription` or `Renew`.
    pub fn camera_events_reserve_lease(&self, endpoint: &str, until_ms: i64) -> Result<()> {
        self.admin()?;
        self.tx.execute(
            "INSERT INTO control_camera_events_gate(endpoint, lease_until_ms) VALUES(?1, ?2) \
             ON CONFLICT(endpoint) DO UPDATE SET lease_until_ms=max(lease_until_ms, excluded.lease_until_ms)",
            params![endpoint, until_ms],
        )?;
        Ok(())
    }

    /// Clear `lease_until_ms` to `0` for an ONVIF `endpoint` key after a confirmed `UnsubscribeResponse`.
    pub fn camera_events_clear_lease(&self, endpoint: &str) -> Result<()> {
        self.admin()?;
        self.tx.execute(
            "DELETE FROM control_camera_events_gate WHERE endpoint=?1",
            [endpoint],
        )?;
        Ok(())
    }

    /// Complete camera-events subscription snapshot for the running server.
    pub fn camera_events_plan(&self) -> Result<CameraEventsPlan> {
        self.admin()?;
        let version = self.config_version()?;
        let running: i64 = self.tx.query_row(
            "SELECT running FROM control_runtime WHERE singleton=1",
            [],
            |r| r.get(0),
        )?;
        let topics = self.camera_events_topics()?;
        let mut vaults = BTreeMap::<String, String>::new();
        {
            let mut q = self
                .tx
                .prepare("SELECT id,ref FROM control_vault WHERE kind='credential'")?;
            let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for r in rows {
                let (id, vref) = r?;
                vaults.insert(id, vref);
            }
        }
        let mut archives = BTreeMap::<String, String>::new();
        {
            let mut q = self
                .tx
                .prepare("SELECT camera,stream_name FROM control_archives")?;
            let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for r in rows {
                let (cam, name) = r?;
                archives.insert(cam, name);
            }
        }
        let mut q = self.tx.prepare(
            "SELECT id,value FROM control_items WHERE kind='camera' AND value IS NOT NULL ORDER BY id",
        )?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut cameras = Vec::new();
        for r in rows {
            let (id_str, text) = r?;
            let val: Value = serde_json::from_str(&text)?;
            let camera: Id = id_str.clone().try_into()?;
            let archive_name = archives
                .get(&id_str)
                .cloned()
                .unwrap_or_else(|| id_str.clone());
            let enabled = super::states::stored_state(&val) != sw_api::CameraState::Disabled;
            let mode = stored_mode(&val);
            let management_url = val
                .get("management")
                .and_then(|m| m.get("url"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let management_driver = val
                .get("management")
                .and_then(|m| m.get("driver"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let cred_id = val
                .get("credential_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let (credential, missing_login) = match cred_id.as_deref() {
                Some(cid) => match vaults.get(cid) {
                    Some(r) => (Some(r.clone()), false),
                    None => (None, true),
                },
                None => (None, false),
            };
            let main_ep = val
                .get("endpoints")
                .and_then(|e| e.get("main"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let sub_ep = val
                .get("endpoints")
                .and_then(|e| e.get("sub"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let auth_config =
                super::recording::login_fingerprint_parts(&main_ep, &sub_ep, &credential)?;
            cameras.push(CameraEventsTarget {
                camera,
                archive_name,
                enabled,
                mode,
                management_url,
                management_driver,
                credential,
                auth_config,
                missing_login,
            });
        }
        Ok(CameraEventsPlan {
            version,
            running: running != 0,
            topics,
            cameras,
        })
    }
}
