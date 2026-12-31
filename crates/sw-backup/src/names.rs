//! What the folders of copies are called: the day, then the time, the camera and what was seen, in the home's local time.
use jiff::{Timestamp, tz::TimeZone};

/// The longest a camera's name may be in a folder's name, in characters.
const CAMERA_CHARS: usize = 60;

/// The day's folder and the event's folder in it, like `2026-12-27` and `18-04-33 Driveway, person`.
pub fn event(at_us: i64, zone: &TimeZone, camera: &str, seen: &[&str]) -> (String, String) {
    let at = zone.to_datetime(Timestamp::from_microsecond(at_us).unwrap_or(Timestamp::UNIX_EPOCH));
    let time = at.strftime("%H-%M-%S").to_string();
    (
        at.strftime("%Y-%m-%d").to_string(),
        titled(&time, camera, seen),
    )
}

/// The event's folder by its time as text.
pub fn titled(time: &str, camera: &str, seen: &[&str]) -> String {
    let mut name = format!("{} {}", plain(time), plain(camera));
    if !seen.is_empty() {
        name.push_str(", ");
        name.push_str(&plain(&seen.join(", ")));
    }
    name
}

/// The event's folder in a bucket, `2026-12-27/18-04-33-7f3a91c2`: when it was and nothing else. The letters keep two
/// events of the same second apart.
pub fn online(at_us: i64, zone: &TimeZone, id: &str) -> String {
    let at = zone.to_datetime(Timestamp::from_microsecond(at_us).unwrap_or(Timestamp::UNIX_EPOCH));
    let short: String = id
        .chars()
        .rev()
        .filter(char::is_ascii_hexdigit)
        .take(8)
        .collect();
    format!(
        "{}-{}",
        at.strftime("%Y-%m-%d/%H-%M-%S"),
        short.to_lowercase()
    )
}

/// `text` without what a Windows, a Mac or a Linux disk refuses in a name.
pub fn plain(text: &str) -> String {
    let clean: String = text
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .take(CAMERA_CHARS)
        .collect();
    let clean = clean.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if clean.is_empty() {
        "Camera".into()
    } else {
        clean.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_says_when_where_and_what_and_fits_any_disk() {
        let zone = TimeZone::get("Europe/Amsterdam").unwrap();
        // 27 December 2026, 17:04:33 UTC.
        let at = 1_798_391_073_000_000;
        assert_eq!(
            event(at, &zone, "Driveway", &["person", "car"]),
            ("2026-12-27".into(), "18-04-33 Driveway, person, car".into())
        );
        assert_eq!(event(at, &zone, "Gate", &[]).1, "18-04-33 Gate");
        let id = "11111111-0000-4000-8000-00002c19a3f7";
        assert_eq!(online(at, &zone, id), "2026-12-27/18-04-33-7f3a91c2");
        assert_eq!(
            event(at, &zone, "../Back/Yard: \"left\"? ", &[]).1,
            "18-04-33 -Back-Yard- -left--"
        );
        assert_eq!(event(at, &zone, " .. ", &[]).1, "18-04-33 Camera");
    }
}
