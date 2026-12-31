//! Conversion from [`IncidentNotice`] to [`sw_notify::Notification`].

use serde_json::{Map, Value};
use sw_notify::{Image, ImageType, Notification, Priority};
use url::Url;

use crate::types::{IncidentNotice, NoticePhase};

/// Maximum length of [`Notification::id`] in ASCII bytes.
/// Matches `crates/sw-notify/src/types.rs`.
pub(crate) const MAX_ID_LEN: usize = 128;
/// Maximum length of [`Notification::title`] in Unicode scalar values.
/// Matches `crates/sw-notify/src/types.rs`.
pub(crate) const MAX_TITLE_CHARS: usize = 200;
/// Maximum length of [`Notification::body`] in Unicode scalar values.
/// Matches `crates/sw-notify/src/types.rs`.
pub(crate) const MAX_BODY_CHARS: usize = 2000;
/// Maximum number of tags in [`Notification::tags`].
/// Matches `crates/sw-notify/src/types.rs`.
pub(crate) const MAX_TAGS: usize = 16;
/// Maximum length of a single tag in [`Notification::tags`] in Unicode scalar values.
/// Matches `crates/sw-notify/src/types.rs`.
pub(crate) const MAX_TAG_CHARS: usize = 64;

/// The notification for a notice; `base` is the client origin the link is made from.
///
/// The returned [`Notification`] always satisfies `sw-notify`'s validation limits:
/// - `id` is `<incident>-start`, `<incident>-zone-<time the zone was reached>`,
///   `<incident>-named-<time the name was sure>` or `<incident>-end`, within `MAX_ID_LEN`.
/// - `title` is cut to at most 200 Unicode scalar values. For `left_object` and
///   `object_removed`, it is `"Left object"` or `"Object removed"` (with `" ended"` on
///   [`NoticePhase::End`]). Empty entries in `class_names` are ignored when forming
///   `<classes>`, and any other kind beside `"motion"` uses `<classes>` when non-empty
///   class names are present and capitalized `kind` otherwise.
/// - `body` for `left_object` and `object_removed` is `"<zone> · <camera>"` (plus
///   `" · with a person"` when `with_person` is `Some(true)`), cut to 2,000 Unicode scalar
///   values. For other kinds, it ignores empty entries in `zone_names` and drops whole
///   names from the end with `" and N more"` when needed to stay within 2,000 Unicode
///   scalar values. When the first name together with `"Zones: "` and `" and N more"` (or
///   `"Zones: "` alone when there is only one zone) does not fit in 2,000 characters,
///   `body` falls back to `"1 zone"` or `"<N> zones"`.
/// - `link` is `None` when `base`'s scheme is not `http` or `https`, when `base` has a
///   username or password, or when joining `/events?incident=<id>` fails. A `base` with a
///   path prefix is not supported (its path is replaced).
/// - `tags` keeps up to 16 non-empty `class_names` after replacing each comma with a space
///   and trimming whitespace, each cut to 64 Unicode scalar values.
/// - `image` accepts exact lowercase `"image/jpeg"`, `"image/png"` and `"image/webp"` media types and drops others.
pub fn notification(notice: &IncidentNotice, base: &Url) -> Notification {
    // An alert for a zone reached later, or for an animal named later, is a start to whoever gets it, with an id of its own: a receiver that drops
    // repeats must not take it for the start another rule sent.
    let (phase_str, id_suffix) = match notice.phase {
        NoticePhase::Start => ("start", "start".to_owned()),
        NoticePhase::Reached => ("start", format!("zone-{}", notice.moment_us())),
        NoticePhase::Named | NoticePhase::Turned => {
            ("start", format!("named-{}", notice.moment_us()))
        }
        NoticePhase::End => ("end", "end".to_owned()),
    };

    let id = truncate_ascii(&format!("{}-{id_suffix}", notice.incident), MAX_ID_LEN);

    let time_us = match notice.phase {
        NoticePhase::Start | NoticePhase::Reached | NoticePhase::Named | NoticePhase::Turned => {
            notice.moment_us()
        }
        NoticePhase::End => notice.end_us.unwrap_or(notice.activity_start_us),
    };

    let title = format_title(notice);
    let body = if is_left_object(&notice.kind) {
        format_left_body(notice)
    } else {
        format_body(&notice.zone_names)
    };
    let link = build_link(base, notice.incident);

    let tags: Vec<String> = notice
        .class_names
        .iter()
        .filter_map(|name| {
            let cleaned = name.replace(',', " ");
            let trimmed = cleaned.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(truncate_chars(trimmed, MAX_TAG_CHARS))
            }
        })
        .take(MAX_TAGS)
        .collect();

    let image = notice.snapshot.as_ref().and_then(|snap| {
        let media_type = match snap.media_type.as_str() {
            "image/jpeg" => ImageType::Jpeg,
            "image/png" => ImageType::Png,
            "image/webp" => ImageType::Webp,
            _ => return None,
        };
        Some(Image {
            bytes: snap.bytes.clone(),
            media_type,
            width: snap.width,
            height: snap.height,
        })
    });

    let event = build_event_json(notice, phase_str);

    Notification {
        id,
        time_us,
        title,
        body,
        link,
        priority: Priority::Normal,
        tags,
        image,
        event,
    }
}

fn build_link(base: &Url, incident: uuid::Uuid) -> Option<Url> {
    if !matches!(base.scheme(), "http" | "https") {
        return None;
    }
    if !base.username().is_empty() || base.password().is_some() {
        return None;
    }
    base.join(&format!("/events?incident={incident}")).ok()
}

fn is_left_object(kind: &str) -> bool {
    matches!(kind, "left_object" | "object_removed")
}

/// What happened, for a notification that already names its camera: "Person", "Left object", "Car, Person ended".
pub fn description(notice: &IncidentNotice) -> String {
    let happened = capitalize_first(&subject(notice));
    match notice.phase {
        NoticePhase::Start | NoticePhase::Reached | NoticePhase::Named | NoticePhase::Turned => {
            happened
        }
        NoticePhase::End => format!("{happened} ended"),
    }
}

fn subject(notice: &IncidentNotice) -> String {
    let classes: Vec<&str> = notice
        .class_names
        .iter()
        .map(String::as_str)
        .filter(|name| !name.is_empty())
        .collect();
    match notice.kind.as_str() {
        "left_object" => "Left object".to_string(),
        "object_removed" => "Object removed".to_string(),
        "motion" => "Motion".to_string(),
        _ if !classes.is_empty() => classes.join(", "),
        kind => capitalize_first(kind),
    }
}

fn format_title(notice: &IncidentNotice) -> String {
    let mut title = subject(notice);
    if !is_left_object(&notice.kind) {
        title.push_str(" on ");
        title.push_str(&notice.camera_name);
    }
    if notice.phase == NoticePhase::End {
        title.push_str(" ended");
    }
    truncate_chars(&title, MAX_TITLE_CHARS)
}

fn format_left_body(notice: &IncidentNotice) -> String {
    let zones: Vec<&str> = notice
        .zone_names
        .iter()
        .map(String::as_str)
        .filter(|name| !name.is_empty())
        .collect();
    let mut out = if zones.is_empty() {
        notice.camera_name.clone()
    } else {
        format!("{} · {}", zones.join(", "), notice.camera_name)
    };
    if notice.with_person == Some(true) {
        out.push_str(" · with a person");
    }
    truncate_chars(&out, MAX_BODY_CHARS)
}

fn format_body(zone_names: &[String]) -> String {
    let names: Vec<&str> = zone_names
        .iter()
        .map(String::as_str)
        .filter(|name| !name.is_empty())
        .collect();
    if names.is_empty() {
        return String::new();
    }

    const PREFIX: &str = "Zones: ";
    const SEP: &str = ", ";
    let prefix_chars = PREFIX.chars().count();
    let sep_chars = SEP.chars().count();

    let name_chars: Vec<usize> = names.iter().map(|name| name.chars().count()).collect();
    let total = names.len();

    let full_chars = prefix_chars
        .saturating_add(
            name_chars
                .iter()
                .copied()
                .fold(0usize, usize::saturating_add),
        )
        .saturating_add(total.saturating_sub(1).saturating_mul(sep_chars));
    if full_chars <= MAX_BODY_CHARS {
        let mut out = String::from(PREFIX);
        for (idx, name) in names.iter().enumerate() {
            if idx > 0 {
                out.push_str(SEP);
            }
            out.push_str(name);
        }
        return out;
    }

    let mut kept_chars = prefix_chars;
    let mut best_k = 0usize;
    for (idx, &len) in name_chars.iter().enumerate() {
        let k = idx.saturating_add(1);
        if k >= total {
            break;
        }
        if idx > 0 {
            kept_chars = kept_chars.saturating_add(sep_chars);
        }
        kept_chars = kept_chars.saturating_add(len);
        let dropped = total.saturating_sub(k);
        let suffix_chars = format!(" and {dropped} more").chars().count();
        if kept_chars.saturating_add(suffix_chars) <= MAX_BODY_CHARS {
            best_k = k;
        } else {
            // Each additional non-empty name adds at least sep (2) + 1 = 3 chars while
            // decreasing `dropped` shrinks the suffix by at most 1 digit, so total length
            // is strictly increasing with k.
            break;
        }
    }

    if best_k == 0 {
        return if total == 1 {
            "1 zone".to_string()
        } else {
            format!("{total} zones")
        };
    }

    let dropped = total.saturating_sub(best_k);
    let mut out = String::from(PREFIX);
    for (idx, name) in names.iter().take(best_k).enumerate() {
        if idx > 0 {
            out.push_str(SEP);
        }
        out.push_str(name);
    }
    out.push_str(&format!(" and {dropped} more"));
    out
}

fn build_event_json(notice: &IncidentNotice, phase_str: &str) -> Value {
    let names = |names: &[String]| {
        let shown = names.iter().filter(|name| !name.is_empty());
        Value::Array(shown.cloned().map(Value::String).collect())
    };
    let mut map = Map::with_capacity(14);
    map.insert(
        "incident_id".to_string(),
        Value::String(notice.incident.to_string()),
    );
    map.insert("phase".to_string(), Value::String(phase_str.to_string()));
    map.insert("kind".to_string(), Value::String(notice.kind.clone()));
    map.insert(
        "camera_id".to_string(),
        Value::String(notice.camera_id.clone()),
    );
    // The names beside the IDs and codes: a person writing an automation goes by them.
    map.insert(
        "camera_name".to_string(),
        Value::String(notice.camera_name.clone()),
    );
    map.insert(
        "classes".to_string(),
        Value::Array(notice.classes.iter().map(|&c| Value::from(c)).collect()),
    );
    map.insert("class_names".to_string(), names(&notice.class_names));
    map.insert(
        "zone_ids".to_string(),
        Value::Array(notice.zone_ids.iter().cloned().map(Value::String).collect()),
    );
    map.insert("zone_names".to_string(), names(&notice.zone_names));
    map.insert("start_us".to_string(), Value::from(notice.start_us));
    map.insert(
        "activity_start_us".to_string(),
        Value::from(notice.activity_start_us),
    );
    map.insert(
        "end_us".to_string(),
        match notice.end_us {
            Some(end_us) => Value::from(end_us),
            None => Value::Null,
        },
    );
    if notice.phase == NoticePhase::Reached
        && let Some(reached_us) = notice.reached_us
    {
        map.insert("reached_us".to_string(), Value::from(reached_us));
    }
    if let Some(with_person) = notice.with_person {
        map.insert("with_person".to_string(), Value::Bool(with_person));
    }
    Value::Object(map)
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => {
            let mut out = String::with_capacity(s.len());
            for ch in first.to_uppercase() {
                out.push(ch);
            }
            out.push_str(chars.as_str());
            out
        }
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => s.get(..byte_idx).unwrap_or_default().to_string(),
        None => s.to_string(),
    }
}

fn truncate_ascii(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        s.to_string()
    } else {
        truncate_chars(s, max_bytes)
    }
}
