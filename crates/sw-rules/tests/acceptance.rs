use bytes::Bytes;
use sw_geom::ClassCode;
use sw_notify::{ImageType, Notification, Priority};
use sw_rules::{IncidentNotice, Matcher, NoticeImage, NoticePhase, Rule, RuleError, notification};
use sw_schedule::{Schedule, ScheduleError, Weekday, WeeklyInterval};
use url::Url;
use uuid::Uuid;

const US_PER_SEC: i64 = 1_000_000;

const MAX_ID_LEN: usize = 128;
const MAX_TITLE_CHARS: usize = 200;
const MAX_BODY_CHARS: usize = 2000;
const MAX_TAGS: usize = 16;
const MAX_TAG_CHARS: usize = 64;

fn uuid_u() -> Uuid {
    Uuid::from_u128(0x0195_0000_0000_7000_8000_0000_0000_0001)
}

fn uuid_v() -> Uuid {
    Uuid::from_u128(0x0195_0000_0000_7000_8000_0000_0000_0002)
}

fn rule_r() -> Rule {
    Rule {
        id: "r1".to_string(),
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

fn notice_n() -> IncidentNotice {
    IncidentNotice {
        phase: NoticePhase::Start,
        incident: uuid_u(),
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

fn validate_notification(n: &Notification) -> Result<(), &'static str> {
    if n.id.is_empty() || n.id.len() > MAX_ID_LEN || !n.id.is_ascii() {
        return Err("id");
    }
    let title_chars = n.title.chars().count();
    if title_chars == 0 || title_chars > MAX_TITLE_CHARS {
        return Err("title");
    }
    if n.body.chars().count() > MAX_BODY_CHARS {
        return Err("body");
    }
    if n.tags.len() > MAX_TAGS {
        return Err("tags");
    }
    for tag in &n.tags {
        let len = tag.chars().count();
        if len == 0 || len > MAX_TAG_CHARS || tag.contains(',') {
            return Err("tags");
        }
    }
    Ok(())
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
fn empty_rule_matches_object_incidents() {
    let mut matcher = Matcher::new(vec![rule_r()]).unwrap();
    let n = notice_n();
    assert_eq!(matcher.matches(&n), vec!["r1".to_string()]);

    let mut motion = notice_n();
    motion.incident = uuid_v();
    motion.kind = "motion".to_string();
    assert!(matcher.matches(&motion).is_empty());
}

#[test]
fn filters_cameras_classes_zones() {
    // R with cameras ["c2"] vs N on "c1" -> []
    let mut r_cam = rule_r();
    r_cam.cameras = vec!["c2".to_string()];
    let mut m_cam = Matcher::new(vec![r_cam]).unwrap();
    assert!(m_cam.matches(&notice_n()).is_empty());

    // R with classes [3] and N with classes [302] -> ["r1"]
    let mut r_parent = rule_r();
    r_parent.classes = vec![3];
    let mut n_cat = notice_n();
    n_cat.classes = vec![302];
    n_cat.class_names = vec!["cat".to_string()];
    let mut m_parent = Matcher::new(vec![r_parent]).unwrap();
    assert_eq!(m_parent.matches(&n_cat), vec!["r1".to_string()]);

    // R with classes [302] and N with classes [3] -> []
    let mut r_species = rule_r();
    r_species.classes = vec![302];
    let mut n_animal = notice_n();
    n_animal.classes = vec![3];
    n_animal.class_names = vec!["animal".to_string()];
    let mut m_species = Matcher::new(vec![r_species]).unwrap();
    assert!(m_species.matches(&n_animal).is_empty());

    // R with zones ["z9"] vs N with zones ["z1"] -> []
    let mut r_zone = rule_r();
    r_zone.zones = vec!["z9".to_string()];
    let mut m_zone = Matcher::new(vec![r_zone]).unwrap();
    assert!(m_zone.matches(&notice_n()).is_empty());
}

#[test]
fn schedule_uses_activity_start() {
    let mut r = rule_r();
    r.schedule = Some(Schedule {
        zone: "UTC".to_string(),
        intervals: vec![WeeklyInterval {
            day: Weekday::Thu,
            start_minute: 0,
            end_minute: 1,
        }],
    });
    let mut matcher = Matcher::new(vec![r]).unwrap();

    let n = notice_n();
    assert_eq!(matcher.matches(&n), vec!["r1".to_string()]);

    let mut late = notice_n();
    late.incident = uuid_v();
    late.activity_start_us = 61 * US_PER_SEC;
    assert!(matcher.matches(&late).is_empty());
}

#[test]
fn cooldown_per_rule_and_camera() {
    let mut r = rule_r();
    r.cooldown_us = 60 * US_PER_SEC;
    let mut matcher = Matcher::new(vec![r]).unwrap();

    let make_start = |id: u128, cam: &str, activity_sec: i64| {
        let mut n = notice_n();
        n.incident = Uuid::from_u128(id);
        n.camera_id = cam.to_string();
        n.activity_start_us = activity_sec * US_PER_SEC;
        n
    };

    assert_eq!(matcher.matches(&make_start(1, "c1", 10)), vec!["r1"]);
    assert!(matcher.matches(&make_start(2, "c1", 40)).is_empty());
    assert_eq!(matcher.matches(&make_start(3, "c1", 75)), vec!["r1"]);
    assert_eq!(matcher.matches(&make_start(4, "c2", 40)), vec!["r1"]);
}

#[test]
fn end_follows_its_start() {
    let mut r = rule_r();
    r.cooldown_us = 60 * US_PER_SEC;
    let mut matcher = Matcher::new(vec![r]).unwrap();

    let mut start_u = notice_n();
    start_u.incident = uuid_u();
    start_u.activity_start_us = 10 * US_PER_SEC;

    let mut start_v = notice_n();
    start_v.incident = uuid_v();
    start_v.activity_start_us = 20 * US_PER_SEC;

    let mut end_u = start_u.clone();
    end_u.phase = NoticePhase::End;
    end_u.end_us = Some(30 * US_PER_SEC);

    let mut end_v = start_v.clone();
    end_v.phase = NoticePhase::End;
    end_v.end_us = Some(35 * US_PER_SEC);

    assert_eq!(matcher.matches(&start_u), vec!["r1"]);
    assert!(matcher.matches(&start_v).is_empty());
    assert_eq!(matcher.matches(&end_u), vec!["r1"]);
    assert!(matcher.matches(&end_v).is_empty());
    assert!(matcher.matches(&end_u).is_empty());
}

#[test]
fn disabled_rule_never_matches() {
    let mut r = rule_r();
    r.enabled = false;
    let mut matcher = Matcher::new(vec![r]).unwrap();
    assert!(matcher.matches(&notice_n()).is_empty());
}

#[test]
fn set_rules_keeps_state() {
    let mut r = rule_r();
    r.cooldown_us = 60 * US_PER_SEC;
    let mut matcher = Matcher::new(vec![r.clone()]).unwrap();

    let mut s1 = notice_n();
    s1.incident = Uuid::from_u128(1);
    s1.activity_start_us = 10 * US_PER_SEC;
    assert_eq!(matcher.matches(&s1), vec!["r1"]);

    matcher.set_rules(vec![r.clone()]).unwrap();

    let mut s2 = notice_n();
    s2.incident = Uuid::from_u128(2);
    s2.activity_start_us = 40 * US_PER_SEC;
    assert!(matcher.matches(&s2).is_empty());

    let mut r2 = r;
    r2.id = "r2".to_string();
    matcher.set_rules(vec![r2]).unwrap();

    let mut s3 = notice_n();
    s3.incident = Uuid::from_u128(3);
    s3.activity_start_us = 41 * US_PER_SEC;
    assert_eq!(matcher.matches(&s3), vec!["r2"]);
}

#[test]
fn bad_schedule_refused() {
    let mut r = rule_r();
    r.schedule = Some(Schedule {
        zone: "Nowhere/City".to_string(),
        intervals: Vec::new(),
    });
    let err = Matcher::new(vec![r]).unwrap_err();
    assert_eq!(
        err,
        RuleError::Schedule {
            rule: "r1".to_string(),
            error: ScheduleError::UnknownZone("Nowhere/City".to_string()),
        }
    );
}

#[test]
fn notification_fields() {
    let base = Url::parse("https://example.test/").unwrap();
    let mut n = notice_n();
    n.classes = vec![1, 2];
    n.class_names = vec!["person".to_string(), "vehicle".to_string()];

    let start_notif = notification(&n, &base);
    let u = uuid_u();
    assert_eq!(start_notif.id, format!("{u}-start"));
    assert_eq!(start_notif.time_us, 10_100_000);
    assert_eq!(start_notif.title, "person, vehicle on Driveway");
    assert_eq!(start_notif.body, "Zones: Gate");
    assert_eq!(
        start_notif.link,
        Some(Url::parse(&format!("https://example.test/events?incident={u}")).unwrap())
    );
    assert_eq!(start_notif.priority, Priority::Normal);
    assert_eq!(
        start_notif.tags,
        vec!["person".to_string(), "vehicle".to_string()]
    );
    assert_eq!(start_notif.image, None);
    assert_eq!(
        start_notif.event,
        serde_json::json!({
            "incident_id": u.to_string(),
            "phase": "start",
            "kind": "object",
            "camera_id": "c1",
            "camera_name": "Driveway",
            "classes": [1, 2],
            "class_names": ["person", "vehicle"],
            "zone_ids": ["z1"],
            "zone_names": ["Gate"],
            "start_us": 5_100_000,
            "activity_start_us": 10_100_000,
            "end_us": null,
        })
    );

    let mut end_notice = n;
    end_notice.phase = NoticePhase::End;
    end_notice.end_us = Some(25 * US_PER_SEC);
    let end_notif = notification(&end_notice, &base);
    assert_eq!(end_notif.id, format!("{u}-end"));
    assert_eq!(end_notif.time_us, 25_000_000);
    assert!(end_notif.title.ends_with(" ended"));
    assert_eq!(end_notif.title, "person, vehicle on Driveway ended");
    assert_eq!(end_notif.event["phase"], "end");
    assert_eq!(end_notif.event["end_us"], 25_000_000);
}

#[test]
fn notification_image_types() {
    let base = Url::parse("https://example.test/").unwrap();
    let payload = Bytes::from_static(b"\xff\xd8\xff\xe0");

    let mut n_jpeg = notice_n();
    n_jpeg.snapshot = Some(NoticeImage {
        snapshot: uuid::Uuid::from_u128(0xa1),
        subject: false,
        bytes: payload.clone(),
        media_type: "image/jpeg".to_string(),
        width: 320,
        height: 180,
    });
    let notif_jpeg = notification(&n_jpeg, &base);
    let img = notif_jpeg.image.expect("jpeg image should be kept");
    assert_eq!(img.media_type, ImageType::Jpeg);
    assert_eq!(img.width, 320);
    assert_eq!(img.height, 180);
    assert_eq!(img.bytes, payload);

    let mut n_webp = notice_n();
    n_webp.snapshot = Some(NoticeImage {
        snapshot: uuid::Uuid::from_u128(0xa1),
        subject: false,
        bytes: Bytes::from_static(b"RIFF\x00\x00\x00\x00WEBP"),
        media_type: "image/webp".to_string(),
        width: 320,
        height: 180,
    });
    let notif_webp = notification(&n_webp, &base);
    let img = notif_webp.image.expect("webp image should be kept");
    assert_eq!(img.media_type, ImageType::Webp);
    assert_eq!((img.width, img.height), (320, 180));

    let mut n_gif = notice_n();
    n_gif.snapshot = Some(NoticeImage {
        snapshot: uuid::Uuid::from_u128(0xa1),
        subject: false,
        bytes: Bytes::from_static(b"GIF89a"),
        media_type: "image/gif".to_string(),
        width: 320,
        height: 180,
    });
    assert_eq!(notification(&n_gif, &base).image, None);
}

#[test]
fn motion_titles() {
    let base = Url::parse("https://example.test/").unwrap();
    let mut n = notice_n();
    n.kind = "motion".to_string();
    n.classes.clear();
    n.class_names.clear();

    let start_notif = notification(&n, &base);
    assert_eq!(start_notif.title, "Motion on Driveway");
    assert!(start_notif.tags.is_empty());

    let mut end_n = n;
    end_n.phase = NoticePhase::End;
    end_n.end_us = None;
    let end_notif = notification(&end_n, &base);
    assert_eq!(end_notif.title, "Motion on Driveway ended");
    assert_eq!(end_notif.time_us, 10_100_000);
}

#[test]
fn long_zone_list_is_cut_by_whole_names() {
    let base = Url::parse("https://example.test/").unwrap();
    let mut n = notice_n();
    n.zone_ids = (1..=32).map(|i| format!("z{i:02}")).collect();
    n.zone_names = (1..=32)
        .map(|i| format!("{i:02}{}", "z".repeat(62)))
        .collect();

    let notif = notification(&n, &base);
    let expected = format!("Zones: {} and 2 more", n.zone_names[..30].join(", "));
    assert_eq!(notif.body.chars().count(), 1996);
    assert_eq!(notif.body, expected);
}

#[test]
fn every_notice_passes_notify_checks() {
    const CLASS_TABLE: &[(ClassCode, &str)] = &[
        (0, "unknown"),
        (1, "person"),
        (2, "vehicle"),
        (3, "animal"),
        (301, "bird"),
        (302, "cat"),
        (303, "dog"),
        (304, "bear"),
        (305, "deer"),
        (306, "mountain lion"),
        (307, "bobcat"),
        (308, "coyote"),
    ];
    // Unicode letters across 1-, 2-, 3-, and 4-byte UTF-8 encodings.
    const ASCII_LETTERS: &[char] = &['a', 'z', 'A', 'Z', 'm', 'n', 'x', 'y'];
    const LETTERS: &[char] = &[
        'a', 'z', 'A', 'Z', 'é', 'ü', 'ñ', 'Ω', 'λ', 'Ж', 'я', 'ש', 'क', 'あ', '漢', '한', '𐌀', '𝐀',
    ];
    const MULTIBYTE_LETTERS: &[char] = &[
        'é', 'ü', 'ñ', 'Ω', 'λ', 'Ж', 'я', 'ש', 'क', 'あ', '漢', '한', '𐌀', '𝐀',
    ];

    let base = Url::parse("https://example.test/").unwrap();
    let mut rng = SplitMix64::new(0x5EED_0019_CAFE_BABE);
    let mut cut_count = 0usize;
    let mut multibyte_cut_count = 0usize;

    for i in 0..10_000u64 {
        let kind = if rng.range(2) == 0 {
            "object"
        } else {
            "motion"
        };
        let class_count = rng.range(13) as usize; // 0..=12
        let mut classes = Vec::with_capacity(class_count);
        let mut class_names = Vec::with_capacity(class_count);
        for _ in 0..class_count {
            let &(code, name) = &CLASS_TABLE[rng.range(CLASS_TABLE.len() as u64) as usize];
            classes.push(code);
            let class_name = match rng.range(16) {
                0 => format!("{name},tag"),
                1 => ",".to_string(),
                _ => name.to_string(),
            };
            class_names.push(class_name);
        }

        // Roughly 1 in 4 notices generate 31..=32 zones of 62..=64 chars (reliably crossing
        // 2,000 chars), 1 in 8 generate 28..=32 zones of 57..=64 chars (near the boundary),
        // with half of each long group pure ASCII and half strictly multi-byte UTF-8 letters.
        let bucket = rng.range(8);
        let (zone_count, min_len, len_span, alphabet) = if bucket < 2 {
            let alpha = if bucket == 0 {
                MULTIBYTE_LETTERS
            } else {
                ASCII_LETTERS
            };
            (31 + rng.range(2) as usize, 62usize, 3u64, alpha)
        } else if bucket == 2 {
            let alpha = if rng.range(2) == 0 {
                MULTIBYTE_LETTERS
            } else {
                ASCII_LETTERS
            };
            (28 + rng.range(5) as usize, 57usize, 8u64, alpha)
        } else {
            (rng.range(33) as usize, 1usize, 64u64, LETTERS)
        };
        let mut zone_ids = Vec::with_capacity(zone_count);
        let mut zone_names = Vec::with_capacity(zone_count);
        for z in 0..zone_count {
            zone_ids.push(format!("z{z}"));
            let char_len = min_len + rng.range(len_span) as usize;
            let mut name = String::new();
            for _ in 0..char_len {
                let ch = alphabet[rng.range(alphabet.len() as u64) as usize];
                name.push(ch);
            }
            zone_names.push(name);
        }

        // Camera name of 1..=256 bytes of Unicode letters.
        let target_bytes = (rng.range(256) + 1) as usize;
        let mut camera_name = String::with_capacity(target_bytes);
        while camera_name.len() < target_bytes {
            let rem = target_bytes - camera_name.len();
            let ch = LETTERS[rng.range(LETTERS.len() as u64) as usize];
            if ch.len_utf8() <= rem {
                camera_name.push(ch);
            } else {
                camera_name.push('a');
            }
        }
        assert!((1..=256).contains(&camera_name.len()));

        let phase = if rng.range(2) == 0 {
            NoticePhase::Start
        } else {
            NoticePhase::End
        };
        let start_us = (rng.range(1_000_000_000) as i64) * 1_000;
        let activity_start_us = start_us + (rng.range(10_000_000) as i64);
        let end_us = if rng.range(2) == 0 {
            Some(activity_start_us + (rng.range(60_000_000) as i64))
        } else {
            None
        };

        let notice = IncidentNotice {
            phase,
            incident: Uuid::from_u128(u128::from(i + 1)),
            kind: kind.to_string(),
            camera_id: format!("cam-{}", i % 16),
            camera_name,
            classes,
            class_names,
            zone_ids,
            zone_names,
            entered: vec![],
            reached_us: None,
            start_us,
            activity_start_us,
            end_us,
            snapshot: None,
            with_person: None,
        };

        let notif = notification(&notice, &base);
        assert_eq!(
            validate_notification(&notif),
            Ok(()),
            "case {i} failed validation: {notif:?}"
        );

        // Verify the body never ends mid-name and drops the fewest whole names needed.
        if notice.zone_names.is_empty() {
            assert!(notif.body.is_empty(), "case {i}: expected empty body");
        } else {
            let full = format!("Zones: {}", notice.zone_names.join(", "));
            if full.chars().count() <= MAX_BODY_CHARS {
                assert_eq!(notif.body, full, "case {i}: full zone list should fit");
            } else {
                cut_count += 1;
                if notice
                    .zone_names
                    .iter()
                    .any(|name| name.len() > name.chars().count())
                {
                    multibyte_cut_count += 1;
                }
                let mut matched = false;
                for k in (1..notice.zone_names.len()).rev() {
                    let dropped = notice.zone_names.len() - k;
                    let candidate = format!(
                        "Zones: {} and {dropped} more",
                        notice.zone_names[..k].join(", ")
                    );
                    if candidate.chars().count() <= MAX_BODY_CHARS {
                        assert_eq!(
                            notif.body, candidate,
                            "case {i}: body did not use fewest whole-name drops"
                        );
                        matched = true;
                        break;
                    }
                }
                assert!(matched, "case {i}: expected at least one zone to fit");
            }
        }
    }

    assert!(
        cut_count >= 1_000,
        "expected at least 1,000 cut bodies, got {cut_count}"
    );
    assert!(
        multibyte_cut_count >= 300,
        "expected at least 300 multi-byte cut bodies, got {multibyte_cut_count}"
    );
}
