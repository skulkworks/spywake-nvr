//! Clips sent with a link (capability `server.clip_links.v1`): who may send one, and what of the configuration it needs.
//! The links themselves and their keys are never in this database; the transport keeps them in a private file.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use sw_api::{Role, User};

/// The camera a clip is read from, as it is when somebody who may asks for it.
#[derive(Clone, Debug)]
pub struct ClipSource {
    /// What the camera is called.
    pub name: String,
    /// The name its footage is stored under.
    pub archive: String,
    /// Its lifecycle generation. Another one later means that it was disabled in between.
    pub generation: u64,
}

impl Authorized<'_> {
    /// Whoever may send clips at all: administrators, and the people they allow it.
    pub fn may_send_links(&self) -> Result<()> {
        match self.session.may_send_links {
            true => Ok(()),
            false => Err(Error::Rule("forbidden")),
        }
    }

    /// The camera to send a clip of, for somebody who may send links and play it back, and hear it if the clip is to have
    /// its `sound`.
    pub fn clip_source(&self, camera: &Id, sound: bool) -> Result<ClipSource> {
        self.may_send_links()?;
        self.camera_access(camera, false, true)?;
        self.camera_video(camera)?;
        if sound && !self.may_hear_recorded(camera) {
            return Err(Error::Rule("forbidden"));
        }
        let name = self.tx.query_row(
            "SELECT json_extract(value,'$.name') FROM control_items WHERE kind='camera' AND id=?",
            [camera.as_str()],
            |r| r.get(0),
        )?;
        Ok(ClipSource {
            name,
            archive: self.archive_name(camera)?,
            generation: self.lifecycle_generation(camera)?,
        })
    }

    /// For the server itself, which goes on with a clip after whoever asked for it has gone: the same camera, as long as
    /// `person` may still send a clip of it. The computer's owner is no person of the list, and always may.
    pub fn clip_source_for(&self, person: &Id, camera: &Id, sound: bool) -> Result<ClipSource> {
        self.admin()?;
        if person != self.installation() {
            let user = super::items::value::<User>(self.tx, "user", person.as_str())?;
            let user = user.ok_or(Error::Rule("forbidden"))?;
            let sees =
                |g: &sw_api::Grant| g.camera_id == *camera && g.playback && (g.sound || !sound);
            let may = matches!(user.role, Role::Admin)
                || user.may_send_links && user.grants.iter().any(sees);
            if !may {
                return Err(Error::Rule("forbidden"));
            }
        }
        self.clip_source(camera, sound)
    }

    /// The names of those of `people` who are still there.
    pub fn names_of(&self, people: BTreeSet<Id>) -> Result<BTreeMap<Id, String>> {
        let mut names = BTreeMap::new();
        for id in people {
            if let Some(user) = super::items::value::<User>(self.tx, "user", id.as_str())? {
                names.insert(id, user.name);
            }
        }
        Ok(names)
    }
}
