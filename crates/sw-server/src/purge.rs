//! `spywake camera remove --purge <key>`: counts what the removal would delete, prints the
//! lines the web's Remove dialog shows, asks, and removes only on "y" or "yes" typed at a terminal. The
//! count and the removal are the server's own (`sw_serve::Server::removal_count` and `remove_camera`, the code of GET
//! /cameras/{id}/removal and POST /cameras/{id}/remove) while it runs; while it is stopped, the same count is read
//! from each location's index opened read-only and the same transaction removes the camera, and the server deletes
//! the footage and events at its next start.
use crate::admin::{Admin, call};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{io::Write, path::Path};
use sw_api::RemovalCount;
use sw_control::{Control, Credential};

/// What the CLI shows before it asks.
#[derive(Serialize, Deserialize)]
pub struct Preview {
    /// The camera.
    pub camera_id: sw_api::Id,
    /// Its archive key.
    pub key: String,
    /// Its display name.
    pub name: String,
    /// Its version, the removal's If-Match.
    pub version: u64,
    /// What the removal would delete.
    pub count: RemovalCount,
}

/// Runs the command: count, show, ask, remove.
pub async fn run(data: &Path, name: &str) -> Result<()> {
    let preview: Preview = serde_json::from_slice(
        &call(
            data,
            Admin::RemovalCount {
                name: name.to_owned(),
            },
        )
        .await?,
    )?;
    let zone = crate::analysis::timezone()
        .ok()
        .and_then(|name| jiff::tz::TimeZone::get(&name).ok())
        .unwrap_or(jiff::tz::TimeZone::UTC);
    print!("{}", lines(&preview, &zone));
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        bail!(
            "nothing was removed: standard input is not a terminal, so the question could not be answered; run the command in a terminal"
        );
    }
    print!("Remove {} and delete all of this? [y/N] ", preview.name);
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        println!("Nothing was removed.");
        return Ok(());
    }
    let removed: sw_api::Removed = serde_json::from_slice(
        &call(
            data,
            Admin::Purge {
                name: preview.key.clone(),
                version: preview.version,
                key: uuid::Uuid::new_v4().hyphenated().to_string(),
            },
        )
        .await?,
    )?;
    let away: Vec<_> = removed
        .removal
        .footage
        .locations
        .iter()
        .filter(|l| l.state == "away")
        .map(|l| format!("“{}”", l.name))
        .collect();
    if away.is_empty() {
        println!(
            "{} was removed. Its footage and events are being deleted.",
            preview.name
        );
    } else {
        println!(
            "{} was removed. Footage on {} will be deleted when that drive is connected.",
            preview.name,
            away.join(", ")
        );
    }
    Ok(())
}

/// The camera to remove by its key, with its version: `not_found` for one that is not configured.
pub(crate) fn subject(
    c: &mut Control,
    name: &str,
) -> sw_control::Result<(sw_api::Id, String, String, u64)> {
    c.read(Credential::Owner, "unix", |a| {
        let (id, key, display) = a.local_camera(name)?;
        let version = a.resource(sw_control::ResourceKind::Camera, &id)?.version;
        Ok((id, key, display, version.into()))
    })
}

/// The footage of `archive` on every configured location, read with the server stopped: each location's index opened
/// read-only, a location whose volume is not mounted by its tag counted as away.
pub(crate) fn measure_offline(
    c: &mut Control,
    settings: &sw_control::recorder::Settings,
    archive: &str,
) -> sw_control::Result<Vec<sw_serve::removal::LocationFigures>> {
    let (plan, configured) = c.read(Credential::Owner, "unix", |a| {
        Ok((a.recording_plan(None, settings)?, a.footage_locations()?))
    })?;
    let open: Vec<_> = plan
        .map(|p| p.locations)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|loc| {
            let volume = loc
                .tag
                .as_deref()
                .and_then(|t| sw_store::VolumeId::parse(t).ok())
                .filter(|v| v.is_present(&loc.root))?;
            let reader = sw_store::ArchiveReader::open_read_only(sw_store::Config {
                root: loc.root.clone(),
                index: loc.index.clone(),
                volume: Some(volume),
                quota_bytes: loc.quota_bytes,
                segment_seconds: settings.segment_seconds,
                retention: Default::default(),
                removing: Default::default(),
            })
            .ok()?;
            Some(sw_serve::removal::OpenLocation {
                id: loc.id,
                reader,
                status: None,
            })
        })
        .collect();
    Ok(sw_serve::removal::measure(&configured, &open, archive))
}

/// The analysis store's figures for `camera`, read with the server stopped: none stored without a store, `None` when
/// it could not be read.
pub(crate) fn analysis_offline(
    data: &Path,
    camera: &str,
) -> Option<sw_analysis_store::CameraFigures> {
    let (db, root) = crate::analysis_config::store_paths(data);
    let timed_db = crate::analysis_config::timed_store_path(data);
    let mut figures = if db.is_file() {
        match sw_analysis_store::AnalysisStore::open_current(&db, &root)
            .and_then(|s| s.reader())
            .and_then(|r| r.camera_figures(camera))
        {
            Ok(figures) => figures,
            Err(error) => {
                eprintln!("the camera's events could not be counted: {error}");
                return None;
            }
        }
    } else {
        Default::default()
    };
    if timed_db.is_file()
        && let Ok(reader) = sw_analysis_store::TimedReader::open(&timed_db, &root)
        && let Ok(bytes) = reader.camera_picture_bytes(camera)
    {
        figures.picture_bytes = figures.picture_bytes.saturating_add(bytes);
    }
    Some(figures)
}

fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn hours(us: u64) -> String {
    let h = us as f64 / 3_600_000_000.0;
    if h < 0.1 {
        "less than an hour".to_owned()
    } else if h < 10.0 {
        format!("{h:.1} hours")
    } else {
        format!("{} hours", thousands(h.round() as u64))
    }
}

fn size(bytes: u64) -> String {
    let gb = bytes as f64 / 1e9;
    if gb < 10.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{} GB", thousands(gb.round() as u64))
    }
}

fn date(us: i64, zone: &jiff::tz::TimeZone) -> String {
    let Ok(at) = jiff::Timestamp::from_microsecond(us) else {
        return "?".to_owned();
    };
    let at = zone.to_datetime(at);
    let now = zone.to_datetime(jiff::Timestamp::now());
    if at.year() == now.year() {
        at.strftime("%-d %b").to_string()
    } else {
        at.strftime("%-d %b %Y").to_string()
    }
}

fn span(
    first: Option<sw_api::TimeUs>,
    last: Option<sw_api::TimeUs>,
    zone: &jiff::tz::TimeZone,
) -> String {
    match (first, last) {
        (Some(first), Some(last)) => {
            let (a, b) = (date(first.into(), zone), date(last.into(), zone));
            if a == b {
                format!("on {a}")
            } else {
                format!("{a} – {b}")
            }
        }
        _ => String::new(),
    }
}

/// The lines of the Remove dialog for a terminal.
pub fn lines(p: &Preview, zone: &jiff::tz::TimeZone) -> String {
    let mut out = format!(
        "Removing {} takes the camera off every device now and deletes its footage and events. It can't be undone.\n",
        p.name
    );
    for line in items(&p.count, zone, true) {
        out.push_str(&format!("  • {line}\n"));
    }
    out
}

/// What a removal deletes, one line each, as the dialog lists it. `settings` adds the line for the camera's zones,
/// masks and settings, which a camera removed under the rule before removal had its own action no longer has.
pub(crate) fn items(
    c: &sw_api::RemovalCount,
    zone: &jiff::tz::TimeZone,
    settings: bool,
) -> Vec<String> {
    let mut out = vec![];
    let mut item = |line: String| out.push(line);
    let at_least = |yes: bool| if yes { "At least " } else { "" };
    let recorded: u64 = c.footage.recorded_us.into();
    if recorded == 0 && u64::from(c.footage.bytes) == 0 {
        item(format!(
            "{}No footage",
            if c.footage.at_least { "At least: " } else { "" }
        ));
    } else {
        item(format!(
            "{}{} of footage, {} ({})",
            at_least(c.footage.at_least),
            hours(recorded),
            span(c.footage.first_us, c.footage.last_us, zone),
            size(c.footage.bytes.into())
        ));
    }
    match c.events.count.map(u64::from) {
        None => item("The events couldn't be counted. All of them will be deleted.".to_owned()),
        Some(0) => item("No events".to_owned()),
        Some(1) => item(format!(
            "1 event {}, with its pictures",
            span(c.events.first_us, c.events.last_us, zone)
        )),
        Some(n) => item(format!(
            "{} events, {}, with their pictures",
            thousands(n),
            span(c.events.first_us, c.events.last_us, zone)
        )),
    }
    if settings {
        item("Its zones, masks and settings".to_owned());
    }
    match c.rules.turned_off.as_slice() {
        [] => {}
        [one] => item(format!(
            "The rule “{}” watches only this camera and will be turned off",
            one.name
        )),
        many => item(format!(
            "{} rules watch only this camera and will be turned off",
            many.len()
        )),
    }
    match c.rules.changed.as_slice() {
        [] => {}
        [one] => item(format!("It's taken out of the rule “{}”", one.name)),
        many => item(format!(
            "It's taken out of {} other notification rules",
            many.len()
        )),
    }
    match u64::from(c.footage.quarantined) {
        0 => {}
        1 => item("1 damaged file is kept in quarantine and isn't deleted.".to_owned()),
        n => item(format!(
            "{} damaged files are kept in quarantine and aren't deleted.",
            thousands(n)
        )),
    }
    for l in &c.footage.locations {
        match l.reason.as_deref() {
            Some("away") => item(format!(
                "Footage on “{}” can't be counted because the drive isn't connected. It will be deleted when it's back.",
                l.name
            )),
            Some("checking") => item(format!(
                "“{}” is still being checked, so its footage may be more than counted. All of it will be deleted.",
                l.name
            )),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_api::{EventCount, FootageCount, LocationCount, PictureCount, RuleChanges, RuleName};

    fn id(n: u8) -> sw_api::Id {
        format!("00000000-0000-4000-8000-0000000000{n:02x}")
            .try_into()
            .unwrap()
    }

    #[test]
    fn the_cli_prints_the_dialogs_lines_with_their_lower_bounds() {
        let first = 1_763_294_400_000_000i64; // 16 Nov 2025, 12:00 UTC
        let last = first + 30 * 86_400_000_000;
        let location = |n: u8, name: &str, reason: Option<&str>| LocationCount {
            location_id: id(n),
            name: name.into(),
            recorded_us: 0u64.try_into().unwrap(),
            bytes: 0u64.try_into().unwrap(),
            first_us: None,
            last_us: None,
            quarantined: 0u64.try_into().unwrap(),
            at_least: reason.is_some(),
            reason: reason.map(Into::into),
        };
        let preview = Preview {
            camera_id: id(1),
            key: "porch".into(),
            name: "Front porch".into(),
            version: 3,
            count: RemovalCount {
                footage: FootageCount {
                    recorded_us: (142 * 3_600_000_000u64).try_into().unwrap(),
                    bytes: 183_000_000_000u64.try_into().unwrap(),
                    first_us: Some(first.try_into().unwrap()),
                    last_us: Some(last.try_into().unwrap()),
                    quarantined: 3u64.try_into().unwrap(),
                    at_least: true,
                    locations: vec![
                        location(2, "Main", None),
                        location(3, "Disk Two 2TB", Some("away")),
                        location(4, "Backup", Some("checking")),
                    ],
                },
                events: EventCount {
                    count: Some(1204u64.try_into().unwrap()),
                    first_us: Some(first.try_into().unwrap()),
                    last_us: Some(last.try_into().unwrap()),
                    at_least: false,
                },
                pictures: PictureCount {
                    bytes: Some(10u64.try_into().unwrap()),
                },
                rules: RuleChanges {
                    changed: vec![
                        RuleName {
                            id: id(5),
                            name: "A".into(),
                        },
                        RuleName {
                            id: id(6),
                            name: "B".into(),
                        },
                    ],
                    turned_off: vec![RuleName {
                        id: id(7),
                        name: "Night person alert".into(),
                    }],
                },
            },
        };
        let text = lines(&preview, &jiff::tz::TimeZone::UTC);
        for expected in [
            "  • At least 142 hours of footage, 16 Nov 2025 – 16 Dec 2025 (183 GB)\n",
            "  • 1,204 events, 16 Nov 2025 – 16 Dec 2025, with their pictures\n",
            "  • Its zones, masks and settings\n",
            "  • The rule “Night person alert” watches only this camera and will be turned off\n",
            "  • It's taken out of 2 other notification rules\n",
            "  • 3 damaged files are kept in quarantine and aren't deleted.\n",
            "  • Footage on “Disk Two 2TB” can't be counted because the drive isn't connected. It will be deleted when it's back.\n",
            "  • “Backup” is still being checked, so its footage may be more than counted. All of it will be deleted.\n",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
        assert_eq!(hours(3_600_000_000 * 7 / 2), "3.5 hours");
        assert_eq!(hours(1_000_000), "less than an hour");
        assert_eq!(size(3_400_000_000), "3.4 GB");
    }
}
