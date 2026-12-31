//! How a message's text writes the time an event happened.

use std::time::SystemTime;

use jiff::Timestamp;
use jiff::tz::TimeZone;

const DAY: &str = "%-d %b %Y";

/// The time in a message's text, in the server's `zone`, as the web writes one with its day: "24 Dec 2026 at 15:04:05
/// MST", or with the 12-hour clock "24 Dec 2026 at 3:04:05 PM MST". The year is always there, since an email is kept,
/// and the zone's abbreviation (or its offset, for a zone with no abbreviation), since it may be read in another zone.
pub(crate) fn time_text(date: SystemTime, zone: &TimeZone, twelve_hour: bool) -> String {
    let Ok(timestamp) = Timestamp::try_from(date) else {
        return String::from("an unknown time");
    };
    let at = timestamp.to_zoned_datetime(zone.clone());
    let day = at.strftime(DAY);
    let hour = at.hour().unsigned_abs();
    let (minute, second) = (at.minute().unsigned_abs(), at.second().unsigned_abs());
    let name = at.strftime("%Z");
    if twelve_hour {
        let twelve = match hour % 12 {
            0 => 12,
            other => other,
        };
        let half = if hour < 12 { "AM" } else { "PM" };
        format!("{day} at {twelve}:{minute:02}:{second:02} {half} {name}")
    } else {
        format!("{day} at {hour:02}:{minute:02}:{second:02} {name}")
    }
}

/// The day alone, as [`time_text`] writes it.
pub(crate) fn day_text(date: SystemTime, zone: &TimeZone) -> String {
    match Timestamp::try_from(date) {
        Ok(at) => at.to_zoned_datetime(zone.clone()).strftime(DAY).to_string(),
        Err(_) => String::from("an unknown day"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn at(rfc3339: &str) -> SystemTime {
        let timestamp: Timestamp = rfc3339.parse().unwrap();
        UNIX_EPOCH + Duration::from_secs(u64::try_from(timestamp.as_second()).unwrap())
    }

    fn boise() -> TimeZone {
        TimeZone::get("America/Boise").unwrap()
    }

    #[test]
    fn a_zone_with_daylight_saving_gives_its_own_time_on_both_sides_of_the_change() {
        // Boise changed to daylight time at 02:00 local on 8 Mar 2026 (09:00 UTC), and back at 02:00 on 1 Nov 2026.
        for (utc, long, twelve) in [
            (
                "2026-03-08T08:59:59Z",
                "8 Mar 2026 at 01:59:59 MST",
                "8 Mar 2026 at 1:59:59 AM MST",
            ),
            (
                "2026-03-08T09:00:00Z",
                "8 Mar 2026 at 03:00:00 MDT",
                "8 Mar 2026 at 3:00:00 AM MDT",
            ),
            (
                "2026-11-01T07:59:59Z",
                "1 Nov 2026 at 01:59:59 MDT",
                "1 Nov 2026 at 1:59:59 AM MDT",
            ),
            (
                "2026-11-01T08:00:00Z",
                "1 Nov 2026 at 01:00:00 MST",
                "1 Nov 2026 at 1:00:00 AM MST",
            ),
            (
                "2026-12-24T22:04:05Z",
                "24 Dec 2026 at 15:04:05 MST",
                "24 Dec 2026 at 3:04:05 PM MST",
            ),
            (
                "2026-07-01T06:00:00Z",
                "1 Jul 2026 at 00:00:00 MDT",
                "1 Jul 2026 at 12:00:00 AM MDT",
            ),
            (
                "2026-07-01T18:30:00Z",
                "1 Jul 2026 at 12:30:00 MDT",
                "1 Jul 2026 at 12:30:00 PM MDT",
            ),
        ] {
            assert_eq!(time_text(at(utc), &boise(), false), long, "{utc}");
            assert_eq!(time_text(at(utc), &boise(), true), twelve, "{utc}");
        }
    }

    #[test]
    fn utc_is_named_utc() {
        let date = at("2026-12-24T15:04:05Z");
        assert_eq!(
            time_text(date, &TimeZone::UTC, false),
            "24 Dec 2026 at 15:04:05 UTC"
        );
        assert_eq!(
            time_text(date, &TimeZone::UTC, true),
            "24 Dec 2026 at 3:04:05 PM UTC"
        );
    }
}
