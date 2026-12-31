//! Copy a camera's effective policy sections to other cameras as explicit overrides, in one transaction.
use super::*;
use serde_json::Value;
use sw_api::{CopySettings, Item, Section, Setting};

/// The policy keys each section copies, for both profiles.
pub(crate) fn keys(section: &Section) -> &'static [&'static str] {
    match section {
        Section::Recording => &["mode", "pre_roll_us", "post_roll_us", "timed_stills"],
        Section::Retention => &["max_age_us", "max_bytes", "location_id"],
        Section::Video => VIDEO_KEYS,
        Section::CameraEvents => &[],
    }
}

fn section_tag(section: &Section) -> u8 {
    match section {
        Section::Recording => 0,
        Section::Retention => 1,
        Section::Video => 2,
        Section::CameraEvents => 3,
    }
}

/// The desired camera hardware settings, as policy keys.
pub(crate) const VIDEO_KEYS: &[&str] = &[
    "codec",
    "width",
    "height",
    "fps",
    "bitrate_bps",
    "bitrate_mode",
    "quality",
    "key_interval_frames",
    "smart_codec",
    "osd_clock",
    "osd_title",
    "time_server",
];

fn key(s: &Setting) -> Result<String> {
    Ok(serde_json::to_value(s)?["key"]
        .as_str()
        .ok_or(Error::Unavailable)?
        .to_owned())
}

impl Authorized<'_> {
    /// Copy the source's effective values for the selected sections to each target's overrides. Every version is
    /// checked and the whole resulting configuration validated before anything is written. Replays return the
    /// original items.
    pub fn copy_settings(
        &mut self,
        input: CopySettings,
        receipt: Receipt<'_>,
    ) -> Result<Vec<Item<Value>>> {
        self.admin()?;
        if let Some(done) = self.replayed(&receipt)? {
            return Ok(done);
        }
        let items = self.copy_now(&input)?;
        self.remember(&receipt, &items)?;
        Ok(items)
    }

    /// The copy itself, with no receipt: [`Authorized::copy_settings`], and the retention estimate's apply.
    pub(crate) fn copy_now(&mut self, input: &CopySettings) -> Result<Vec<Item<Value>>> {
        let (backup, versions) = self.copied(input)?;
        let copy_events = input
            .sections
            .iter()
            .any(|s| matches!(s, Section::CameraEvents));
        let source_mode = if copy_events {
            Some(
                self.raw_item(ResourceKind::Camera, &input.source.camera_id)?
                    .map(|item| super::camera_events::stored_mode(&item.value))
                    .ok_or(Error::Rule("not_found"))?,
            )
        } else {
            None
        };
        if let Some(mode) = source_mode {
            let mut modes = self.camera_events_modes()?;
            for t in &input.targets {
                modes.insert(t.camera_id.clone(), mode);
            }
            super::camera_events::check_unique_endpoints(&backup, &modes)?;
        }
        let mut items = vec![];
        for (t, version) in input.targets.iter().zip(versions) {
            let mut value = serde_json::to_value(&backup.cameras[&t.camera_id])?;
            // The backup read strips state and camera_events; a copy keeps each target's state, and copies
            // camera_events only when Section::CameraEvents was selected.
            let raw = self
                .raw_item(ResourceKind::Camera, &t.camera_id)?
                .ok_or(Error::Rule("not_found"))?;
            let state = super::states::stored_state(&raw.value);
            let mode = source_mode.unwrap_or_else(|| super::camera_events::stored_mode(&raw.value));
            super::states::set_state(&mut value, state);
            super::camera_events::set_mode(&mut value, mode);
            // A copy never touches a camera's sound.
            super::sound::set(
                &mut value,
                super::sound::stored(&raw.value).unwrap_or_default(),
            );
            self.apply_item(ResourceKind::Camera, &t.camera_id, version, value)?;
        }
        self.bump_config()?;
        for t in &input.targets {
            items.push(self.resource(ResourceKind::Camera, &t.camera_id)?);
        }
        Ok(items)
    }

    /// The configuration the copy makes, validated, and each target's next version, after checking the request and
    /// every version: what [`Authorized::copy_now`] writes, and what the retention estimate resolves.
    pub(crate) fn copied(&self, input: &CopySettings) -> Result<(sw_api::PutBackup, Vec<u64>)> {
        let mut seen = std::collections::BTreeSet::new();
        if input.targets.is_empty()
            || input.sections.is_empty()
            || !input
                .targets
                .iter()
                .all(|t| t.camera_id != input.source.camera_id && seen.insert(&t.camera_id))
        {
            return Err(Error::Rule("invalid_value"));
        }
        let mut seen_sections = std::collections::BTreeSet::new();
        let mut sections = std::collections::BTreeSet::new();
        for s in &input.sections {
            if !seen_sections.insert(section_tag(s)) {
                return Err(Error::Rule("invalid_value"));
            }
            sections.insert(keys(s));
        }
        let copied: std::collections::BTreeSet<&str> =
            sections.iter().flat_map(|k| k.iter().copied()).collect();
        let source = &input.source.camera_id;
        // Versions first, so a stale request learns that before anything else.
        self.check(
            "camera",
            source,
            Condition::Match(input.source.version.into()),
        )?;
        let mut versions = vec![];
        for t in &input.targets {
            versions.push(self.check(
                "camera",
                &t.camera_id,
                Condition::Match(t.version.into()),
            )?);
        }
        let mut backup = self.backup()?;
        let from = backup.cameras.get(source).ok_or(Error::Rule("not_found"))?;
        let effective = super::policy::resolve(
            &backup,
            self.installation,
            from.template_id.as_ref(),
            Some((source, from)),
        )?;
        let pick = |values: &[sw_api::EffectiveSetting]| -> Result<Vec<Setting>> {
            values
                .iter()
                .filter(|v| copied.contains(v.setting.key.as_str()))
                .map(|v| Ok(serde_json::from_value(serde_json::to_value(&v.setting)?)?))
                .collect()
        };
        let (mut main, sub) = (pick(&effective.main)?, pick(&effective.sub)?);
        // When Recording is copied from a source with no timed_stills at any layer (effective off),
        // write an explicit main-stream `every_s: 0` override so targets with an enabled template or
        // server default become off rather than inheriting it.
        if copied.contains("timed_stills")
            && !main.iter().any(|s| matches!(s, Setting::TimedStills(_)))
        {
            main.push(Setting::TimedStills(sw_api::TimedStills { every_s: 0 }));
        }
        for t in &input.targets {
            let camera = backup
                .cameras
                .get_mut(&t.camera_id)
                .ok_or(Error::Rule("not_found"))?;
            for (layer, values) in [
                (&mut camera.settings.main, &main),
                (&mut camera.settings.sub, &sub),
            ] {
                let mut kept = vec![];
                for s in layer.drain(..) {
                    if !copied.contains(key(&s)?.as_str()) {
                        kept.push(s);
                    }
                }
                kept.extend(values.iter().cloned());
                *layer = kept;
            }
        }
        super::policy::validate(&backup, self.installation)?;
        Ok((backup, versions))
    }
}
