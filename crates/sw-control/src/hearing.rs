//! Who may hear what was recorded (`sound` beside `playback` in a grant, capability `media.sound.recorded`). Hearing a camera
//! live is in sound.rs.
use super::*;
use sw_api::{Grant, Role};

impl Authorized<'_> {
    /// Whether this caller may hear a camera's recordings: an administrator, or somebody whose grant has both playing it back
    /// and its sound. A key goes by its own grant. Whether the camera's sound is off now doesn't matter, as older sound may
    /// be there. The caller has passed the check for playing it back.
    pub fn may_hear_recorded(&self, camera: &Id) -> bool {
        let session = self.session();
        matches!(session.role, Role::Admin) || hears_recorded(&session.grants, camera)
    }
}

pub(crate) fn hears_recorded(grants: &[Grant], camera: &Id) -> bool {
    grants
        .iter()
        .any(|g| g.camera_id == *camera && g.playback && g.sound)
}
