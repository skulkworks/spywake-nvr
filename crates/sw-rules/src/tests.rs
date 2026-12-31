use bytes::Bytes;
use sw_notify::{ImageType, Priority};
use sw_schedule::{Schedule, ScheduleError, Weekday, WeeklyInterval};
use url::Url;
use uuid::Uuid;

use crate::notify::{MAX_BODY_CHARS, MAX_ID_LEN, MAX_TAG_CHARS, MAX_TAGS, MAX_TITLE_CHARS};
use crate::{IncidentNotice, Matcher, NoticeImage, NoticePhase, Rule, RuleError, notification};

const US_PER_SEC: i64 = 1_000_000;

fn base_rule(id: &str) -> Rule {
    Rule {
        id: id.to_string(),
        enabled: true,
        cameras: Vec::new(),
        classes: Vec::new(),
        zones: Vec::new(),
        kinds: Vec::new(),
        left_objects: false,
        modes: vec![],
        schedule: None,
        cooldown_us: 0,
    }
}

fn base_notice(id: u128) -> IncidentNotice {
    IncidentNotice {
        phase: NoticePhase::Start,
        incident: Uuid::from_u128(id),
        kind: "object".to_string(),
        camera_id: "c1".to_string(),
        camera_name: "Driveway".to_string(),
        classes: vec![1],
        class_names: vec!["person".to_string()],
        zone_ids: vec!["z1".to_string()],
        zone_names: vec!["Gate".to_string()],
        entered: vec![(1, "z1".to_string())],
        reached_us: None,
        start_us: 5_100_000,
        activity_start_us: 10_100_000,
        end_us: None,
        snapshot: None,
        with_person: None,
    }
}

#[test]
fn module_paths_match_root_reexports() {
    let phase: crate::types::NoticePhase = NoticePhase::Start;
    assert_eq!(phase, NoticePhase::Start);
    let _matcher: crate::matcher::Matcher = Matcher::new(Vec::new()).unwrap();
    let base = Url::parse("https://example.test/").unwrap();
    let n = base_notice(1);
    assert_eq!(
        notification(&n, &base),
        crate::notify::notification(&n, &base)
    );
}

#[test]
fn limit_constants_match_sw_notify() {
    assert_eq!(MAX_ID_LEN, 128);
    assert_eq!(MAX_TITLE_CHARS, 200);
    assert_eq!(MAX_BODY_CHARS, 2000);
    assert_eq!(MAX_TAGS, 16);
    assert_eq!(MAX_TAG_CHARS, 64);

    let notify_types = include_str!("../../sw-notify/src/types.rs");
    for expected in [
        format!("const MAX_ID_LEN: usize = {MAX_ID_LEN};"),
        format!("const MAX_TITLE_CHARS: usize = {MAX_TITLE_CHARS};"),
        format!("const MAX_BODY_CHARS: usize = {MAX_BODY_CHARS};"),
        format!("const MAX_TAGS: usize = {MAX_TAGS};"),
        format!("const MAX_TAG_CHARS: usize = {MAX_TAG_CHARS};"),
    ] {
        assert!(
            notify_types.lines().any(|line| line.contains(&expected)),
            "expected `{expected}` in crates/sw-notify/src/types.rs"
        );
    }
}

#[test]
fn negative_cooldown_refused_even_when_disabled() {
    let mut r = base_rule("r-neg");
    r.enabled = false;
    r.cooldown_us = -1;
    assert_eq!(
        Matcher::new(vec![r]).unwrap_err(),
        RuleError::Cooldown("r-neg".to_string())
    );
}

#[test]
fn invalid_schedule_refused_even_when_disabled() {
    let mut r = base_rule("r-sched");
    r.enabled = false;
    r.schedule = Some(Schedule {
        zone: "Invalid/Zone".to_string(),
        intervals: Vec::new(),
    });
    assert_eq!(
        Matcher::new(vec![r]).unwrap_err(),
        RuleError::Schedule {
            rule: "r-sched".to_string(),
            error: ScheduleError::UnknownZone("Invalid/Zone".to_string()),
        }
    );
}

#[test]
fn set_rules_error_is_atomic() {
    let mut r1 = base_rule("r1");
    r1.cooldown_us = 60 * US_PER_SEC;
    let mut matcher = Matcher::new(vec![r1]).unwrap();

    let mut s1 = base_notice(1);
    s1.activity_start_us = 10 * US_PER_SEC;
    assert_eq!(matcher.matches(&s1), vec!["r1"]);

    let mut bad = base_rule("r2");
    bad.cooldown_us = -5;
    assert_eq!(
        matcher.set_rules(vec![bad]).unwrap_err(),
        RuleError::Cooldown("r2".to_string())
    );

    // Existing cooldown and open incident for r1 must remain intact.
    let mut s2 = base_notice(2);
    s2.activity_start_us = 40 * US_PER_SEC;
    assert!(matcher.matches(&s2).is_empty());

    let mut end1 = s1;
    end1.phase = NoticePhase::End;
    assert_eq!(matcher.matches(&end1), vec!["r1"]);
}

#[test]
fn set_rules_keeps_open_incidents_for_remaining_and_drops_removed() {
    let mut matcher = Matcher::new(vec![base_rule("r1"), base_rule("r2")]).unwrap();
    let s1 = base_notice(1);
    assert_eq!(matcher.matches(&s1), vec!["r1", "r2"]);

    // Keep r1 (even disabled now), remove r2.
    let mut r1_disabled = base_rule("r1");
    r1_disabled.enabled = false;
    matcher.set_rules(vec![r1_disabled]).unwrap();

    let mut end1 = s1;
    end1.phase = NoticePhase::End;
    assert_eq!(matcher.matches(&end1), vec!["r1"]);
}

#[test]
fn multiple_rules_preserve_rule_order_and_independent_cooldowns() {
    let mut r1 = base_rule("first");
    r1.cooldown_us = 60 * US_PER_SEC;
    let r2 = base_rule("second");
    let mut r3 = base_rule("third");
    r3.cameras = vec!["c2".to_string()];

    let mut matcher = Matcher::new(vec![r1, r2, r3]).unwrap();

    let mut s1 = base_notice(1);
    s1.activity_start_us = 10 * US_PER_SEC;
    assert_eq!(matcher.matches(&s1), vec!["first", "second"]);

    let mut s2 = base_notice(2);
    s2.activity_start_us = 20 * US_PER_SEC;
    assert_eq!(matcher.matches(&s2), vec!["second"]);

    let mut end1 = s1;
    end1.phase = NoticePhase::End;
    assert_eq!(matcher.matches(&end1), vec!["first", "second"]);
}

#[test]
fn repeated_rule_id_is_returned_once() {
    let mut matcher = Matcher::new(vec![base_rule("r1"), base_rule("r1")]).unwrap();

    let start = base_notice(1);
    assert_eq!(matcher.matches(&start), vec!["r1"]);

    let mut end = start;
    end.phase = NoticePhase::End;
    assert_eq!(matcher.matches(&end), vec!["r1"]);

    // Order follows the first rule with that ID even when an earlier copy did not match.
    let mut r1_disabled = base_rule("r1");
    r1_disabled.enabled = false;
    matcher
        .set_rules(vec![r1_disabled, base_rule("r2"), base_rule("r1")])
        .unwrap();

    let start2 = base_notice(2);
    assert_eq!(matcher.matches(&start2), vec!["r1", "r2"]);
    let mut end2 = start2;
    end2.phase = NoticePhase::End;
    assert_eq!(matcher.matches(&end2), vec!["r1", "r2"]);
}

#[test]
fn cooldown_exact_boundary_and_extreme_timestamps() {
    let mut r = base_rule("r1");
    r.cooldown_us = 60 * US_PER_SEC;
    let mut matcher = Matcher::new(vec![r]).unwrap();

    let mut s1 = base_notice(1);
    s1.activity_start_us = 10 * US_PER_SEC;
    assert_eq!(matcher.matches(&s1), vec!["r1"]);

    // 1 us short of cooldown -> suppressed.
    let mut s2 = base_notice(2);
    s2.activity_start_us = 70 * US_PER_SEC - 1;
    assert!(matcher.matches(&s2).is_empty());

    // Out-of-order timestamp earlier than last sent -> suppressed.
    let mut s_early = base_notice(3);
    s_early.activity_start_us = 5 * US_PER_SEC;
    assert!(matcher.matches(&s_early).is_empty());

    // Exact cooldown boundary -> allowed.
    let mut s3 = base_notice(4);
    s3.activity_start_us = 70 * US_PER_SEC;
    assert_eq!(matcher.matches(&s3), vec!["r1"]);

    // Extreme i64 values must never overflow.
    let mut r_ext = base_rule("ext");
    r_ext.cooldown_us = i64::MAX;
    let mut m_ext = Matcher::new(vec![r_ext]).unwrap();

    let mut min_start = base_notice(10);
    min_start.activity_start_us = i64::MIN;
    assert_eq!(m_ext.matches(&min_start), vec!["ext"]);

    let mut max_start = base_notice(11);
    max_start.activity_start_us = i64::MAX;
    assert_eq!(m_ext.matches(&max_start), vec!["ext"]);

    let mut back_start = base_notice(12);
    back_start.activity_start_us = i64::MIN;
    assert!(m_ext.matches(&back_start).is_empty());
}

#[test]
fn kinds_and_class_species_matching() {
    let mut r = base_rule("r1");
    r.kinds = vec!["motion".to_string(), "tamper".to_string()];
    let mut matcher = Matcher::new(vec![r]).unwrap();

    assert!(matcher.matches(&base_notice(1)).is_empty());

    let mut motion = base_notice(2);
    motion.kind = "motion".to_string();
    motion.classes.clear();
    assert_eq!(matcher.matches(&motion), vec!["r1"]);

    let mut tamper = base_notice(3);
    tamper.kind = "tamper".to_string();
    tamper.classes.clear();
    assert_eq!(matcher.matches(&tamper), vec!["r1"]);

    // Species rule matches exact species, not sibling species.
    let mut r_cat = base_rule("cat");
    r_cat.classes = vec![302];
    let mut m_cat = Matcher::new(vec![r_cat]).unwrap();

    let mut dog = base_notice(4);
    dog.classes = vec![303];
    assert!(m_cat.matches(&dog).is_empty());

    let mut cat = base_notice(5);
    cat.classes = vec![302];
    assert_eq!(m_cat.matches(&cat), vec!["cat"]);
}

#[test]
fn riders_count_for_vehicles_and_people_rules() {
    let rule_for = |classes: Vec<u16>| {
        let mut r = base_rule("r");
        r.classes = classes;
        Matcher::new(vec![r]).unwrap()
    };
    for rider in [101, 102] {
        let mut notice = base_notice(1);
        notice.classes = vec![rider];
        notice.class_names = vec!["rider".to_string()];

        assert_eq!(
            rule_for(vec![2]).matches(&notice),
            vec!["r"],
            "vehicles, {rider}"
        );
        assert_eq!(
            rule_for(vec![1]).matches(&notice),
            vec!["r"],
            "people, {rider}"
        );
        assert_eq!(
            rule_for(vec![rider]).matches(&notice),
            vec!["r"],
            "itself, {rider}"
        );
        for vehicle in [201, 202, 203] {
            assert!(
                rule_for(vec![vehicle]).matches(&notice).is_empty(),
                "{vehicle} only, {rider}"
            );
        }
        assert!(
            rule_for(vec![3]).matches(&notice).is_empty(),
            "animals, {rider}"
        );
    }
    // A plain person is still not a vehicle, and a car is still not a person.
    let mut person = base_notice(2);
    person.classes = vec![1];
    assert!(rule_for(vec![2]).matches(&person).is_empty());
    let mut car = base_notice(3);
    car.classes = vec![201];
    assert!(rule_for(vec![1]).matches(&car).is_empty());
    assert_eq!(rule_for(vec![2]).matches(&car), vec!["r"]);
}

#[test]
fn empty_rule_zones_matches_notice_with_no_zones() {
    let mut matcher = Matcher::new(vec![base_rule("r1")]).unwrap();

    let mut no_zones = base_notice(1);
    no_zones.zone_ids.clear();
    no_zones.zone_names.clear();
    no_zones.entered.clear();
    assert_eq!(matcher.matches(&no_zones), vec!["r1"]);
}

#[test]
fn schedule_follows_local_time_across_dst() {
    let mut r = base_rule("r1");
    r.schedule = Some(Schedule {
        zone: "America/Boise".to_string(),
        intervals: vec![WeeklyInterval {
            day: Weekday::Sun,
            start_minute: 2 * 60 + 30, // 02:30
            end_minute: 3 * 60 + 30,   // 03:30
        }],
    });
    let mut matcher = Matcher::new(vec![r]).unwrap();

    // Spring forward: 2026-03-08 (Sunday), clocks jump 02:00 MST -> 03:00 MDT at 09:00 UTC.
    // 2026-03-08T09:15:00Z = 03:15 MDT -> matches.
    let mut spring_in = base_notice(1);
    spring_in.activity_start_us = 1_772_961_300 * US_PER_SEC;
    assert_eq!(matcher.matches(&spring_in), vec!["r1"]);

    // 2026-03-08T08:45:00Z = 01:45 MST -> does not match.
    let mut spring_out = base_notice(2);
    spring_out.activity_start_us = 1_772_959_500 * US_PER_SEC;
    assert!(matcher.matches(&spring_out).is_empty());

    // Fall back: 2026-11-01 (Sunday), 01:00..02:00 repeats (07:00 UTC MDT, 08:00 UTC MST).
    // 2026-11-01T09:45:00Z = 02:45 MST -> matches.
    let mut fall_in = base_notice(3);
    fall_in.activity_start_us = 1_793_526_300 * US_PER_SEC;
    assert_eq!(matcher.matches(&fall_in), vec!["r1"]);

    // 2026-11-01T08:15:00Z = 01:15 MST (second occurrence) -> does not match.
    let mut fall_out = base_notice(4);
    fall_out.activity_start_us = 1_793_520_900 * US_PER_SEC;
    assert!(matcher.matches(&fall_out).is_empty());
}

#[test]
fn a_description_says_what_happened_without_the_camera() {
    let mut n = base_notice(42);
    n.class_names = vec!["person".into(), String::new(), "car".into()];
    for (kind, start) in [
        ("object", "Person, car"),
        ("motion", "Motion"),
        ("left_object", "Left object"),
        ("object_removed", "Object removed"),
    ] {
        n.kind = kind.to_string();
        n.phase = NoticePhase::Start;
        assert_eq!(crate::description(&n), start);
        n.phase = NoticePhase::End;
        assert_eq!(crate::description(&n), format!("{start} ended"));
    }
}

#[test]
fn notification_png_and_title_truncation_and_custom_kind() {
    let base = Url::parse("https://example.test/prefix/ignored").unwrap();
    let mut n = base_notice(42);
    n.kind = "doorbell".to_string();
    n.classes.clear();
    n.class_names.clear();
    n.zone_ids.clear();
    n.zone_names.clear();
    n.snapshot = Some(NoticeImage {
        snapshot: uuid::Uuid::from_u128(0xa1),
        subject: false,
        bytes: Bytes::from_static(b"\x89PNG"),
        media_type: "image/png".to_string(),
        width: 640,
        height: 360,
    });

    let notif = notification(&n, &base);
    assert_eq!(notif.title, "Doorbell on Driveway");
    assert_eq!(notif.body, "");
    assert_eq!(notif.priority, Priority::Normal);
    assert_eq!(
        notif.link,
        Some(
            Url::parse(&format!(
                "https://example.test/events?incident={}",
                n.incident
            ))
            .unwrap()
        )
    );
    let img = notif.image.expect("png image should be kept");
    assert_eq!(img.media_type, ImageType::Png);
    assert_eq!(img.width, 640);
    assert_eq!(img.height, 360);

    // Long Unicode title is cut to exact MAX_TITLE_CHARS scalar values.
    let mut long_cam = base_notice(43);
    long_cam.camera_name = "漢".repeat(250);
    let long_notif = notification(&long_cam, &base);
    assert_eq!(long_notif.title.chars().count(), MAX_TITLE_CHARS);
    assert!(long_notif.title.starts_with("person on "));
}

#[test]
fn notification_tags_filter_empty_and_cap_count_and_length() {
    let base = Url::parse("https://example.test/").unwrap();
    let mut n = base_notice(50);
    let mut names = vec![String::new(), "é".repeat(80)];
    for i in 0..20 {
        names.push(format!("class-{i}"));
    }
    n.class_names = names;

    let notif = notification(&n, &base);
    assert_eq!(notif.tags.len(), MAX_TAGS);
    assert_eq!(notif.tags[0].chars().count(), MAX_TAG_CHARS);
    assert_eq!(notif.tags[1], "class-0");
    assert_eq!(notif.tags[15], "class-14");
}

#[test]
fn notification_oversized_single_zone_and_cannot_be_a_base_url() {
    let base = Url::parse("mailto:alerts@example.test").unwrap();
    let mut n = base_notice(60);
    n.zone_names = vec!["a".repeat(2500)];

    let notif = notification(&n, &base);
    assert_eq!(notif.link, None);
    assert_eq!(notif.body, "1 zone");
    assert!(notif.body.chars().count() <= MAX_BODY_CHARS);

    let mut n2 = base_notice(61);
    n2.zone_names = vec!["a".repeat(1990), "short".to_string()];
    let notif2 = notification(&n2, &base);
    assert_eq!(notif2.body, "2 zones");
    assert!(notif2.body.chars().count() <= MAX_BODY_CHARS);

    // Exact 2000-char fit with 1 kept and 1 dropped.
    let mut n3 = base_notice(62);
    n3.zone_names = vec!["a".repeat(1982), "b".repeat(20)];
    let notif3 = notification(&n3, &base);
    assert_eq!(notif3.body.chars().count(), MAX_BODY_CHARS);
    assert_eq!(
        notif3.body,
        format!("Zones: {} and 1 more", "a".repeat(1982))
    );
}

#[test]
fn link_refuses_unsafe_bases() {
    let n = base_notice(70);
    for unsafe_base in [
        "https://u:p@example.test/",
        "https://u@example.test/",
        "https://:p@example.test/",
        "file:///tmp/",
        "ftp://example.test/",
    ] {
        let base = Url::parse(unsafe_base).unwrap();
        assert_eq!(
            notification(&n, &base).link,
            None,
            "expected None for {unsafe_base}"
        );
    }

    let http_base = Url::parse("http://example.test:8765/").unwrap();
    assert_eq!(
        notification(&n, &http_base).link,
        Some(
            Url::parse(&format!(
                "http://example.test:8765/events?incident={}",
                n.incident
            ))
            .unwrap()
        )
    );

    let https_base = Url::parse("https://example.test/").unwrap();
    assert_eq!(
        notification(&n, &https_base).link,
        Some(
            Url::parse(&format!(
                "https://example.test/events?incident={}",
                n.incident
            ))
            .unwrap()
        )
    );
}

#[test]
fn tags_hold_no_comma() {
    let base = Url::parse("https://example.test/").unwrap();
    let mut n = base_notice(75);
    n.class_names = vec!["a,b".to_string(), ",".to_string(), "deer".to_string()];

    let notif = notification(&n, &base);
    assert_eq!(notif.tags, vec!["a b".to_string(), "deer".to_string()]);
    assert_eq!(notif.title, "a,b, ,, deer on Driveway");
}

#[test]
fn existing_rules_never_fire_on_camera_incidents() {
    let mut default_kinds = base_rule("default-kinds");
    default_kinds.kinds = vec![];
    let mut object_only = base_rule("object-only");
    object_only.kinds = vec!["object".into()];
    let mut object_and_motion = base_rule("object-and-motion");
    object_and_motion.kinds = vec!["object".into(), "motion".into()];
    let mut matcher = Matcher::new(vec![default_kinds, object_only, object_and_motion]).unwrap();

    let mut notice = base_notice(99);
    notice.kind = "camera".to_string();
    notice.classes = vec![];
    notice.class_names = vec![];
    assert!(matcher.matches(&notice).is_empty());

    let mut end = notice;
    end.phase = NoticePhase::End;
    end.end_us = Some(20_000_000);
    assert!(matcher.matches(&end).is_empty());
}

#[test]
fn existing_rules_do_not_match_left_object_or_object_removed() {
    let mut default_rule = base_rule("r-default");
    default_rule.kinds = vec![];
    let mut both_rule = base_rule("r-object-motion");
    both_rule.kinds = vec!["object".to_string(), "motion".to_string()];
    let mut matcher = Matcher::new(vec![default_rule, both_rule]).unwrap();

    for kind in ["left_object", "object_removed"] {
        let mut n = base_notice(80);
        n.kind = kind.to_string();
        n.classes = vec![];
        assert!(
            matcher.matches(&n).is_empty(),
            "existing rule matched {kind} unexpectedly"
        );
    }
}

#[test]
fn left_objects_rule_matches_left_object_and_object_removed() {
    let mut off_even_if_kind_named = base_rule("r-off");
    off_even_if_kind_named.kinds = vec!["left_object".to_string(), "object_removed".to_string()];
    off_even_if_kind_named.left_objects = false;

    let mut on_with_class_and_motion = base_rule("r-on");
    on_with_class_and_motion.kinds = vec!["motion".to_string()];
    on_with_class_and_motion.classes = vec![1];
    on_with_class_and_motion.cameras = vec!["c1".to_string()];
    on_with_class_and_motion.zones = vec!["z1".to_string()];
    on_with_class_and_motion.left_objects = true;
    on_with_class_and_motion.cooldown_us = 60 * US_PER_SEC;

    let mut wrong_zone = base_rule("r-wrong-zone");
    wrong_zone.zones = vec!["z2".to_string()];
    wrong_zone.left_objects = true;

    let mut wrong_cam = base_rule("r-wrong-cam");
    wrong_cam.cameras = vec!["c2".to_string()];
    wrong_cam.left_objects = true;

    let mut disabled = base_rule("r-disabled");
    disabled.enabled = false;
    disabled.left_objects = true;

    let mut matcher = Matcher::new(vec![
        off_even_if_kind_named,
        on_with_class_and_motion,
        wrong_zone,
        wrong_cam,
        disabled,
    ])
    .unwrap();

    let mut left = base_notice(81);
    left.kind = "left_object".to_string();
    left.classes = vec![];
    left.class_names = vec![];
    assert_eq!(matcher.matches(&left), vec!["r-on".to_string()]);

    let mut left_end = left.clone();
    left_end.phase = NoticePhase::End;
    left_end.end_us = Some(left.activity_start_us + 5 * US_PER_SEC);
    assert_eq!(matcher.matches(&left_end), vec!["r-on".to_string()]);

    // Within cooldown: suppressed.
    let mut too_soon = left.clone();
    too_soon.incident = Uuid::from_u128(82);
    too_soon.activity_start_us += 10 * US_PER_SEC;
    assert!(matcher.matches(&too_soon).is_empty());

    // After cooldown: object_removed matches too.
    let mut removed = left.clone();
    removed.incident = Uuid::from_u128(83);
    removed.kind = "object_removed".to_string();
    removed.activity_start_us += 61 * US_PER_SEC;
    assert_eq!(matcher.matches(&removed), vec!["r-on".to_string()]);
}

#[test]
fn left_object_and_object_removed_notifications() {
    let base = Url::parse("https://example.test/").unwrap();
    let img = NoticeImage {
        snapshot: uuid::Uuid::from_u128(0xa1),
        subject: false,
        bytes: Bytes::from_static(b"crop"),
        media_type: "image/webp".to_string(),
        width: 128,
        height: 96,
    };

    let mut left = base_notice(90);
    left.kind = "left_object".to_string();
    left.classes = vec![];
    left.class_names = vec![];
    left.with_person = Some(false);
    left.snapshot = Some(img.clone());
    let notif = notification(&left, &base);
    assert_eq!(notif.title, "Left object");
    assert_eq!(notif.body, "Gate · Driveway");
    assert_eq!(notif.event["with_person"], serde_json::json!(false));
    let attached = notif.image.expect("attached crop");
    assert_eq!(attached.bytes, img.bytes);
    assert_eq!(attached.media_type, ImageType::Webp);
    assert_eq!((attached.width, attached.height), (128, 96));

    left.with_person = Some(true);
    let notif_person = notification(&left, &base);
    assert_eq!(notif_person.title, "Left object");
    assert_eq!(notif_person.body, "Gate · Driveway · with a person");
    assert_eq!(notif_person.event["with_person"], serde_json::json!(true));

    let mut left_end = left.clone();
    left_end.phase = NoticePhase::End;
    left_end.end_us = Some(left.activity_start_us + US_PER_SEC);
    assert_eq!(notification(&left_end, &base).title, "Left object ended");

    let mut removed = left.clone();
    removed.kind = "object_removed".to_string();
    removed.with_person = Some(true);
    let rem_notif = notification(&removed, &base);
    assert_eq!(rem_notif.title, "Object removed");
    assert_eq!(rem_notif.body, "Gate · Driveway · with a person");

    removed.phase = NoticePhase::End;
    removed.end_us = Some(removed.activity_start_us + US_PER_SEC);
    assert_eq!(notification(&removed, &base).title, "Object removed ended");

    // Empty zone names fall back to the camera name without a leading separator.
    let mut no_zone = base_notice(91);
    no_zone.kind = "object_removed".to_string();
    no_zone.classes = vec![];
    no_zone.class_names = vec![];
    no_zone.zone_names = vec![];
    no_zone.with_person = None;
    let bare = notification(&no_zone, &base);
    assert_eq!(bare.title, "Object removed");
    assert_eq!(bare.body, "Driveway");
    assert!(bare.event.get("with_person").is_none());

    // Long zone and camera names stay within MAX_BODY_CHARS.
    let mut long = base_notice(92);
    long.kind = "left_object".to_string();
    long.zone_names = vec!["z".repeat(MAX_BODY_CHARS)];
    long.with_person = Some(true);
    assert_eq!(
        notification(&long, &base).body.chars().count(),
        MAX_BODY_CHARS
    );
}

/// A rule with a zone alerts when somebody of its classes reaches the zone,
/// also when that is after the start, once per event; its wait and its schedule are held against that moment.
#[test]
fn a_rule_with_a_zone_alerts_once_when_its_zone_is_reached() {
    let mut zone = base_rule("zone");
    zone.zones = vec!["drive".to_string()];
    zone.classes = vec![1];
    zone.cooldown_us = 60 * US_PER_SEC;
    let any = base_rule("any");
    let start = |id: u128, at: i64, entered: &[(u16, &str)]| {
        let mut n = base_notice(id);
        n.classes = vec![1, 2];
        n.zone_ids = entered.iter().map(|e| e.1.to_string()).collect();
        n.entered = entered.iter().map(|e| (e.0, e.1.to_string())).collect();
        n.activity_start_us = at * US_PER_SEC;
        n
    };
    let reached = |id: u128, began: i64, at: i64, entered: &[(u16, &str)]| IncidentNotice {
        phase: NoticePhase::Reached,
        reached_us: Some(at * US_PER_SEC),
        ..start(id, began, entered)
    };
    let end = |id: u128| IncidentNotice {
        phase: NoticePhase::End,
        ..start(id, 0, &[])
    };
    let mut m = Matcher::new(vec![any, zone.clone()]).unwrap();

    // A car is on the drive and a person on the street: not a person on the drive yet.
    assert_eq!(m.matches(&start(1, 100, &[(2, "drive")])), ["any"]);
    assert!(m.matches(&reached(1, 100, 110, &[(1, "path")])).is_empty());
    assert_eq!(m.matches(&reached(1, 100, 150, &[(1, "drive")])), ["zone"]);
    assert!(m.matches(&reached(1, 100, 300, &[(1, "drive")])).is_empty());
    assert_eq!(m.matches(&end(1)), ["any", "zone"]);

    // The wait runs from the alert at 150 s, not from that event's start.
    assert_eq!(m.matches(&start(2, 170, &[])), ["any"]);
    assert!(m.matches(&reached(2, 170, 200, &[(1, "drive")])).is_empty());
    assert_eq!(m.matches(&reached(2, 170, 215, &[(1, "drive")])), ["zone"]);

    // The schedule is asked about the moment the zone was reached. 2026-01-05 is a Monday.
    let monday = 1_767_571_200;
    zone.schedule = Some(Schedule {
        zone: "UTC".to_string(),
        intervals: vec![WeeklyInterval {
            day: Weekday::Mon,
            start_minute: 60,
            end_minute: 120,
        }],
    });
    let mut m = Matcher::new(vec![zone]).unwrap();
    let (began, at) = (monday + 3_500, monday + 3_700);
    assert!(m.matches(&start(3, began, &[])).is_empty());
    assert_eq!(m.matches(&reached(3, began, at, &[(1, "drive")])), ["zone"]);
}

/// An animal has its name once it is sure. A rule on Dog alerts then, once; one on Animals, or on
/// anything, alerted at the start and hears nothing of the name.
#[test]
fn a_rule_on_dog_alerts_once_when_the_name_is_sure() {
    let rule = |id: &str, classes: &[u16], zones: &[&str]| Rule {
        classes: classes.to_vec(),
        zones: zones.iter().map(|z| z.to_string()).collect(),
        ..base_rule(id)
    };
    let rules = vec![
        rule("any", &[], &[]),
        rule("animals", &[3], &[]),
        rule("dog", &[303], &[]),
        rule("dog on the drive", &[303], &["drive"]),
        rule("cat", &[302], &[]),
        rule("dogs and other animals", &[3, 303], &[]),
        rule("people and dogs", &[1, 303], &[]),
    ];
    let mut m = Matcher::new(rules).unwrap();
    let start = |class: u16| IncidentNotice {
        classes: vec![class],
        entered: vec![(class, "path".to_string())],
        ..base_notice(1)
    };
    let named = |zone: &str| IncidentNotice {
        phase: NoticePhase::Named,
        reached_us: Some(start(3).activity_start_us + US_PER_SEC),
        entered: vec![(303, zone.to_string())],
        ..start(303)
    };
    let at_once = ["any", "animals", "dogs and other animals"];
    assert_eq!(m.matches(&start(3)), at_once);
    assert_eq!(m.matches(&named("path")), ["dog", "people and dogs"]);
    assert_eq!(m.matches(&named("drive")), ["dog on the drive"]);
    assert!(m.matches(&named("drive")).is_empty());
    let end = IncidentNotice {
        phase: NoticePhase::End,
        ..start(303)
    };
    assert_eq!(m.matches(&end).len(), 6);

    let base = Url::parse("https://example.test/").unwrap();
    let sent = notification(&named("path"), &base);
    assert_eq!(sent.event["phase"], "start");
    assert!(sent.event.get("reached_us").is_none());
    assert!(sent.id.contains("-named-") && sent.id != notification(&start(3), &base).id);
}

/// A dog that began as a car: the rules for animals were asked about a car, so they are asked again when it turns out to be
/// one. One alert per rule and event, and none more for vehicles.
#[test]
fn a_car_that_turns_out_to_be_an_animal_alerts_the_rules_for_animals_once() {
    let rule = |id: &str, classes: &[u16]| Rule {
        classes: classes.to_vec(),
        ..base_rule(id)
    };
    let mut m = Matcher::new(vec![
        rule("any", &[]),
        rule("vehicles", &[2]),
        rule("animals", &[3]),
        rule("vehicles and animals", &[2, 3]),
        rule("dog", &[303]),
    ])
    .unwrap();
    let start = IncidentNotice {
        classes: vec![201],
        ..base_notice(1)
    };
    let later = |phase, class: u16, s: i64| IncidentNotice {
        phase,
        classes: vec![class],
        reached_us: Some(start.activity_start_us + s * US_PER_SEC),
        ..base_notice(1)
    };
    assert_eq!(
        m.matches(&start),
        ["any", "vehicles", "vehicles and animals"]
    );
    assert_eq!(m.matches(&later(NoticePhase::Turned, 3, 1)), ["animals"]);
    assert_eq!(m.matches(&later(NoticePhase::Named, 303, 2)), ["dog"]);
    assert!(m.matches(&later(NoticePhase::Turned, 303, 3)).is_empty());
}

/// A rule for one mode works in that mode, whatever else holds; one for neither works in both; and when nobody can say
/// which it was, the alert is sent.
#[test]
fn a_rule_for_one_mode_matches_only_in_it_and_when_the_mode_is_not_known() {
    use crate::HouseMode::{Away, Home};
    let rules = [vec![], vec![Away], vec![Home]].map(|modes| Rule {
        id: format!("{modes:?}"),
        modes,
        ..base_rule("r")
    });
    let matched = |mode, incident| {
        let mut m = Matcher::new(rules.to_vec()).unwrap();
        m.matches_in(&base_notice(incident), mode)
    };
    assert_eq!(matched(Some(Away), 1), ["[]", "[Away]"]);
    assert_eq!(matched(Some(Home), 2), ["[]", "[Home]"]);
    assert_eq!(matched(None, 3), ["[]", "[Away]", "[Home]"]);
}
