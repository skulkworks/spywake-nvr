//! Talking through a camera's speaker (capability `camera.talk`): the setting (`speaker` per camera), what the camera said
//! of its speaker, who may talk (`talk` in a grant), who is talking now (the `talking` mirror kind) and the log.
//!
//! As with sound, none of it is ever in the stored camera, catalog entry, health, person, key or journal: an older server
//! refuses a camera with a field it doesn't know. It is in tables of its own and put into an item where it is read or
//! sent. A copy or an import leaves every camera's speaker as it is, and a settings file neither carries it nor may ask
//! for it.
use super::*;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use sw_api::{
    Id, Page, PrincipalKind, PrincipalToken, PutCamera, Role, SpeakerHealth, SpeakerMode, Talk,
    Talking, TimeUs, User,
};

/// The kind of the item that says somebody is talking.
pub(crate) const TALKING: &str = "talking";
/// Who turned a speaker off, where it was a person.
const PERSON: &str = "person";
/// Why the server turns a speaker off by itself.
pub const RECORDING_BROKE: &str = "recording_broke";

/// Why somebody may not talk through a camera now, as the talk socket says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoTalk {
    /// They haven't the right, or don't see the camera live.
    Forbidden,
    /// The camera's speaker is off, or the camera is disabled.
    Off,
    /// The camera has no speaker this server can talk through, as far as is known.
    NoSpeaker,
}

impl NoTalk {
    /// The word the talk socket uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Forbidden => "forbidden",
            Self::Off => "off",
            Self::NoSpeaker => "no_speaker",
        }
    }
}

/// Where and how to reach a camera's speaker.
#[derive(Clone, Debug)]
pub struct SpeakerTarget {
    /// The camera.
    pub camera: Id,
    /// The recorder's name for it, under which its login gate is published.
    pub archive_name: String,
    /// The credential-free RTSP address to ask: the sub stream's, or the main one's where there is no sub.
    pub url: String,
    /// The management address and driver, where there is one.
    pub management: Option<(String, String)>,
    /// The vault reference of its login, where it has one.
    pub credential: Option<String>,
    /// Its login exists, but the secret has to be supplied again.
    pub missing_login: bool,
    /// The login fingerprint its gate carries.
    pub login: String,
    /// Where it would be asked, and with which login. An answer is only good for the same.
    pub address: String,
    /// Whether what is known of its speaker is an answer from there.
    pub known: bool,
}

/// A talk that has been written down.
#[derive(Clone, Debug)]
pub struct Began {
    /// Its row in the log.
    pub seq: i64,
    /// The person's name, which the others are shown.
    pub name: String,
}

/// Why a camera's speaker is off, if it is.
fn turned_off(db: &Connection, camera: &str) -> Result<Option<String>> {
    Ok(db
        .prepare_cached("SELECT off FROM control_camera_speaker WHERE camera=?")?
        .query_row([camera], |r| r.get(0))
        .optional()?)
}

fn mode(off: Option<&str>) -> SpeakerMode {
    off.map_or(SpeakerMode::On, |_| SpeakerMode::Off)
}

/// What the camera said, whenever it was asked.
fn found(db: &Connection, camera: &str) -> Result<Option<SpeakerHealth>> {
    let text: Option<String> = db
        .prepare_cached("SELECT found FROM control_speaker_found WHERE camera=?")?
        .query_row([camera], |r| r.get(0))
        .optional()?;
    Ok(text.and_then(|text| serde_json::from_str(&text).ok()))
}

fn health(db: &Connection, camera: &str) -> Result<SpeakerHealth> {
    let mut speaker = found(db, camera)?.unwrap_or(SpeakerHealth {
        state: "unknown".into(),
        offered: vec![],
        reason: None,
        turned_off: None,
    });
    speaker.turned_off = turned_off(db, camera)?.filter(|why| why != PERSON);
    Ok(speaker)
}

/// The speaker setting a camera value says, if it says any.
pub(crate) fn stored(value: &Value) -> Option<SpeakerMode> {
    let word = value.get("speaker")?.as_str()?;
    Some(SpeakerMode::parse(word).unwrap_or(SpeakerMode::Off))
}

/// Write a camera's speaker setting into its value.
pub(crate) fn set(value: &mut Value, mode: SpeakerMode) {
    if let Some(object) = value.as_object_mut() {
        object.insert("speaker".into(), json!(mode.as_str()));
    }
}

/// Puts what is kept beside an item into it: a camera's setting, whether it can be talked through into its catalog entry,
/// what is known of its speaker into its health, and who may talk into the grants of a person or a key.
pub(crate) fn fill(db: &Connection, kind: &str, id: &str, value: &mut Value) -> Result<()> {
    match kind {
        "camera" => set(value, mode(turned_off(db, id)?.as_deref())),
        "catalog" => {
            let talk = turned_off(db, id)?.is_none()
                && value["enabled"] != false
                && found(db, id)?.is_some_and(|f| f.state == "yes");
            if let Some(object) = value.as_object_mut() {
                object.insert("talk".into(), json!(talk));
            }
        }
        "health" => {
            let speaker = serde_json::to_value(health(db, id)?)?;
            if let Some(object) = value.as_object_mut() {
                object.insert("speaker".into(), speaker);
            }
        }
        "user" | "key" => {
            let Some(grants) = value
                .get_mut("grants")
                .and_then(Value::as_array_mut)
                .filter(|grants| !grants.is_empty())
            else {
                return Ok(());
            };
            let talks: BTreeSet<String> = db
                .prepare_cached("SELECT camera FROM control_talkers WHERE kind=? AND id=?")?
                .query_map([kind, id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for grant in grants.iter_mut().filter_map(Value::as_object_mut) {
                let may = grant
                    .get("camera_id")
                    .and_then(Value::as_str)
                    .is_some_and(|camera| talks.contains(camera));
                grant.remove("talk");
                if may {
                    grant.insert("talk".into(), json!(true));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Takes all of it out of an item before it is stored, and gives the cameras its grants let somebody talk through.
pub(crate) fn take(kind: &str, value: &mut Value) -> Vec<String> {
    let member = match kind {
        "camera" | "health" => "speaker",
        "catalog" => "talk",
        "user" | "key" => {
            return value
                .get_mut("grants")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
                .filter_map(Value::as_object_mut)
                .filter_map(|grant| {
                    let talks = grant.remove("talk") == Some(json!(true));
                    let camera = grant.get("camera_id")?.as_str()?;
                    talks.then(|| camera.to_owned())
                })
                .collect();
        }
        _ => return vec![],
    };
    if let Some(object) = value.as_object_mut() {
        object.remove(member);
    }
    vec![]
}

/// Take `speaker` out of a camera write. None when it wasn't there, which keeps what is stored.
pub(crate) fn take_requested(input: &mut Value) -> Result<Option<SpeakerMode>> {
    let Some(raw) = input.as_object_mut().and_then(|o| o.remove("speaker")) else {
        return Ok(None);
    };
    raw.as_str()
        .and_then(SpeakerMode::parse)
        .map(Some)
        .ok_or_else(|| Error::Detail {
            code: "malformed",
            message: "speaker must be off or on".to_owned(),
            field: Some("speaker".to_owned()),
        })
}

/// A settings file never turns a camera's speaker on or off.
pub(crate) fn refuse_in_backup(table: &toml::Table) -> Result<()> {
    let asks = table
        .get("cameras")
        .and_then(toml::Value::as_table)
        .is_some_and(|cameras| {
            cameras
                .values()
                .filter_map(toml::Value::as_table)
                .any(|camera| camera.contains_key("speaker"))
        });
    if asks {
        return Err(Error::Detail {
            code: "malformed",
            message:
                "A settings file can't turn a camera's speaker on or off. Do that on the camera's own page."
                    .into(),
            field: Some("cameras".into()),
        });
    }
    Ok(())
}

impl Control {
    /// Nobody is talking when a server starts, whatever one that was cut off left behind. Only for that: other programs
    /// open the same database while the server runs.
    pub fn nobody_is_talking(&mut self) -> Result<()> {
        self.authorized(Credential::Owner, "server", |a| {
            let left: Vec<String> =
                a.tx.prepare("SELECT id FROM control_items WHERE kind=? AND value IS NOT NULL")?
                    .query_map([TALKING], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
            for camera in left {
                a.silent(&camera.try_into()?)?;
            }
            Ok(())
        })
    }
}

impl Authorized<'_> {
    /// Keeps a camera's speaker setting as a person wants it. Whether that changed it.
    pub(crate) fn save_camera_speaker(&self, id: &Id, wanted: SpeakerMode) -> Result<bool> {
        let before = mode(turned_off(self.tx, id.as_str())?.as_deref());
        match wanted {
            SpeakerMode::On => self.tx.execute(
                "DELETE FROM control_camera_speaker WHERE camera=?",
                [id.as_str()],
            )?,
            // Off already, by whoever it was: a write that repeats what it read changes nothing.
            SpeakerMode::Off => self.tx.execute(
                "INSERT OR IGNORE INTO control_camera_speaker VALUES(?,?)",
                [id.as_str(), PERSON],
            )?,
        };
        Ok(before != wanted)
    }

    /// Turns a camera's speaker off because talking costs it its recording, and says so to everybody. Not where it is off.
    pub fn turn_speaker_off(&mut self, id: &Id) -> Result<()> {
        self.admin()?;
        let Some(camera) = self.raw_item(ResourceKind::Camera, id)? else {
            return Ok(());
        };
        if self.tx.execute(
            "INSERT OR IGNORE INTO control_camera_speaker VALUES(?,?)",
            [id.as_str(), RECORDING_BROKE],
        )? == 0
        {
            return Ok(());
        }
        let mut value = camera.value;
        set(&mut value, SpeakerMode::Off);
        self.save(
            "camera",
            id,
            super::resources::next_version(camera.version)?,
            value,
        )?;
        self.tell_speaker(id)
    }

    /// Sends a camera's catalog entry and health again, when something changed that is kept beside them.
    pub(crate) fn tell_speaker(&self, id: &Id) -> Result<()> {
        for kind in [ResourceKind::Catalog, ResourceKind::Health] {
            if let Some(item) = self.raw_item(kind, id)? {
                let version = super::resources::next_version(item.version)?;
                self.save(kind.name(), id, version, item.value)?;
            }
        }
        Ok(())
    }

    /// Keeps which cameras a person may talk through, in place of what was kept. A key never may.
    pub(crate) fn save_talkers(&self, kind: &str, id: &Id, cameras: &[String]) -> Result<()> {
        if kind != "user" {
            return Ok(());
        }
        self.tx.execute(
            "DELETE FROM control_talkers WHERE kind=? AND id=?",
            [kind, id.as_str()],
        )?;
        for camera in cameras {
            self.tx.execute(
                "INSERT INTO control_talkers VALUES(?,?,?)",
                [kind, id.as_str(), camera.as_str()],
            )?;
        }
        Ok(())
    }

    /// Whether this caller sees the camera live and has the right to talk through it: a person's own device, of an
    /// administrator or of somebody whose grant says so.
    pub fn talk_right(&self, id: &Id) -> Result<()> {
        self.camera_access(id, true, false)?;
        let s = self.session();
        let may = matches!(s.kind, PrincipalKind::Device)
            && (matches!(s.role, Role::Admin)
                || s.grants
                    .iter()
                    .any(|g| g.camera_id == *id && g.live && g.talk));
        if may {
            Ok(())
        } else {
            Err(Error::Rule("forbidden"))
        }
    }

    /// Whether this caller may talk through the camera now: the right, the setting, and a speaker.
    pub fn may_talk(&self, id: &Id) -> Result<std::result::Result<(), NoTalk>> {
        match self.talk_right(id) {
            Ok(()) => {}
            Err(Error::Rule("not_found" | "forbidden")) => return Ok(Err(NoTalk::Forbidden)),
            Err(e) => return Err(e),
        }
        let enabled = self
            .raw_item(ResourceKind::Camera, id)?
            .is_some_and(|c| c.value["enabled"] != false);
        if !enabled || turned_off(self.tx, id.as_str())?.is_some() {
            return Ok(Err(NoTalk::Off));
        }
        if found(self.tx, id.as_str())?.is_none_or(|f| f.state != "yes") {
            return Ok(Err(NoTalk::NoSpeaker));
        }
        Ok(Ok(()))
    }

    /// The enabled cameras with an address, to be asked or talked through.
    pub fn speaker_targets(&self) -> Result<Vec<SpeakerTarget>> {
        self.admin()?;
        let cameras: std::collections::BTreeMap<Id, PutCamera> =
            self.collection(ResourceKind::Camera)?;
        let mut targets = vec![];
        for (id, camera) in &cameras {
            if let Some(target) = self.target(id, camera)? {
                targets.push(target);
            }
        }
        Ok(targets)
    }

    /// One camera's, or None while it is disabled or has no address.
    pub fn speaker_target(&self, id: &Id) -> Result<Option<SpeakerTarget>> {
        self.admin()?;
        let item = self
            .raw_item(ResourceKind::Camera, id)?
            .ok_or(Error::Rule("not_found"))?;
        let camera =
            super::camera_events::without_camera_events(super::states::without_state(item.value));
        self.target(id, &serde_json::from_value(camera)?)
    }

    fn target(&self, id: &Id, camera: &PutCamera) -> Result<Option<SpeakerTarget>> {
        let url = camera.endpoints.sub.clone();
        let Some(url) = url
            .or_else(|| camera.endpoints.main.clone())
            .filter(|_| camera.enabled)
        else {
            return Ok(None);
        };
        let credential = self.vault_reference(camera)?;
        let login = super::recording::login_fingerprint(camera, &credential)?;
        let management = camera
            .management
            .as_ref()
            .map(|m| (m.url.clone(), m.driver.clone()));
        let address = serde_json::to_string(&(&login, &management))?;
        let asked: Option<String> = self
            .tx
            .prepare_cached("SELECT asked FROM control_speaker_found WHERE camera=?")?
            .query_row([id.as_str()], |r| r.get(0))
            .optional()?;
        Ok(Some(SpeakerTarget {
            camera: id.clone(),
            archive_name: self.archive_name(id)?,
            url,
            management,
            missing_login: camera.credential_id.is_some() && credential.is_none(),
            credential,
            login,
            known: asked.as_deref() == Some(address.as_str()),
            address,
        }))
    }

    /// Keeps what a camera said of its speaker when it was asked at `address`, and tells everybody if that is news. An
    /// answer for an address or a login that has changed meanwhile is dropped.
    pub fn speaker_found(&mut self, id: &Id, address: &str, speaker: &SpeakerHealth) -> Result<()> {
        self.admin()?;
        if self
            .speaker_target(id)?
            .is_none_or(|t| t.address != address)
        {
            return Ok(());
        }
        let news = found(self.tx, id.as_str())?.as_ref() != Some(speaker);
        self.tx.execute(
            "INSERT OR REPLACE INTO control_speaker_found VALUES(?,?,?)",
            [id.as_str(), address, &serde_json::to_string(speaker)?],
        )?;
        if news {
            self.tell_speaker(id)?;
        }
        Ok(())
    }

    /// A camera's speaker as its health tells it.
    pub fn speaker(&self, id: &Id) -> Result<SpeakerHealth> {
        self.camera_access(id, false, false)?;
        health(self.tx, id.as_str())
    }

    /// The caller's name, as others are shown it.
    pub fn talker(&self) -> Result<String> {
        let user = self.session.user_id.as_str();
        Ok(super::items::value::<User>(self.tx, "user", user)?
            .map_or_else(|| "This server".into(), |u| u.name))
    }

    /// Somebody begins to talk: the right is checked again, the talk is written down, and those who see the camera are
    /// told.
    pub fn talk_began(&mut self, id: &Id) -> Result<std::result::Result<Began, NoTalk>> {
        if let Err(no) = self.may_talk(id)? {
            return Ok(Err(no));
        }
        let user = self.session.user_id.as_str().to_owned();
        let name = self.talker()?;
        let device: Option<PrincipalToken> =
            super::items::value(self.tx, "device", self.session.principal_id.as_str())?;
        self.tx.execute(
            "DELETE FROM control_talks WHERE at_us<?",
            [self.now - sw_api::TALKS_KEPT_US],
        )?;
        self.tx.execute(
            "INSERT INTO control_talks(camera,at_us,by_id,by_name,by_device) VALUES(?,?,?,?,?)",
            params![id.as_str(), self.now, user, name, device.map(|d| d.name)],
        )?;
        let seq = self.tx.last_insert_rowid();
        let talking = Talking {
            camera_id: id.clone(),
            name: name.clone(),
            since_us: TimeUs::try_from(self.now)?,
        };
        self.save(TALKING, id, self.after_talking(id)?, talking)?;
        Ok(Ok(Began { seq, name }))
    }

    /// The talk is over, after `duration_us`.
    pub fn talk_ended(&mut self, id: &Id, seq: i64, duration_us: i64) -> Result<()> {
        self.admin()?;
        self.tx.execute(
            "UPDATE control_talks SET duration_us=? WHERE seq=? AND duration_us IS NULL",
            [duration_us.max(0), seq],
        )?;
        self.silent(id)
    }

    /// The next version of the item that says somebody is talking, which an ended talk keeps counting.
    fn after_talking(&self, id: &Id) -> Result<u64> {
        let version: Option<i64> = self
            .tx
            .query_row(
                "SELECT version FROM control_items WHERE kind=? AND id=?",
                [TALKING, id.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(version.unwrap_or(0) as u64 + 1)
    }

    fn silent(&mut self, id: &Id) -> Result<()> {
        if super::items::value::<Value>(self.tx, TALKING, id.as_str())?.is_some() {
            let version = self.after_talking(id)?;
            self.erase(TALKING, id, version)?;
        }
        Ok(())
    }

    /// GET /cameras/{id}/talks: the last 90 days, newest first, for administrators.
    pub fn talks(&self, id: &Id, limit: u16, cursor: Option<&str>) -> Result<Page<Value>> {
        self.admin()?;
        self.camera_access(id, false, false)?;
        self.page(&format!("talks/{}", id.as_str()), limit, cursor, || {
            let mut q = self.tx.prepare(
                "SELECT at_us,duration_us,by_name,by_device FROM control_talks WHERE camera=? AND at_us>=? ORDER BY seq DESC",
            )?;
            let mut rows = q.query(params![id.as_str(), self.now - sw_api::TALKS_KEPT_US])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                out.push(serde_json::to_value(Talk {
                    at_us: r.get::<_, i64>(0)?.try_into()?,
                    duration_us: r
                        .get::<_, Option<i64>>(1)?
                        .map(|us| (us as u64).try_into())
                        .transpose()?,
                    by_name: r.get(2)?,
                    by_device: r.get(3)?,
                })?);
            }
            Ok(out)
        })
    }
}
