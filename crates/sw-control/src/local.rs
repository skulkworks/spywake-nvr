//! Compatibility with the recorder CLI's physical stream names and existing vault.
use super::*;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use sw_api::{Id, PutBackup, PutCamera};

/// A credential that an import would drop, along with the keys of active cameras using it.
#[derive(Debug, PartialEq, Eq)]
pub struct DroppedCredential {
    /// Credential display name (never its username or secret).
    pub name: String,
    /// Keys of active cameras currently referencing this credential.
    pub cameras: Vec<String>,
}

/// Outcome of a local CLI configuration import.
#[derive(Debug, PartialEq, Eq)]
pub enum LocalImport {
    /// Import succeeded; returns vault references of credentials dropped by the import.
    Applied(Vec<String>),
    /// Import was refused because it leaves out cameras the server has (their keys): an import never removes a
    /// camera, with or without `--replace`.
    WouldRemoveCameras(Vec<String>),
    /// Import was refused because it would drop one or more credentials without `--replace`.
    WouldRemoveCredentials(Vec<DroppedCredential>),
    /// Import was refused because `[camera_keys]` gave an existing camera a different key.
    CameraKeyChanged {
        /// Existing camera ID.
        camera: Id,
        /// Existing key stored in the database.
        current: String,
        /// Different key supplied in the import file.
        requested: String,
    },
    /// Import was refused because `[camera_keys]` listed the same key more than once.
    DuplicateCameraKey {
        /// The duplicated camera key.
        key: String,
    },
    /// Import was refused because `[camera_keys]` named a camera ID absent from `[cameras]`.
    UnknownCameraKeyTarget {
        /// Camera ID absent from `[cameras]`.
        camera: Id,
        /// Camera key assigned to that ID.
        key: String,
    },
    /// Import was refused because `[camera_keys]` used a key belonging to another live camera.
    CameraKeyInUse {
        /// The conflicting camera key.
        key: String,
        /// The live camera ID that already owns the key.
        camera: String,
    },
    /// Import was refused because `[camera_keys]` reused a key from a removed camera.
    CameraKeyRetired {
        /// The retired camera key.
        key: String,
    },
    /// Import was refused because `[server]` changed the footage or index path.
    ServerPathChanged {
        /// Which path differed (`"footage"`, `"index"`, or `"footage and index"`).
        which: &'static str,
    },
    /// Import was refused because it would lower the footage cap below what is in use without `--replace`.
    QuotaBelowUse {
        /// Requested footage cap in bytes.
        cap: u64,
        /// Bytes currently in use.
        used: u64,
    },
}

/// Server-level settings carried alongside the v0 backup in CLI exports.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalServerConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    footage: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    index: Option<PathBuf>,
    listen: std::net::SocketAddr,
    segment_seconds: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quota_bytes: Option<u64>,
}

/// Smallest footage cap allowed by the CLI (1 GB in powers of 1000).
pub const MIN_QUOTA_BYTES: u64 = 1_000_000_000;

/// Largest footage cap the CLI accepts: the API's exact integer limit (2^53-1 bytes, [`sw_api::MAX_EXACT`]), so
/// `GET /server-settings` can always report it.
pub const MAX_QUOTA_BYTES: u64 = sw_api::MAX_EXACT as u64;

/// Parse a CLI byte size: a whole number followed by `MB`, `GB`, or `TB` (powers of 1000, no space, case ignored),
/// or `none`. Does not enforce the minimum cap.
pub fn parse_size(text: &str) -> Result<Option<u64>> {
    if text.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    if text.len() < 3 || !text.is_ascii() {
        return Err(Error::Rule("invalid_quota_format"));
    }
    let split = text.len() - 2;
    let (digits, unit) = text.split_at(split);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Rule("invalid_quota_format"));
    }
    let multiplier: u64 = if unit.eq_ignore_ascii_case("mb") {
        1_000_000
    } else if unit.eq_ignore_ascii_case("gb") {
        1_000_000_000
    } else if unit.eq_ignore_ascii_case("tb") {
        1_000_000_000_000
    } else {
        return Err(Error::Rule("invalid_quota_format"));
    };
    let count: u64 = digits.parse().map_err(|_| Error::Rule("quota_too_large"))?;
    let bytes = count
        .checked_mul(multiplier)
        .filter(|&b| b <= MAX_QUOTA_BYTES)
        .ok_or(Error::Rule("quota_too_large"))?;
    Ok(Some(bytes))
}

/// The one check of a footage cap being set, by the CLI's setter and by both import formats (the legacy `[server]`
/// format before the first start too): at least [`MIN_QUOTA_BYTES`] and at most [`MAX_QUOTA_BYTES`]. A cap already
/// stored is never checked again here: one above the limit stays readable.
pub fn check_quota(quota_bytes: Option<u64>) -> Result<()> {
    match quota_bytes {
        Some(b) if b < MIN_QUOTA_BYTES => Err(Error::Rule("quota_too_small")),
        Some(b) if b > MAX_QUOTA_BYTES => Err(Error::Rule("quota_too_large")),
        _ => Ok(()),
    }
}

/// Parse and validate a footage cap: `none` or at least 1 GB.
pub fn parse_quota(text: &str) -> Result<Option<u64>> {
    let size = parse_size(text)?;
    check_quota(size)?;
    Ok(size)
}

/// Whether `c` is a control, invisible, line/paragraph separator, or direction-changing character
/// disallowed in CLI display names and replaced with `?` when printing `camera list --long`.
pub fn is_unprintable_display_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
        )
}

/// Replace any control, invisible, separator, or direction-changing character in a display name with `?`.
pub fn sanitize_display_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if is_unprintable_display_char(c) {
                '?'
            } else {
                c
            }
        })
        .collect()
}

/// Validate a CLI display name: 1 to 64 characters after trimming, with at least one non-whitespace
/// character and no control, invisible, separator, or direction-changing characters.
pub fn valid_display_name(text: &str) -> Result<&str> {
    if text.chars().any(is_unprintable_display_char) {
        return Err(Error::Rule("unprintable_display_name"));
    }
    let trimmed = text.trim();
    let count = trimmed.chars().count();
    if count == 0 || count > 64 || !trimmed.chars().any(|c| !c.is_whitespace()) {
        return Err(Error::Rule("invalid_display_name"));
    }
    Ok(trimmed)
}

impl Authorized<'_> {
    fn owner(&self) -> Result<()> {
        if self.session.principal_id != *self.installation {
            return Err(Error::Rule("forbidden"));
        }
        Ok(())
    }
    /// Create a camera from a CLI archive key, optional display name, and endpoints. An optional private vault reference was written by the local owner.
    pub fn add_local_camera(
        &mut self,
        key: &str,
        display_name: Option<&str>,
        main: &str,
        sub: &str,
        credential: Option<(&str, &str)>,
    ) -> Result<Id> {
        self.owner()?;
        sw_media::StreamKey::new(key, sw_media::StreamKind::Main)
            .map_err(|_| Error::Rule("invalid_camera_key"))?;
        let label = match display_name {
            Some(text) => valid_display_name(text)?,
            None => key,
        };
        let existing: Option<bool> = self
            .tx
            .query_row(
                "SELECT i.value IS NOT NULL FROM control_archives a LEFT JOIN control_items i ON i.kind='camera' AND i.id=a.camera WHERE a.stream_name=?",
                [key],
                |r| r.get(0),
            )
            .optional()?;
        match existing {
            Some(true) => return Err(Error::Rule("already_exists")),
            Some(false) => return Err(Error::Rule("retired_id")),
            None => {}
        }
        let camera = Id::try_from(key.to_owned()).or_else(|_| id())?;
        let credentials = if let Some((username, reference)) = credential {
            let cid = id()?;
            self.save(
                "credential",
                &cid,
                1,
                json!({"name":key,"username":username}),
            )?;
            self.tx.execute(
                "INSERT INTO control_vault VALUES('credential',?,?)",
                params![cid.as_str(), reference],
            )?;
            Some(cid)
        } else {
            None
        };
        self.claim_archive(&camera, key, "key")?;
        let value = json!({"name":label,"enabled":true,"credential_id":credentials,"endpoints":{"main":main,"sub":sub},"settings":{"main":[],"sub":[]}});
        self.put_resource(ResourceKind::Camera, &camera, Condition::Create, value)?;
        Ok(camera)
    }
    /// Change only the display name of an active camera, leaving its archive key and other settings intact.
    pub fn rename_local_camera(&mut self, key: &str, display_name: &str) -> Result<Id> {
        self.owner()?;
        let label = valid_display_name(display_name)?;
        let id: Id = self
            .tx
            .query_row(
                "SELECT camera FROM control_archives WHERE stream_name=?1 OR camera=?1",
                [key],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .ok_or(Error::Rule("not_found"))?
            .try_into()?;
        let mut item = self.resource(ResourceKind::Camera, &id)?;
        item.value = super::states::without_state(item.value);
        item.value["name"] = json!(label);
        self.put_resource(
            ResourceKind::Camera,
            &id,
            Condition::Match(item.version.into()),
            item.value,
        )?;
        Ok(id)
    }
    /// A configured camera by its archive key (or ID): its ID, key and display name.
    pub fn local_camera(&self, name: &str) -> Result<(Id, String, String)> {
        self.owner()?;
        let (id, key): (String, String) = self
            .tx
            .query_row(
                "SELECT a.camera,a.stream_name FROM control_archives a JOIN control_items i \
                 ON i.kind='camera' AND i.id=a.camera AND i.value IS NOT NULL \
                 WHERE a.stream_name=?1 OR a.camera=?1",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or(Error::Rule("not_found"))?;
        let id: Id = id.try_into()?;
        let item = self.resource(ResourceKind::Camera, &id)?;
        let display = item.value["name"].as_str().unwrap_or(&key).to_owned();
        Ok((id, key, display))
    }
    /// The credential a camera's settings name, read before `camera remove --purge` removes it.
    pub fn camera_credential(&self, camera: &Id) -> Result<Option<Id>> {
        self.owner()?;
        let item = self.resource(ResourceKind::Camera, camera)?;
        let camera: PutCamera = serde_json::from_value(super::states::without_state(item.value))?;
        Ok(camera.credential_id)
    }

    /// After `camera remove --purge` has removed a camera: its credential, once no camera names it, is deleted as the
    /// CLI's `camera remove` always did (a camera added with `--username` has a credential of its own). Returns the
    /// vault reference whose file the caller deletes. A credential still named elsewhere is kept.
    pub fn drop_unshared_credential(&mut self, credential: &Id) -> Result<Option<String>> {
        self.owner()?;
        let shared=self.tx.query_row("SELECT EXISTS(SELECT 1 FROM control_items WHERE kind='camera' AND json_extract(value,'$.credential_id')=?)",[credential.as_str()],|r|r.get::<_,bool>(0))?;
        let Some(meta) = self.raw_item(ResourceKind::Credential, credential)? else {
            return Ok(None);
        };
        if shared {
            return Ok(None);
        }
        let reference = self
            .tx
            .query_row(
                "SELECT ref FROM control_vault WHERE kind='credential' AND id=?",
                [credential.as_str()],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        match self.delete_resource(
            ResourceKind::Credential,
            credential,
            Condition::Match(meta.version.into()),
        ) {
            Ok(_) => Ok(reference),
            Err(Error::Rule("in_use")) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// `spywake camera remove <key>` without `--purge`: refused, naming the command that removes the camera and
    /// deletes its footage and events. Nothing changes.
    pub fn remove_local_camera(&mut self, name: &str) -> Result<()> {
        let (_, key, display) = self.local_camera(name)?;
        Err(Error::Detail {
            code: "use_remove_action",
            message: format!(
                "To remove {display} and delete its footage and events, run spywake camera remove --purge {key}."
            ),
            field: None,
        })
    }
    /// List active archive prefixes, retaining the original CLI's output format.
    pub fn local_cameras(&self) -> Result<Vec<String>> {
        self.owner()?;
        let mut q=self.tx.prepare("SELECT stream_name FROM control_archives JOIN control_items ON camera=id WHERE kind='camera' AND value IS NOT NULL ORDER BY stream_name")?;
        Ok(q.query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
    /// List active archive keys with their display names.
    pub fn local_cameras_with_names(&self) -> Result<Vec<(String, String)>> {
        self.owner()?;
        let mut q = self.tx.prepare(
            "SELECT a.stream_name, coalesce(json_extract(i.value,'$.name'), a.stream_name) \
             FROM control_archives a JOIN control_items i ON a.camera=i.id \
             WHERE i.kind='camera' AND i.value IS NOT NULL ORDER BY a.stream_name",
        )?;
        Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }
    /// Read the stored server settings row when present in this database.
    pub fn local_settings(&self) -> Result<Option<recorder::Settings>> {
        let has_table: bool = self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='settings')",
            [],
            |r| r.get(0),
        )?;
        if !has_table {
            return Ok(None);
        }
        let raw: Option<String> = self
            .tx
            .query_row("SELECT value FROM settings WHERE id=1", [], |r| r.get(0))
            .optional()?;
        raw.map(|text| toml::from_str(&text).map_err(|_| Error::Unavailable))
            .transpose()
    }
    /// Update the installation's footage cap and bump the configuration version so a running server applies it.
    pub fn set_local_quota(&mut self, quota_bytes: Option<u64>) -> Result<()> {
        self.owner()?;
        check_quota(quota_bytes)?;
        let mut settings = self.local_settings()?.ok_or(Error::Unavailable)?;
        settings.quota_bytes = quota_bytes;
        let encoded = toml::to_string(&settings).map_err(|_| Error::Unavailable)?;
        self.tx
            .execute("UPDATE settings SET value=? WHERE id=1", [encoded])?;
        self.bump_config()?;
        Ok(())
    }
    /// The footage cap and the footage location it applies to, from the current configuration (`GET
    /// /server-settings`): the configured footage location whose directory is the default footage directory, as the
    /// recording plan applies the cap ([`Self::recording_plan`]), or `None` when there is none. Admin only.
    pub fn footage_cap(&self) -> Result<(Option<u64>, Option<Id>)> {
        self.admin()?;
        let settings = self.local_settings()?.ok_or(Error::Unavailable)?;
        let location = self
            .backup()?
            .storage
            .into_iter()
            .find(|(_, s)| {
                matches!(s.purpose, sw_api::StoragePurpose::Footage)
                    && std::path::Path::new(&s.directory) == settings.footage
            })
            .map(|(id, _)| id);
        Ok((settings.quota_bytes, location))
    }
    /// Recheck and initialize a previously configured legacy footage directory when the owner requests it.
    pub fn initialize_local_volume(&mut self, path: &Path) -> Result<()> {
        self.owner()?;
        let backup = self.backup()?;
        let (id, storage) = backup
            .storage
            .iter()
            .find(|(_, s)| Path::new(&s.directory) == path)
            .ok_or(Error::Rule("invalid_value"))?;
        let current = self.resource(ResourceKind::Storage, id)?;
        self.put_resource(
            ResourceKind::Storage,
            id,
            Condition::Match(current.version.into()),
            serde_json::to_value(storage)?,
        )?;
        Ok(())
    }
}

impl Authorized<'_> {
    /// Export the full CLI configuration: the v0 backup plus server settings (including the footage cap)
    /// and active camera keys so a round trip rebuilds the exact same configuration.
    pub fn export_local_config(&self) -> Result<String> {
        self.owner()?;
        let mut table = super::stills::schema_0(&self.backup()?)?;
        if let Some(settings) = self.local_settings()? {
            let server = LocalServerConfig {
                footage: Some(settings.footage),
                index: Some(settings.index),
                listen: settings.listen,
                segment_seconds: settings.segment_seconds,
                quota_bytes: settings.quota_bytes,
            };
            table.insert(
                "server".into(),
                toml::Value::try_from(&server).map_err(|_| Error::Unavailable)?,
            );
        }
        let mut keys = toml::Table::new();
        let mut q = self.tx.prepare(
            "SELECT a.camera, a.stream_name FROM control_archives a \
             JOIN control_items i ON a.camera=i.id \
             WHERE i.kind='camera' AND i.value IS NOT NULL ORDER BY a.camera",
        )?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (id, key) = row?;
            keys.insert(id, toml::Value::String(key));
        }
        table.insert("camera_keys".into(), toml::Value::Table(keys));
        toml::to_string_pretty(&table).map_err(|_| Error::Unavailable)
    }

    /// Import a CLI configuration file (either v0 format with optional `[server]` and `[camera_keys]`
    /// or the legacy `[server]` + `[[cameras]]` format). Refuses changing `[server]` footage/index paths,
    /// rekeying existing cameras, leaving out a camera the server has (always), or dropping credentials or lowering
    /// the cap below `used_bytes` without `replace`.
    pub fn import_local_config(
        &mut self,
        text: &str,
        replace: bool,
        used_bytes: u64,
    ) -> Result<LocalImport> {
        self.owner()?;
        let mut table: toml::Table = toml::from_str(text).map_err(|_| Error::Rule("malformed"))?;
        if !table.contains_key("schema_version") && table.contains_key("server") {
            return self.import_local_recorder_checked(text, replace, used_bytes);
        }
        let existing_settings = self.local_settings()?;
        let server = match table.remove("server") {
            Some(val) => {
                let s: LocalServerConfig = val.try_into().map_err(|_| Error::Rule("malformed"))?;
                if s.footage.as_ref().is_some_and(|p| !p.is_absolute())
                    || s.index.as_ref().is_some_and(|p| !p.is_absolute())
                    || !s.listen.ip().is_loopback()
                    || s.listen.port() == 0
                    || !(1..=86400).contains(&s.segment_seconds)
                {
                    return Err(Error::Rule("invalid_value"));
                }
                check_quota(s.quota_bytes)?;
                if let Some(current) = &existing_settings {
                    let footage_changed = s.footage.as_ref().is_some_and(|p| p != &current.footage);
                    let index_changed = s.index.as_ref().is_some_and(|p| p != &current.index);
                    match (footage_changed, index_changed) {
                        (true, true) => {
                            return Ok(LocalImport::ServerPathChanged {
                                which: "footage and index",
                            });
                        }
                        (true, false) => {
                            return Ok(LocalImport::ServerPathChanged { which: "footage" });
                        }
                        (false, true) => {
                            return Ok(LocalImport::ServerPathChanged { which: "index" });
                        }
                        (false, false) => {}
                    }
                    if let Some(new_cap) = s.quota_bytes
                        && new_cap < used_bytes
                        && current.quota_bytes.is_none_or(|old| new_cap < old)
                        && !replace
                    {
                        return Ok(LocalImport::QuotaBelowUse {
                            cap: new_cap,
                            used: used_bytes,
                        });
                    }
                }
                Some(s)
            }
            None => None,
        };
        let camera_keys: Option<BTreeMap<Id, String>> = match table.remove("camera_keys") {
            Some(val) => {
                let map: BTreeMap<Id, String> =
                    val.try_into().map_err(|_| Error::Rule("malformed"))?;
                let mut seen = HashSet::new();
                for key in map.values() {
                    sw_media::StreamKey::new(key, sw_media::StreamKind::Main)
                        .map_err(|_| Error::Rule("invalid_camera_key"))?;
                    if !seen.insert(key.to_ascii_lowercase()) {
                        return Ok(LocalImport::DuplicateCameraKey { key: key.clone() });
                    }
                }
                Some(map)
            }
            None => None,
        };
        let clean_toml = toml::to_string(&table).map_err(|_| Error::Unavailable)?;
        // The shared decoder, as the import itself reads it: a schema 2 file's `"any"` is null.
        let next: PutBackup = super::record_classes::backup_from_toml(table.clone())?;
        if let Some(map) = &camera_keys {
            for (id, key) in map {
                if !next.cameras.contains_key(id) {
                    return Ok(LocalImport::UnknownCameraKeyTarget {
                        camera: id.clone(),
                        key: key.clone(),
                    });
                }
            }
        }
        let mut new_keys = Vec::new();
        if let Some(map) = &camera_keys {
            for (cid, key) in map {
                let current: Option<String> = self
                    .tx
                    .query_row(
                        "SELECT stream_name FROM control_archives WHERE camera=?",
                        [cid.as_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(existing_key) = current {
                    if existing_key != *key {
                        return Ok(LocalImport::CameraKeyChanged {
                            camera: cid.clone(),
                            current: existing_key,
                            requested: key.clone(),
                        });
                    }
                    continue;
                }
                let owner: Option<(String, bool)> = self
                    .tx
                    .query_row(
                        "SELECT a.camera, i.value IS NOT NULL FROM control_archives a \
                         LEFT JOIN control_items i ON i.kind='camera' AND i.id=a.camera \
                         WHERE a.stream_name=?",
                        [key],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((other_camera, live)) = owner {
                    if live {
                        return Ok(LocalImport::CameraKeyInUse {
                            key: key.clone(),
                            camera: other_camera,
                        });
                    }
                    return Ok(LocalImport::CameraKeyRetired { key: key.clone() });
                }
                new_keys.push((cid, key));
            }
        }
        let removed = self.cameras_removed_by_ids(&next.cameras)?;
        if !removed.is_empty() {
            return Ok(LocalImport::WouldRemoveCameras(removed));
        }
        let dropped_creds = self.credentials_removed_by_ids(&next.credentials)?;
        if !dropped_creds.is_empty() && !replace {
            return Ok(LocalImport::WouldRemoveCredentials(dropped_creds));
        }
        for (cid, key) in new_keys {
            self.claim_archive(cid, key, "camera_keys")?;
        }
        let version = self.config_version()?;
        let (_, dropped) = self.import_config_files(Condition::Match(version), &clean_toml)?;
        if let Some(server) = server
            && let Some(mut existing) = existing_settings
        {
            existing.listen = server.listen;
            existing.segment_seconds = server.segment_seconds;
            existing.quota_bytes = server.quota_bytes;
            let encoded = toml::to_string(&existing).map_err(|_| Error::Unavailable)?;
            self.tx
                .execute("UPDATE settings SET value=? WHERE id=1", [encoded])?;
        }
        Ok(LocalImport::Applied(dropped))
    }

    fn cameras_removed_by_ids(&self, incoming: &BTreeMap<Id, PutCamera>) -> Result<Vec<String>> {
        let mut q = self.tx.prepare(
            "SELECT a.camera, a.stream_name FROM control_archives a \
             JOIN control_items i ON a.camera=i.id \
             WHERE i.kind='camera' AND i.value IS NOT NULL ORDER BY a.stream_name",
        )?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut removed = Vec::new();
        for row in rows {
            let (id_str, key) = row?;
            let id: Id = id_str.try_into()?;
            if !incoming.contains_key(&id) {
                removed.push(key);
            }
        }
        Ok(removed)
    }

    fn credentials_removed_by_ids(
        &self,
        incoming: &BTreeMap<Id, sw_api::BackupCredential>,
    ) -> Result<Vec<DroppedCredential>> {
        let mut q = self.tx.prepare(
            "SELECT id, coalesce(json_extract(value, '$.name'), id) FROM control_items \
             WHERE kind='credential' AND value IS NOT NULL ORDER BY id",
        )?;
        let rows: Vec<(String, String)> = q
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut cam_q = self.tx.prepare(
            "SELECT a.stream_name FROM control_items i \
             JOIN control_archives a ON a.camera=i.id \
             WHERE i.kind='camera' AND i.value IS NOT NULL \
             AND json_extract(i.value, '$.credential_id')=? \
             ORDER BY a.stream_name",
        )?;
        let mut dropped = Vec::new();
        for (id_str, name) in rows {
            let id: Id = id_str.clone().try_into()?;
            if !incoming.contains_key(&id) {
                let cameras: Vec<String> = cam_q
                    .query_map([&id_str], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                dropped.push(DroppedCredential { name, cameras });
            }
        }
        dropped.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(dropped)
    }

    fn import_local_recorder_checked(
        &mut self,
        text: &str,
        replace: bool,
        used_bytes: u64,
    ) -> Result<LocalImport> {
        self.owner()?;
        let cfg: recorder::Config = toml::from_str(text).map_err(|_| Error::Rule("malformed"))?;
        cfg.validate().map_err(|_| Error::Rule("invalid_value"))?;
        check_quota(cfg.server.quota_bytes)?;
        if let Some(current) = self.local_settings()? {
            let footage_changed = cfg.server.footage != current.footage;
            let index_changed = cfg.server.index != current.index;
            match (footage_changed, index_changed) {
                (true, true) => {
                    return Ok(LocalImport::ServerPathChanged {
                        which: "footage and index",
                    });
                }
                (true, false) => {
                    return Ok(LocalImport::ServerPathChanged { which: "footage" });
                }
                (false, true) => {
                    return Ok(LocalImport::ServerPathChanged { which: "index" });
                }
                (false, false) => {}
            }
            if let Some(new_cap) = cfg.server.quota_bytes
                && new_cap < used_bytes
                && current.quota_bytes.is_none_or(|old| new_cap < old)
                && !replace
            {
                return Ok(LocalImport::QuotaBelowUse {
                    cap: new_cap,
                    used: used_bytes,
                });
            }
        }
        let incoming: HashSet<String> = cfg
            .cameras
            .iter()
            .map(|c| c.id.to_ascii_lowercase())
            .collect();
        let removed: Vec<String> = self
            .local_cameras()?
            .into_iter()
            .filter(|k| !incoming.contains(&k.to_ascii_lowercase()))
            .collect();
        if !removed.is_empty() {
            return Ok(LocalImport::WouldRemoveCameras(removed));
        }
        self.import_local_recorder(text)?;
        Ok(LocalImport::Applied(vec![]))
    }

    /// Import a TOML file of the first format into the same versioned resources used by v0 clients.
    pub fn import_local_recorder(&mut self, text: &str) -> Result<()> {
        self.owner()?;
        let cfg: recorder::Config = toml::from_str(text).map_err(|_| Error::Rule("malformed"))?;
        cfg.validate().map_err(|_| Error::Rule("invalid_value"))?;
        let mut backup = self.backup()?;
        let root = cfg
            .server
            .footage
            .to_str()
            .ok_or(Error::Rule("invalid_value"))?;
        let location = backup
            .storage
            .iter()
            .find(|(_, s)| s.directory == root)
            .map(|(id, _)| id.clone())
            .map(Ok)
            .unwrap_or_else(id)?;
        backup.storage.insert(
            location.clone(),
            sw_api::PutStorage {
                name: "Recordings".into(),
                directory: root.into(),
                purpose: sw_api::StoragePurpose::Footage,
                reserve_bytes: 0u64.try_into()?,
            },
        );
        backup.defaults = policy::defaults(Some(location))?;
        for new in migrate::settings(&cfg.server.defaults)? {
            for profile in [&mut backup.defaults.main, &mut backup.defaults.sub] {
                if let Some(old) = profile
                    .iter_mut()
                    .find(|s| std::mem::discriminant(*s) == std::mem::discriminant(&new))
                {
                    *old = new.clone();
                }
            }
        }
        let previous = std::mem::take(&mut backup.cameras);
        for c in cfg.cameras {
            let existing = self
                .tx
                .query_row(
                    "SELECT camera FROM control_archives WHERE stream_name=?",
                    [&c.id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            let cid = match existing {
                Some(id) => id.try_into()?,
                None => {
                    let cid = Id::try_from(c.id.clone()).or_else(|_| id())?;
                    self.claim_archive(&cid, &c.id, "cameras")?;
                    cid
                }
            };
            let credential_id = previous.get(&cid).and_then(|p| p.credential_id.clone());
            let name = previous.get(&cid).map(|p| p.name.clone()).unwrap_or(c.id);
            backup.cameras.insert(
                cid,
                PutCamera {
                    text_overlays_follow_defaults: None,
                    text_overlays_viewing_version: None,
                    text_overlays: None,
                    name,
                    enabled: true,
                    state: None,
                    camera_events: None,
                    sound: None,
                    speaker: None,
                    template_id: None,
                    credential_id,
                    management: None,
                    endpoints: sw_api::PutProfiles {
                        main: Some(c.main.url),
                        sub: Some(c.sub.url),
                    },
                    settings: sw_api::PutProfiles {
                        main: migrate::settings(&c.policy.overlay(&c.main.policy))?,
                        sub: migrate::settings(&c.policy.overlay(&c.sub.policy))?,
                    },
                },
            );
        }
        backup
            .zones
            .retain(|_, z| backup.cameras.contains_key(&z.camera_id));
        backup
            .masks
            .retain(|_, m| backup.cameras.contains_key(&m.camera_id));
        backup
            .camera_analysis
            .retain(|id, _| backup.cameras.contains_key(id));
        let current = self.config_version()?;
        self.import_config(
            Condition::Match(current),
            &toml::to_string(&super::stills::schema_0(&backup)?).map_err(|_| Error::Unavailable)?,
        )?;
        self.tx.execute(
            "UPDATE settings SET value=?",
            [toml::to_string(&cfg.server).map_err(|_| Error::Unavailable)?],
        )?;
        Ok(())
    }
}
