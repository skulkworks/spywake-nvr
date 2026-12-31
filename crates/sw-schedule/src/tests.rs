use super::*;

fn utc_us(year: i16, month: i8, day: i8, hour: i8, minute: i8, second: i8) -> i64 {
    Offset::UTC
        .to_timestamp(Date::constant(year, month, day).at(hour, minute, second, 0))
        .unwrap()
        .as_microsecond()
}

fn hhmm(hour: u16, minute: u16) -> u16 {
    hour * 60 + minute
}

fn bundled_db() -> TimeZoneDatabase {
    TimeZoneDatabase::bundled()
}

fn compile(schedule: &Schedule) -> Result<CompiledSchedule, ScheduleError> {
    CompiledSchedule::new_with_db(schedule, &bundled_db())
}

fn compile_single(
    zone: &str,
    day: Weekday,
    start_minute: u16,
    end_minute: u16,
) -> CompiledSchedule {
    compile(&Schedule {
        zone: zone.to_string(),
        intervals: vec![WeeklyInterval {
            day,
            start_minute,
            end_minute,
        }],
    })
    .unwrap()
}

fn assert_single_span_on_day(
    sched: &CompiledSchedule,
    day_start: i64,
    day_end: i64,
    expected_start: i64,
    expected_end: i64,
) {
    assert!(!sched.active_at(expected_start - 1));
    assert!(sched.active_at(expected_start));
    assert!(sched.active_at(expected_end - 1));
    assert!(!sched.active_at(expected_end));

    let expected_day_changes = if expected_end < day_end {
        vec![
            Change {
                at_us: expected_start,
                active: true,
            },
            Change {
                at_us: expected_end,
                active: false,
            },
        ]
    } else {
        vec![Change {
            at_us: expected_start,
            active: true,
        }]
    };
    assert_eq!(sched.changes(day_start, day_end), expected_day_changes);
    assert_eq!(
        sched.changes(day_start, day_end + 1),
        vec![
            Change {
                at_us: expected_start,
                active: true,
            },
            Change {
                at_us: expected_end,
                active: false,
            },
        ]
    );
}

#[test]
fn boise_2026_spring_and_fall_worked_examples() {
    // Sun 8 March 2026 in America/Boise: 02:00 MST (-7) jumps to 03:00 MDT (-6) at 09:00Z.
    // Whole local day: 00:00 MST (07:00Z) to Mon 9 March 00:00 MDT (06:00Z on 9 March), 23 hours.
    let mar8_start = utc_us(2026, 3, 8, 7, 0, 0);
    let mar8_end = utc_us(2026, 3, 9, 6, 0, 0);
    assert_eq!(mar8_end - mar8_start, 23 * 3600 * 1_000_000);

    // Row 1: Sun 01:30-02:30 -> inside 08:30Z to 09:00Z.
    let s1 = compile_single("America/Boise", Weekday::Sun, hhmm(1, 30), hhmm(2, 30));
    assert_single_span_on_day(
        &s1,
        mar8_start,
        mar8_end,
        utc_us(2026, 3, 8, 8, 30, 0),
        utc_us(2026, 3, 8, 9, 0, 0),
    );

    // Row 2: Sun 02:15-02:45 -> empty on 8 March.
    let s2 = compile_single("America/Boise", Weekday::Sun, hhmm(2, 15), hhmm(2, 45));
    let jump = utc_us(2026, 3, 8, 9, 0, 0);
    assert!(!s2.active_at(jump - 1));
    assert!(!s2.active_at(jump));
    assert!(!s2.active_at(jump + 1));
    assert_eq!(s2.changes(mar8_start, mar8_end), vec![]);

    // Row 3: Sun 02:30-03:30 -> inside 09:00Z to 09:30Z.
    let s3 = compile_single("America/Boise", Weekday::Sun, hhmm(2, 30), hhmm(3, 30));
    assert_single_span_on_day(
        &s3,
        mar8_start,
        mar8_end,
        utc_us(2026, 3, 8, 9, 0, 0),
        utc_us(2026, 3, 8, 9, 30, 0),
    );

    // Sun 1 November 2026 in America/Boise: 02:00 MDT (-6) goes back to 01:00 MST (-7) at 08:00Z.
    // Whole local day: 00:00 MDT (06:00Z) to Mon 2 Nov 00:00 MST (07:00Z on 2 Nov), 25 hours.
    let nov1_start = utc_us(2026, 11, 1, 6, 0, 0);
    let nov1_end = utc_us(2026, 11, 2, 7, 0, 0);
    assert_eq!(nov1_end - nov1_start, 25 * 3600 * 1_000_000);

    // Row 4: Sun 01:15-01:45 -> inside 07:15Z to 08:45Z.
    let s4 = compile_single("America/Boise", Weekday::Sun, hhmm(1, 15), hhmm(1, 45));
    assert_single_span_on_day(
        &s4,
        nov1_start,
        nov1_end,
        utc_us(2026, 11, 1, 7, 15, 0),
        utc_us(2026, 11, 1, 8, 45, 0),
    );

    // Row 5: Sun 00:30-01:30 -> inside 06:30Z to 08:30Z.
    let s5 = compile_single("America/Boise", Weekday::Sun, hhmm(0, 30), hhmm(1, 30));
    assert_single_span_on_day(
        &s5,
        nov1_start,
        nov1_end,
        utc_us(2026, 11, 1, 6, 30, 0),
        utc_us(2026, 11, 1, 8, 30, 0),
    );

    // Row 6: Sun 01:30-03:00 -> inside 07:30Z to 10:00Z.
    let s6 = compile_single("America/Boise", Weekday::Sun, hhmm(1, 30), hhmm(3, 0));
    assert_single_span_on_day(
        &s6,
        nov1_start,
        nov1_end,
        utc_us(2026, 11, 1, 7, 30, 0),
        utc_us(2026, 11, 1, 10, 0, 0),
    );

    // Row 7: Sun 00:00-24:00 -> inside 06:00Z to 07:00Z on 2 November (25 hours).
    let s7 = compile_single("America/Boise", Weekday::Sun, hhmm(0, 0), hhmm(24, 0));
    assert_single_span_on_day(&s7, nov1_start, nov1_end, nov1_start, nov1_end);
}

#[test]
fn europe_london_2026_spring_and_autumn() {
    // Spring: Sun 29 March 2026. 01:00 GMT (UTC+0) jumps to 02:00 BST (UTC+1) at 2026-03-29T01:00:00Z.
    // Whole local day: 2026-03-29T00:00:00Z to 2026-03-29T23:00:00Z (23 hours).
    let mar29_start = utc_us(2026, 3, 29, 0, 0, 0);
    let mar29_end = utc_us(2026, 3, 29, 23, 0, 0);

    // Straddling the spring jump: Sun 00:30-02:30.
    // 00:30 GMT (UTC+0) = 00:30Z; 02:30 BST (UTC+1) = 02:30 - 1h = 01:30Z (1 hour real time).
    let spring_straddle = compile_single("Europe/London", Weekday::Sun, hhmm(0, 30), hhmm(2, 30));
    assert_single_span_on_day(
        &spring_straddle,
        mar29_start,
        mar29_end,
        utc_us(2026, 3, 29, 0, 30, 0),
        utc_us(2026, 3, 29, 1, 30, 0),
    );

    // Straddling into the spring gap: Sun 00:30-01:30.
    // 00:30 GMT = 00:30Z; 01:30 is skipped so end is the jump at 01:00Z.
    let spring_into_gap = compile_single("Europe/London", Weekday::Sun, hhmm(0, 30), hhmm(1, 30));
    assert_single_span_on_day(
        &spring_into_gap,
        mar29_start,
        mar29_end,
        utc_us(2026, 3, 29, 0, 30, 0),
        utc_us(2026, 3, 29, 1, 0, 0),
    );

    // Wholly inside missing hour [01:00, 02:00): Sun 01:15-01:45.
    // Both 01:15 and 01:45 map to the jump at 01:00Z, so the interval is empty.
    let spring_inside_gap = compile_single("Europe/London", Weekday::Sun, hhmm(1, 15), hhmm(1, 45));
    let spring_jump = utc_us(2026, 3, 29, 1, 0, 0);
    assert!(!spring_inside_gap.active_at(spring_jump - 1));
    assert!(!spring_inside_gap.active_at(spring_jump));
    assert_eq!(spring_inside_gap.changes(mar29_start, mar29_end), vec![]);

    // Autumn: Sun 25 October 2026. 02:00 BST (UTC+1) goes back to 01:00 GMT (UTC+0) at 2026-10-25T01:00:00Z.
    // Whole local day: 2026-10-24T23:00:00Z (00:00 BST) to 2026-10-26T00:00:00Z (00:00 GMT), 25 hours.
    let oct25_start = utc_us(2026, 10, 24, 23, 0, 0);
    let oct25_end = utc_us(2026, 10, 26, 0, 0, 0);

    // Straddling the autumn fold: Sun 00:30-01:30.
    // 00:30 BST (UTC+1) = 2026-10-24T23:30:00Z;
    // 01:30 occurs twice, second occurrence is GMT (UTC+0) = 2026-10-25T01:30:00Z (2 hours real time).
    let autumn_straddle = compile_single("Europe/London", Weekday::Sun, hhmm(0, 30), hhmm(1, 30));
    assert_single_span_on_day(
        &autumn_straddle,
        oct25_start,
        oct25_end,
        utc_us(2026, 10, 24, 23, 30, 0),
        utc_us(2026, 10, 25, 1, 30, 0),
    );

    // Wholly inside repeated hour [01:00, 02:00): Sun 01:15-01:45.
    // Start is first 01:15 (BST, UTC+1) = 2026-10-25T00:15:00Z;
    // End is second 01:45 (GMT, UTC+0) = 2026-10-25T01:45:00Z (90 minutes real time).
    let autumn_inside_fold =
        compile_single("Europe/London", Weekday::Sun, hhmm(1, 15), hhmm(1, 45));
    assert_single_span_on_day(
        &autumn_inside_fold,
        oct25_start,
        oct25_end,
        utc_us(2026, 10, 25, 0, 15, 0),
        utc_us(2026, 10, 25, 1, 45, 0),
    );
}

#[test]
fn australia_lord_howe_2026_autumn_and_spring() {
    // Autumn fall-back: Sun 5 April 2026 (first Sunday in April).
    // 02:00 (+11:00) goes back 30 minutes to 01:30 (+10:30) at 2026-04-05 02:00 - 11:00 = 2026-04-04T15:00:00Z.
    // Whole local day: 2026-04-04T13:00:00Z (00:00 +11:00) to 2026-04-05T13:30:00Z (Mon 00:00 +10:30), 24.5 hours.
    let apr5_start = utc_us(2026, 4, 4, 13, 0, 0);
    let apr5_end = utc_us(2026, 4, 5, 13, 30, 0);
    assert_eq!(apr5_end - apr5_start, (24 * 60 + 30) * 60 * 1_000_000);

    // Straddling the autumn fold: Sun 01:00-01:45.
    // 01:00 (+11:00) = 2026-04-04T14:00:00Z;
    // 01:45 occurs twice, second occurrence (+10:30) = 01:45 - 10:30 = 2026-04-04T15:15:00Z (75 minutes).
    let autumn_straddle =
        compile_single("Australia/Lord_Howe", Weekday::Sun, hhmm(1, 0), hhmm(1, 45));
    assert_single_span_on_day(
        &autumn_straddle,
        apr5_start,
        apr5_end,
        utc_us(2026, 4, 4, 14, 0, 0),
        utc_us(2026, 4, 4, 15, 15, 0),
    );

    // Wholly inside repeated half-hour [01:30, 02:00): Sun 01:35-01:55.
    // Start is first 01:35 (+11:00) = 2026-04-04T14:35:00Z;
    // End is second 01:55 (+10:30) = 2026-04-04T15:25:00Z (50 minutes).
    let autumn_inside_fold = compile_single(
        "Australia/Lord_Howe",
        Weekday::Sun,
        hhmm(1, 35),
        hhmm(1, 55),
    );
    assert_single_span_on_day(
        &autumn_inside_fold,
        apr5_start,
        apr5_end,
        utc_us(2026, 4, 4, 14, 35, 0),
        utc_us(2026, 4, 4, 15, 25, 0),
    );

    // Spring forward: Sun 4 October 2026 (first Sunday in October).
    // 02:00 (+10:30) jumps forward 30 minutes to 02:30 (+11:00) at 2026-10-04 02:00 - 10:30 = 2026-10-03T15:30:00Z.
    // Whole local day: 2026-10-03T13:30:00Z (00:00 +10:30) to 2026-10-04T13:00:00Z (Mon 00:00 +11:00), 23.5 hours.
    let oct4_start = utc_us(2026, 10, 3, 13, 30, 0);
    let oct4_end = utc_us(2026, 10, 4, 13, 0, 0);
    assert_eq!(oct4_end - oct4_start, (23 * 60 + 30) * 60 * 1_000_000);

    // Straddling the spring jump: Sun 01:45-02:45.
    // 01:45 (+10:30) = 2026-10-03T15:15:00Z;
    // 02:45 (+11:00) = 2026-10-03T15:45:00Z (30 minutes).
    let spring_straddle = compile_single(
        "Australia/Lord_Howe",
        Weekday::Sun,
        hhmm(1, 45),
        hhmm(2, 45),
    );
    assert_single_span_on_day(
        &spring_straddle,
        oct4_start,
        oct4_end,
        utc_us(2026, 10, 3, 15, 15, 0),
        utc_us(2026, 10, 3, 15, 45, 0),
    );

    // Straddling into the spring gap: Sun 01:45-02:15.
    // 01:45 (+10:30) = 2026-10-03T15:15:00Z; 02:15 is skipped so end is the jump at 15:30:00Z.
    let spring_into_gap = compile_single(
        "Australia/Lord_Howe",
        Weekday::Sun,
        hhmm(1, 45),
        hhmm(2, 15),
    );
    assert_single_span_on_day(
        &spring_into_gap,
        oct4_start,
        oct4_end,
        utc_us(2026, 10, 3, 15, 15, 0),
        utc_us(2026, 10, 3, 15, 30, 0),
    );

    // Wholly inside missing half-hour [02:00, 02:30): Sun 02:05-02:25.
    // Both 02:05 and 02:25 map to the jump at 2026-10-03T15:30:00Z, so the interval is empty.
    let spring_inside_gap =
        compile_single("Australia/Lord_Howe", Weekday::Sun, hhmm(2, 5), hhmm(2, 25));
    let spring_jump = utc_us(2026, 10, 3, 15, 30, 0);
    assert!(!spring_inside_gap.active_at(spring_jump - 1));
    assert!(!spring_inside_gap.active_at(spring_jump));
    assert_eq!(spring_inside_gap.changes(oct4_start, oct4_end), vec![]);
}

#[test]
fn america_havana_2026_spring_missing_midnight() {
    // Spring forward: Sun 8 March 2026 (second Sunday in March).
    // 00:00 CST (UTC-5) jumps to 01:00 CDT (UTC-4) at 2026-03-08 00:00 - (-5h) = 2026-03-08T05:00:00Z.
    // Midnight does not exist on Sun 8 March; the date begins at 05:00:00Z (01:00 CDT).
    // Mon 9 March begins at 00:00 CDT = 2026-03-09T04:00:00Z (23 hours later).
    let mar8_start = utc_us(2026, 3, 8, 5, 0, 0);
    let mar8_end = utc_us(2026, 3, 9, 4, 0, 0);
    assert_eq!(mar8_end - mar8_start, 23 * 3600 * 1_000_000);

    // Straddling the missing midnight hour on Sunday: Sun 00:30-01:30.
    // 00:30 is skipped -> starts at the jump 05:00Z; 01:30 CDT (UTC-4) = 05:30Z (30 minutes).
    let straddle_sun = compile_single("America/Havana", Weekday::Sun, hhmm(0, 30), hhmm(1, 30));
    assert_single_span_on_day(
        &straddle_sun,
        mar8_start,
        mar8_end,
        utc_us(2026, 3, 8, 5, 0, 0),
        utc_us(2026, 3, 8, 5, 30, 0),
    );

    // Straddling from Saturday night into Sunday morning across missing midnight:
    // Sat 23:00-24:00 (04:00Z to first instant of Sun = 05:00Z) plus Sun 00:00-02:00 (05:00Z to 06:00Z)
    // forms one continuous span [04:00Z, 06:00Z) with no change at 05:00Z.
    let overnight = compile(&Schedule {
        zone: "America/Havana".to_string(),
        intervals: vec![
            WeeklyInterval {
                day: Weekday::Sat,
                start_minute: hhmm(23, 0),
                end_minute: hhmm(24, 0),
            },
            WeeklyInterval {
                day: Weekday::Sun,
                start_minute: hhmm(0, 0),
                end_minute: hhmm(2, 0),
            },
        ],
    })
    .unwrap();
    let sat_2300 = utc_us(2026, 3, 8, 4, 0, 0);
    let sun_0200 = utc_us(2026, 3, 8, 6, 0, 0);
    assert!(!overnight.active_at(sat_2300 - 1));
    assert!(overnight.active_at(sat_2300));
    assert!(overnight.active_at(mar8_start - 1));
    assert!(overnight.active_at(mar8_start));
    assert!(overnight.active_at(sun_0200 - 1));
    assert!(!overnight.active_at(sun_0200));
    assert_eq!(
        overnight.changes(sat_2300 - 3600 * 1_000_000, sun_0200 + 3600 * 1_000_000),
        vec![
            Change {
                at_us: sat_2300,
                active: true,
            },
            Change {
                at_us: sun_0200,
                active: false,
            },
        ]
    );

    // Wholly inside the missing hour [00:00, 01:00): Sun 00:15-00:45.
    // Both 00:15 and 00:45 map to 05:00Z, so the interval is empty on 8 March.
    let inside_gap = compile_single("America/Havana", Weekday::Sun, hhmm(0, 15), hhmm(0, 45));
    assert!(!inside_gap.active_at(mar8_start - 1));
    assert!(!inside_gap.active_at(mar8_start));
    assert_eq!(inside_gap.changes(mar8_start, mar8_end), vec![]);
}

#[test]
fn asia_kathmandu_and_utc_plain_cases() {
    // Asia/Kathmandu is permanently UTC+05:45 (no DST).
    // Mon 15 June 2026: 00:00 local = 2026-06-14T18:15:00Z; Tue 00:00 local = 2026-06-15T18:15:00Z.
    // Mon 09:00-17:30 -> 09:00 - 05:45 = 2026-06-15T03:15:00Z to 17:30 - 05:45 = 2026-06-15T11:45:00Z.
    let ktm = compile_single("Asia/Kathmandu", Weekday::Mon, hhmm(9, 0), hhmm(17, 30));
    assert_single_span_on_day(
        &ktm,
        utc_us(2026, 6, 14, 18, 15, 0),
        utc_us(2026, 6, 15, 18, 15, 0),
        utc_us(2026, 6, 15, 3, 15, 0),
        utc_us(2026, 6, 15, 11, 45, 0),
    );

    // UTC plain case: Wed 17 June 2026, 08:00-16:00 -> 08:00Z to 16:00Z.
    let utc = compile_single("UTC", Weekday::Wed, hhmm(8, 0), hhmm(16, 0));
    assert_single_span_on_day(
        &utc,
        utc_us(2026, 6, 17, 0, 0, 0),
        utc_us(2026, 6, 18, 0, 0, 0),
        utc_us(2026, 6, 17, 8, 0, 0),
        utc_us(2026, 6, 17, 16, 0, 0),
    );
}

#[test]
fn week_wrap_sun_to_mon() {
    // Sun 22:00-24:00 + Mon 00:00-06:00 in America/Boise (MDT, UTC-6 in June 2026).
    let sched = compile(&Schedule {
        zone: "America/Boise".to_string(),
        intervals: vec![
            WeeklyInterval {
                day: Weekday::Sun,
                start_minute: hhmm(22, 0),
                end_minute: hhmm(24, 0),
            },
            WeeklyInterval {
                day: Weekday::Mon,
                start_minute: hhmm(0, 0),
                end_minute: hhmm(6, 0),
            },
        ],
    })
    .unwrap();

    // Sat 13 June 2026 12:00 MDT = 18:00Z.
    let sat_noon = utc_us(2026, 6, 13, 18, 0, 0);
    // Sun 14 June 2026 22:00 MDT = Mon 15 June 04:00Z.
    let sun_2200 = utc_us(2026, 6, 15, 4, 0, 0);
    // Mon 15 June 2026 00:00 MDT = Mon 15 June 06:00Z.
    let mon_0000 = utc_us(2026, 6, 15, 6, 0, 0);
    // Mon 15 June 2026 06:00 MDT = Mon 15 June 12:00Z.
    let mon_0600 = utc_us(2026, 6, 15, 12, 0, 0);

    assert!(!sched.active_at(sat_noon));
    assert!(!sched.active_at(sun_2200 - 1));
    assert!(sched.active_at(sun_2200));
    assert!(sched.active_at(mon_0000 - 1));
    assert!(sched.active_at(mon_0000));
    assert!(sched.active_at(mon_0600 - 1));
    assert!(!sched.active_at(mon_0600));

    assert_eq!(sched.next_change(sat_noon), Some(sun_2200));
    assert_eq!(sched.next_change(sun_2200), Some(mon_0600));
    assert_eq!(sched.next_change(mon_0000 - 1), Some(mon_0600));
    assert_eq!(sched.next_change(mon_0000), Some(mon_0600));

    // Only two changes across the whole weekend-to-Tuesday window (no change at midnight).
    let tue_noon = utc_us(2026, 6, 16, 18, 0, 0);
    assert_eq!(
        sched.changes(sat_noon, tue_noon),
        vec![
            Change {
                at_us: sun_2200,
                active: true,
            },
            Change {
                at_us: mon_0600,
                active: false,
            },
        ]
    );
}

#[test]
fn empty_and_full_week_schedules() {
    let probe_points = [
        utc_us(2026, 1, 1, 0, 0, 0),
        utc_us(2026, 3, 8, 9, 0, 0),
        utc_us(2026, 11, 1, 8, 0, 0),
        utc_us(2026, 12, 31, 23, 59, 59),
    ];
    let year_start = utc_us(2026, 1, 1, 0, 0, 0);
    let year_end = utc_us(2027, 1, 1, 0, 0, 0);

    // Empty schedule.
    let empty = compile(&Schedule {
        zone: "America/Boise".to_string(),
        intervals: vec![],
    })
    .unwrap();
    for &t in &probe_points {
        assert!(!empty.active_at(t));
        assert_eq!(empty.next_change(t), None);
    }
    assert_eq!(empty.changes(year_start, year_end), vec![]);

    // Full week via seven 0..1440 intervals.
    let all_days = [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
        Weekday::Sat,
        Weekday::Sun,
    ];
    let full_seven = compile(&Schedule {
        zone: "America/Boise".to_string(),
        intervals: all_days
            .iter()
            .map(|&day| WeeklyInterval {
                day,
                start_minute: 0,
                end_minute: 1440,
            })
            .collect(),
    })
    .unwrap();
    for &t in &probe_points {
        assert!(full_seven.active_at(t));
        assert_eq!(full_seven.next_change(t), None);
    }
    assert_eq!(full_seven.changes(year_start, year_end), vec![]);

    // Full week via overlapping and touching pieces on every day.
    let mut pieces = Vec::new();
    for &day in &all_days {
        pieces.push(WeeklyInterval {
            day,
            start_minute: 600,
            end_minute: 1200,
        });
        pieces.push(WeeklyInterval {
            day,
            start_minute: 0,
            end_minute: 700,
        });
        pieces.push(WeeklyInterval {
            day,
            start_minute: 1200,
            end_minute: 1440,
        });
        pieces.push(WeeklyInterval {
            day,
            start_minute: 300,
            end_minute: 400,
        });
    }
    let full_mixed = compile(&Schedule {
        zone: "America/Boise".to_string(),
        intervals: pieces,
    })
    .unwrap();
    for &t in &probe_points {
        assert!(full_mixed.active_at(t));
        assert_eq!(full_mixed.next_change(t), None);
    }
    assert_eq!(full_mixed.changes(year_start, year_end), vec![]);

    // Reversed or empty range for changes().
    let normal = compile_single("UTC", Weekday::Mon, hhmm(9, 0), hhmm(17, 0));
    assert_eq!(normal.changes(year_start, year_start), vec![]);
    assert_eq!(normal.changes(year_end, year_start), vec![]);
}

#[test]
fn overlapping_and_unsorted_intervals_match_sorted_union() {
    let messy = compile(&Schedule {
        zone: "America/Boise".to_string(),
        intervals: vec![
            WeeklyInterval {
                day: Weekday::Sun,
                start_minute: hhmm(1, 30),
                end_minute: hhmm(3, 0),
            },
            WeeklyInterval {
                day: Weekday::Mon,
                start_minute: hhmm(14, 0),
                end_minute: hhmm(18, 0),
            },
            WeeklyInterval {
                day: Weekday::Sun,
                start_minute: hhmm(0, 30),
                end_minute: hhmm(1, 30),
            },
            WeeklyInterval {
                day: Weekday::Mon,
                start_minute: hhmm(9, 0),
                end_minute: hhmm(12, 0),
            },
            WeeklyInterval {
                day: Weekday::Mon,
                start_minute: hhmm(11, 0),
                end_minute: hhmm(14, 0),
            },
            WeeklyInterval {
                day: Weekday::Sun,
                start_minute: hhmm(1, 0),
                end_minute: hhmm(2, 0),
            },
        ],
    })
    .unwrap();

    let canonical = compile(&Schedule {
        zone: "America/Boise".to_string(),
        intervals: vec![
            WeeklyInterval {
                day: Weekday::Mon,
                start_minute: hhmm(9, 0),
                end_minute: hhmm(18, 0),
            },
            WeeklyInterval {
                day: Weekday::Sun,
                start_minute: hhmm(0, 30),
                end_minute: hhmm(3, 0),
            },
        ],
    })
    .unwrap();

    // Compare across all of 2026 (including spring-forward and fall-back Sundays).
    let start = utc_us(2026, 1, 1, 0, 0, 0);
    let end = utc_us(2027, 1, 1, 0, 0, 0);
    let messy_changes = messy.changes(start, end);
    let canonical_changes = canonical.changes(start, end);
    assert_eq!(messy_changes, canonical_changes);
    assert!(!messy_changes.is_empty());
    for change in &messy_changes {
        assert_eq!(
            messy.active_at(change.at_us - 1),
            canonical.active_at(change.at_us - 1)
        );
        assert_eq!(
            messy.active_at(change.at_us),
            canonical.active_at(change.at_us)
        );
        assert_eq!(
            messy.next_change(change.at_us),
            canonical.next_change(change.at_us)
        );
    }

    // Disjoint local intervals that touch or overlap in real time on DST days also merge cleanly.
    // On Boise fall-back Sun 1 Nov 2026: 01:00-01:20 -> [07:00Z, 08:20Z), 01:40-01:50 -> [07:40Z, 08:50Z).
    // Union in real time is [07:00Z, 08:50Z).
    let fold_overlap = compile(&Schedule {
        zone: "America/Boise".to_string(),
        intervals: vec![
            WeeklyInterval {
                day: Weekday::Sun,
                start_minute: hhmm(1, 0),
                end_minute: hhmm(1, 20),
            },
            WeeklyInterval {
                day: Weekday::Sun,
                start_minute: hhmm(1, 40),
                end_minute: hhmm(1, 50),
            },
        ],
    })
    .unwrap();
    assert_single_span_on_day(
        &fold_overlap,
        utc_us(2026, 11, 1, 6, 0, 0),
        utc_us(2026, 11, 2, 7, 0, 0),
        utc_us(2026, 11, 1, 7, 0, 0),
        utc_us(2026, 11, 1, 8, 50, 0),
    );

    // On Boise spring-forward Sun 8 March 2026: 01:30-02:15 -> [08:30Z, 09:00Z), 02:45-03:30 -> [09:00Z, 09:30Z).
    // Touching at 09:00Z merges into [08:30Z, 09:30Z) with no change at 09:00Z.
    let gap_touch = compile(&Schedule {
        zone: "America/Boise".to_string(),
        intervals: vec![
            WeeklyInterval {
                day: Weekday::Sun,
                start_minute: hhmm(1, 30),
                end_minute: hhmm(2, 15),
            },
            WeeklyInterval {
                day: Weekday::Sun,
                start_minute: hhmm(2, 45),
                end_minute: hhmm(3, 30),
            },
        ],
    })
    .unwrap();
    assert_single_span_on_day(
        &gap_touch,
        utc_us(2026, 3, 8, 7, 0, 0),
        utc_us(2026, 3, 9, 6, 0, 0),
        utc_us(2026, 3, 8, 8, 30, 0),
        utc_us(2026, 3, 8, 9, 30, 0),
    );
}

#[test]
fn validation_errors() {
    // Unknown zone.
    assert_eq!(
        compile(&Schedule {
            zone: "Mars/Olympus_Mons".to_string(),
            intervals: vec![],
        })
        .unwrap_err(),
        ScheduleError::UnknownZone("Mars/Olympus_Mons".to_string())
    );
    assert_eq!(
        compile(&Schedule {
            zone: String::new(),
            intervals: vec![],
        })
        .unwrap_err(),
        ScheduleError::UnknownZone(String::new())
    );

    let ok_iv = WeeklyInterval {
        day: Weekday::Mon,
        start_minute: 0,
        end_minute: 60,
    };

    // StartOutOfRange at index 2.
    assert_eq!(
        compile(&Schedule {
            zone: "UTC".to_string(),
            intervals: vec![
                ok_iv,
                ok_iv,
                WeeklyInterval {
                    day: Weekday::Tue,
                    start_minute: 1440,
                    end_minute: 1440,
                },
            ],
        })
        .unwrap_err(),
        ScheduleError::BadInterval {
            index: 2,
            reason: BadInterval::StartOutOfRange,
        }
    );

    // EndOutOfRange (0 and 1441) at index 1.
    assert_eq!(
        compile(&Schedule {
            zone: "UTC".to_string(),
            intervals: vec![
                ok_iv,
                WeeklyInterval {
                    day: Weekday::Wed,
                    start_minute: 0,
                    end_minute: 0,
                },
            ],
        })
        .unwrap_err(),
        ScheduleError::BadInterval {
            index: 1,
            reason: BadInterval::EndOutOfRange,
        }
    );
    assert_eq!(
        compile(&Schedule {
            zone: "UTC".to_string(),
            intervals: vec![
                ok_iv,
                WeeklyInterval {
                    day: Weekday::Wed,
                    start_minute: 100,
                    end_minute: 1441,
                },
            ],
        })
        .unwrap_err(),
        ScheduleError::BadInterval {
            index: 1,
            reason: BadInterval::EndOutOfRange,
        }
    );

    // EndNotAfterStart (equal and less) at index 3.
    assert_eq!(
        compile(&Schedule {
            zone: "UTC".to_string(),
            intervals: vec![
                ok_iv,
                ok_iv,
                ok_iv,
                WeeklyInterval {
                    day: Weekday::Thu,
                    start_minute: 120,
                    end_minute: 120,
                },
            ],
        })
        .unwrap_err(),
        ScheduleError::BadInterval {
            index: 3,
            reason: BadInterval::EndNotAfterStart,
        }
    );
    assert_eq!(
        compile(&Schedule {
            zone: "UTC".to_string(),
            intervals: vec![
                ok_iv,
                ok_iv,
                ok_iv,
                WeeklyInterval {
                    day: Weekday::Thu,
                    start_minute: 300,
                    end_minute: 120,
                },
            ],
        })
        .unwrap_err(),
        ScheduleError::BadInterval {
            index: 3,
            reason: BadInterval::EndNotAfterStart,
        }
    );

    // 336 intervals is allowed; 337 returns TooManyIntervals.
    let ok_336 = compile(&Schedule {
        zone: "UTC".to_string(),
        intervals: vec![ok_iv; 336],
    });
    assert!(ok_336.is_ok());

    assert_eq!(
        compile(&Schedule {
            zone: "UTC".to_string(),
            intervals: vec![ok_iv; 337],
        })
        .unwrap_err(),
        ScheduleError::TooManyIntervals
    );
}

#[test]
fn json_serialization_and_validation() {
    let schedule = Schedule {
        zone: "America/Boise".to_string(),
        intervals: vec![
            WeeklyInterval {
                day: Weekday::Mon,
                start_minute: 0,
                end_minute: 60,
            },
            WeeklyInterval {
                day: Weekday::Tue,
                start_minute: 60,
                end_minute: 120,
            },
            WeeklyInterval {
                day: Weekday::Wed,
                start_minute: 120,
                end_minute: 180,
            },
            WeeklyInterval {
                day: Weekday::Thu,
                start_minute: 180,
                end_minute: 240,
            },
            WeeklyInterval {
                day: Weekday::Fri,
                start_minute: 240,
                end_minute: 300,
            },
            WeeklyInterval {
                day: Weekday::Sat,
                start_minute: 300,
                end_minute: 360,
            },
            WeeklyInterval {
                day: Weekday::Sun,
                start_minute: 360,
                end_minute: 1440,
            },
        ],
    };

    let json = serde_json::to_string(&schedule).unwrap();
    for day_str in [
        "\"mon\"", "\"tue\"", "\"wed\"", "\"thu\"", "\"fri\"", "\"sat\"", "\"sun\"",
    ] {
        assert!(json.contains(day_str), "expected {day_str} in {json}");
    }
    let decoded: Schedule = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, schedule);

    // Unknown field on Schedule is refused.
    let bad_schedule_field = r#"{"zone":"UTC","intervals":[],"extra":true}"#;
    assert!(serde_json::from_str::<Schedule>(bad_schedule_field).is_err());

    // Unknown field on WeeklyInterval is refused.
    let bad_interval_field =
        r#"{"zone":"UTC","intervals":[{"day":"mon","start_minute":0,"end_minute":60,"extra":1}]}"#;
    assert!(serde_json::from_str::<Schedule>(bad_interval_field).is_err());

    // Unknown day names are refused.
    for bad_day in ["monday", "Mon", "MON", "funday"] {
        let bad_json = format!(
            r#"{{"zone":"UTC","intervals":[{{"day":"{bad_day}","start_minute":0,"end_minute":60}}]}}"#
        );
        assert!(serde_json::from_str::<Schedule>(&bad_json).is_err());
    }
}

#[test]
fn far_instants_and_extreme_i64_bounds() {
    let boise = compile_single("America/Boise", Weekday::Mon, hhmm(9, 0), hhmm(17, 0));

    // Year 1971: Mon 4 Jan 1971 in America/Boise (MST, UTC-7).
    // 09:00 MST = 16:00Z, 17:00 MST = Tue 5 Jan 00:00Z.
    let start_1971 = utc_us(1971, 1, 4, 16, 0, 0);
    let end_1971 = utc_us(1971, 1, 5, 0, 0, 0);
    assert!(!boise.active_at(start_1971 - 1));
    assert!(boise.active_at(start_1971));
    assert_eq!(boise.next_change(start_1971 - 1), Some(start_1971));
    assert_eq!(boise.next_change(start_1971), Some(end_1971));
    assert_eq!(
        boise.changes(utc_us(1971, 1, 4, 0, 0, 0), utc_us(1971, 1, 6, 0, 0, 0)),
        vec![
            Change {
                at_us: start_1971,
                active: true,
            },
            Change {
                at_us: end_1971,
                active: false,
            },
        ]
    );

    // Year 2100: Mon 4 Jan 2100 in America/Boise (MST, UTC-7).
    let start_2100 = utc_us(2100, 1, 4, 16, 0, 0);
    let end_2100 = utc_us(2100, 1, 5, 0, 0, 0);
    assert!(!boise.active_at(start_2100 - 1));
    assert!(boise.active_at(start_2100));
    assert_eq!(boise.next_change(start_2100 - 1), Some(start_2100));
    assert_eq!(boise.next_change(start_2100), Some(end_2100));

    let empty = compile(&Schedule {
        zone: "America/Boise".to_string(),
        intervals: vec![],
    })
    .unwrap();
    let full = compile(&Schedule {
        zone: "America/Boise".to_string(),
        intervals: [
            Weekday::Mon,
            Weekday::Tue,
            Weekday::Wed,
            Weekday::Thu,
            Weekday::Fri,
            Weekday::Sat,
            Weekday::Sun,
        ]
        .into_iter()
        .map(|day| WeeklyInterval {
            day,
            start_minute: 0,
            end_minute: 1440,
        })
        .collect(),
    })
    .unwrap();

    // At the far ends where the zone database cannot answer, active_at returns false and next_change returns None.
    for sched in [&boise, &empty, &full] {
        assert!(!sched.active_at(i64::MIN));
        assert!(!sched.active_at(i64::MAX));
        assert_eq!(sched.next_change(i64::MIN), None);
        assert_eq!(sched.next_change(i64::MAX), None);
        assert_eq!(sched.changes(i64::MIN, i64::MIN + 1_000_000), vec![]);
        assert_eq!(sched.changes(i64::MAX - 1_000_000, i64::MAX), vec![]);
        assert_eq!(sched.changes(i64::MAX, i64::MIN), vec![]);

        // Near jiff's Timestamp::MIN and Timestamp::MAX must also never panic.
        let min_us = Timestamp::MIN.as_microsecond();
        let max_us = Timestamp::MAX.as_microsecond();
        let _ = sched.active_at(min_us - 1);
        let _ = sched.active_at(min_us);
        let _ = sched.active_at(max_us);
        let _ = sched.active_at(max_us + 1);
        assert_eq!(sched.next_change(min_us - 1), None);
        let _ = sched.next_change(min_us);
        let _ = sched.next_change(max_us);
        assert_eq!(sched.next_change(max_us + 1), None);
    }
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn range(&mut self, upper: u64) -> u64 {
        self.next_u64() % upper
    }
}

#[test]
fn seeded_agreement_over_2026() {
    // Fixed seed for deterministic schedule generation: 0x5EED_2026_CAFE_BABE.
    const SEED: u64 = 0x5EED_2026_CAFE_BABE;
    const SCHEDULE_COUNT: usize = 200;
    const ZONES: [&str; 5] = [
        "America/Boise",
        "Europe/London",
        "Australia/Lord_Howe",
        "America/Havana",
        "Asia/Kathmandu",
    ];
    const DAYS: [Weekday; 7] = [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
        Weekday::Sat,
        Weekday::Sun,
    ];

    let mut rng = SplitMix64::new(SEED);
    let year_start = utc_us(2026, 1, 1, 0, 0, 0);
    let year_end = utc_us(2027, 1, 1, 0, 0, 0);

    for i in 0..SCHEDULE_COUNT {
        let zone = ZONES[i % ZONES.len()];
        let count = match i % 20 {
            0 => 0, // empty
            1 => 7, // candidate full-week or dense
            _ => (rng.range(16) + 1) as usize,
        };

        let mut intervals = Vec::with_capacity(count);
        if i % 20 == 1 {
            for &day in &DAYS {
                intervals.push(WeeklyInterval {
                    day,
                    start_minute: 0,
                    end_minute: 1440,
                });
            }
        } else {
            for _ in 0..count {
                let day = DAYS[rng.range(7) as usize];
                // Bias some intervals toward 00:00..04:00 and day boundaries to stress DST and midnight wraps.
                let (start_minute, end_minute) = match rng.range(5) {
                    0 => {
                        // Early morning (00:00..04:00) to hit gaps and folds.
                        let a = rng.range(240) as u16;
                        let b = (a + 1 + rng.range(u64::from(240 - a)) as u16).min(1440);
                        (a, b)
                    }
                    1 => {
                        // Starts at midnight.
                        (0, (1 + rng.range(1440)) as u16)
                    }
                    2 => {
                        // Ends at 24:00.
                        (rng.range(1440) as u16, 1440)
                    }
                    _ => {
                        let a = rng.range(1440) as u16;
                        let b = a + 1 + rng.range(u64::from(1440 - a)) as u16;
                        (a, b)
                    }
                };
                intervals.push(WeeklyInterval {
                    day,
                    start_minute,
                    end_minute,
                });
            }
        }

        let compiled = compile(&Schedule {
            zone: zone.to_string(),
            intervals,
        })
        .unwrap();

        let changes = compiled.changes(year_start, year_end);

        if let Some(first) = changes.first() {
            assert_eq!(compiled.next_change(year_start - 1), Some(first.at_us));
        } else if let Some(after) = compiled.next_change(year_start - 1) {
            assert!(after >= year_end);
        }

        for (idx, change) in changes.iter().enumerate() {
            assert!(
                change.at_us >= year_start && change.at_us < year_end,
                "schedule {i} ({zone}): change out of range"
            );
            assert_eq!(
                compiled.active_at(change.at_us),
                change.active,
                "schedule {i} ({zone}): active_at mismatch at change {idx}"
            );
            assert_eq!(
                compiled.active_at(change.at_us - 1),
                !change.active,
                "schedule {i} ({zone}): active_at mismatch 1us before change {idx}"
            );
            if idx > 0 {
                let prev = changes[idx - 1];
                assert!(
                    prev.at_us < change.at_us,
                    "schedule {i} ({zone}): changes not strictly increasing"
                );
                assert_ne!(
                    prev.active, change.active,
                    "schedule {i} ({zone}): changes do not alternate"
                );
            }
            if let Some(next_in_vec) = changes.get(idx + 1) {
                assert_eq!(
                    compiled.next_change(change.at_us),
                    Some(next_in_vec.at_us),
                    "schedule {i} ({zone}): next_change mismatch at change {idx}"
                );
            } else if let Some(after_year) = compiled.next_change(change.at_us) {
                assert!(
                    after_year >= year_end,
                    "schedule {i} ({zone}): missed change before year_end"
                );
            }
        }
    }
}

#[test]
fn end_at_first_minute_of_repeated_hour() {
    // Europe/London, Sun 25 October 2026: 02:00 BST (UTC+1) goes back to 01:00 GMT (UTC+0) at 01:00Z.
    // Whole local day: Sat 24 Oct 23:00Z (00:00 BST) to Mon 26 Oct 00:00Z (00:00 GMT), 25 hours.
    let london_day_start = utc_us(2026, 10, 24, 23, 0, 0);
    let london_day_end = utc_us(2026, 10, 26, 0, 0, 0);

    // Sun 00:00-01:00: 00:00 BST = 2026-10-24T23:00:00Z.
    // After the first 01:00 BST (= 2026-10-25T00:00:00Z), the clock never reads a time before 01:00
    // again on that date, so the end is 00:00Z (one hour, not two).
    let london_00_01 = compile_single("Europe/London", Weekday::Sun, hhmm(0, 0), hhmm(1, 0));
    assert_single_span_on_day(
        &london_00_01,
        london_day_start,
        london_day_end,
        utc_us(2026, 10, 24, 23, 0, 0),
        utc_us(2026, 10, 25, 0, 0, 0),
    );

    // Sun 00:00-01:00 together with Sun 01:00-02:00 is one continuous stretch from Sat 23:00Z to 02:00Z
    // with no change at 00:00Z (first 01:00) or 01:00Z (second 01:00).
    let london_combined = compile(&Schedule {
        zone: "Europe/London".to_string(),
        intervals: vec![
            WeeklyInterval {
                day: Weekday::Sun,
                start_minute: hhmm(0, 0),
                end_minute: hhmm(1, 0),
            },
            WeeklyInterval {
                day: Weekday::Sun,
                start_minute: hhmm(1, 0),
                end_minute: hhmm(2, 0),
            },
        ],
    })
    .unwrap();
    assert_single_span_on_day(
        &london_combined,
        london_day_start,
        london_day_end,
        utc_us(2026, 10, 24, 23, 0, 0),
        utc_us(2026, 10, 25, 2, 0, 0),
    );
    assert!(london_combined.active_at(utc_us(2026, 10, 25, 0, 0, 0)));
    assert!(london_combined.active_at(utc_us(2026, 10, 25, 1, 0, 0)));
    assert_eq!(
        london_combined.next_change(utc_us(2026, 10, 24, 23, 0, 0)),
        Some(utc_us(2026, 10, 25, 2, 0, 0))
    );

    // America/Boise, Sun 1 November 2026: 02:00 MDT (-6) goes back to 01:00 MST (-7) at 08:00Z.
    // Whole local day: 06:00Z (00:00 MDT) to 07:00Z on 2 Nov (00:00 MST), 25 hours.
    let boise_day_start = utc_us(2026, 11, 1, 6, 0, 0);
    let boise_day_end = utc_us(2026, 11, 2, 7, 0, 0);

    // Sun 00:00-01:00: 00:00 MDT = 06:00Z; first 01:00 MDT = 07:00Z (one hour).
    let boise_00_01 = compile_single("America/Boise", Weekday::Sun, hhmm(0, 0), hhmm(1, 0));
    assert_single_span_on_day(
        &boise_00_01,
        boise_day_start,
        boise_day_end,
        utc_us(2026, 11, 1, 6, 0, 0),
        utc_us(2026, 11, 1, 7, 0, 0),
    );

    // Sun 01:00-01:30: start is first 01:00 MDT = 07:00Z; end is strictly inside the repeated hour,
    // so second 01:30 MST = 08:30Z (90 minutes).
    let boise_01_0130 = compile_single("America/Boise", Weekday::Sun, hhmm(1, 0), hhmm(1, 30));
    assert_single_span_on_day(
        &boise_01_0130,
        boise_day_start,
        boise_day_end,
        utc_us(2026, 11, 1, 7, 0, 0),
        utc_us(2026, 11, 1, 8, 30, 0),
    );
}

#[test]
fn next_change_and_changes_return_none_past_timestamp_max() {
    let all_days = [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
        Weekday::Sat,
        Weekday::Sun,
    ];
    let max_us = Timestamp::MAX.as_microsecond();

    for zone in ["UTC", "America/Boise"] {
        // Every day 00:00-23:59: active at Timestamp::MAX - 1, but the nominal 23:59 end
        // lies past Timestamp::MAX, so next_change must return None and changes must not
        // emit an instant past Timestamp::MAX.
        let sched = compile(&Schedule {
            zone: zone.to_string(),
            intervals: all_days
                .iter()
                .map(|&day| WeeklyInterval {
                    day,
                    start_minute: 0,
                    end_minute: hhmm(23, 59),
                })
                .collect(),
        })
        .unwrap();

        assert!(sched.active_at(max_us - 1));
        assert_eq!(sched.next_change(max_us - 1), None);

        let tail_changes = sched.changes(max_us - 2 * DAY_US, i64::MAX);
        assert!(!tail_changes.is_empty());
        for change in &tail_changes {
            assert!(change.at_us <= max_us);
            assert_eq!(sched.active_at(change.at_us), change.active);
            assert_eq!(sched.active_at(change.at_us - 1), !change.active);
        }

        // Inactive at Timestamp::MAX - 1 with next nominal start past Timestamp::MAX.
        let late_only = compile(&Schedule {
            zone: zone.to_string(),
            intervals: all_days
                .iter()
                .map(|&day| WeeklyInterval {
                    day,
                    start_minute: hhmm(23, 0),
                    end_minute: hhmm(23, 59),
                })
                .collect(),
        })
        .unwrap();
        assert!(!late_only.active_at(max_us - 1));
        assert_eq!(late_only.next_change(max_us - 1), None);
    }
}

#[test]
fn public_new_uses_environment_database() {
    let compiled = CompiledSchedule::new(&Schedule {
        zone: "America/Boise".to_string(),
        intervals: vec![WeeklyInterval {
            day: Weekday::Mon,
            start_minute: hhmm(9, 0),
            end_minute: hhmm(17, 0),
        }],
    })
    .unwrap();

    let probe = utc_us(2026, 6, 15, 16, 0, 0);
    let _ = compiled.active_at(probe);
    let _ = compiled.next_change(probe);
    let _ = compiled.changes(probe, probe + 7 * DAY_US);
}

#[test]
fn independent_minute_oracle_over_2026_transitions() {
    // Fixed seed for deterministic schedule generation: 0x0AAC_1E20_2604_1234.
    const SEED: u64 = 0x0AAC_1E20_2604_1234;
    const SCHEDULES_PER_WINDOW: usize = 16;
    const DAYS: [Weekday; 7] = [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
        Weekday::Sat,
        Weekday::Sun,
    ];
    // Boundary minutes likely to land directly on DST transitions and midnight.
    const HOT_MINUTES: [u16; 9] = [0, 60, 90, 120, 150, 180, 210, 240, 1440];

    let db = bundled_db();
    let year_start = utc_us(2026, 1, 1, 0, 0, 0);
    let year_end = utc_us(2027, 1, 1, 0, 0, 0);

    // Collect windows: 3 days either side of every 2026 transition in the 4 DST zones,
    // plus one week in Asia/Kathmandu.
    let mut windows: Vec<(&str, i64, i64)> = Vec::new();
    for zone in [
        "America/Boise",
        "Europe/London",
        "Australia/Lord_Howe",
        "America/Havana",
    ] {
        let tz = db.get(zone).unwrap();
        let mut count = 0usize;
        for tr in tz.following(Timestamp::from_microsecond(year_start).unwrap()) {
            let tr_us = tr.timestamp().as_microsecond();
            if tr_us >= year_end {
                break;
            }
            // Round down to an exact minute boundary (all modern transitions are on whole minutes).
            let center_us = tr_us - tr_us.rem_euclid(US_PER_MINUTE);
            windows.push((zone, center_us - 3 * DAY_US, center_us + 3 * DAY_US));
            count += 1;
        }
        assert!(
            count >= 1,
            "expected at least one 2026 transition in {zone}"
        );
    }
    let ktm_start = utc_us(2026, 6, 15, 0, 0, 0);
    windows.push(("Asia/Kathmandu", ktm_start, ktm_start + 7 * DAY_US));

    let mut rng = SplitMix64::new(SEED);

    for &(zone, win_start, win_end) in &windows {
        let tz = db.get(zone).unwrap();

        // Pad by 2 days on each side so every local date overlapping [win_start, win_end)
        // has all of its real-time minutes inside the scanned timeline.
        let pad_us = 2 * DAY_US;
        let scan_start = win_start - pad_us;
        let scan_end = win_end + pad_us;
        let total_minutes = ((scan_end - scan_start) / US_PER_MINUTE) as usize;
        let win_start_idx = ((win_start - scan_start) / US_PER_MINUTE) as usize;
        let win_end_idx = ((win_end - scan_start) / US_PER_MINUTE) as usize;

        // Precompute local (date, minute_of_day) for every scanned minute using only tz.to_datetime.
        let mut local_dates = Vec::with_capacity(total_minutes);
        let mut local_mins = Vec::with_capacity(total_minutes);
        for k in 0..total_minutes {
            let ts = Timestamp::from_microsecond(scan_start + (k as i64) * US_PER_MINUTE).unwrap();
            let dt = tz.to_datetime(ts);
            local_dates.push(dt.date());
            local_mins.push(u16::from(dt.hour() as u8) * 60 + u16::from(dt.minute() as u8));
        }

        // Collect all distinct local calendar dates present in the scanned timeline.
        let first_date = local_dates[0];
        let last_date = local_dates[total_minutes - 1];
        let mut dates_in_scan = Vec::new();
        let mut d = first_date;
        while d <= last_date {
            dates_in_scan.push(d);
            d = d.tomorrow().unwrap();
        }

        for sched_idx in 0..SCHEDULES_PER_WINDOW {
            let interval_count = match sched_idx {
                0 => 0,
                1 => 7,
                _ => (rng.range(10) + 1) as usize,
            };
            let mut intervals = Vec::with_capacity(interval_count);
            if sched_idx == 1 {
                for &day in &DAYS {
                    intervals.push(WeeklyInterval {
                        day,
                        start_minute: 0,
                        end_minute: 1440,
                    });
                }
            } else {
                for _ in 0..interval_count {
                    let day = DAYS[rng.range(7) as usize];
                    let (start_minute, end_minute) = match rng.range(4) {
                        0 => {
                            // Pair of hot boundary minutes (hits exact fold starts and jumps).
                            let a = HOT_MINUTES[rng.range(HOT_MINUTES.len() as u64 - 1) as usize];
                            let candidates: Vec<u16> =
                                HOT_MINUTES.iter().copied().filter(|&m| m > a).collect();
                            let b = candidates[rng.range(candidates.len() as u64) as usize];
                            (a, b)
                        }
                        1 => {
                            // Early-morning stretch (00:00..04:00).
                            let a = rng.range(240) as u16;
                            let b = (a + 1 + rng.range(u64::from(240 - a)) as u16).min(1440);
                            (a, b)
                        }
                        2 => {
                            // Cross-midnight anchor (starts at 0 or ends at 1440).
                            if rng.range(2) == 0 {
                                (0, (1 + rng.range(1440)) as u16)
                            } else {
                                (rng.range(1440) as u16, 1440)
                            }
                        }
                        _ => {
                            let a = rng.range(1440) as u16;
                            let b = a + 1 + rng.range(u64::from(1440 - a)) as u16;
                            (a, b)
                        }
                    };
                    intervals.push(WeeklyInterval {
                        day,
                        start_minute,
                        end_minute,
                    });
                }
            }

            let schedule = Schedule {
                zone: zone.to_string(),
                intervals: intervals.clone(),
            };
            let compiled = compile(&schedule).unwrap();

            // Oracle: directly apply the rule's wording to each
            // (local date, interval) over the minute-by-minute real-time timeline.
            let mut oracle_active = vec![false; total_minutes];
            for &date in &dates_in_scan {
                let day_idx = jiff_weekday_index(date.weekday());
                let next_date = date.tomorrow().unwrap();
                for iv in &intervals {
                    if iv.day.index() != day_idx {
                        continue;
                    }
                    // Start: first instant where wall clock is >= (date, start_minute).
                    let start_k = (0..total_minutes).find(|&k| {
                        local_dates[k] > date
                            || (local_dates[k] == date && local_mins[k] >= iv.start_minute)
                    });
                    let Some(start_k) = start_k else {
                        continue;
                    };

                    // End: if 1440, first instant of next_date; otherwise instant after the last
                    // moment wall clock reads a time < end_minute on `date`.
                    let end_k = if iv.end_minute == 1440 {
                        (0..total_minutes)
                            .find(|&k| local_dates[k] >= next_date)
                            .unwrap_or(total_minutes)
                    } else {
                        let last_before = (0..total_minutes)
                            .rev()
                            .find(|&k| local_dates[k] == date && local_mins[k] < iv.end_minute);
                        match last_before {
                            Some(kl) => (kl + 1).min(total_minutes),
                            None => (0..total_minutes)
                                .find(|&k| local_dates[k] >= date)
                                .unwrap_or(total_minutes),
                        }
                    };

                    if start_k < end_k {
                        for slot in &mut oracle_active[start_k..end_k] {
                            *slot = true;
                        }
                    }
                }
            }

            // Compare active_at at every minute in [win_start, win_end).
            for (k, &expected_active) in oracle_active
                .iter()
                .enumerate()
                .take(win_end_idx)
                .skip(win_start_idx)
            {
                let t_us = scan_start + (k as i64) * US_PER_MINUTE;
                assert_eq!(
                    compiled.active_at(t_us),
                    expected_active,
                    "oracle active_at mismatch in {zone} sched {sched_idx} at minute {k} (t_us={t_us})"
                );
            }

            // Compare changes over [win_start, win_end).
            let expected_changes: Vec<Change> = (win_start_idx..win_end_idx)
                .filter(|&k| oracle_active[k] != oracle_active[k - 1])
                .map(|k| Change {
                    at_us: scan_start + (k as i64) * US_PER_MINUTE,
                    active: oracle_active[k],
                })
                .collect();
            assert_eq!(
                compiled.changes(win_start, win_end),
                expected_changes,
                "oracle changes mismatch in {zone} sched {sched_idx}"
            );
        }
    }
}

#[test]
fn end_at_spring_jump_and_far_year_week_changes() {
    // America/Boise, Sun 8 March 2026: 02:00 MST (-7) jumps to 03:00 MDT (-6) at 09:00Z.
    // Whole local day: 07:00Z to 06:00Z on 9 March (23 hours).
    let mar8_start = utc_us(2026, 3, 8, 7, 0, 0);
    let mar8_end = utc_us(2026, 3, 9, 6, 0, 0);

    // End exactly at the first skipped minute (02:00): 01:00 MST = 08:00Z to jump 09:00Z.
    let end_at_0200 = compile_single("America/Boise", Weekday::Sun, hhmm(1, 0), hhmm(2, 0));
    assert_single_span_on_day(
        &end_at_0200,
        mar8_start,
        mar8_end,
        utc_us(2026, 3, 8, 8, 0, 0),
        utc_us(2026, 3, 8, 9, 0, 0),
    );

    // End exactly at the jump instant (03:00): 01:00 MST = 08:00Z to 03:00 MDT = 09:00Z.
    let end_at_0300 = compile_single("America/Boise", Weekday::Sun, hhmm(1, 0), hhmm(3, 0));
    assert_single_span_on_day(
        &end_at_0300,
        mar8_start,
        mar8_end,
        utc_us(2026, 3, 8, 8, 0, 0),
        utc_us(2026, 3, 8, 9, 0, 0),
    );

    // Adding Sun 03:00-04:00 (09:00Z to 10:00Z) merges into one unbroken stretch [08:00Z, 10:00Z)
    // with no change at 09:00Z, whether the first piece ends at 02:00 or at 03:00.
    for first_end in [hhmm(2, 0), hhmm(3, 0)] {
        let combined = compile(&Schedule {
            zone: "America/Boise".to_string(),
            intervals: vec![
                WeeklyInterval {
                    day: Weekday::Sun,
                    start_minute: hhmm(1, 0),
                    end_minute: first_end,
                },
                WeeklyInterval {
                    day: Weekday::Sun,
                    start_minute: hhmm(3, 0),
                    end_minute: hhmm(4, 0),
                },
            ],
        })
        .unwrap();
        assert_single_span_on_day(
            &combined,
            mar8_start,
            mar8_end,
            utc_us(2026, 3, 8, 8, 0, 0),
            utc_us(2026, 3, 8, 10, 0, 0),
        );
        assert!(combined.active_at(utc_us(2026, 3, 8, 9, 0, 0)));
        assert_eq!(
            combined.next_change(utc_us(2026, 3, 8, 8, 0, 0)),
            Some(utc_us(2026, 3, 8, 10, 0, 0))
        );
    }

    // changes() over a full week in 1971 and in 2100 (America/Boise, MST = UTC-7 in January).
    // Mon 4 Jan and Fri 8 Jan exist in both 1971 and 2100.
    let mon_fri = compile(&Schedule {
        zone: "America/Boise".to_string(),
        intervals: vec![
            WeeklyInterval {
                day: Weekday::Mon,
                start_minute: hhmm(9, 0),
                end_minute: hhmm(17, 0),
            },
            WeeklyInterval {
                day: Weekday::Fri,
                start_minute: hhmm(9, 0),
                end_minute: hhmm(17, 0),
            },
        ],
    })
    .unwrap();

    for year in [1971i16, 2100i16] {
        let week_start = utc_us(year, 1, 3, 0, 0, 0);
        let week_end = utc_us(year, 1, 10, 0, 0, 0);
        assert_eq!(
            mon_fri.changes(week_start, week_end),
            vec![
                Change {
                    at_us: utc_us(year, 1, 4, 16, 0, 0),
                    active: true,
                },
                Change {
                    at_us: utc_us(year, 1, 5, 0, 0, 0),
                    active: false,
                },
                Change {
                    at_us: utc_us(year, 1, 8, 16, 0, 0),
                    active: true,
                },
                Change {
                    at_us: utc_us(year, 1, 9, 0, 0, 0),
                    active: false,
                },
            ]
        );
    }
}
