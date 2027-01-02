//! Immutable configuration read by the running recorder after a committed edit.
use super::*;
use rusqlite::OptionalExtension;
use std::{collections::BTreeMap, path::PathBuf};
use sw_api::{Health, Id, Mode, PutCamera, Setting, StoragePurpose};

/// A camera's login fingerprint from its endpoints and vault reference. The recorder keeps a camera's login gate
/// under it, so a gate published for an earlier login of the camera is told apart from one for its current login.
pub(crate) fn login_fingerprint_parts(
    main: &Option<String>,
    sub: &Option<String>,
    vault: &Option<String>,
) -> Result<String> {
    Ok(serde_json::to_string(&(main, sub, vault))?)
}

/// A camera's login fingerprint: both endpoints and its vault reference.
pub(crate) fn login_fingerprint(camera: &PutCamera, vault: &Option<String>) -> Result<String> {
    login_fingerprint_parts(&camera.endpoints.main, &camera.endpoints.sub, vault)
}

/// Resolved configuration for one camera profile.
#[derive(Clone, PartialEq)]
pub struct ProfilePlan {
    /// Public camera identity.
    pub camera: Id,
    /// The first format's stream prefix, also used by pre-migration archive rows.
    pub archive_name: String,
    /// Main or sub.
    pub kind: sw_media::StreamKind,
    /// Credential-free stream URL, absent when disabled.
    pub endpoint: Option<String>,
    /// Whether the camera has an address for this stream, disabled or not: there is a profile for main and sub either
    /// way.
    pub configured: bool,
    /// Opaque local vault reference.
    pub credential: Option<String>,
    /// Credential metadata exists but its secret needs to be supplied.
    pub missing_login: bool,
    /// Both endpoint identities and the vault reference bound to the shared camera login budget.
    pub auth_config: String,
    /// Selected footage location; None means live-only.
    pub location: Option<Id>,
    /// Recording policy.
    pub mode: recorder::Mode,
    /// Incident pre-roll in microseconds.
    pub pre_us: i64,
    /// Incident post-roll in microseconds.
    pub post_us: u64,
    /// Retention age in microseconds.
    pub max_age_us: u64,
    /// Retention size in bytes.
    pub max_bytes: u64,
    /// Full-size timed stills cadence in seconds on the main stream (0 for off, or 10, 30 or 60).
    pub timed_stills_every_s: u32,
    /// Take the stream's sound beside its pictures.
    pub sound: bool,
    /// And record it where the pictures are recorded.
    pub record_sound: bool,
}

/// Location identity and index selected for a footage archive.
#[derive(Clone, PartialEq)]
pub struct LocationPlan {
    /// Public storage location.
    pub id: Id,
    /// Dedicated archive directory.
    pub root: PathBuf,
    /// Index file for this archive.
    pub index: PathBuf,
    /// Marker bound to the intended volume.
    pub tag: Option<String>,
    /// The explicit index location's directory and the marker bound to its volume, when one is configured. The index
    /// is opened only while that volume is mounted, so a bare mount point never receives a blank index.
    pub index_volume: Option<(PathBuf, Option<String>)>,
    /// Space reserved for other uses.
    pub reserve: u64,
    /// Optional aggregate footage byte cap for this location.
    pub quota_bytes: Option<u64>,
}

/// The explicit index location (purpose `index`), which holds every footage location's index while it is configured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexLocation {
    /// The location.
    pub id: Id,
    /// Its directory.
    pub directory: PathBuf,
    /// The marker registered for its volume at this directory: the index is opened only while it is there.
    pub tag: Option<String>,
}

/// Complete set of resources to reconcile.
pub struct RecordingPlan {
    /// The explicit index location, if one is configured (its row in the status).
    pub index_location: Option<IndexLocation>,
    /// Last selected retention limits for each location and stream.
    pub retained: Vec<SavedRetention>,
    /// Cursor for the next configuration poll.
    pub version: u64,
    /// One record per profile, including disabled profiles.
    pub profiles: Vec<ProfilePlan>,
    /// Current locations.
    pub locations: Vec<LocationPlan>,
    /// Whether recorder tasks should be active.
    pub running: bool,
    /// Last explicit recorder action, including restart, or a credential moved to a rewritten secret file.
    pub action: u64,
    /// Every removed camera's archive name: its streams are removing on every location, for good.
    pub removing: Vec<String>,
    /// Until when each camera's recorded sound was deleted, by archive name.
    pub sound_deleted: BTreeMap<String, i64>,
}

/// Where a camera's recent frame comes from ([`Authorized::frame_source`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameSource {
    /// The stream: the camera's sub stream, or its main stream when it has no sub.
    pub stream: sw_media::StreamKey,
    /// The display aspect its analysis pictures use, as `W:H`; `None` for the 16:9 default.
    pub aspect: Option<String>,
    /// The camera's lifecycle generation when the request was authorized.
    pub generation: u64,
}

/// The storage location the analysis stills live in (purpose `images`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImagesLocation {
    /// The location.
    pub id: Id,
    /// Its directory, where the image packs and the store's marker are.
    pub directory: PathBuf,
    /// Its free-space reserve.
    pub reserve: u64,
    /// The file that stamps the directory as this location (written when the location was registered): an empty
    /// mount point in its place lacks it.
    pub stamp: String,
    /// What the stamp holds: the tag registered for this location at this directory.
    pub tag: String,
}

/// A change of the `images` location by the offline move ([`Authorized::move_images_location`]).
#[derive(Clone, Debug)]
pub enum ImagesChange {
    /// Create or update the `images` location `id`. With `adopt`, its directory is the one the pictures are in
    /// already (the move copies nothing), so it is registered although it is not empty.
    Set {
        /// The location.
        id: Id,
        /// Its value.
        value: sw_api::PutStorage,
        /// Register a directory that already holds the pictures.
        adopt: bool,
    },
    /// Remove the `images` location `id`: the stills go back to the data directory.
    Remove {
        /// The location.
        id: Id,
    },
}

/// Where a configuration puts the stills: the `images` location's ID and directory, `None` for the data directory. A
/// write through the API or an import must leave this unchanged; the name and reserve may
/// change.
pub(crate) fn images_place(backup: &sw_api::PutBackup) -> Option<(Id, String)> {
    backup
        .storage
        .iter()
        .find(|(_, s)| matches!(s.purpose, StoragePurpose::Images))
        .map(|(id, s)| (id.clone(), s.directory.clone()))
}

/// Refuses a write that changes [`images_place`] unless it is the offline move's.
pub(crate) fn images_unchanged(
    a: &Authorized<'_>,
    before: &sw_api::PutBackup,
    after: &sw_api::PutBackup,
) -> Result<()> {
    if a.images_move.get() == super::access::ImagesMove::No
        && images_place(before) != images_place(after)
    {
        return Err(Error::Rule("images_offline"));
    }
    Ok(())
}

impl Authorized<'_> {
    /// The offline move's change of the `images` location: the one way it is set, changed or
    /// removed. The caller holds `service.lock` (the server is stopped), copies the pictures in the same transaction,
    /// and commits it as the switch.
    pub fn move_images_location(&mut self, change: ImagesChange) -> Result<()> {
        use super::access::ImagesMove;
        self.admin()?;
        let (id, mode) = match &change {
            ImagesChange::Set { id, adopt, .. } => (
                id.clone(),
                if *adopt {
                    ImagesMove::Adopt
                } else {
                    ImagesMove::Move
                },
            ),
            ImagesChange::Remove { id } => (id.clone(), ImagesMove::Move),
        };
        let version = self
            .raw_item(super::ResourceKind::Storage, &id)?
            .map(|r| u64::from(r.version));
        self.images_move.set(mode);
        let result = match change {
            ImagesChange::Set { value, .. } => {
                let condition = version.map_or(Condition::Create, Condition::Match);
                serde_json::to_value(value)
                    .map_err(Error::from)
                    .and_then(|value| {
                        self.put_resource(super::ResourceKind::Storage, &id, condition, value)
                    })
                    .map(|_| ())
            }
            ImagesChange::Remove { .. } => match version {
                Some(version) => self
                    .delete_resource(super::ResourceKind::Storage, &id, Condition::Match(version))
                    .map(|_| ()),
                None => Err(Error::Rule("not_found")),
            },
        };
        self.images_move.set(ImagesMove::No);
        result
    }

    /// The configured location for the analysis stills; `None` when there is none, and the stills live in the
    /// application data directory.
    pub fn images_location(&mut self) -> Result<Option<ImagesLocation>> {
        self.admin()?;
        let backup = self.backup()?;
        let Some((id, s)) = backup
            .storage
            .iter()
            .find(|(_, s)| matches!(s.purpose, StoragePurpose::Images))
        else {
            return Ok(None);
        };
        let tag: String = self
            .tx
            .query_row(
                "SELECT tag FROM control_volumes WHERE location=? AND path=?",
                rusqlite::params![id.as_str(), s.directory],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::Unavailable)?;
        Ok(Some(ImagesLocation {
            id: id.clone(),
            directory: PathBuf::from(&s.directory),
            reserve: s.reserve_bytes.into(),
            stamp: super::locations::stamp_name(self.installation, id),
            tag,
        }))
    }

    /// Read the runtime configuration if a camera edit or recorder action committed.
    pub fn recording_plan(
        &self,
        after: Option<(u64, u64)>,
        legacy: &recorder::Settings,
    ) -> Result<Option<RecordingPlan>> {
        self.admin()?;
        let version = self.config_version()?;
        let (running, action): (bool, i64) =
            self.tx
                .query_row("SELECT running,action FROM control_runtime", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
        let action = action as u64;
        if after == Some((version, action)) {
            return Ok(None);
        }
        let backup = self.backup()?;
        let stored_settings = self.local_settings()?;
        let effective_footage = stored_settings
            .as_ref()
            .map(|s| &s.footage)
            .unwrap_or(&legacy.footage);
        let effective_index = stored_settings
            .as_ref()
            .map(|s| &s.index)
            .unwrap_or(&legacy.index);
        let effective_quota = stored_settings
            .as_ref()
            .map(|s| s.quota_bytes)
            .unwrap_or(legacy.quota_bytes);
        let index_location = backup
            .storage
            .iter()
            .find(|(_, s)| matches!(s.purpose, StoragePurpose::Index));
        let index_dir = index_location.map(|(_, s)| PathBuf::from(&s.directory));
        let index_location = match index_location {
            Some((id, s)) => Some(IndexLocation {
                id: id.clone(),
                directory: PathBuf::from(&s.directory),
                tag: self
                    .tx
                    .query_row(
                        "SELECT tag FROM control_volumes WHERE location=? AND path=?",
                        params![id.as_str(), s.directory],
                        |r| r.get(0),
                    )
                    .optional()?,
            }),
            None => None,
        };
        let index_volume = index_location
            .as_ref()
            .map(|l| (l.directory.clone(), l.tag.clone()));
        let mut locations = vec![];
        for (id, s) in &backup.storage {
            if !matches!(s.purpose, StoragePurpose::Footage) {
                continue;
            }
            let root = PathBuf::from(&s.directory);
            let index = if let Some(dir) = &index_dir {
                dir.join(format!("{}.db", id.as_str()))
            } else if root == *effective_footage {
                effective_index.clone()
            } else {
                effective_index.with_file_name(format!("archive-{}.db", id.as_str()))
            };
            let quota_bytes = if root == *effective_footage {
                effective_quota
            } else {
                None
            };
            let tag = self
                .tx
                .query_row(
                    "SELECT tag FROM control_volumes WHERE location=? AND path=?",
                    params![id.as_str(), s.directory],
                    |r| r.get(0),
                )
                .optional()?;
            locations.push(LocationPlan {
                id: id.clone(),
                root,
                index,
                tag,
                index_volume: index_volume.clone(),
                reserve: s.reserve_bytes.into(),
                quota_bytes,
            });
        }
        let sounds = self.sounds()?;
        let mut profiles = vec![];
        for (id, camera) in &backup.cameras {
            let archive_name = self.archive_name(id)?;
            let sound = sounds.get(id).copied().unwrap_or_default();
            let vault = self.vault_reference(camera)?;
            let effective = policy::resolve(
                &backup,
                self.installation,
                camera.template_id.as_ref(),
                Some((id, camera)),
            )?;
            for (kind, endpoint, values) in [
                (
                    sw_media::StreamKind::Main,
                    &camera.endpoints.main,
                    effective.main,
                ),
                (
                    sw_media::StreamKind::Sub,
                    &camera.endpoints.sub,
                    effective.sub,
                ),
            ] {
                let mut p = ProfilePlan {
                    camera: id.clone(),
                    archive_name: archive_name.clone(),
                    kind,
                    endpoint: endpoint.clone().filter(|_| camera.enabled),
                    configured: endpoint.is_some(),
                    credential: vault.clone(),
                    auth_config: login_fingerprint(camera, &vault)?,
                    missing_login: camera.credential_id.is_some() && vault.is_none(),
                    location: None,
                    mode: recorder::Mode::Continuous,
                    pre_us: 0,
                    post_us: 0,
                    max_age_us: 0,
                    max_bytes: 0,
                    timed_stills_every_s: 0,
                    sound: sound != sw_api::SoundMode::Off,
                    record_sound: sound == sw_api::SoundMode::Recorded,
                };
                for v in values {
                    match serde_json::from_value::<Setting>(serde_json::to_value(v.setting)?)? {
                        Setting::Mode(m) => {
                            p.mode = match m {
                                Mode::Continuous => recorder::Mode::Continuous,
                                Mode::Incidents => recorder::Mode::IncidentsOnly,
                                Mode::Off => recorder::Mode::Off,
                            }
                        }
                        Setting::PreRollUs(n) => p.pre_us = u64::from(n) as i64,
                        Setting::PostRollUs(n) => p.post_us = n.into(),
                        Setting::MaxAgeUs(n) => p.max_age_us = n.into(),
                        Setting::MaxBytes(n) => p.max_bytes = n.into(),
                        Setting::LocationId(id) => p.location = id,
                        Setting::TimedStills(ts) if kind == sw_media::StreamKind::Main => {
                            p.timed_stills_every_s = ts.every_s;
                        }
                        _ => {}
                    }
                }
                profiles.push(p);
            }
        }
        Ok(Some(RecordingPlan {
            index_location,
            retained: self.saved_retention()?,
            version,
            action,
            running,
            profiles,
            locations,
            removing: self.removing_streams()?,
            sound_deleted: self.deleted_sound()?,
        }))
    }
    /// Resolve the one footage location that the server's footage cap applies to, using the exact same
    /// index-path resolution as [`Self::recording_plan`]. Returns `None` if no configured footage location
    /// matches the server's configured footage directory.
    pub fn capped_storage_location(
        &self,
        legacy: &recorder::Settings,
    ) -> Result<Option<LocationPlan>> {
        let plan = self
            .recording_plan(None, legacy)?
            .ok_or(Error::Unavailable)?;
        let stored = self.local_settings()?;
        let target = stored
            .as_ref()
            .map(|s| &s.footage)
            .unwrap_or(&legacy.footage);
        Ok(plan.locations.into_iter().find(|l| &l.root == target))
    }
    /// Resolve the effective timed stills cadence for a camera's main stream (0 when off). Requires the playback grant.
    pub fn camera_timed_stills_every_s(&self, id: &Id) -> Result<u32> {
        self.camera_access(id, false, true)?;
        let stored: serde_json::Value =
            crate::items::value(self.tx, "camera", id.as_str())?.ok_or(Error::Rule("not_found"))?;
        let camera: PutCamera = serde_json::from_value(super::states::without_state(stored))?;
        let defaults: sw_api::PutProfiles<Vec<Setting>> =
            crate::items::value(self.tx, "defaults", self.installation.as_str())?
                .unwrap_or(super::policy::defaults(None)?);
        let template: Option<sw_api::PutTemplate> = match &camera.template_id {
            Some(tpl_id) => crate::items::value(self.tx, "template", tpl_id.as_str())?,
            None => None,
        };
        let mut every_s = 0u32;
        for layer in [
            Some(&defaults.main),
            template.as_ref().map(|t| &t.settings.main),
            Some(&camera.settings.main),
        ]
        .into_iter()
        .flatten()
        {
            for s in layer {
                if let Setting::TimedStills(ts) = s {
                    every_s = ts.every_s;
                }
            }
        }
        Ok(every_s)
    }

    /// Check a `GET /cameras/{id}/stills` request and decode its cursor. Returns the position to resume from and when
    /// the pagination expires. Bound by a server-keyed digest to the principal, authorization generation, camera and
    /// exact query parameters (`from`, `to`, `limit`), just as [`Self::coverage_start`] is.
    pub fn timed_stills_start(
        &self,
        id: &Id,
        query: &TimedStillsPage,
        cursor: Option<&str>,
    ) -> Result<(i64, i64)> {
        self.camera_access(id, false, true)?;
        self.archive_name(id)?;
        if query.from >= query.to {
            return Err(Error::Rule("invalid_value"));
        }
        let Some(cursor) = cursor else {
            return Ok((query.from, self.now + COVERAGE_LIFETIME_US));
        };
        self.cursor_position(cursor, "s.", &query.scope(id), query.from..query.to)
    }

    /// Cursor resuming a `GET /cameras/{id}/stills` query at `at`, within the pagination's expiry.
    pub fn timed_stills_cursor(
        &self,
        id: &Id,
        query: &TimedStillsPage,
        at: i64,
        expires: i64,
    ) -> Result<String> {
        self.camera_access(id, false, true)?;
        self.cursor_at("s.", &query.scope(id), at, expires)
    }

    /// Resolve the recorder's physical stream prefix, including for retired cameras.
    pub fn archive_name(&self, id: &Id) -> Result<String> {
        self.camera_access(id, false, false)?;
        self.tx
            .query_row(
                "SELECT stream_name FROM control_archives WHERE camera=?",
                [id.as_str()],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::Rule("not_found"))
    }
    /// The login fingerprint of a configured camera as it is now, the key its login gate is kept under.
    pub fn camera_login(&self, id: &Id) -> Result<String> {
        let item = self
            .raw_item(ResourceKind::Camera, id)?
            .ok_or(Error::Rule("not_found"))?;
        let camera: PutCamera = serde_json::from_value(super::states::without_state(item.value))?;
        login_fingerprint(&camera, &self.vault_reference(&camera)?)
    }
    pub(crate) fn vault_reference(&self, c: &PutCamera) -> Result<Option<String>> {
        if let Some(id) = &c.credential_id {
            Ok(self
                .tx
                .query_row(
                    "SELECT ref FROM control_vault WHERE kind='credential' AND id=?",
                    [id.as_str()],
                    |r| r.get(0),
                )
                .optional()?)
        } else {
            Ok(None)
        }
    }

    /// Resolve a permitted media lane without exposing its network address or vault reference.
    pub fn media_stream(&self, lane: &sw_api::Lane) -> Result<sw_media::StreamKey> {
        let live = matches!(lane.source, sw_api::Source::Live {});
        self.camera_access(&lane.camera_id, live, !live)?;
        // The lifecycle after the grants (concealment first): a disabled camera's video is `camera_disabled`.
        self.camera_video(&lane.camera_id)?;
        if live {
            let stored: serde_json::Value =
                crate::items::value(self.tx, "camera", lane.camera_id.as_str())?
                    .ok_or(Error::Rule("not_found"))?;
            let camera: sw_api::PutCamera =
                serde_json::from_value(super::states::without_state(stored))?;
            let profile = match lane.stream {
                sw_api::Profile::Main => &camera.endpoints.main,
                sw_api::Profile::Sub => &camera.endpoints.sub,
            };
            if !camera.enabled || profile.is_none() {
                return Err(Error::Rule("not_found"));
            }
        }
        let key = self.archive_name(&lane.camera_id)?;
        let kind = match lane.stream {
            sw_api::Profile::Main => sw_media::StreamKind::Main,
            sw_api::Profile::Sub => sw_media::StreamKind::Sub,
        };
        sw_media::StreamKey::new(&key, kind).map_err(|_| Error::Unavailable)
    }

    /// Where a camera's recent frame comes from (`GET /cameras/{id}/frame`): its sub stream, or its main stream when it
    /// has no sub, under exactly the checks a live lane on that stream passes ([`Self::media_stream`]: the live grant,
    /// then `camera_disabled` for a Disabled camera, then `not_found` for one with ingest off or no stream at all);
    /// with the display aspect its analysis pictures use, as `W:H` (the camera's own `display_aspect`, else the
    /// defaults'), `None` for the 16:9 default; and the camera's lifecycle generation, so a frame request that waited
    /// checks again before it answers ([`Self::camera_video_since`]), as an export does.
    pub fn frame_source(&self, id: &Id) -> Result<FrameSource> {
        self.camera_access(id, true, false)?;
        self.camera_video(id)?;
        let stored: serde_json::Value =
            crate::items::value(self.tx, "camera", id.as_str())?.ok_or(Error::Rule("not_found"))?;
        let camera: sw_api::PutCamera =
            serde_json::from_value(super::states::without_state(stored))?;
        let kind = match (&camera.endpoints.sub, &camera.endpoints.main) {
            _ if !camera.enabled => return Err(Error::Rule("not_found")),
            (Some(_), _) => sw_media::StreamKind::Sub,
            (None, Some(_)) => sw_media::StreamKind::Main,
            (None, None) => return Err(Error::Rule("not_found")),
        };
        let key = sw_media::StreamKey::new(&self.archive_name(id)?, kind)
            .map_err(|_| Error::Unavailable)?;
        // The camera's own value wins, a null one included (it means 16:9), as in its effective analysis values.
        let own =
            crate::items::value::<sw_api::CameraAnalysis>(self.tx, "camera_analysis", id.as_str())?
                .and_then(|c| c.0.get("display_aspect").cloned());
        let aspect = match own {
            Some(value) => value.as_str().map(str::to_owned),
            None => {
                crate::items::value::<sw_api::AnalysisSettings>(
                    self.tx,
                    "analysis",
                    self.installation.as_str(),
                )?
                .unwrap_or_else(super::policy::default_analysis_settings)
                .defaults
                .display_aspect
            }
        };
        Ok(FrameSource {
            stream: key,
            aspect,
            generation: self.lifecycle_generation(id)?,
        })
    }

    /// Commit a debounced batch of measured health entries.
    pub fn publish_health(&mut self, measurements: BTreeMap<Id, Health>) -> Result<()> {
        self.admin()?;
        for (id, health) in measurements {
            if self.raw_item(ResourceKind::Camera, &id)?.is_none() {
                continue;
            }
            let previous = self.raw_item(ResourceKind::Health, &id)?;
            let measured = serde_json::to_value(&health)?;
            // A stream's state, offline reason and recording status are edges in the mirror, and so are the analysis's state
            // and model, detection being slowed down or no longer, a package it could not move to, what the detector runs on, and the camera's own
            // detection.
            let metrics_only = previous.as_ref().is_some_and(|p| {
                ["main", "sub"].iter().all(|k| {
                    let (was, now) = (&p.value["streams"][*k], &measured["streams"][*k]);
                    was["state"] == now["state"]
                        && was["offline_reason"] == now["offline_reason"]
                        && was["recording"] == now["recording"]
                }) && p.value["analysis"]["state"] == measured["analysis"]["state"]
                    && p.value["analysis"]["model"] == measured["analysis"]["model"]
                    && p.value["analysis"]["slowed"]["since_us"]
                        == measured["analysis"]["slowed"]["since_us"]
                    && p.value["analysis"]["failed_update"] == measured["analysis"]["failed_update"]
                    && p.value["analysis"]["detector"] == measured["analysis"]["detector"]
                    && ["offered", "state"].iter().all(|k| {
                        p.value["camera_detection"][*k] == measured["camera_detection"][*k]
                    })
                    && p.value["camera_detection"]["last_detection_us"].is_i64()
                        == measured["camera_detection"]["last_detection_us"].is_i64()
            });
            let version = previous.map(|v| u64::from(v.version) + 1).unwrap_or(1);
            self.save("health", &id, version, measured)?;
            if metrics_only && let Some(change) = self.changes.borrow_mut().last_mut() {
                change["_metrics"] = true.into();
            }
        }
        Ok(())
    }

    /// Cameras whose footage the recorder reports, with their archive stream names.
    pub fn footage_cameras(&self) -> Result<Vec<(Id, String)>> {
        self.admin()?;
        let mut q = self.tx.prepare_cached(
            "SELECT id,stream_name FROM control_items JOIN control_archives ON camera=id \
             WHERE kind='catalog' AND value IS NOT NULL ORDER BY id",
        )?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?;
        rows.map(|r| {
            let (id, name) = r?;
            Ok((id.try_into()?, name))
        })
        .collect()
    }

    /// The footage entries now published, by camera.
    pub fn published_footage(&self) -> Result<BTreeMap<Id, sw_api::Footage>> {
        self.admin()?;
        let mut q = self.tx.prepare(
            "SELECT id,value FROM control_items WHERE kind='footage' AND value IS NOT NULL",
        )?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.map(|r| {
            let (id, value) = r?;
            Ok((id.try_into()?, serde_json::from_str(&value)?))
        })
        .collect()
    }

    /// Publish footage per camera; None erases an entry. A change of nothing but `earliest_us` is marked as a metric,
    /// so catch-up keeps only the newest of a run of them, as it does for health measurements.
    pub fn publish_footage(
        &mut self,
        footage: BTreeMap<Id, Option<sw_api::Footage>>,
    ) -> Result<()> {
        self.admin()?;
        for (id, value) in footage {
            let previous = self.raw_item(ResourceKind::Footage, &id)?;
            let Some(value) = value else {
                if let Some(previous) = previous {
                    self.erase("footage", &id, u64::from(previous.version) + 1)?;
                }
                continue;
            };
            if self.raw_item(ResourceKind::Catalog, &id)?.is_none() {
                continue;
            }
            let value = serde_json::to_value(&value)?;
            let without_earliest = |v: &serde_json::Value| {
                let mut v = v.clone();
                for stream in ["main", "sub"] {
                    if let Some(s) = v[stream].as_object_mut() {
                        s.remove("earliest_us");
                    }
                }
                v
            };
            let earliest_only = match &previous {
                Some(p) if p.value == value => continue,
                Some(p) => without_earliest(&p.value) == without_earliest(&value),
                None => false,
            };
            let version = previous.map(|v| u64::from(v.version) + 1).unwrap_or(1);
            self.save("footage", &id, version, value)?;
            if earliest_only && let Some(change) = self.changes.borrow_mut().last_mut() {
                change["_metrics"] = true.into();
            }
        }
        Ok(())
    }

    /// Check a GET /coverage request and return each camera's archive stream name, in request order. Every camera must
    /// be visible with the playback grant, or the whole request is not_found, as the per-camera route conceals it.
    /// The values are checked only after that, so bad input tells no one else anything.
    pub fn coverage_summary(
        &self,
        cameras: &[Id],
        start: i64,
        end: i64,
        resolution: u64,
    ) -> Result<Vec<String>> {
        let mut names = Vec::with_capacity(cameras.len());
        for id in cameras {
            self.camera_access(id, false, true)?;
            names.push(self.archive_name(id)?);
        }
        let distinct: std::collections::BTreeSet<_> = cameras.iter().collect();
        let span = u64::try_from(end.saturating_sub(start)).unwrap_or(0);
        if cameras.is_empty()
            || cameras.len() > usize::from(COVERAGE_MAX_CAMERAS)
            || distinct.len() != cameras.len()
            || start >= end
            || resolution < 1_000_000
            || resolution < span.div_ceil(u64::from(COVERAGE_MAX_BUCKETS))
        {
            return Err(Error::Rule("invalid_value"));
        }
        Ok(names)
    }

    /// Check a coverage request and decode its cursor. Returns the archive stream name, the position to resume from and
    /// when the pagination expires. A coverage cursor holds only that position and expiry, bound by a server-keyed
    /// digest to the principal, its authorization generation and the exact query including `limit`, so no page is
    /// stored. A cursor reused with other parameters gives invalid_cursor; one past its five minutes, or issued before
    /// a permission change, gives expired.
    pub fn coverage_start(
        &self,
        id: &Id,
        query: &Coverage,
        cursor: Option<&str>,
    ) -> Result<(String, i64, i64)> {
        self.camera_access(id, false, true)?;
        if query.start >= query.end {
            return Err(Error::Rule("invalid_value"));
        }
        let name = self.archive_name(id)?;
        let Some(cursor) = cursor else {
            return Ok((name, query.start, self.now + COVERAGE_LIFETIME_US));
        };
        let (at, expires) =
            self.cursor_position(cursor, "c.", &query.scope(id), query.start..query.end)?;
        Ok((name, at, expires))
    }

    /// Cursor resuming the same coverage query at `at`, within the pagination's expiry. Camera access is checked
    /// again here, in the transaction that issues it.
    pub fn coverage_cursor(
        &self,
        id: &Id,
        query: &Coverage,
        at: i64,
        expires: i64,
    ) -> Result<String> {
        self.camera_access(id, false, true)?;
        self.cursor_at("c.", &query.scope(id), at, expires)
    }

    /// The position and expiry in a cursor that [`Self::cursor_at`] made for this query: `prefix` and `scope` are its.
    fn cursor_position(
        &self,
        cursor: &str,
        prefix: &str,
        scope: &str,
        range: std::ops::Range<i64>,
    ) -> Result<(i64, i64)> {
        let invalid = || Error::Rule("invalid_cursor");
        let mut parts = cursor
            .strip_prefix(prefix)
            .ok_or_else(invalid)?
            .splitn(4, '.');
        let mut field = || parts.next().ok_or_else(invalid);
        let (at, expires, view, tag) = (field()?, field()?, field()?, field()?);
        let at: i64 = at.parse().map_err(|_| invalid())?;
        let expires: i64 = expires.parse().map_err(|_| invalid())?;
        let expected = self.cursor_tag(scope, at, expires, view)?;
        if !range.contains(&at)
            || !bool::from(subtle::ConstantTimeEq::ct_eq(
                tag.as_bytes(),
                expected.as_bytes(),
            ))
        {
            return Err(invalid());
        }
        if expires <= self.now || view != self.view_tag()? {
            return Err(Error::Rule("expired"));
        }
        Ok((at, expires))
    }

    fn cursor_at(&self, prefix: &str, scope: &str, at: i64, expires: i64) -> Result<String> {
        let view = self.view_tag()?;
        let tag = self.cursor_tag(scope, at, expires, &view)?;
        Ok(format!("{prefix}{at}.{expires}.{view}.{tag}"))
    }

    fn cursor_tag(&self, scope: &str, at: i64, expires: i64, view: &str) -> Result<String> {
        let digest = mac(
            self.digest_key,
            &[
                b"cursor",
                self.session.principal_id.as_str().as_bytes(),
                format!("{scope}/{at}/{expires}/{view}").as_bytes(),
            ],
        )?;
        Ok(URL_SAFE_NO_PAD.encode(&digest[..16]))
    }

    /// A short digest naming the principal's authorization generation without revealing it.
    fn view_tag(&self) -> Result<String> {
        let generation = self.generation()?;
        let digest = mac(
            self.digest_key,
            &[b"cursor-view", generation.as_str().as_bytes()],
        )?;
        Ok(URL_SAFE_NO_PAD.encode(&digest[..8]))
    }
}

/// A timed stills list query as a cursor binds it.
pub struct TimedStillsPage {
    /// Inclusive start of the range, in microseconds.
    pub from: i64,
    /// Exclusive end of the range, in microseconds.
    pub to: i64,
    /// The page size.
    pub limit: u32,
}
impl TimedStillsPage {
    fn scope(&self, id: &Id) -> String {
        let Self { from, to, limit } = self;
        format!("timed_stills/{}/{from}/{to}/{limit}", id.as_str())
    }
}

/// A coverage query as a cursor binds it.
pub struct Coverage {
    /// The stream profile, main or sub.
    pub profile: &'static str,
    /// The interval's start, in microseconds.
    pub start: i64,
    /// The interval's end, in microseconds.
    pub end: i64,
    /// The page size.
    pub limit: u32,
}
impl Coverage {
    fn scope(&self, id: &Id) -> String {
        let Self {
            profile,
            start,
            end,
            limit,
        } = self;
        format!("coverage/{}/{profile}/{start}/{end}/{limit}", id.as_str())
    }
}

/// How long a coverage pagination may run from its first page.
const COVERAGE_LIFETIME_US: i64 = 300_000_000;

impl Authorized<'_> {
    /// Every camera deleted from the configuration, by ID. A deleted camera's tombstone is never removed (it stops the
    /// ID from being used again), so this is the durable record analysis removes a camera's data by: a camera that is
    /// neither configured nor listed here was never deleted, and its data is kept.
    pub fn deleted_cameras(&self) -> Result<Vec<Id>> {
        self.admin()?;
        let mut q = self.tx.prepare(
            "SELECT id FROM control_items WHERE kind='camera' AND value IS NULL ORDER BY id",
        )?;
        let rows = q.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|r| Ok(r?.try_into()?)).collect()
    }
}

/// Most cameras in one GET /coverage request, as /info advertises it.
pub const COVERAGE_MAX_CAMERAS: u16 = 16;
/// GET /coverage needs a resolution of at least its interval divided by this, as /info advertises it.
pub const COVERAGE_MAX_BUCKETS: u16 = 2048;

/// Last effective limits remain active on retained footage after camera retirement or a destination change.
pub struct SavedRetention {
    /// Footage location.
    pub location: Id,
    /// Physical archive stream.
    pub stream: sw_media::StreamKey,
    /// Configured age and byte caps.
    pub limits: (u64, u64),
}
impl Authorized<'_> {
    pub(crate) fn remember_retention(&self) -> Result<()> {
        for r in self.effective_retention(&self.backup()?, false)? {
            let (age, bytes) = r.limits;
            self.tx.execute(
                "INSERT OR REPLACE INTO control_retention VALUES(?,?,?,?)",
                params![
                    r.location.as_str(),
                    r.stream.to_string(),
                    age as i64,
                    bytes as i64
                ],
            )?;
        }
        Ok(())
    }
    /// Each camera stream's effective age and byte limits at the footage location it records to, in `backup`: what
    /// [`Authorized::remember_retention`] saves, and what the recording plan gives each stream's location. With
    /// `mapped_only`, a camera without an archive mapping yet (one a write or an import would create) is left out;
    /// otherwise it fails.
    pub(crate) fn effective_retention(
        &self,
        backup: &sw_api::PutBackup,
        mapped_only: bool,
    ) -> Result<Vec<SavedRetention>> {
        let mut rows = vec![];
        for (id, camera) in &backup.cameras {
            let name = match self.archive_name(id) {
                Err(Error::Rule("not_found")) if mapped_only => continue,
                name => name?,
            };
            let effective = policy::resolve(
                backup,
                self.installation,
                camera.template_id.as_ref(),
                Some((id, camera)),
            )?;
            for (kind, values) in [
                (sw_media::StreamKind::Main, effective.main),
                (sw_media::StreamKind::Sub, effective.sub),
            ] {
                let leaf = |key: &str| {
                    values
                        .iter()
                        .find(|s| s.setting.key == key)
                        .and_then(|s| s.setting.value.as_ref())
                };
                if let Some(location) = leaf("location_id").and_then(|v| v.as_str()) {
                    let age = leaf("max_age_us")
                        .and_then(|v| v.as_u64())
                        .ok_or(Error::Unavailable)?;
                    let bytes = leaf("max_bytes")
                        .and_then(|v| v.as_u64())
                        .ok_or(Error::Unavailable)?;
                    rows.push(SavedRetention {
                        location: location.to_owned().try_into()?,
                        stream: sw_media::StreamKey::new(&name, kind)
                            .map_err(|_| Error::Unavailable)?,
                        limits: (age, bytes),
                    });
                }
            }
        }
        Ok(rows)
    }
    pub(crate) fn saved_retention(&self) -> Result<Vec<SavedRetention>> {
        let mut q = self
            .tx
            .prepare("SELECT location,stream,age_us,bytes FROM control_retention")?;
        let mut rows = q.query([])?;
        let mut saved = vec![];
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            let (camera, kind) = name.split_once('/').ok_or(Error::Unavailable)?;
            let kind = match kind {
                "main" => sw_media::StreamKind::Main,
                "sub" => sw_media::StreamKind::Sub,
                _ => return Err(Error::Unavailable),
            };
            saved.push(SavedRetention {
                location: row.get::<_, String>(0)?.try_into()?,
                stream: sw_media::StreamKey::new(camera, kind).map_err(|_| Error::Unavailable)?,
                limits: (row.get::<_, i64>(2)? as u64, row.get::<_, i64>(3)? as u64),
            });
        }
        Ok(saved)
    }
}
