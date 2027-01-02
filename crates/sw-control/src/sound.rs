//! A camera's sound: whether it is taken and recorded (`sound` per camera, capabilities `media.sound` and
//! `media.sound.recorded`) and who may hear it (`sound` in a grant: beside `live` what is heard now, beside `playback` what
//! was recorded).
//!
//! A camera that is added has it recorded, which is written down for it then. One nobody has said anything about, as every
//! camera from before that, has it live only: an update never starts recording what people say by itself. Nothing but a
//! write of the camera itself changes it. What was said is in tables of their own, `control_camera_sound`
//! and `control_hearing`, and never in the stored camera, person or key, or in the journal: an older server refuses a camera
//! with a field it doesn't know, and would record nothing at all. They are put into an item where it is read or sent, so a
//! replayed change gives them as they are now. A copy or an import leaves every camera's sound as it is, and a settings
//! file neither carries it nor may ask for it.
use super::*;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use sw_api::{Id, Role, SoundMode};

/// The longest stretch that is looked through for recorded sound at once: seven days.
pub const SOUND_COVERAGE_US: i64 = 7 * 24 * 3600 * 1_000_000;

/// What was kept. Something this server doesn't know is off.
fn kept(mode: &str) -> SoundMode {
    SoundMode::parse(mode).unwrap_or(SoundMode::Off)
}

/// The sound a camera value says, if it says any.
pub(crate) fn stored(value: &Value) -> Option<SoundMode> {
    value.get("sound").and_then(Value::as_str).map(kept)
}

/// Write a camera's sound into its value.
pub(crate) fn set(value: &mut Value, mode: SoundMode) {
    if let Some(object) = value.as_object_mut() {
        object.insert("sound".into(), json!(mode.as_str()));
    }
}

fn camera_mode(db: &Connection, camera: &str) -> Result<SoundMode> {
    let mode: Option<String> = db
        .prepare_cached("SELECT mode FROM control_camera_sound WHERE camera=?")?
        .query_row([camera], |r| r.get(0))
        .optional()?;
    Ok(mode.as_deref().map(kept).unwrap_or_default())
}

/// Puts a camera's sound into it and into its catalog entry, and who may hear into the grants of a person or a key.
pub(crate) fn fill(db: &Connection, kind: &str, id: &str, value: &mut Value) -> Result<()> {
    match kind {
        "camera" | "catalog" => set(value, camera_mode(db, id)?),
        "user" | "key" => {
            let Some(grants) = value
                .get_mut("grants")
                .and_then(Value::as_array_mut)
                .filter(|grants| !grants.is_empty())
            else {
                return Ok(());
            };
            let heard: BTreeSet<String> = db
                .prepare_cached("SELECT camera FROM control_hearing WHERE kind=? AND id=?")?
                .query_map([kind, id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for grant in grants.iter_mut().filter_map(Value::as_object_mut) {
                let hears = grant
                    .get("camera_id")
                    .and_then(Value::as_str)
                    .is_some_and(|camera| heard.contains(camera));
                grant.remove("sound");
                if hears {
                    grant.insert("sound".into(), json!(true));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Takes sound out of an item before it is stored, and gives the cameras its grants let somebody hear.
pub(crate) fn take(kind: &str, value: &mut Value) -> Vec<String> {
    match kind {
        "camera" | "catalog" => {
            if let Some(object) = value.as_object_mut() {
                object.remove("sound");
            }
        }
        "user" | "key" => {
            return value
                .get_mut("grants")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
                .filter_map(Value::as_object_mut)
                .filter_map(|grant| {
                    let hears = grant.remove("sound") == Some(json!(true));
                    let camera = grant.get("camera_id")?.as_str()?;
                    hears.then(|| camera.to_owned())
                })
                .collect();
        }
        _ => {}
    }
    vec![]
}

/// Take `sound` out of a camera write. None when it wasn't there, which keeps what is stored.
pub(crate) fn take_requested(input: &mut Value) -> Result<Option<SoundMode>> {
    let Some(raw) = input.as_object_mut().and_then(|o| o.remove("sound")) else {
        return Ok(None);
    };
    raw.as_str()
        .and_then(SoundMode::parse)
        .map(Some)
        .ok_or_else(|| Error::Detail {
            code: "malformed",
            message: "sound must be off, live or recorded".to_owned(),
            field: Some("sound".to_owned()),
        })
}

/// A settings file never turns a camera's sound on or off.
pub(crate) fn refuse_in_backup(table: &toml::Table) -> Result<()> {
    let asks = table
        .get("cameras")
        .and_then(toml::Value::as_table)
        .is_some_and(|cameras| {
            cameras
                .values()
                .filter_map(toml::Value::as_table)
                .any(|camera| camera.contains_key("sound"))
        });
    if asks {
        return Err(Error::Detail {
            code: "malformed",
            message:
                "A settings file can't turn a camera's microphone on or off. Do that on the camera's own page."
                    .into(),
            field: Some("cameras".into()),
        });
    }
    Ok(())
}

/// A camera's reports may put a block of sound a little later than it came, so what is deleted reaches this far past now.
const AHEAD_US: i64 = 500_000;

impl Authorized<'_> {
    /// The sound of every camera something was said about.
    pub(crate) fn sounds(&self) -> Result<BTreeMap<Id, SoundMode>> {
        let mut q = self
            .tx
            .prepare("SELECT camera,mode FROM control_camera_sound ORDER BY camera")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.map(|r| {
            let (id, mode) = r?;
            Ok((id.try_into()?, kept(&mode)))
        })
        .collect()
    }

    /// Whether this caller may hear what a camera recorded: `forbidden` without the grant to hear it beside the one to play
    /// it back. What the camera's sound is set to now has no say: older sound may be there. The caller has passed the check
    /// for playing it back.
    pub fn recorded_sound(&self, id: &Id) -> Result<()> {
        let session = self.session();
        let hears = |g: &sw_api::Grant| g.camera_id == *id && g.playback && g.sound;
        if matches!(session.role, Role::Admin) || session.grants.iter().any(hears) {
            return Ok(());
        }
        Err(Error::Rule("forbidden"))
    }

    /// Where a camera's recorded sound may be looked for: its archive name, for somebody who may play it back and hear it.
    pub fn sound_coverage(&self, id: &Id, start: i64, end: i64) -> Result<String> {
        self.camera_access(id, false, true)?;
        self.recorded_sound(id)?;
        if start >= end || end.saturating_sub(start) > SOUND_COVERAGE_US {
            return Err(Error::Rule("invalid_value"));
        }
        self.archive_name(id)
    }

    /// The archive name a camera is recorded as, for an administrator.
    pub fn recorded_as(&self, id: &Id) -> Result<String> {
        self.admin()?;
        self.archive_name(id)
    }

    /// Has the recorder delete everything heard at a camera until now; the pictures stay. Written down, so it is done on
    /// every location, also one that is away or an index that is made anew later. `recorded_to` is how far the camera is
    /// recorded by then ([`Authorized::recorded_as`]): later than now where the clock was put back since.
    pub fn delete_recorded_sound(
        &mut self,
        id: &Id,
        recorded_to: Option<i64>,
        receipt: &Receipt<'_>,
    ) -> Result<()> {
        self.admin()?;
        if self.replayed::<Value>(receipt)?.is_some() {
            return Ok(());
        }
        self.raw_item(ResourceKind::Camera, id)?
            .ok_or(Error::Rule("not_found"))?;
        let name = self.archive_name(id)?;
        self.tx.execute(
            "INSERT INTO control_sound_deleted VALUES(?,?)
             ON CONFLICT(stream_name) DO UPDATE SET before_us=max(before_us,excluded.before_us)",
            params![name, recorded_to.unwrap_or(0).max(now_us()?) + AHEAD_US],
        )?;
        self.bump_config()?;
        self.remember(receipt, &json!({}))
    }

    /// Until when each camera's sound was deleted, by archive name.
    pub(crate) fn deleted_sound(&self) -> Result<BTreeMap<String, i64>> {
        let mut q = self
            .tx
            .prepare("SELECT stream_name,before_us FROM control_sound_deleted")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Keeps a camera's sound beside it. Whether that changed it.
    pub(crate) fn save_camera_sound(&self, id: &Id, mode: SoundMode) -> Result<bool> {
        let changed = camera_mode(self.tx, id.as_str())? != mode;
        if mode == SoundMode::default() {
            self.tx.execute(
                "DELETE FROM control_camera_sound WHERE camera=?",
                [id.as_str()],
            )?;
        } else {
            self.tx.execute(
                "INSERT OR REPLACE INTO control_camera_sound VALUES(?,?)",
                [id.as_str(), mode.as_str()],
            )?;
        }
        Ok(changed)
    }

    /// Keeps which cameras a person or a key may hear, in place of what was kept.
    pub(crate) fn save_hearing(&self, kind: &str, id: &Id, cameras: &[String]) -> Result<()> {
        if !matches!(kind, "user" | "key") {
            return Ok(());
        }
        self.tx.execute(
            "DELETE FROM control_hearing WHERE kind=? AND id=?",
            [kind, id.as_str()],
        )?;
        for camera in cameras {
            self.tx.execute(
                "INSERT INTO control_hearing VALUES(?,?,?)",
                [kind, id.as_str(), camera.as_str()],
            )?;
        }
        Ok(())
    }

    /// Whether this caller may hear a camera live: `forbidden` without the grant to hear it, which seeing it doesn't
    /// include, and `unsupported_feature` while the camera's sound is off. The caller has passed the check for seeing it.
    pub fn camera_sound(&self, id: &Id) -> Result<()> {
        let session = self.session();
        if !matches!(session.role, Role::Admin)
            && !session
                .grants
                .iter()
                .any(|g| g.camera_id == *id && g.live && g.sound)
        {
            return Err(Error::Rule("forbidden"));
        }
        if camera_mode(self.tx, id.as_str())? == SoundMode::Off {
            return Err(Error::Rule("unsupported_feature"));
        }
        Ok(())
    }
}
