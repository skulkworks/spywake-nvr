//! What a video settings plan needs to know about one camera, read at one consistent cut.
use super::*;
use rusqlite::OptionalExtension;
use sw_api::{Profile, ReadSetting};

/// One camera's configuration as a video plan uses it. Nothing here is a secret: the credential is named by its
/// private file reference, which only the server's secret store can open.
pub struct PlanCamera {
    /// The camera's configuration version.
    pub version: u64,
    /// The management URL and driver, if configured.
    pub management: Option<(String, String)>,
    /// The configured credential-free RTSP endpoints, main then sub.
    pub endpoints: [Option<String>; 2],
    /// The camera's credential and its secret file reference, if it has one.
    pub credential: Option<(Id, Option<String>)>,
    /// The effective video settings for the selected stream, which a later change of template or defaults alters.
    pub inherited: Vec<ReadSetting>,
    /// The key the camera login vault keeps this device's refusal history under: the discovery key when the camera
    /// was added from a discovery, otherwise one derived from the camera ID.
    pub vault_key: String,
    /// The recorder's name for the camera, under which it publishes the camera's login gate.
    pub archive_name: String,
    /// The camera's login fingerprint, which the gate for its current login carries.
    pub login: String,
    /// The camera's own values and addresses now: what a server-side save of a plan's applied values checks against.
    pub baseline: OwnBaseline,
}

/// A camera's own values (its sparse per-stream overrides) and its addresses, as a plan's preview found them. The
/// server saves a verified plan's values as the camera's own only while the addresses are these and no leaf the save
/// writes has changed from these.
#[derive(Debug, Clone)]
pub struct OwnBaseline {
    /// The management URL and driver.
    pub management: Option<(String, String)>,
    /// The main and sub stream addresses.
    pub endpoints: [Option<String>; 2],
    /// The camera's own leaves, main then sub.
    pub own: [Vec<ReadSetting>; 2],
}

/// What a server-side save of a verified plan's values as the camera's own did. Any other failure is the error a
/// camera write would give.
#[derive(Debug, Clone, PartialEq)]
pub enum OwnSaved {
    /// Saved: the camera's new configuration version.
    Saved(u64),
    /// The camera's management address or a stream address is no longer the one the plan was previewed on: the values
    /// were verified on other hardware, so nothing is saved.
    AddressChanged,
    /// These own leaves, by stream and key, changed since the preview: nothing is saved over them.
    ChangedSince(Vec<(Profile, String)>),
}

fn own_baseline(camera: sw_api::Camera) -> OwnBaseline {
    OwnBaseline {
        management: camera.management.map(|m| (m.url, m.driver)),
        endpoints: [camera.endpoints.main, camera.endpoints.sub],
        own: [camera.settings.main, camera.settings.sub],
    }
}

/// Whether two leaf values are the same; a missing leaf and a null one both mean "not set".
fn same_leaf(a: Option<&ReadSetting>, b: Option<&ReadSetting>) -> bool {
    let value = |l: Option<&ReadSetting>| l.and_then(|l| l.value.clone());
    value(a) == value(b)
}

/// The leaf `key` in a stream's own leaves.
fn leaf<'a>(leaves: &'a [ReadSetting], key: &str) -> Option<&'a ReadSetting> {
    leaves.iter().find(|l| l.key == key)
}

/// The stream's own leaves, main then sub.
fn index(stream: &Profile) -> usize {
    usize::from(matches!(stream, Profile::Sub))
}

impl Authorized<'_> {
    /// Read one plan target, admin only. With `version`, a different current version is a stale edit.
    pub fn plan_camera(
        &self,
        id: &Id,
        version: Option<u64>,
        stream: &Profile,
    ) -> Result<PlanCamera> {
        self.admin()?;
        if let Some(v) = version {
            self.check("camera", id, Condition::Match(v))?;
        }
        let item = self
            .raw_item(ResourceKind::Camera, id)?
            .ok_or(Error::Rule("not_found"))?;
        let camera: sw_api::Camera = serde_json::from_value(item.value)?;
        let effective = self.effective(id)?;
        let values = match stream {
            Profile::Main => &effective.values.main,
            Profile::Sub => &effective.values.sub,
        };
        let baseline = own_baseline(camera.clone());
        let video = super::copy::VIDEO_KEYS;
        let inherited = values
            .iter()
            .filter(|v| video.contains(&v.setting.key.as_str()))
            .map(|v| v.setting.clone())
            .collect();
        let credential = camera
            .credential_id
            .map(|c| Ok::<_, Error>((c.clone(), self.vault_ref(ResourceKind::Credential, &c)?)))
            .transpose()?;
        let key: Option<String> = self
            .tx
            .query_row(
                "SELECT key FROM control_discovered WHERE camera=? ORDER BY key LIMIT 1",
                [id.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(PlanCamera {
            version: item.version.into(),
            management: camera.management.map(|m| (m.url, m.driver)),
            endpoints: [camera.endpoints.main, camera.endpoints.sub],
            credential,
            inherited,
            vault_key: key.unwrap_or_else(|| format!("camera:{}", id.as_str())),
            archive_name: self.archive_name(id)?,
            login: self.camera_login(id)?,
            baseline,
        })
    }

    /// Camera `id`'s own values and addresses now, admin only.
    pub fn own_baseline(&self, id: &Id) -> Result<OwnBaseline> {
        self.admin()?;
        Ok(own_baseline(serde_json::from_value(
            self.resource(ResourceKind::Camera, id)?.value,
        )?))
    }

    /// Save a verified plan's `values` (the policy leaves it applied to `stream`) as camera `id`'s own values, as the
    /// server, when the camera still has the addresses of `baseline` and none of the leaves the save writes changed
    /// since it: those leaves on `stream`, and the time server on the other stream too (the two must resolve to the
    /// same server). A rename or an edit of other leaves is no conflict. The write is a full replacement of the camera
    /// at its current version, through every check PUT /cameras/{id} makes; a refusal is that write's error.
    ///
    /// With `reviewed`, the camera version a person reviewed after the save met a change (`changed_since`), the leaves
    /// are written over what is there, only at that version (`stale_version` otherwise) and only on the baseline's
    /// addresses.
    pub fn save_video_own(
        &mut self,
        id: &Id,
        baseline: &OwnBaseline,
        stream: &Profile,
        values: &[ReadSetting],
        reviewed: Option<u64>,
    ) -> Result<OwnSaved> {
        let other = match stream {
            Profile::Main => Profile::Sub,
            Profile::Sub => Profile::Main,
        };
        let mut writes = [vec![], vec![]];
        for v in values {
            writes[index(stream)].push(v.clone());
            if v.key == "time_server" {
                writes[index(&other)].push(v.clone());
            }
        }
        self.save_video_profiles(id, baseline, &writes, reviewed)
    }

    /// Save reviewed values for main and sub in the same configuration write.
    pub fn save_video_profiles(
        &mut self,
        id: &Id,
        baseline: &OwnBaseline,
        values: &[Vec<ReadSetting>; 2],
        reviewed: Option<u64>,
    ) -> Result<OwnSaved> {
        self.admin()?;
        let item = self.resource(ResourceKind::Camera, id)?;
        let now = own_baseline(serde_json::from_value(item.value.clone())?);
        if now.management != baseline.management || now.endpoints != baseline.endpoints {
            return Ok(OwnSaved::AddressChanged);
        }
        let version = u64::from(item.version);
        if reviewed.is_some_and(|r| r != version) {
            return Err(Error::Stale(Some(version)));
        }
        let writes = || {
            [Profile::Main, Profile::Sub]
                .into_iter()
                .flat_map(|p| values[index(&p)].iter().map(move |v| (p.clone(), v)))
        };
        let changed: Vec<(Profile, String)> = writes()
            .filter(|(p, v)| {
                !same_leaf(
                    leaf(&now.own[index(p)], &v.key),
                    leaf(&baseline.own[index(p)], &v.key),
                )
            })
            .map(|(p, v)| (p.clone(), v.key.clone()))
            .collect();
        if !changed.is_empty() && reviewed.is_none() {
            return Ok(OwnSaved::ChangedSince(changed));
        }
        let mut settings = now.own;
        for (p, v) in writes() {
            let leaves = &mut settings[index(&p)];
            match leaves.iter_mut().find(|l| l.key == v.key) {
                Some(l) => l.value = v.value.clone(),
                None => leaves.push(v.clone()),
            }
        }
        let [main, sub] = settings;
        let mut value = item.value;
        value["settings"] = serde_json::to_value(sw_api::Profiles { main, sub })?;
        let written = self.put_resource(
            ResourceKind::Camera,
            id,
            Condition::Match(item.version.into()),
            value,
        )?;
        Ok(OwnSaved::Saved(written.version.into()))
    }
}
