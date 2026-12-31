use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, path::Path};
use sw_api::*;

const DOC: &str = include_str!("../../../docs/api.md");

fn file(name: &str) -> String {
    fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures")
            .join(name),
    )
    .unwrap()
}

fn fixture<T: DeserializeOwned>(name: &str) -> T {
    serde_json::from_str(&file(&format!("{name}.json"))).unwrap()
}

fn roundtrip<T: DeserializeOwned + Serialize>(name: &str) {
    let original: Value = fixture(name);
    let typed: T = serde_json::from_value(original.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), original, "{name}");
}

// Directions and binary summaries are transcript annotations, not protocol fields.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Exchange {
    Client(MediaCommand),
    Server(MediaReply),
    Timing {
        lane: u16,
        epoch: u32,
    },
    Picture {
        lane: u16,
        epoch: u32,
        pts_us: TimeUs,
        sequence: Uint,
        configured_reset: bool,
    },
}

#[test]
fn every_worked_control_example_is_typed_and_linked() {
    let mut checked = BTreeSet::new();
    macro_rules! example {
        ($name:literal, $ty:ty) => {{
            roundtrip::<$ty>($name);
            checked.insert(concat!($name, ".json").to_string());
        }};
    }
    example!("info", Info);
    example!("status", Status);
    example!("server-settings", ServerSettings);
    example!("recorder", RecorderCommand);
    example!("conflict", ApiError);
    example!("refusal", ApiError);
    example!("camera-put", PutCamera);
    example!("session", Session);
    example!("invitation", Invitation);
    example!("seek-limit", MediaReply);
    example!("disabled-camera", Item<Catalog>);
    example!("removal-count", RemovalCount);
    example!("removal", Entry);
    example!("health", Item<Health>);
    example!("footage", Entry);
    example!("effective", EffectivePolicy);
    example!("template", Item<Template>);
    example!("credential-put", PutCredential);
    example!("storage", Item<Storage>);
    example!("discovery", Item<Discovery>);
    example!("discovery-add", AddCandidates);
    example!("discovery-added", Vec<AddedCamera>);
    example!("discovery-add-approved", AddCandidates);
    example!("copy", CopySettings);
    example!("video-plan", Item<VideoPlan>);
    example!("video-plan-applied", Item<VideoPlan>);
    example!("coverage", Page<Range>);
    example!("coverage-summary", CoverageSummary);
    example!("range-query", RangeQuery);
    example!("user", Item<User>);
    example!("redeem", Redeem);
    example!("issued", IssuedToken);
    example!("opened-session", Item<PrincipalToken>);
    example!("browser-ticket", BrowserTicket);
    example!("key", IssueKey);
    example!("snapshot", Snapshot);
    example!("resume", Resume);
    example!("event", Event);
    example!("reset", Event);
    example!("incident", Event);
    example!("zone", Item<Zone>);
    example!("mask", Item<Mask>);
    example!("analysis", Item<AnalysisSettings>);
    example!("camera-analysis", Item<CameraAnalysis>);
    example!("effective-analysis", EffectiveAnalysis);
    example!("track", TrackDetail);
    example!("camera-tracks", CameraTracks);
    example!("camera-tracks-still", CameraTracks);
    example!("incidents-page", IncidentPage);
    example!("incidents-search", IncidentSearchPage);
    example!("incidents-area", IncidentPage);
    example!("movement", MovementPage);
    example!("activity", Activity);
    example!("activity-days", ActivityDays);
    example!("subscription", Subscriptions);
    example!("accepted", MediaReply);
    example!("clock-probe", MediaCommand);
    example!("clock-reply", MediaReply);
    example!("playback", Vec<MediaCommand>);
    example!("backward-step", Vec<Exchange>);
    example!("deep-resume", Vec<Exchange>);
    example!("play-gap", Vec<Exchange>);
    example!("lane-reuse", Vec<Exchange>);
    example!("recorded", Subscriptions);
    example!("recorded-follow", Subscriptions);
    example!("notification-rule", Item<NotificationRule>);
    example!("notification-channel", Item<NotificationChannel>);
    example!("notification-channel-put", PutNotificationChannel);
    example!("notification-deliveries", NotificationDeliveries);
    example!("channel-test-result", ChannelTestResult);
    example!("import-preview", ImportPreview);
    example!("retention-change", RetentionChange);
    example!("retention-preview", RetentionPreview);
    let backup: Backup = toml::from_str(&file("configuration.toml")).unwrap();
    let imported: PutBackup = toml::from_str(&file("configuration.toml")).unwrap();
    assert_eq!(imported.cameras.len(), 1);
    let saved = toml::to_string(&backup).unwrap();
    let reopened: Backup = toml::from_str(&saved).unwrap();
    assert_eq!(
        serde_json::to_value(reopened).unwrap(),
        serde_json::to_value(backup).unwrap()
    );
    checked.insert("configuration.toml".to_string());
    let directory: BTreeSet<_> =
        fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures"))
            .unwrap()
            .map(|f| f.unwrap().file_name().to_str().unwrap().to_string())
            .collect();
    assert_eq!(directory, checked);
    let links: BTreeSet<_> = DOC
        .split("../crates/sw-api/fixtures/")
        .skip(1)
        .map(|s| s.split_once(')').unwrap().0.to_string())
        .collect();
    assert_eq!(links, checked);
}

#[test]
fn replay_is_transactional_with_filtered_commits_and_history_changes() {
    let resume: Resume = fixture("resume");
    let event: Event = fixture("event");
    assert_eq!(resume.classify(&event), Replay::Apply);
    let mut raw: Value = fixture("event");
    for (field, value, result) in [
        ("previous", json!(40), Replay::Resnapshot),
        ("previous", json!(42), Replay::Resnapshot),
        ("previous", json!(44), Replay::Resnapshot),
        (
            "generation",
            json!("00000000-0000-4000-8000-000000000099"),
            Replay::Resnapshot,
        ),
    ] {
        let mut changed = raw.clone();
        changed[field] = value;
        assert_eq!(
            resume.classify(&serde_json::from_value(changed).unwrap()),
            result
        );
    }
    raw["previous"] = json!(39);
    raw["revision"] = json!(41);
    assert_eq!(
        resume.classify(&serde_json::from_value(raw).unwrap()),
        Replay::Duplicate
    );
    assert_eq!(resume.classify(&fixture("reset")), Replay::Resnapshot);
}

#[test]
fn future_kinds_and_malformed_known_kinds_are_distinct() {
    let mut raw: Value = fixture("event");
    let ent = &mut raw["changes"][0]["entry"]["resource"];
    ent["kind"] = json!("future");
    ent["data"] = json!({"unknown":[{"nested":true}]});
    let event: Event = serde_json::from_value(raw.clone()).unwrap();
    let Event::Transaction { changes, .. } = event else {
        panic!()
    };
    assert!(matches!(
        &changes[0],
        Change::Upsert {
            entry: Entry {
                resource: Resource::Unknown,
                ..
            }
        }
    ));
    raw["changes"][0]["entry"]["resource"]["kind"] = json!("health");
    assert!(serde_json::from_value::<Event>(raw).is_err());
}

#[test]
fn portable_integers_ids_and_write_only_secrets() {
    for n in [-MAX_EXACT, 0, MAX_EXACT] {
        assert_eq!(
            i64::from(serde_json::from_value::<TimeUs>(json!(n)).unwrap()),
            n
        );
    }
    for n in [-MAX_EXACT - 1, MAX_EXACT + 1] {
        assert!(serde_json::from_value::<TimeUs>(json!(n)).is_err());
    }
    for n in [json!(-1), json!(1.5), json!(MAX_EXACT + 1)] {
        assert!(serde_json::from_value::<Uint>(n).is_err());
    }
    for bad in [
        "",
        "00000000-0000-0000-0000-00000000000A",
        "00000000000000000000000000000000",
    ] {
        assert!(Id::try_from(bad.to_owned()).is_err());
    }
    let secret: PutCredential = fixture("credential-put");
    assert!(!format!("{secret:?}").contains("fixture-only"));
    let public = Credential {
        name: secret.name,
        username: secret.username,
    };
    assert!(
        serde_json::to_value(public)
            .unwrap()
            .get("password")
            .is_none()
    );
    let token: IssuedToken = fixture("issued");
    assert!(!format!("{token:?}").contains("fixture-token"));
}

#[test]
fn subscription_bounds_and_recorded_range() {
    let mut s: Subscriptions = fixture("recorded");
    assert_eq!(s.validate(), Ok(()));
    s.lanes[0].lane = 0;
    assert_eq!(s.validate(), Err(SubscriptionError::Lane));
    s.lanes[0].lane = 1;
    s.lanes.push(s.lanes[0].clone());
    assert_eq!(s.validate(), Err(SubscriptionError::Lane));
    s.lanes.resize(33, s.lanes[0].clone());
    assert_eq!(s.validate(), Err(SubscriptionError::TooManyLanes));
    s.lanes.truncate(1);
    let Source::Recorded { range, .. } = &mut s.lanes[0].source else {
        panic!()
    };
    range.end_us = range.start_us;
    assert_eq!(s.validate(), Err(SubscriptionError::Range));
}

#[cfg(feature = "schema")]
#[test]
fn committed_openapi_and_typescript_are_current() {
    #[path = "../examples/generate/routes.rs"]
    mod routes;
    #[path = "../examples/generate/typescript.rs"]
    mod typescript;
    let actual = routes::document();
    let expected: Value = serde_json::from_str(include_str!("../generated/openapi.json")).unwrap();
    assert_eq!(actual, expected, "regenerate the HTTP contract");
    assert_eq!(
        typescript::declarations(&actual["components"]["schemas"]).unwrap(),
        include_str!("../generated/api.ts")
    );
}

/// A camera PUT may give `state` without `enabled`; the legacy DELETE of a camera documents only
/// its refusal; the export documents its `409 camera_disabled`.
#[test]
fn the_camera_contract_documents_what_the_server_answers() {
    let doc: Value = serde_json::from_str(include_str!("../generated/openapi.json")).unwrap();
    let put = &doc["components"]["schemas"]["PutCamera"];
    let required: Vec<&str> = put["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(!required.contains(&"enabled"), "{required:?}");
    assert!(put["properties"]["enabled"].is_object());
    assert!(put["properties"]["state"].is_object());
    // A request needs `state` or `enabled`, and `state` is never null.
    assert_eq!(
        put["anyOf"],
        serde_json::json!([{"required":["state"]},{"required":["enabled"]}])
    );
    assert_eq!(
        put["properties"]["state"]["$ref"], "#/components/schemas/CameraState",
        "{}",
        put["properties"]["state"]
    );
    assert!(put["properties"]["state"].get("anyOf").is_none());
    let ts = include_str!("../generated/api.ts");
    let start = ts.find("export type PutCamera = ").unwrap();
    let declaration = &ts[start..start + ts[start..].find(";\n\n").unwrap()];
    assert!(
        declaration.contains("  state: CameraState;"),
        "{declaration}"
    );
    assert!(declaration.contains("  enabled: boolean;"), "{declaration}");
    assert!(declaration.contains("} | {"), "{declaration}");
    assert!(!declaration.contains("CameraState | null"), "{declaration}");
    // The removal's If-Match may be left out only by a retry that replays a stored receipt.
    let if_match = doc["paths"]["/cameras/{id}/remove"]["post"]["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "If-Match")
        .unwrap();
    assert_eq!(if_match["required"], false, "{if_match}");
    assert!(
        if_match["description"]
            .as_str()
            .unwrap()
            .contains("replays the stored receipt"),
        "{if_match}"
    );

    let delete = doc["paths"]["/cameras/{id}"]["delete"]["responses"]
        .as_object()
        .unwrap();
    assert!(
        delete.keys().all(|status| !status.starts_with('2')),
        "{delete:?}"
    );
    assert!(
        delete["409"]["description"]
            .as_str()
            .unwrap()
            .starts_with("use_remove_action")
    );

    let export = &doc["paths"]["/cameras/{id}/export"]["get"]["responses"]["409"];
    assert!(
        export["description"]
            .as_str()
            .unwrap()
            .starts_with("camera_disabled"),
        "{export}"
    );
}

#[test]
fn an_rtsp_port_approval_is_optional_in_and_out() {
    // A client that knows nothing of approvals sends and reads exactly what it did before.
    let legacy: Value = fixture("discovery-add");
    let typed: AddCandidates = serde_json::from_value(legacy.clone()).unwrap();
    assert!(typed.rtsp_ports.is_empty());
    assert_eq!(serde_json::to_value(&typed).unwrap(), legacy);
    let ok = AddedCamera {
        candidate_id: Id::try_from("00000000-0000-4000-8000-000000000009".to_string()).unwrap(),
        camera_id: Some(Id::try_from("00000000-0000-4000-8000-000000000001".to_string()).unwrap()),
        camera_name: None,
        error: None,
        rtsp_port: None,
    };
    let out = serde_json::to_value(&ok).unwrap();
    assert!(out.get("rtsp_port").is_none(), "{out}");
    // The port to approve is data a client reads without parsing the message, and the approval names it back.
    let failed: Vec<AddedCamera> = fixture("discovery-added");
    let approved: AddCandidates = fixture("discovery-add-approved");
    assert_eq!(
        failed[0].error.as_ref().unwrap().code,
        "unsupported_feature"
    );
    assert_eq!(
        approved.rtsp_ports,
        vec![RtspApproval {
            candidate_id: failed[0].candidate_id.clone(),
            port: failed[0].rtsp_port.unwrap(),
        }]
    );
    // Approvals are a closed input like the rest of the request.
    let mut extra: Value = fixture("discovery-add-approved");
    extra["rtsp_ports"][0]["host"] = json!("192.0.2.1");
    assert!(serde_json::from_value::<AddCandidates>(extra).is_err());
    let mut too_large: Value = fixture("discovery-add-approved");
    too_large["rtsp_ports"][0]["port"] = json!(65536);
    assert!(serde_json::from_value::<AddCandidates>(too_large).is_err());
    // A login entered for the candidate is part of the closed input too, and printing the request shows none of it.
    let mut entered: Value = fixture("discovery-add-approved");
    entered["login"] = json!({"username": "synthetic-user", "password": "synthetic-pass"});
    let typed: AddCandidates = serde_json::from_value(entered.clone()).unwrap();
    let printed = format!("{typed:?}");
    assert!(
        !printed.contains("synthetic-user") && !printed.contains("synthetic-pass"),
        "{printed}"
    );
    entered["login"]["realm"] = json!("x");
    assert!(serde_json::from_value::<AddCandidates>(entered).is_err());
}

#[test]
fn reordered_video_requires_opt_in_and_leaves_legacy_requests_readable() {
    let mut request: Value = fixture("subscription");
    let legacy: Subscriptions = serde_json::from_value(request.clone()).unwrap();
    assert!(!legacy.lanes[0].allow_reorder);
    assert_eq!(serde_json::to_value(legacy).unwrap(), request);
    request["lanes"][0]["allow_reorder"] = json!(true);
    let opted_in: Subscriptions = serde_json::from_value(request.clone()).unwrap();
    assert!(opted_in.lanes[0].allow_reorder);
    assert_eq!(serde_json::to_value(opted_in).unwrap(), request);
}

#[test]
fn media_commands_and_lane_isolation() {
    let commands: Vec<MediaCommand> = fixture("playback");
    for cmd in commands {
        let MediaCommand::Playback { action, .. } = cmd else {
            panic!()
        };
        action.validate().unwrap();
    }
    let mut live: Subscriptions = fixture("subscription");
    let archive: Subscriptions = fixture("recorded");
    live.lanes.extend(archive.lanes);
    assert_eq!(live.validate(), Err(SubscriptionError::Mixed));
    let mut raw: Value = fixture("playback");
    raw[0]["action"]["rate_quarters"] = json!(65);
    let MediaCommand::Playback { action, .. } = serde_json::from_value(raw[0].clone()).unwrap()
    else {
        panic!()
    };
    assert!(action.validate().is_err());
}

#[test]
fn future_read_fields_survive_known_resources_and_writes_are_closed() {
    let mut camera: Value = fixture("camera-put");
    camera["future"] = json!(true);
    camera["endpoints"]["third"] = json!("extra");
    camera["management"]["extension"] = json!(true);
    camera["settings"]["main"] =
        json!([{"key":"analysis_classes","value":["vehicle"],"unit":"array"}]);
    let read: Camera = serde_json::from_value(camera).unwrap();
    assert_eq!(read.settings.main[0].key, "analysis_classes");
    let mut issued: Value = fixture("issued");
    issued["item"]["value"]["grants"] =
        json!([{"camera_id":read.credential_id,"live":true,"playback":false,"ptz":true}]);
    assert!(serde_json::from_value::<IssuedToken>(issued).is_ok());
    for path in [
        "/endpoints",
        "/management",
        "/settings",
        "/settings/main/0",
        "",
    ] {
        let mut raw: Value = fixture("camera-put");
        raw.pointer_mut(path).unwrap()["typo"] = json!(1);
        assert!(serde_json::from_value::<PutCamera>(raw).is_err(), "{path}");
    }
    assert!(serde_json::from_value::<Source>(json!({"kind":"live","range":{}})).is_err());
    let mut key: Value = fixture("key");
    key["grants"][0]["future"] = json!(true);
    assert!(serde_json::from_value::<IssueKey>(key).is_err());
}

#[test]
fn archive_work_and_credit_have_independent_limits() {
    let limits = fixture::<Info>("info").limits;
    assert_eq!(limits.grant_credit(8, 48), Some(56));
    assert_eq!(limits.grant_credit(56, 8), Some(64));
    assert_eq!(limits.grant_credit(56, 9), None);
    assert_eq!(limits.grant_credit(u16::MAX, 1), None);
    let cost = DecodeCost {
        pictures: 128,
        span_us: 8_000_000,
        bytes: 32 * 1024 * 1024,
    };
    assert!(cost.permits_exact());
    assert!(
        !DecodeCost {
            pictures: 129,
            ..cost
        }
        .permits_exact()
    );
    assert!(
        !DecodeCost {
            span_us: 479_000_000,
            ..cost
        }
        .permits_exact()
    );
    assert!(
        !DecodeCost {
            bytes: cost.bytes + 1,
            ..cost
        }
        .permits_exact()
    );
}

#[test]
fn version_and_future_resource_schemas_match_the_transport() {
    for v in [0, MAX_EXACT + 1] {
        assert!(serde_json::from_value::<Version>(json!(v)).is_err());
    }
    assert!(serde_json::from_value::<Version>(json!(1)).is_ok());
    let schema: Value = serde_json::from_str(include_str!("../generated/openapi.json")).unwrap();
    let variants = schema["components"]["schemas"]["Resource"]["oneOf"]
        .as_array()
        .unwrap();
    let (fallback, known) = variants.split_last().unwrap();
    let excluded = fallback["properties"]["kind"]["not"]["enum"]
        .as_array()
        .unwrap();
    assert_eq!(fallback["properties"]["kind"]["type"], "string");
    assert_eq!(fallback["properties"]["data"], true);
    assert!(
        known
            .iter()
            .all(|v| excluded.contains(&v["properties"]["kind"]["enum"][0]))
    );
    assert!(!excluded.contains(&json!("future")));
    let query = &schema["paths"]["/catalog"]["get"]["parameters"];
    let limit = query
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "limit")
        .unwrap();
    assert_eq!(limit["schema"]["type"], "integer");
    assert_eq!(limit["schema"]["default"], 50);
    for path in ["/devices/{id}", "/keys/{id}"] {
        assert!(
            !schema["paths"][path]["delete"]["parameters"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["name"] == "If-Match")
        );
    }
}

#[test]
fn reconnect_purpose_is_fixed_even_for_empty_sets() {
    let mut live: Subscriptions = fixture("subscription");
    let archive: Subscriptions = fixture("recorded");
    let connection = MediaConnection {
        instance: live.lanes[0].camera_id.clone(),
        purpose: MediaPurpose::Live,
        connection: None,
    };
    assert!(connection.validate_set(&live).is_ok());
    assert_eq!(
        connection.validate_set(&archive),
        Err(SubscriptionError::Mixed)
    );
    live.lanes.clear();
    assert!(connection.validate_set(&live).is_ok());
    let connection = MediaConnection {
        purpose: MediaPurpose::Archive,
        ..connection
    };
    assert!(connection.validate_set(&live).is_ok());
    assert!(connection.validate_set(&archive).is_ok());
}

#[test]
fn playback_window_and_exact_start_boundaries() {
    let mut limits = fixture::<Info>("info").limits;
    for max in [31, 32, 256, 257] {
        limits.playback_credit_max = max;
        assert_eq!(
            limits.grant_credit(0, max).is_some(),
            matches!(max, 32 | 256)
        );
    }
    assert_eq!(
        u64::from(limits.playback_max_duration_us),
        sw_api::PLAYBACK_MAX_DURATION_US
    );
    let week = 7 * 86_400_000_000_i64;
    for (start, end, allowed) in [
        (0, week, true),
        (0, week + 1, false),
        (5, 5, false),
        (9, 1, false),
    ] {
        let range: PutRange =
            serde_json::from_value(json!({"start_us": start, "end_us": end})).unwrap();
        assert_eq!(limits.allows_binding(&range), allowed, "{start}..{end}");
    }
    for (speed, exact, sequence, valid) in [
        (16, true, Some(401), true),
        (17, true, None, false),
        (64, false, None, true),
        (4, false, Some(401), false),
    ] {
        let play: Playback = serde_json::from_value(json!({"op":"play","at_us":20050000,"rate_quarters":speed,"exact_start":exact,"sequence":sequence})).unwrap();
        assert_eq!(play.validate().is_ok(), valid);
    }
}

#[test]
fn transcripts_resolve_position_and_lane_races() {
    let step: Vec<Exchange> = fixture("backward-step");
    let [
        Exchange::Client(MediaCommand::Playback {
            action:
                Playback::Step {
                    from_us,
                    direction: Direction::Backward,
                    ..
                },
            ..
        }),
        Exchange::Server(MediaReply::Positioned {
            target_us,
            precision: PositionPrecision::DecodeLimit,
            preroll_pictures,
            ..
        }),
        ..,
        Exchange::Server(MediaReply::Rejected { error, .. }),
    ] = &step[..]
    else {
        panic!("backward step flow")
    };
    assert!(target_us < from_us);
    assert_eq!(u64::from(*preroll_pictures), 0);
    assert_eq!(error.code, "range_end");

    let resume: Vec<Exchange> = fixture("deep-resume");
    let [
        Exchange::Picture { epoch: before, .. },
        Exchange::Client(MediaCommand::Playback {
            action: Playback::Credit { for_request, .. },
            ..
        }),
        _,
        Exchange::Picture {
            epoch: after,
            pts_us,
            sequence,
            ..
        },
        Exchange::Client(MediaCommand::Playback {
            action: Playback::Pause,
            ..
        }),
        _,
        Exchange::Client(MediaCommand::Playback {
            action:
                Playback::Play {
                    exact_start: true,
                    sequence: Some(saved),
                    ..
                },
            ..
        }),
        Exchange::Server(MediaReply::Positioned {
            target_us,
            preroll_pictures,
            ..
        }),
        ..,
    ] = &resume[..]
    else {
        panic!("deep resume flow")
    };
    assert_eq!(u64::from(*for_request), 3);
    assert_eq!(before, after);
    assert_eq!(pts_us, target_us);
    assert_eq!(sequence, saved);
    assert_eq!(
        i64::from(*target_us) / 50_000,
        u64::from(*preroll_pictures) as i64
    );

    let gap: Vec<Exchange> = fixture("play-gap");
    let [
        Exchange::Picture {
            epoch: old,
            pts_us: last,
            ..
        },
        Exchange::Server(MediaReply::Gap {
            start_us, end_us, ..
        }),
        Exchange::Timing { epoch: timing, .. },
        Exchange::Picture {
            epoch: new,
            pts_us: first,
            configured_reset: true,
            ..
        },
        ..,
    ] = &gap[..]
    else {
        panic!("gap traversal")
    };
    assert!(last < start_us && start_us < end_us);
    assert_eq!(end_us, first);
    assert_ne!(old, new);
    assert_eq!(new, timing);

    let reuse: Vec<Exchange> = fixture("lane-reuse");
    let [
        Exchange::Client(MediaCommand::Subscribe(racing)),
        Exchange::Server(MediaReply::Closed { lane, .. }),
        Exchange::Server(MediaReply::Accepted { request: raced }),
        Exchange::Client(MediaCommand::Subscribe(omit)),
        Exchange::Server(MediaReply::Accepted { request: omitted }),
        Exchange::Client(MediaCommand::Subscribe(rebind)),
        Exchange::Server(MediaReply::Accepted { request: rebound }),
    ] = &reuse[..]
    else {
        panic!("close race")
    };
    assert_eq!(
        (racing.request, omit.request, rebind.request),
        (*raced, *omitted, *rebound)
    );
    assert!(!omit.lanes.iter().any(|l| l.lane == lane.get()));
    let old = racing.lanes.iter().find(|l| l.lane == lane.get()).unwrap();
    let new = rebind.lanes.iter().find(|l| l.lane == lane.get()).unwrap();
    assert_ne!(old.camera_id, new.camera_id);
}

#[test]
fn observed_codecs_and_terminal_reasons_accept_new_names() {
    let mut event: Value = fixture("snapshot");
    let health = event["items"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|item| item["resource"]["kind"] == "health")
        .unwrap();
    health["resource"]["data"]["streams"]["main"]["probe"]["codec"] = json!("av1");
    let snapshot: Snapshot = serde_json::from_value(event).unwrap();
    assert!(snapshot.items.iter().any(|item|
        matches!(&item.resource, Resource::Health { data } if data.streams.main.probe.codec.as_deref() == Some("av1"))));
    let close: MediaReply =
        serde_json::from_value(json!({"type":"closed","lane":1,"reason":"future_reason"})).unwrap();
    assert!(matches!(close, MediaReply::Closed {reason, ..} if reason=="future_reason"));
    let mut binding: Value = fixture("subscription");
    binding["lanes"][0]["codecs"] = json!(["av1"]);
    assert!(serde_json::from_value::<Subscriptions>(binding).is_err());
}

#[test]
fn codec_lists_and_analysis_run_require_valid_options() {
    let original: Value = fixture("recorded");
    for (field, value) in [
        ("tentative", json!(true)),
        ("still", json!(true)),
        ("codecs", json!([])),
        ("codecs", json!(["avc", "avc"])),
    ] {
        let mut raw = original.clone();
        raw["lanes"][0][field] = value;
        let set: Subscriptions = serde_json::from_value(raw).unwrap();
        assert_eq!(set.validate(), Err(SubscriptionError::Options));
    }
    // Still needs tracks, as tentative does.
    let mut raw = original.clone();
    raw["lanes"][0]["still"] = json!(true);
    raw["lanes"][0]["tracks"] = json!(true);
    let set: Subscriptions = serde_json::from_value(raw).unwrap();
    assert!(set.validate().is_ok());
    assert!(set.lanes[0].still);
    assert_eq!(capabilities::ANALYSIS_STILL, "analysis.still");
    assert_eq!(capabilities::TRACKS_STILL_SAMPLES, "tracks.still_samples");
    let mut raw = original;
    raw["lanes"][0]["source"]["analysis_run_id"] = raw["lanes"][0]["camera_id"].clone();
    let set: Subscriptions = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(set.validate(), Err(SubscriptionError::Options));
    raw["lanes"][0]["tracks"] = json!(true);
    assert!(
        serde_json::from_value::<Subscriptions>(raw)
            .unwrap()
            .validate()
            .is_ok()
    );
}

#[test]
fn successor_pin_set_validates_every_digest() {
    let mut info: Value = fixture("info");
    let pin = info["next_spki_sha256"][0].clone();
    let invitation: Invitation = fixture("invitation");
    assert_ne!(
        invitation.payload.spki_sha256,
        fixture::<Info>("info").next_spki_sha256[0]
    );
    for invalid in [
        json!(""),
        json!("B".repeat(43) + "="),
        json!("A".repeat(44)),
        json!("_".repeat(42) + "A="),
    ] {
        info["next_spki_sha256"] = json!([pin, invalid]);
        assert!(serde_json::from_value::<Info>(info.clone()).is_err());
    }
    for invalid in [
        vec![pin.clone(); 2],
        (0..5)
            .map(|n| json!(format!("{}{}A=", n, "A".repeat(41))))
            .collect(),
    ] {
        info["next_spki_sha256"] = json!(invalid);
        assert!(serde_json::from_value::<Info>(info.clone()).is_err());
    }
    info["next_spki_sha256"] = json!([]);
    assert!(
        serde_json::from_value::<Info>(info)
            .unwrap()
            .next_spki_sha256
            .is_empty()
    );
}

#[test]
fn disabled_catalog_and_observed_sub_profile_agree_with_registry() {
    let disabled = fixture::<Item<Catalog>>("disabled-camera").value;
    assert!(!disabled.retired && !disabled.enabled);
    assert_eq!(disabled.state, CameraState::Disabled);
    let health = fixture::<Item<Health>>("health").value;
    let sub = health.streams.sub;
    assert!(sub.probe.height.unwrap() < 480);
    assert!(sub.warnings.iter().any(|w| w == "sub_under_480"));
    assert!(sub.offered_sizes.iter().all(|s| s.height < 720));
    assert!(sub.warnings.iter().any(|w| w == "sub_under_720"));
    assert_eq!(
        u64::from(sub.probe.median_key_interval_us.unwrap()),
        4_000_000
    );
    assert!(!sub.warnings.iter().any(|w| w == "irregular_keys"));
    let expected = fixture::<Value>("health")["value"].clone();
    assert_eq!(fixture::<Value>("status")["cameras"][0]["value"], expected);
    assert_eq!(
        fixture::<Value>("snapshot")["items"][1]["resource"]["data"],
        expected
    );
}

#[test]
fn media_lanes_and_osd_schema_bounds() {
    let schemas = &serde_json::from_str::<Value>(include_str!("../generated/openapi.json"))
        .unwrap()["components"]["schemas"];
    for name in ["MediaCommand", "MediaReply"] {
        for branch in schemas[name]["oneOf"].as_array().unwrap() {
            if let Some(lane) = branch["properties"].get("lane") {
                assert_eq!(lane["minimum"].as_f64(), Some(1.0));
                assert_eq!(lane["maximum"].as_f64(), Some(65535.0));
            }
        }
    }
    for name in ["x", "y", "width", "height"] {
        let field = &schemas["OsdRect"]["properties"][name];
        assert_eq!(field["minimum"].as_f64(), Some(0.0));
        assert_eq!(field["maximum"].as_f64(), Some(1.0));
        if matches!(name, "width" | "height") {
            assert_eq!(field["exclusiveMinimum"], 0);
        }
    }
    let mut positioned: Value = fixture("seek-limit");
    positioned["lane"] = json!(0);
    assert!(serde_json::from_value::<MediaReply>(positioned).is_err());
}

#[test]
fn a_following_binding_round_trips_and_is_not_combined_with_an_analysis_run() {
    let set: Subscriptions = fixture("recorded-follow");
    assert!(set.validate().is_ok());
    assert!(matches!(
        set.lanes[0].source,
        Source::Recorded { follow: true, .. }
    ));
    // A binding that does not follow serializes exactly as before.
    let plain: Subscriptions = fixture("recorded");
    assert!(
        serde_json::to_value(&plain).unwrap()["lanes"][0]["source"]
            .get("follow")
            .is_none()
    );
    let mut raw: Value = fixture("recorded-follow");
    raw["lanes"][0]["source"]["analysis_run_id"] = raw["lanes"][0]["camera_id"].clone();
    raw["lanes"][0]["tracks"] = json!(true);
    let set: Subscriptions = serde_json::from_value(raw).unwrap();
    assert_eq!(set.validate(), Err(SubscriptionError::Options));
}

#[test]
fn analysis_fixtures_round_trip() {
    roundtrip::<Item<Zone>>("zone");
    roundtrip::<Item<Mask>>("mask");
    roundtrip::<Item<AnalysisSettings>>("analysis");
    roundtrip::<Item<CameraAnalysis>>("camera-analysis");
    roundtrip::<EffectiveAnalysis>("effective-analysis");
    roundtrip::<TrackDetail>("track");
    roundtrip::<CameraTracks>("camera-tracks");
    roundtrip::<CameraTracks>("camera-tracks-still");
    roundtrip::<Event>("incident");
    roundtrip::<IncidentPage>("incidents-page");
    roundtrip::<IncidentSearchPage>("incidents-search");
    roundtrip::<IncidentPage>("incidents-area");
    roundtrip::<MovementPage>("movement");
    roundtrip::<Activity>("activity");
    roundtrip::<ActivityDays>("activity-days");
    roundtrip::<Item<Health>>("health");
    roundtrip::<Info>("info");

    let days: ActivityDays = fixture("activity-days");
    assert_eq!(days.tz, "America/Boise");
    assert_eq!(days.days[0].date, "2026-11-01");
    assert_eq!(
        i64::from(days.days[0].end_us) - i64::from(days.days[0].start_us),
        25 * 3_600_000_000
    );
    assert_eq!(capabilities::ANALYSIS_V1, "analysis.v1");
    assert_eq!(sw_api::ANALYSIS_V1, "analysis.v1");
    assert_eq!(
        capabilities::INCIDENTS_LEFT_OBJECTS,
        "incidents.left_objects"
    );
    assert_eq!(sw_api::INCIDENTS_LEFT_OBJECTS, "incidents.left_objects");
    assert_eq!(capabilities::INCIDENTS_AREA, "incidents.area");

    // Closed write DTOs reject unknown fields; PutCameraAnalysis keeps arbitrary keys for validation.
    let mut bad_zone = fixture::<Value>("zone")["value"].clone();
    bad_zone["typo"] = json!(1);
    assert!(serde_json::from_value::<PutZone>(bad_zone).is_err());
    let mut bad_mask = fixture::<Value>("mask")["value"].clone();
    bad_mask["typo"] = json!(1);
    assert!(serde_json::from_value::<PutMask>(bad_mask).is_err());
    let mut mask_with_left = fixture::<Value>("mask")["value"].clone();
    mask_with_left["left_objects"] = json!(true);
    assert!(serde_json::from_value::<PutMask>(mask_with_left).is_err());
    let mut bad_analysis = fixture::<Value>("analysis")["value"].clone();
    assert!(serde_json::from_value::<PutAnalysisSettings>(bad_analysis.clone()).is_err()); // `models` is read-only
    bad_analysis.as_object_mut().unwrap().remove("models");
    assert!(serde_json::from_value::<PutAnalysisSettings>(bad_analysis).is_ok());
    let cam_override: PutCameraAnalysis =
        serde_json::from_value(json!({"schedule": "gate", "unknown_key": 1})).unwrap();
    assert_eq!(cam_override.0.len(), 2);

    // TrackDetail without samples omits the key.
    let mut no_samples: Value = fixture("track");
    no_samples.as_object_mut().unwrap().remove("samples");
    let detail: TrackDetail = serde_json::from_value(no_samples.clone()).unwrap();
    assert!(detail.samples.is_none());
    assert_eq!(serde_json::to_value(&detail).unwrap(), no_samples);
}

#[test]
fn track_sample_is_an_array() {
    let sample = TrackSample(TimeUs::try_from(1).unwrap(), 2, 3, 4, 5, 6);
    assert_eq!(serde_json::to_string(&sample).unwrap(), "[1,2,3,4,5,6]");
    let decoded: TrackSample = serde_json::from_str("[1,2,3,4,5,6]").unwrap();
    assert_eq!(i64::from(decoded.0), 1);
    assert_eq!(
        (decoded.1, decoded.2, decoded.3, decoded.4, decoded.5),
        (2, 3, 4, 5, 6)
    );
}

#[test]
fn camera_track_sample_may_carry_the_still_bit_as_a_seventh_element() {
    // The still bit, 1 or 0, only in an answer that asked for it (GET /cameras/{id}/tracks?still=true); a single
    // track's sample stays six elements.
    assert!(serde_json::from_str::<TrackSample>("[1,2,3,4,5,6,1]").is_err());
    for text in ["[1,2,3,4,5,6,1]", "[1,2,3,4,5,6,0]", "[1,2,3,4,5,6]"] {
        let decoded: CameraTrackSample = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_string(&decoded).unwrap(), text);
    }
    for bad in [
        "[1,2,3,4,5,6,2]",
        "[1,2,3,4,5,6,1,0]",
        "[1,2,3,4,5]",
        "[1,2,3,4,5,6,true]",
    ] {
        assert!(
            serde_json::from_str::<CameraTrackSample>(bad).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn generated_track_samples_are_six_for_one_track_and_may_be_seven_for_a_camera() {
    // GET /tracks/{id} keeps its six-element sample; only GET /cameras/{id}/tracks has the optional still bit.
    let schemas = &serde_json::from_str::<Value>(include_str!("../generated/openapi.json"))
        .unwrap()["components"]["schemas"];
    let refers = |name: &str, to: &str| {
        serde_json::to_string(&schemas[name])
            .unwrap()
            .contains(&format!("\"#/components/schemas/{to}\""))
    };
    let six = &schemas["TrackSample"];
    assert_eq!(
        six["prefixItems"].as_array().map(Vec::len),
        Some(6),
        "{six}"
    );
    assert_eq!((&six["minItems"], &six["maxItems"]), (&json!(6), &json!(6)));
    assert!(refers("TrackDetail", "TrackSample"));
    assert!(!refers("TrackDetail", "CameraTrackSample"));
    let seven = &schemas["CameraTrackSample"];
    assert_eq!(
        seven["prefixItems"].as_array().map(Vec::len),
        Some(7),
        "{seven}"
    );
    assert_eq!(seven["prefixItems"][6]["enum"], json!([0, 1]));
    assert_eq!(
        (&seven["minItems"], &seven["maxItems"]),
        (&json!(6), &json!(7))
    );
    assert!(refers("CameraTracks", "CameraTrack"));
    assert!(!refers("CameraTracks", "TrackDetail"));
    assert!(refers("CameraTrack", "CameraTrackSample"));
    assert!(!refers("CameraTrack", "TrackSample"));
}

#[test]
fn incident_and_track_accept_new_kinds_and_reasons() {
    let mut page: Value = fixture("incidents-page");
    page["items"][0]["kind"] = json!("doorbell");
    let decoded_page: IncidentPage = serde_json::from_value(page.clone()).unwrap();
    assert_eq!(decoded_page.items[0].incident.kind, "doorbell");
    assert_eq!(serde_json::to_value(&decoded_page).unwrap(), page);

    let mut track: Value = fixture("track");
    track["end_reason"] = json!("camera_lost");
    let decoded_track: TrackDetail = serde_json::from_value(track.clone()).unwrap();
    assert_eq!(
        decoded_track.track.end_reason.as_deref(),
        Some("camera_lost")
    );
    assert_eq!(serde_json::to_value(&decoded_track).unwrap(), track);
}

#[test]
fn classes_carry_parents() {
    let info: Info = fixture("info");
    let expected = [
        (0u16, "unknown", None),
        (1, "person", None),
        (2, "vehicle", None),
        (3, "animal", None),
        (101, "cyclist", Some(1)),
        (102, "motorcyclist", Some(1)),
        (201, "car", Some(2)),
        (202, "bicycle", Some(2)),
        (203, "motorcycle", Some(2)),
        (204, "bus", Some(2)),
        (205, "truck", Some(2)),
        (301, "bird", Some(3)),
        (302, "cat", Some(3)),
        (303, "dog", Some(3)),
        (304, "bear", Some(3)),
        (305, "deer", Some(3)),
        (306, "mountain lion", Some(3)),
        (307, "bobcat", Some(3)),
        (308, "coyote", Some(3)),
    ];
    let actual: Vec<(u16, &str, Option<u16>)> = info
        .classes
        .iter()
        .map(|c| (c.code, c.name.as_str(), c.parent))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn class_code_range() {
    for valid in [0, 99, 101, 199, 308, 9999] {
        assert!(valid_class_code(valid), "expected valid: {valid}");
    }
    for invalid in [100, 200, 300, 10001, 65535] {
        assert!(!valid_class_code(invalid), "expected invalid: {invalid}");
    }
}

#[test]
fn health_without_analysis_still_reads() {
    let mut raw: Value = fixture::<Value>("health")["value"].clone();
    assert!(raw.as_object_mut().unwrap().remove("analysis").is_some());
    let health: Health = serde_json::from_value(raw).unwrap();
    assert!(health.analysis.is_none());
}

#[test]
fn backup_reads_analysis_sections() {
    let text = file("configuration.toml");
    let backup: Backup = toml::from_str(&text).unwrap();
    let imported: PutBackup = toml::from_str(&text).unwrap();
    assert_eq!(backup.zones.len(), 1);
    assert_eq!(backup.masks.len(), 1);
    assert!(backup.analysis.is_some());
    assert_eq!(backup.camera_analysis.len(), 1);
    assert_eq!(imported.zones.len(), 1);
    assert_eq!(imported.masks.len(), 1);
    assert!(imported.analysis.is_some());
    assert_eq!(imported.camera_analysis.len(), 1);

    let legacy_toml = text.split("\n[zones.").next().unwrap();
    let legacy_backup: Backup = toml::from_str(legacy_toml).unwrap();
    let legacy_import: PutBackup = toml::from_str(legacy_toml).unwrap();
    assert!(legacy_backup.zones.is_empty());
    assert!(legacy_backup.masks.is_empty());
    assert!(legacy_backup.analysis.is_none());
    assert!(legacy_backup.camera_analysis.is_empty());
    assert!(legacy_import.zones.is_empty());
    assert!(legacy_import.masks.is_empty());
    assert!(legacy_import.analysis.is_none());
    assert!(legacy_import.camera_analysis.is_empty());

    let exported = toml::to_string_pretty(&legacy_import).unwrap();
    let table: toml::Value = toml::from_str(&exported).unwrap();
    for key in ["zones", "masks", "analysis", "camera_analysis"] {
        assert!(table.get(key).is_none(), "unexpected {key} in:\n{exported}");
    }
}

/// The Analysis v1 schemas are emitted in `components.schemas` and `api.ts`. Every planned route
/// group (configuration, reads, images) is now served and listed in `paths`.
#[test]
fn analysis_schemas_are_emitted() {
    let doc: Value = serde_json::from_str(include_str!("../generated/openapi.json")).unwrap();
    let schemas = doc["components"]["schemas"].as_object().unwrap();
    for name in [
        "Zone",
        "Mask",
        "AnalysisSettings",
        "CameraAnalysis",
        "EffectiveAnalysis",
        "Track",
        "TrackDetail",
        "TrackSample",
        "CameraTracks",
        "Incident",
        "IncidentItem",
        "IncidentPage",
        "IncidentSearchPage",
        "Activity",
        "CameraActivity",
        "ActivityBucket",
        "ActivityDays",
        "ActivityDay",
        "Pictures",
        "PutZone",
        "PutMask",
        "PutAnalysisSettings",
        "PutCameraAnalysis",
        "AnalysisHealth",
        "SnapshotRef",
        "SubjectCrop",
        "Region",
        "SnapshotCrop",
    ] {
        assert!(schemas.contains_key(name), "missing schema {name}");
    }
}

#[test]
fn put_zone_rejects_unknown_point_field() {
    let mut zone = fixture::<Value>("zone")["value"].clone();
    zone["polygon"][0]["z"] = json!(0.5);
    assert!(serde_json::from_value::<PutZone>(zone).is_err());
}

/// An incident's snapshot names its subject crop and region; a snapshot without one (older servers omit the key)
/// reads as none; GET /snapshots/{id} takes crop=subject.
#[test]
fn snapshot_subject_crop_is_in_the_contract() {
    let page: IncidentPage = fixture("incidents-page");
    let subject = page.items[0]
        .incident
        .snapshot
        .as_ref()
        .and_then(|s| s.subject.as_ref())
        .unwrap();
    assert_eq!(
        subject.region,
        Region {
            x: 0.3,
            y: 0.3,
            width: 0.4,
            height: 0.4
        }
    );
    assert_eq!(subject.widths.len(), 1);

    let mut old: Value = fixture("incidents-page");
    old["items"][0]["snapshot"]
        .as_object_mut()
        .unwrap()
        .remove("subject");
    let decoded: IncidentPage = serde_json::from_value(old).unwrap();
    let snapshot = decoded.items[0].incident.snapshot.as_ref().unwrap();
    assert!(snapshot.subject.is_none());
    // A server without a crop says so with null.
    assert_eq!(
        serde_json::to_value(snapshot).unwrap()["subject"],
        Value::Null
    );

    let q: SnapshotImageQuery =
        serde_json::from_value(json!({"crop": "subject", "width": 96})).unwrap();
    assert_eq!(q.crop, Some(SnapshotCrop::Subject));
    assert!(serde_json::from_value::<SnapshotImageQuery>(json!({"crop": "face"})).is_err());

    let doc: Value = serde_json::from_str(include_str!("../generated/openapi.json")).unwrap();
    let params = doc["paths"]["/snapshots/{id}"]["get"]["parameters"]
        .as_array()
        .unwrap();
    let crop = params.iter().find(|p| p["name"] == "crop").unwrap();
    assert_eq!(crop["in"], "query");
    assert_eq!(crop["required"], false);
    assert_eq!(crop["schema"]["$ref"], "#/components/schemas/SnapshotCrop");
    assert_eq!(
        doc["components"]["schemas"]["SnapshotCrop"]["oneOf"][0]["enum"],
        json!(["subject"])
    );
}

/// An incident says whether a detector looked at its pictures; a motion incident published while the detector
/// was not running says false; an incident from an older server (no key) or an older row (null) reads as unknown.
#[test]
fn detector_ran_is_in_the_contract() {
    let page: IncidentPage = fixture("incidents-page");
    assert_eq!(page.items[0].incident.detector_ran, Some(true));

    let mut down: Value = fixture("incidents-page");
    down["items"][0]["kind"] = json!("motion");
    down["items"][0]["track_ids"] = json!([]);
    down["items"][0]["classes"] = json!([]);
    down["items"][0]["motion_peak"] = json!(0.4);
    down["items"][0]["detector_ran"] = json!(false);
    let decoded: IncidentPage = serde_json::from_value(down).unwrap();
    assert_eq!(decoded.items[0].incident.detector_ran, Some(false));

    let mut old: Value = fixture("incidents-page");
    old["items"][0]
        .as_object_mut()
        .unwrap()
        .remove("detector_ran");
    let decoded: IncidentPage = serde_json::from_value(old).unwrap();
    assert_eq!(decoded.items[0].incident.detector_ran, None);
    // Unknown is said with null.
    assert_eq!(
        serde_json::to_value(&decoded.items[0]).unwrap()["detector_ran"],
        Value::Null
    );

    let doc: Value = serde_json::from_str(include_str!("../generated/openapi.json")).unwrap();
    let field = &doc["components"]["schemas"]["Incident"]["properties"]["detector_ran"];
    assert!(
        field.is_object(),
        "Incident.detector_ran missing from the schema"
    );
    let required = doc["components"]["schemas"]["Incident"]["required"]
        .as_array()
        .unwrap();
    assert!(
        !required.iter().any(|r| r == "detector_ran"),
        "additive: a client must not require it"
    );
}

#[test]
fn notification_routes_and_schemas_are_emitted() {
    let doc: Value = serde_json::from_str(include_str!("../generated/openapi.json")).unwrap();
    let paths = doc["paths"].as_object().unwrap();
    for (path, methods) in [
        ("/notification-rules", &["get"][..]),
        ("/notification-rules/{id}", &["get", "put", "delete"][..]),
        ("/notification-channels", &["get"][..]),
        ("/notification-channels/{id}", &["get", "put", "delete"][..]),
        ("/notification-channels/{id}/test", &["post"][..]),
        ("/notification-deliveries", &["get"][..]),
    ] {
        let ops: BTreeSet<&str> = paths[path]
            .as_object()
            .unwrap_or_else(|| panic!("missing route {path}"))
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(ops, methods.iter().copied().collect(), "{path}");
    }
    let schemas = doc["components"]["schemas"].as_object().unwrap();
    for name in [
        "NotificationRule",
        "NotificationSchedule",
        "WeeklyInterval",
        "NotificationChannel",
        "PutNotificationChannel",
        "ChannelSettings",
        "EmailSettings",
        "EmailView",
        "MqttSettings",
        "MqttView",
        "NotificationDeliveries",
        "NotificationDelivery",
        "ChannelTestResult",
    ] {
        assert!(schemas.contains_key(name), "missing schema {name}");
    }
    for field in [
        "url",
        "headers",
        "signing_secret",
        "server",
        "topic",
        "token",
        "application_token",
        "user_key",
        "device",
        "priority",
    ] {
        assert_eq!(
            schemas["ChannelSettings"]["properties"][field]["writeOnly"], true,
            "{field}"
        );
    }
    assert!(schemas["NotificationChannel"]["properties"]["email"].is_object());
    for method in schemas["EmailSettings"]["oneOf"].as_array().unwrap() {
        let props = method["properties"].as_object().unwrap();
        let credential = if props["method"]["enum"][0] == "smtp" {
            "app_password"
        } else {
            "api_key"
        };
        assert_eq!(props[credential]["writeOnly"], true);
        assert!(
            !method["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|name| name == credential)
        );
    }
    let mqtt = &schemas["MqttSettings"];
    assert_eq!(mqtt["properties"]["password"]["writeOnly"], true);
    assert_eq!(mqtt["required"], json!(["host", "port", "tls", "topic"]));
    let shown = schemas["MqttView"]["properties"].as_object().unwrap();
    assert!(shown.contains_key("password_set") && !shown.contains_key("password"));
    for method in schemas["EmailView"]["oneOf"].as_array().unwrap() {
        let props = method["properties"].as_object().unwrap();
        assert!(props.contains_key("credential_set"));
        assert!(!props.contains_key("app_password"));
        assert!(!props.contains_key("api_key"));
    }
}

#[test]
fn notification_rules_use_an_array_of_channel_ids() {
    let mut value = fixture::<Value>("notification-rule")["value"].clone();
    let first = "00000000-0000-4000-8000-000000000031";
    let second = "00000000-0000-4000-8000-000000000032";
    value["channel_ids"] = json!([first, second]);
    let rule: NotificationRule = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(rule).unwrap(), value);

    value.as_object_mut().unwrap().remove("channel_ids");
    value["channel_id"] = json!(first);
    assert!(serde_json::from_value::<NotificationRule>(value).is_err());
}

#[test]
fn channel_settings_are_never_shown() {
    let put: PutNotificationChannel = fixture("notification-channel-put");
    let debug = format!("{put:?}");
    assert!(!debug.contains("fixture-only"), "{debug}");
    let shown: Value = fixture::<Value>("notification-channel")["value"].clone();
    for field in [
        "settings",
        "url",
        "topic",
        "token",
        "signing_secret",
        "headers",
    ] {
        assert!(shown.get(field).is_none(), "{field}");
    }
    // A rule refuses fields it does not know, and a channel's settings too.
    let mut rule = fixture::<Value>("notification-rule")["value"].clone();
    rule["typo"] = json!(1);
    assert!(serde_json::from_value::<NotificationRule>(rule).is_err());
    let mut put = fixture::<Value>("notification-channel-put");
    put["settings"]["password"] = json!("x");
    assert!(serde_json::from_value::<PutNotificationChannel>(put).is_err());
}

/// Debug output of channel settings holds no string that came from them: no host, path, query, topic, token, header
/// name or value.
#[test]
fn channel_settings_debug_holds_no_setting() {
    let settings: sw_api::ChannelSettings = serde_json::from_value(serde_json::json!({
        "url": "https://private-label.example.test/secret-path?q=secret-query",
        "headers": [{"name": "X-Private-Name", "value": "private-value"}],
        "signing_secret": "private-signing",
        "server": "https://private-server.example.test/private-prefix?private=query",
        "topic": "private_topic",
        "token": "private_token",
        "application_token": "private_app_token",
        "user_key": "private_user_key",
        "device": "private_device",
        "priority": -2,
        "mqtt": {"host": "private-broker", "port": 1883, "tls": false, "username": "private-user",
            "password": "private-password", "topic": "private/topic"}
    }))
    .unwrap();
    let put = sw_api::PutNotificationChannel {
        name: "Phone".into(),
        channel_type: sw_api::ChannelType::Pushover,
        settings: Some(settings.clone()),
    };
    assert_eq!(serde_json::to_value(put.channel_type).unwrap(), "pushover");
    for shown in [format!("{settings:?}"), format!("{put:?}")] {
        for private in [
            "private",
            "secret-path",
            "secret-query",
            "X-Private-Name",
            "-2",
        ] {
            assert!(!shown.contains(private), "{shown}");
        }
    }
}

#[test]
fn camera_states_are_optional_on_reads_and_on_full_replacements() {
    // An older server's catalog item has no state: it reads as active.
    let old: Catalog = serde_json::from_value(json!({"name":"Gate","enabled":true})).unwrap();
    assert_eq!(old.state, CameraState::Active);
    // A camera read without state (a schema 0 backup entry) writes none back.
    let mut camera: Value = fixture::<Value>("camera-put");
    camera["settings"] = json!({"main": [], "sub": []});
    let read: Camera = serde_json::from_value(camera.clone()).unwrap();
    assert!(read.state.is_none());
    assert!(serde_json::to_value(&read).unwrap().get("state").is_none());
    camera["state"] = json!("hidden");
    let read: Camera = serde_json::from_value(camera).unwrap();
    assert_eq!(read.state, Some(CameraState::Hidden));
    // The full replacement takes an optional state, so a camera read writes back as it is; `removed` is no state.
    let put: PutCamera = fixture("camera-put");
    assert!(put.state.is_none());
    assert!(serde_json::to_value(&put).unwrap().get("state").is_none());
    let mut put: Value = fixture("camera-put");
    put["state"] = json!("hidden");
    let read: PutCamera = serde_json::from_value(put.clone()).unwrap();
    assert_eq!(read.state, Some(CameraState::Hidden));
    put["state"] = json!("removed");
    assert!(serde_json::from_value::<PutCamera>(put).is_err());
    for state in ["active", "hidden", "disabled"] {
        let body: PutCameraState = serde_json::from_value(json!({ "state": state })).unwrap();
        assert_eq!(body.state.as_str(), state);
        assert_eq!(CameraState::parse(state), Some(body.state));
    }
    assert!(serde_json::from_value::<PutCameraState>(json!({"state":"removed"})).is_err());
    assert!(serde_json::from_value::<PutCameraState>(json!({"state":"active","x":1})).is_err());
    assert_eq!(CameraState::parse("removed"), None);
}

#[test]
fn removal_count_totals_join_its_locations_and_progress_names_each_state() {
    let count: RemovalCount = fixture("removal-count");
    let f = &count.footage;
    let sum = |g: fn(&LocationCount) -> u64| f.locations.iter().map(g).sum::<u64>();
    assert_eq!(u64::from(f.bytes), sum(|l| u64::from(l.bytes)));
    assert_eq!(u64::from(f.quarantined), sum(|l| u64::from(l.quarantined)));
    assert_eq!(f.at_least, f.locations.iter().any(|l| l.at_least));
    let reasons: Vec<_> = f.locations.iter().map(|l| l.reason.as_deref()).collect();
    assert_eq!(reasons, [None, Some("away"), Some("checking")]);
    for l in &f.locations {
        assert_eq!(l.at_least, l.reason.is_some());
    }
    assert!(!count.events.at_least && count.events.count.is_some());
    let entry: Entry = fixture("removal");
    let Resource::Removal { data } = entry.resource else {
        panic!("a removal entry");
    };
    let states: Vec<_> = data
        .footage
        .locations
        .iter()
        .map(|l| l.state.as_str())
        .collect();
    assert_eq!(states, ["deleting", "away", "done"]);
    assert_eq!(
        u64::from(data.footage.segments_left),
        data.footage
            .locations
            .iter()
            .map(|l| u64::from(l.segments_left))
            .sum::<u64>()
    );
}

#[test]
fn viewing_and_the_camera_order_read_added_fields_and_their_writes_are_closed() {
    let viewing = json!({"not_moving":"faint","labels":"class","tile_boxes":"from_320","plain_motion":"faint"});
    let order = json!({"camera_ids":["00000000-0000-4000-8000-000000000001"]});
    for (kind, data) in [("viewing", &viewing), ("camera_order", &order)] {
        let mut data = data.clone();
        data["future"] = json!({"added": true});
        let entry: Entry = serde_json::from_value(json!({
            "id": "00000000-0000-4000-8000-0000000000aa",
            "version": 3,
            "resource": {"kind": kind, "data": data}
        }))
        .unwrap();
        assert!(
            matches!(
                entry.resource,
                Resource::Viewing { .. } | Resource::CameraOrder { .. }
            ),
            "{kind}"
        );
    }
    let mut v = viewing.clone();
    v["future"] = json!(1);
    assert!(serde_json::from_value::<Viewing>(v.clone()).is_ok());
    assert!(serde_json::from_value::<PutViewing>(v).is_err());
    assert!(serde_json::from_value::<PutViewing>(viewing.clone()).is_ok());
    // `plain_motion_tiles`: optional on a write, read as off when a stored item has none.
    let mut tiles = viewing.clone();
    tiles["plain_motion_tiles"] = json!("on");
    let put = serde_json::from_value::<PutViewing>(tiles.clone()).unwrap();
    assert_eq!(put.plain_motion_tiles, Some(PlainMotionTiles::On));
    assert_eq!(
        serde_json::from_value::<Viewing>(viewing.clone())
            .unwrap()
            .plain_motion_tiles,
        PlainMotionTiles::Off
    );
    tiles["plain_motion_tiles"] = json!("bright");
    assert!(serde_json::from_value::<PutViewing>(tiles).is_err());
    // CLOCK's `time_format`: optional on a write, read as 24-hour when a stored item has none.
    let mut clock = viewing.clone();
    assert_eq!(
        serde_json::to_value(serde_json::from_value::<Viewing>(clock.clone()).unwrap()).unwrap()["time_format"],
        json!("24h")
    );
    assert_eq!(
        serde_json::from_value::<PutViewing>(clock.clone())
            .unwrap()
            .time_format,
        None
    );
    clock["time_format"] = json!("12h");
    assert_eq!(
        serde_json::from_value::<PutViewing>(clock.clone())
            .unwrap()
            .time_format,
        Some(TimeFormat::H12)
    );
    for unknown in [json!("12"), json!(12), json!("H12"), json!(null)] {
        clock["time_format"] = unknown.clone();
        assert_eq!(
            serde_json::from_value::<PutViewing>(clock.clone()).is_ok(),
            unknown.is_null(),
            "{unknown}"
        );
    }
    let mut still_labels = viewing.clone();
    assert_eq!(
        serde_json::to_value(serde_json::from_value::<Viewing>(viewing).unwrap()).unwrap()["not_moving_labels"],
        json!("off")
    );
    still_labels["not_moving_labels"] = json!("on");
    assert!(serde_json::from_value::<PutViewing>(still_labels.clone()).is_ok());
    still_labels["not_moving_labels"] = json!("dim");
    assert!(serde_json::from_value::<PutViewing>(still_labels).is_err());
    let mut o = order.clone();
    o["future"] = json!(1);
    assert!(serde_json::from_value::<CameraOrder>(o.clone()).is_ok());
    assert!(serde_json::from_value::<PutCameraOrder>(o).is_err());
    assert!(serde_json::from_value::<PutCameraOrder>(order).is_ok());
}

#[test]
fn a_time_format_writes_a_time_of_day() {
    for (at, long, short) in [
        ((0, 5, 9), "00:05:09", "12:05:09 AM"),
        ((9, 0, 0), "09:00:00", "9:00:00 AM"),
        ((12, 0, 1), "12:00:01", "12:00:01 PM"),
        ((23, 59, 59), "23:59:59", "11:59:59 PM"),
    ] {
        assert_eq!(TimeFormat::H24.time(at.0, at.1, at.2), long);
        assert_eq!(TimeFormat::H12.time(at.0, at.1, at.2), short);
    }
}

/// A zone's or mask's 422 says what it carries now: the reason, the field and the message,
/// not the null field it had before.
#[test]
fn a_zone_or_mask_422_documents_its_reason_and_field() {
    let doc: Value = serde_json::from_str(include_str!("../generated/openapi.json")).unwrap();
    // Each route's own fields: a mask has no classes.
    for (path, fields) in [
        (
            "/zones/{id}",
            "`field` the offending field (camera_id, name, polygon or classes; null for the cap)",
        ),
        (
            "/masks/{id}",
            "`field` the offending field (camera_id, name or polygon; null for the cap)",
        ),
    ] {
        let said = doc["paths"][path]["put"]["responses"]["422"]["description"]
            .as_str()
            .unwrap();
        assert!(!said.contains("field null"), "{path}: {said}");
        for part in ["`reason`", fields, "`message`", "refusal_reasons.v1"] {
            assert!(said.contains(part), "{path} doesn't mention {part}: {said}");
        }
    }
}

#[test]
fn account_sign_in_documents_public_requests_and_the_email_challenge() {
    let spec: Value = serde_json::from_str(include_str!("../generated/openapi.json")).unwrap();
    let sign_in = &spec["paths"]["/sign-in"]["post"];
    assert_eq!(sign_in["security"], serde_json::json!([]));
    assert_eq!(
        sign_in["responses"]["202"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/SignInChallenge"
    );
    assert_eq!(
        sign_in["responses"]["409"]["description"],
        "Account email is unavailable or could not be sent"
    );
    assert!(
        sign_in["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["name"] != "Idempotency-Key")
    );
    let complete = &spec["paths"]["/password/complete"]["post"];
    assert_eq!(complete["parameters"][0]["required"], true);

    let password: PasswordSignIn = serde_json::from_value(serde_json::json!({
        "email": "person@example.test", "password": "fixture password", "name": "Phone", "delivery": "bearer"
    })).unwrap();
    assert!(!format!("{password:?}").contains("fixture password"));
}
