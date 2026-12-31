use super::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use sw_api::{
    AnalysisHealth, Change, Delivery, Event, Health, Id, Incident, IssueKey, IssuedToken, PutGrant,
    Redeem, Resource, TimeUs, Track,
};

fn receipt(key: &Id) -> Receipt<'_> {
    Receipt {
        key,
        method: "POST",
        target: "/v0/pairings/redeem",
        content_type: "application/json",
        body: b"one exact body",
    }
}

fn bootstrap_admin(c: &mut Control) -> IssuedToken {
    let (code, _) = c
        .authorized(Credential::Owner, "local", |a| a.bootstrap())
        .unwrap();
    c.redeem(
        Redeem {
            code,
            name: "Admin".into(),
            delivery: Delivery::Bearer,
        },
        receipt(&id().unwrap()),
        "local",
    )
    .unwrap()
    .response
}

fn bearer(t: &IssuedToken) -> Credential<'_> {
    Credential::Token {
        value: t.token.as_ref().unwrap().expose(),
        cookie: false,
    }
}

fn issue_viewer(
    c: &mut Control,
    admin: &IssuedToken,
    cameras: &[(&Id, bool, bool)],
) -> IssuedToken {
    let user_id = admin.item.value.user_id.clone();
    c.authorized(bearer(admin), "local", |a| {
        a.key(
            IssueKey {
                user_id,
                name: "Viewer".into(),
                expires_us: None,
                grants: cameras
                    .iter()
                    .map(|(cam, live, playback)| PutGrant {
                        camera_id: (*cam).clone(),
                        live: *live,
                        playback: *playback,
                        sound: false,
                        talk: false,
                    })
                    .collect(),
            },
            receipt(&id().unwrap()),
        )
    })
    .unwrap()
}

fn camera_json(name: &str) -> Value {
    json!({
        "name": name,
        "enabled": true,
        "endpoints": {"main": null, "sub": null},
        "settings": {"main": [], "sub": []}
    })
}

fn add_camera(c: &mut Control, admin: &IssuedToken, name: &str) -> Id {
    let cam = id().unwrap();
    c.authorized(bearer(admin), "local", |a| {
        a.put_resource(
            ResourceKind::Camera,
            &cam,
            Condition::Create,
            camera_json(name),
        )
    })
    .unwrap();
    cam
}

fn ts(us: i64) -> TimeUs {
    us.try_into().unwrap()
}

fn sample_track(camera_id: &Id, start_us: i64, last_us: i64) -> Track {
    Track {
        camera_id: camera_id.clone(),
        analysis_run_id: None,
        model_version: Some("rf-detr-small@2026.12.1".into()),
        class: 1,
        start_us: ts(start_us),
        last_us: ts(last_us),
        end_us: None,
        end_reason: None,
        confirmed_us: Some(ts(start_us + 200_000)),
        moved_us: Some(ts(start_us + 300_000)),
        stationary_since_us: None,
        zone_ids: vec![],
        max_confidence: 55_000,
        predecessor_id: None,
        successor_id: None,
        attributes: BTreeMap::new(),
    }
}

fn sample_incident(camera_id: &Id, start_us: i64, activity_end_us: i64) -> Incident {
    Incident {
        camera_id: camera_id.clone(),
        kind: "object".into(),
        start_us: ts(start_us),
        end_us: None,
        activity_start_us: ts(start_us + 5_000_000),
        activity_end_us: ts(activity_end_us),
        track_ids: vec![],
        classes: vec![1],
        zone_ids: vec![],
        snapshot: None,
        motion_peak: None,
        detector_ran: Some(true),
        camera_kind: None,
        topic: None,
        related: vec![],
        region: None,
        with_person: None,
        found_later: None,
    }
}

fn collect_events(
    c: &mut Control,
    cred: Credential<'_>,
    generation: &Id,
    mut sent: u64,
) -> Vec<Event> {
    c.recheck(cred, "local", |a| {
        let mut events = Vec::new();
        let mut scanned = sent;
        loop {
            let (event, next_scanned) = a.next_event(generation, sent, scanned)?;
            if let Some(ev) = event {
                if let Event::Transaction { revision, .. } = &ev {
                    sent = u64::from(*revision);
                }
                events.push(ev);
            }
            if next_scanned == scanned {
                break;
            }
            scanned = next_scanned;
        }
        Ok(events)
    })
    .unwrap()
}

#[test]
fn upsert_then_end_in_one_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = add_camera(&mut c, &admin, "Front");

    let (generation, start_rev) = c
        .read(bearer(&admin), "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();

    let tid = id().unwrap();
    let active = sample_track(&cam, 1_000_000, 2_000_000);
    let mut ended = active.clone();
    ended.last_us = ts(3_000_000);
    ended.end_us = Some(ts(3_000_000));
    ended.end_reason = Some("lost".into());

    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![AnalysisChange::TrackUpsert {
            id: tid.clone(),
            track: active.clone(),
        }])
    })
    .unwrap();
    let rev1 = c
        .read(Credential::Owner, "analysis", |a| a.revision())
        .unwrap();
    assert_eq!(rev1, start_rev + 1);

    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![AnalysisChange::TrackEnd {
            id: tid.clone(),
            track: ended.clone(),
        }])
    })
    .unwrap();
    let rev2 = c
        .read(Credential::Owner, "analysis", |a| a.revision())
        .unwrap();
    assert_eq!(rev2, start_rev + 2);

    let events = collect_events(&mut c, bearer(&admin), &generation, start_rev);
    assert_eq!(events.len(), 2);

    match &events[0] {
        Event::Transaction {
            revision, changes, ..
        } => {
            assert_eq!(u64::from(*revision), rev1);
            assert_eq!(changes.len(), 1);
            match &changes[0] {
                Change::Upsert { entry } => {
                    assert_eq!(entry.id, tid);
                    assert_eq!(u64::from(entry.version), 1);
                    match &entry.resource {
                        Resource::Track { data } => {
                            assert_eq!(data.end_us, None);
                            assert_eq!(data.last_us, ts(2_000_000));
                        }
                        other => panic!("expected track upsert, got {other:?}"),
                    }
                }
                other => panic!("expected upsert, got {other:?}"),
            }
        }
        other => panic!("expected transaction, got {other:?}"),
    }

    match &events[1] {
        Event::Transaction {
            revision, changes, ..
        } => {
            assert_eq!(u64::from(*revision), rev2);
            assert_eq!(changes.len(), 2);
            match &changes[0] {
                Change::Upsert { entry } => {
                    assert_eq!(entry.id, tid);
                    assert_eq!(u64::from(entry.version), 2);
                    match &entry.resource {
                        Resource::Track { data } => {
                            assert_eq!(data.end_us, Some(ts(3_000_000)));
                            assert_eq!(data.end_reason.as_deref(), Some("lost"));
                        }
                        other => panic!("expected terminal track upsert, got {other:?}"),
                    }
                }
                other => panic!("expected upsert, got {other:?}"),
            }
            match &changes[1] {
                Change::Remove { kind, id } => {
                    assert_eq!(kind, "track");
                    assert_eq!(id, &tid);
                }
                other => panic!("expected remove, got {other:?}"),
            }
        }
        other => panic!("expected transaction, got {other:?}"),
    }

    let (tracks, incidents) = c
        .read(Credential::Owner, "analysis", |a| a.active_analysis())
        .unwrap();
    assert!(tracks.is_empty());
    assert!(incidents.is_empty());
}

#[test]
fn ended_rows_are_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = add_camera(&mut c, &admin, "Driveway");

    for i in 0..100i64 {
        let tid = id().unwrap();
        let active = sample_track(&cam, i * 1_000_000, i * 1_000_000 + 500_000);
        let mut ended = active.clone();
        ended.end_us = Some(ended.last_us);
        ended.end_reason = Some("lost".into());

        c.authorized(Credential::Owner, "analysis", |a| {
            a.publish_analysis(vec![AnalysisChange::TrackUpsert {
                id: tid.clone(),
                track: active,
            }])
        })
        .unwrap();
        c.authorized(Credential::Owner, "analysis", |a| {
            a.publish_analysis(vec![AnalysisChange::TrackEnd {
                id: tid,
                track: ended,
            }])
        })
        .unwrap();
    }

    let count: i64 =
        c.db.query_row(
            "SELECT count(*) FROM control_items WHERE kind = 'track'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn viewer_visibility() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam_a = add_camera(&mut c, &admin, "A");
    let cam_b = add_camera(&mut c, &admin, "B");
    let viewer = issue_viewer(&mut c, &admin, &[(&cam_a, true, false)]);

    let (generation, start_rev) = c
        .read(bearer(&viewer), "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();

    let track_a = id().unwrap();
    let track_b = id().unwrap();
    let inc_a = id().unwrap();
    let inc_b = id().unwrap();

    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![
            AnalysisChange::TrackUpsert {
                id: track_a.clone(),
                track: sample_track(&cam_a, 1_000_000, 2_000_000),
            },
            AnalysisChange::TrackUpsert {
                id: track_b.clone(),
                track: sample_track(&cam_b, 1_000_000, 2_000_000),
            },
            AnalysisChange::IncidentUpsert {
                id: inc_a.clone(),
                incident: sample_incident(&cam_a, 1_000_000, 2_000_000),
            },
            AnalysisChange::IncidentUpsert {
                id: inc_b.clone(),
                incident: sample_incident(&cam_b, 1_000_000, 2_000_000),
            },
        ])
    })
    .unwrap();

    let snap = c
        .read(bearer(&viewer), "local", |a| a.snapshot(200, None))
        .unwrap();
    assert!(snap.items.iter().any(|e| e.id == track_a));
    assert!(snap.items.iter().any(|e| e.id == inc_a));
    assert!(!snap.items.iter().any(|e| e.id == track_b));
    assert!(!snap.items.iter().any(|e| e.id == inc_b));

    let mut end_track_a = sample_track(&cam_a, 1_000_000, 3_000_000);
    end_track_a.end_us = Some(ts(3_000_000));
    end_track_a.end_reason = Some("lost".into());
    let mut end_track_b = sample_track(&cam_b, 1_000_000, 3_000_000);
    end_track_b.end_us = Some(ts(3_000_000));
    end_track_b.end_reason = Some("lost".into());
    let mut end_inc_a = sample_incident(&cam_a, 1_000_000, 3_000_000);
    end_inc_a.end_us = Some(ts(3_000_000));
    let mut end_inc_b = sample_incident(&cam_b, 1_000_000, 3_000_000);
    end_inc_b.end_us = Some(ts(3_000_000));

    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![
            AnalysisChange::TrackEnd {
                id: track_a.clone(),
                track: end_track_a,
            },
            AnalysisChange::TrackEnd {
                id: track_b.clone(),
                track: end_track_b,
            },
            AnalysisChange::IncidentEnd {
                id: inc_a.clone(),
                incident: end_inc_a,
            },
            AnalysisChange::IncidentEnd {
                id: inc_b.clone(),
                incident: end_inc_b,
            },
        ])
    })
    .unwrap();

    let events = collect_events(&mut c, bearer(&viewer), &generation, start_rev);
    assert_eq!(events.len(), 2);

    let all_changes: Vec<&Change> = events
        .iter()
        .flat_map(|ev| match ev {
            Event::Transaction { changes, .. } => changes.iter(),
            other => panic!("expected transaction, got {other:?}"),
        })
        .collect();

    assert_eq!(all_changes.len(), 6);
    for ch in &all_changes {
        let changed_id = match *ch {
            Change::Upsert { entry } => &entry.id,
            Change::Remove { id, .. } => id,
        };
        assert!(
            changed_id == &track_a || changed_id == &inc_a,
            "unexpected camera B change delivered: {ch:?}"
        );
    }
    assert!(all_changes.iter().any(|ch| matches!(
        *ch,
        Change::Remove { kind, id } if kind == "track" && id == &track_a
    )));
    assert!(all_changes.iter().any(|ch| matches!(
        *ch,
        Change::Remove { kind, id } if kind == "incident" && id == &inc_a
    )));
}

#[test]
fn playback_grant_also_sees_active_entries() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam_a = add_camera(&mut c, &admin, "A");
    let cam_b = add_camera(&mut c, &admin, "B");
    let viewer = issue_viewer(&mut c, &admin, &[(&cam_a, false, true)]);

    let (generation, start_rev) = c
        .read(bearer(&viewer), "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();

    let track_a = id().unwrap();
    let inc_a = id().unwrap();
    let track_b = id().unwrap();

    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![
            AnalysisChange::TrackUpsert {
                id: track_a.clone(),
                track: sample_track(&cam_a, 1_000_000, 2_000_000),
            },
            AnalysisChange::IncidentUpsert {
                id: inc_a.clone(),
                incident: sample_incident(&cam_a, 1_000_000, 2_000_000),
            },
            AnalysisChange::TrackUpsert {
                id: track_b.clone(),
                track: sample_track(&cam_b, 1_000_000, 2_000_000),
            },
        ])
    })
    .unwrap();

    let snap = c
        .read(bearer(&viewer), "local", |a| a.snapshot(200, None))
        .unwrap();
    assert!(snap.items.iter().any(|e| e.id == track_a));
    assert!(snap.items.iter().any(|e| e.id == inc_a));
    assert!(!snap.items.iter().any(|e| e.id == track_b));

    let mut end_track_a = sample_track(&cam_a, 1_000_000, 3_000_000);
    end_track_a.end_us = Some(ts(3_000_000));
    end_track_a.end_reason = Some("lost".into());
    let mut end_inc_a = sample_incident(&cam_a, 1_000_000, 3_000_000);
    end_inc_a.end_us = Some(ts(3_000_000));

    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![
            AnalysisChange::TrackEnd {
                id: track_a.clone(),
                track: end_track_a,
            },
            AnalysisChange::IncidentEnd {
                id: inc_a.clone(),
                incident: end_inc_a,
            },
        ])
    })
    .unwrap();

    let events = collect_events(&mut c, bearer(&viewer), &generation, start_rev);
    assert_eq!(events.len(), 2);
    let all_changes: Vec<&Change> = events
        .iter()
        .flat_map(|ev| match ev {
            Event::Transaction { changes, .. } => changes.iter(),
            other => panic!("expected transaction, got {other:?}"),
        })
        .collect();
    assert_eq!(all_changes.len(), 6);
    assert!(all_changes.iter().any(|ch| matches!(
        *ch,
        Change::Remove { kind, id } if kind == "track" && id == &track_a
    )));
    assert!(all_changes.iter().any(|ch| matches!(
        *ch,
        Change::Remove { kind, id } if kind == "incident" && id == &inc_a
    )));
    assert!(!all_changes.iter().any(|ch| match *ch {
        Change::Upsert { entry } => entry.id == track_b,
        Change::Remove { id, .. } => id == &track_b,
    }));
}

/// An event found later is one of the past: live view alone hears neither of it nor of its removal from the mirror.
#[test]
fn an_event_found_later_takes_playback() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = add_camera(&mut c, &admin, "A");
    let live = issue_viewer(&mut c, &admin, &[(&cam, true, false)]);
    let playback = issue_viewer(&mut c, &admin, &[(&cam, false, true)]);
    let start_rev = c.read(bearer(&admin), "local", |a| a.revision()).unwrap();
    let mut incident = sample_incident(&cam, 1_000_000, 2_000_000);
    incident.end_us = Some(ts(9_000_000));
    let ended = |incident: &Incident| {
        vec![AnalysisChange::IncidentEnd {
            id: id().unwrap(),
            incident: incident.clone(),
        }]
    };
    let now = ended(&incident);
    incident.found_later = Some(sw_api::FoundLater {
        at_us: ts(99_000_000),
        model: "m@1".into(),
    });
    let later = ended(&incident);
    for changes in [now, later] {
        c.authorized(Credential::Owner, "analysis", |a| {
            a.publish_analysis(changes)
        })
        .unwrap();
    }
    let mut heard = |viewer: &IssuedToken| {
        let generation = c.read(bearer(viewer), "local", |a| a.generation()).unwrap();
        let events = collect_events(&mut c, bearer(viewer), &generation, start_rev);
        let changes = events.iter().map(|e| match e {
            Event::Transaction { changes, .. } => changes.len(),
            other => panic!("expected transaction, got {other:?}"),
        });
        changes.sum::<usize>()
    };
    assert_eq!((heard(&live), heard(&playback)), (2, 4));
}

#[test]
fn end_without_entry_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = add_camera(&mut c, &admin, "Yard");

    let (generation, start_rev) = c
        .read(bearer(&admin), "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();

    let x = id().unwrap();
    let mut ended = sample_incident(&cam, 10_000_000, 20_000_000);
    ended.end_us = Some(ts(25_000_000));

    for _ in 0..2 {
        c.authorized(Credential::Owner, "analysis", |a| {
            a.publish_analysis(vec![AnalysisChange::IncidentEnd {
                id: x.clone(),
                incident: ended.clone(),
            }])
        })
        .unwrap();
    }

    let events = collect_events(&mut c, bearer(&admin), &generation, start_rev);
    assert_eq!(events.len(), 2);

    match &events[1] {
        Event::Transaction { changes, .. } => {
            assert_eq!(changes.len(), 2);
            match &changes[0] {
                Change::Upsert { entry } => {
                    assert_eq!(entry.id, x);
                    assert_eq!(u64::from(entry.version), 1);
                    assert!(matches!(entry.resource, Resource::Incident { .. }));
                }
                other => panic!("expected upsert, got {other:?}"),
            }
            match &changes[1] {
                Change::Remove { kind, id } => {
                    assert_eq!(kind, "incident");
                    assert_eq!(id, &x);
                }
                other => panic!("expected remove, got {other:?}"),
            }
        }
        other => panic!("expected transaction, got {other:?}"),
    }

    let count: i64 =
        c.db.query_row(
            "SELECT count(*) FROM control_items WHERE kind = 'incident' AND id = ?",
            [x.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn reconcile_closes_leftovers() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = add_camera(&mut c, &admin, "Porch");

    let t1 = id().unwrap();
    let t2 = id().unwrap();
    let t3 = id().unwrap();
    let x = id().unwrap();
    let unused = id().unwrap();

    let track1 = sample_track(&cam, 1_000_000, 11_000_000);
    let track2 = sample_track(&cam, 2_000_000, 22_000_000);
    let track3 = sample_track(&cam, 3_000_000, 33_000_000);
    let inc_x = sample_incident(&cam, 4_000_000, 44_000_000);

    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![
            AnalysisChange::TrackUpsert {
                id: t1.clone(),
                track: track1.clone(),
            },
            AnalysisChange::TrackUpsert {
                id: t2.clone(),
                track: track2.clone(),
            },
            AnalysisChange::TrackUpsert {
                id: t3.clone(),
                track: track3.clone(),
            },
            AnalysisChange::IncidentUpsert {
                id: x.clone(),
                incident: inc_x.clone(),
            },
        ])
    })
    .unwrap();

    let (generation, before_reconcile) = c
        .read(bearer(&admin), "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();

    let mut supplied_t1 = track1.clone();
    supplied_t1.last_us = ts(15_000_000);
    supplied_t1.end_us = Some(ts(15_000_000));
    supplied_t1.end_reason = Some("lost".into());

    let mut supplied_x = inc_x.clone();
    supplied_x.activity_end_us = ts(46_000_000);
    supplied_x.end_us = Some(ts(56_000_000));

    let mut supplied_unused = sample_track(&cam, 5_000_000, 55_000_000);
    supplied_unused.end_us = Some(ts(55_000_000));
    supplied_unused.end_reason = Some("server_restart".into());

    c.authorized(Credential::Owner, "analysis", |a| {
        a.reconcile_analysis(
            vec![
                (t1.clone(), supplied_t1.clone()),
                (unused.clone(), supplied_unused),
            ],
            vec![(x.clone(), supplied_x.clone())],
        )
    })
    .unwrap();

    let events = collect_events(&mut c, bearer(&admin), &generation, before_reconcile);
    assert_eq!(events.len(), 1);

    let Event::Transaction { changes, .. } = &events[0] else {
        panic!("expected transaction, got {:?}", events[0]);
    };
    // 4 entries * (terminal upsert + remove) = 8 changes in one revision.
    assert_eq!(changes.len(), 8);

    let mut found_t1 = None;
    let mut found_t2 = None;
    let mut found_t3 = None;
    let mut found_x = None;
    let mut removed = Vec::new();
    for ch in changes {
        match ch {
            Change::Upsert { entry } => match &entry.resource {
                Resource::Track { data } if entry.id == t1 => found_t1 = Some(data.clone()),
                Resource::Track { data } if entry.id == t2 => found_t2 = Some(data.clone()),
                Resource::Track { data } if entry.id == t3 => found_t3 = Some(data.clone()),
                Resource::Incident { data } if entry.id == x => found_x = Some(data.clone()),
                other => panic!("unexpected upsert {} {:?}", entry.id.as_str(), other),
            },
            Change::Remove { kind, id } => removed.push((kind.as_str(), id.clone())),
        }
    }

    let got_t1 = found_t1.expect("T1 terminal upsert");
    assert_eq!(got_t1.last_us, ts(15_000_000));
    assert_eq!(got_t1.end_us, Some(ts(15_000_000)));
    assert_eq!(got_t1.end_reason.as_deref(), Some("lost"));

    let got_t2 = found_t2.expect("T2 terminal upsert");
    assert_eq!(got_t2.end_us, Some(got_t2.last_us));
    assert_eq!(got_t2.last_us, ts(22_000_000));
    assert_eq!(got_t2.end_reason.as_deref(), Some("server_restart"));

    let got_t3 = found_t3.expect("T3 terminal upsert");
    assert_eq!(got_t3.end_us, Some(got_t3.last_us));
    assert_eq!(got_t3.last_us, ts(33_000_000));
    assert_eq!(got_t3.end_reason.as_deref(), Some("server_restart"));

    let got_x = found_x.expect("X terminal upsert");
    assert_eq!(got_x.activity_end_us, ts(46_000_000));
    assert_eq!(got_x.end_us, Some(ts(56_000_000)));

    assert_eq!(removed.len(), 4);
    assert!(removed.contains(&("track", t1)));
    assert!(removed.contains(&("track", t2)));
    assert!(removed.contains(&("track", t3)));
    assert!(removed.contains(&("incident", x)));

    let (tracks, incidents) = c
        .read(Credential::Owner, "analysis", |a| a.active_analysis())
        .unwrap();
    assert!(tracks.is_empty());
    assert!(incidents.is_empty());
}

#[test]
fn reconcile_leftover_incident_ends_at_activity_end() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = add_camera(&mut c, &admin, "Garage");

    let y = id().unwrap();
    let inc_y = sample_incident(&cam, 10_000_000, 50_000_000);
    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![AnalysisChange::IncidentUpsert {
            id: y.clone(),
            incident: inc_y,
        }])
    })
    .unwrap();

    let (generation, before_reconcile) = c
        .read(bearer(&admin), "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();

    c.authorized(Credential::Owner, "analysis", |a| {
        a.reconcile_analysis(vec![], vec![])
    })
    .unwrap();

    let events = collect_events(&mut c, bearer(&admin), &generation, before_reconcile);
    assert_eq!(events.len(), 1);
    let Event::Transaction { changes, .. } = &events[0] else {
        panic!("expected transaction, got {:?}", events[0]);
    };
    assert_eq!(changes.len(), 2);
    match &changes[0] {
        Change::Upsert { entry } => {
            assert_eq!(entry.id, y);
            match &entry.resource {
                Resource::Incident { data } => {
                    assert_eq!(data.end_us, Some(ts(50_000_000)));
                }
                other => panic!("expected incident upsert, got {other:?}"),
            }
        }
        other => panic!("expected upsert, got {other:?}"),
    }
    assert!(matches!(
        &changes[1],
        Change::Remove { kind, id } if kind == "incident" && id == &y
    ));

    let (tracks, incidents) = c
        .read(Credential::Owner, "analysis", |a| a.active_analysis())
        .unwrap();
    assert!(tracks.is_empty());
    assert!(incidents.is_empty());
}

#[test]
fn analysis_state_change_is_not_metrics_only() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = add_camera(&mut c, &admin, "Side");

    let fixture: Value =
        serde_json::from_str(include_str!("../../sw-api/fixtures/health.json")).unwrap();
    let make_health = |analysis_state: &str, delay_p95_us: u64, picture_us: i64| {
        let mut value = fixture["value"].clone();
        value["streams"]["main"]["state"] = "live".into();
        value["streams"]["main"]["last_picture_us"] = picture_us.into();
        let mut health: Health = serde_json::from_value(value).unwrap();
        health.analysis = Some(AnalysisHealth {
            state: analysis_state.into(),
            since_us: ts(1_000_000),
            delay_p95_us: Some(delay_p95_us.try_into().unwrap()),
            runs_per_s: 10.0,
            model: Some("rf-detr-small@2026.12.1".into()),
            dropped_writes: 0u64.try_into().unwrap(),
            slowed: None,
            failed_update: None,
            detector: None,
        });
        BTreeMap::from([(cam.clone(), health)])
    };

    let journal_changes = |c: &Control, rev: u64| -> Vec<Value> {
        let raw: String =
            c.db.query_row(
                "SELECT changes FROM control_journal WHERE revision = ?",
                [rev as i64],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    };

    // 1. Initial health with analysis state "running".
    c.authorized(Credential::Owner, "unix", |a| {
        a.publish_health(make_health("running", 50_000, 1_000))
    })
    .unwrap();
    let rev1 = c.read(Credential::Owner, "unix", |a| a.revision()).unwrap();

    // 2. Analysis state changes to "behind" with identical stream states -> NOT _metrics.
    c.authorized(Credential::Owner, "unix", |a| {
        a.publish_health(make_health("behind", 2_500_000, 2_000))
    })
    .unwrap();
    let rev2 = c.read(Credential::Owner, "unix", |a| a.revision()).unwrap();
    let changes2 = journal_changes(&c, rev2);
    assert_eq!(changes2.len(), 1);
    assert!(
        changes2[0].get("_metrics").is_none(),
        "analysis state change must not have _metrics flag: {:?}",
        changes2[0]
    );

    // 3. Publishing "behind" again with new metrics HAS _metrics: true.
    c.authorized(Credential::Owner, "unix", |a| {
        a.publish_health(make_health("behind", 2_600_000, 3_000))
    })
    .unwrap();
    let rev3 = c.read(Credential::Owner, "unix", |a| a.revision()).unwrap();
    let changes3 = journal_changes(&c, rev3);
    assert_eq!(changes3.len(), 1);
    assert_eq!(changes3[0]["_metrics"], true);

    // Also verify catch-up does not fold across the analysis state transition.
    c.authorized(Credential::Owner, "unix", |a| {
        a.publish_health(make_health("behind", 2_700_000, 4_000))
    })
    .unwrap();
    let rev4 = c.read(Credential::Owner, "unix", |a| a.revision()).unwrap();

    let generation = c.read(bearer(&admin), "local", |a| a.generation()).unwrap();
    let events = collect_events(&mut c, bearer(&admin), &generation, rev1);
    assert_eq!(events.len(), 2);
    match &events[0] {
        Event::Transaction { revision, .. } => assert_eq!(u64::from(*revision), rev2),
        other => panic!("expected transaction, got {other:?}"),
    }
    match &events[1] {
        Event::Transaction { revision, .. } => assert_eq!(u64::from(*revision), rev4),
        other => panic!("expected transaction, got {other:?}"),
    }
}

/// Detection slowed down and back is kept in a catch-up, though the state stays running, and so are another model and a
/// package the server could not move to; the figures alone are metrics.
#[test]
fn changes_of_analysis_with_the_same_state_are_not_metrics_only() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = add_camera(&mut c, &admin, "Side");
    let fixture: Value =
        serde_json::from_str(include_str!("../../sw-api/fixtures/health.json")).unwrap();
    let mut publish_on = |model: &str, managed: Option<f64>, failed: Option<&str>| {
        let mut value = fixture["value"].clone();
        value["analysis"]["model"] = model.into();
        value["analysis"]["failed_update"] = failed.into();
        value["analysis"]["slowed"] = match managed {
            Some(managed) => json!({"since_us": 5, "wanted_per_s": 40.0, "managed_per_s": managed}),
            None => Value::Null,
        };
        let health: Health = serde_json::from_value(value).unwrap();
        c.authorized(Credential::Owner, "unix", |a| {
            a.publish_health(BTreeMap::from([(cam.clone(), health)]))
        })
        .unwrap();
        let raw: String =
            c.db.query_row(
                "SELECT changes FROM control_journal ORDER BY revision DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let changes: Value = serde_json::from_str(&raw).unwrap();
        changes[0].get("_metrics").is_some()
    };
    let mut publish = |managed, failed| publish_on("m@1", managed, failed);
    publish(None, None);
    assert!(publish(None, None));
    assert!(!publish(Some(27.0), None));
    assert!(publish(Some(28.0), None));
    assert!(!publish(None, None));
    assert!(!publish(None, Some("m@2")));
    assert!(publish(None, Some("m@2")));
    assert!(!publish(None, None));
    assert!(!publish_on("m@2", None, None));
    assert!(publish_on("m@2", None, None));
}

#[test]
fn not_in_backup() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = add_camera(&mut c, &admin, "Gate");

    let tid = id().unwrap();
    let iid = id().unwrap();
    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![
            AnalysisChange::TrackUpsert {
                id: tid.clone(),
                track: sample_track(&cam, 1_000_000, 2_000_000),
            },
            AnalysisChange::IncidentUpsert {
                id: iid.clone(),
                incident: sample_incident(&cam, 1_000_000, 2_000_000),
            },
        ])
    })
    .unwrap();

    let (_, toml_text) = c
        .read(bearer(&admin), "local", |a| a.export_config())
        .unwrap();
    let table: toml::Table = toml::from_str(&toml_text).unwrap();
    assert!(!table.contains_key("tracks"));
    assert!(!table.contains_key("track"));
    assert!(!table.contains_key("incidents"));
    assert!(!table.contains_key("incident"));
    assert!(!toml_text.contains(tid.as_str()));
    assert!(!toml_text.contains(iid.as_str()));
}

#[test]
fn batch_order_kept() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = add_camera(&mut c, &admin, "Entry");

    let (generation, start_rev) = c
        .read(bearer(&admin), "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();

    let x = id().unwrap();
    let t = id().unwrap();
    let inc_v1 = sample_incident(&cam, 1_000_000, 2_000_000);
    let track_t = sample_track(&cam, 1_500_000, 2_500_000);
    let mut inc_v2 = inc_v1.clone();
    inc_v2.activity_end_us = ts(3_000_000);
    inc_v2.track_ids = vec![t.clone()];
    inc_v2.classes = vec![1, 2];

    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![
            AnalysisChange::IncidentUpsert {
                id: x.clone(),
                incident: inc_v1.clone(),
            },
            AnalysisChange::TrackUpsert {
                id: t.clone(),
                track: track_t.clone(),
            },
            AnalysisChange::IncidentUpsert {
                id: x.clone(),
                incident: inc_v2.clone(),
            },
        ])
    })
    .unwrap();

    let events = collect_events(&mut c, bearer(&admin), &generation, start_rev);
    assert_eq!(events.len(), 1);

    let Event::Transaction { changes, .. } = &events[0] else {
        panic!("expected transaction, got {:?}", events[0]);
    };
    assert_eq!(changes.len(), 3);

    match &changes[0] {
        Change::Upsert { entry } => {
            assert_eq!(entry.id, x);
            assert_eq!(u64::from(entry.version), 1);
            match &entry.resource {
                Resource::Incident { data } => {
                    assert_eq!(data.activity_end_us, ts(2_000_000));
                    assert!(data.track_ids.is_empty());
                }
                other => panic!("expected incident v1, got {other:?}"),
            }
        }
        other => panic!("expected upsert, got {other:?}"),
    }

    match &changes[1] {
        Change::Upsert { entry } => {
            assert_eq!(entry.id, t);
            assert_eq!(u64::from(entry.version), 1);
            assert!(matches!(entry.resource, Resource::Track { .. }));
        }
        other => panic!("expected upsert, got {other:?}"),
    }

    match &changes[2] {
        Change::Upsert { entry } => {
            assert_eq!(entry.id, x);
            assert_eq!(u64::from(entry.version), 2);
            match &entry.resource {
                Resource::Incident { data } => {
                    assert_eq!(data.activity_end_us, ts(3_000_000));
                    assert_eq!(data.track_ids, vec![t.clone()]);
                    assert_eq!(data.classes, vec![1, 2]);
                }
                other => panic!("expected incident v2, got {other:?}"),
            }
        }
        other => panic!("expected upsert, got {other:?}"),
    }

    let (tracks, incidents) = c
        .read(Credential::Owner, "analysis", |a| a.active_analysis())
        .unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].0, t);
    assert_eq!(incidents.len(), 1);
    assert_eq!(incidents[0].0, x);
    assert_eq!(incidents[0].1.activity_end_us, ts(3_000_000));
    assert_eq!(incidents[0].1.track_ids, vec![t]);
    assert_eq!(incidents[0].1.classes, vec![1, 2]);
}

#[test]
fn reconcile_with_nothing_active_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = add_camera(&mut c, &admin, "Hall");

    let before = c
        .read(Credential::Owner, "analysis", |a| a.revision())
        .unwrap();
    let mut unused_track = sample_track(&cam, 1_000_000, 2_000_000);
    unused_track.end_us = Some(ts(2_000_000));
    unused_track.end_reason = Some("server_restart".into());
    let mut unused_inc = sample_incident(&cam, 1_000_000, 2_000_000);
    unused_inc.end_us = Some(ts(2_000_000));

    c.authorized(Credential::Owner, "analysis", |a| {
        a.reconcile_analysis(
            vec![(id().unwrap(), unused_track)],
            vec![(id().unwrap(), unused_inc)],
        )
    })
    .unwrap();
    let after = c
        .read(Credential::Owner, "analysis", |a| a.revision())
        .unwrap();
    assert_eq!(after, before);
}

#[test]
fn empty_publish_writes_nothing_and_non_admin_is_forbidden() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = add_camera(&mut c, &admin, "Lobby");
    let viewer = issue_viewer(&mut c, &admin, &[(&cam, true, true)]);

    let before = c
        .read(Credential::Owner, "analysis", |a| a.revision())
        .unwrap();
    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![])
    })
    .unwrap();
    let after = c
        .read(Credential::Owner, "analysis", |a| a.revision())
        .unwrap();
    assert_eq!(after, before);

    assert!(matches!(
        c.authorized(bearer(&viewer), "local", |a| a.publish_analysis(vec![])),
        Err(Error::Rule("forbidden"))
    ));
    assert!(matches!(
        c.read(bearer(&viewer), "local", |a| a.active_analysis()),
        Err(Error::Rule("forbidden"))
    ));
    assert!(matches!(
        c.authorized(bearer(&viewer), "local", |a| {
            a.reconcile_analysis(vec![], vec![])
        }),
        Err(Error::Rule("forbidden"))
    ));
}

#[test]
fn reader_connection_publishes_and_advances_shared_journal_head() {
    let dir = tempfile::tempdir().unwrap();
    let mut main = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut main);
    let cam = add_camera(&mut main, &admin, "Back");

    let head = main.journal_head();
    let before = head.get();
    let mut publisher = main.reader().unwrap();

    let tid = id().unwrap();
    publisher
        .authorized(Credential::Owner, "analysis", |a| {
            a.publish_analysis(vec![AnalysisChange::TrackUpsert {
                id: tid.clone(),
                track: sample_track(&cam, 1_000_000, 2_000_000),
            }])
        })
        .unwrap();
    assert_eq!(head.get(), before + 1);

    let (tracks, _) = main
        .read(Credential::Owner, "analysis", |a| a.active_analysis())
        .unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].0, tid);
}

#[test]
fn hidden_camera_only_transactions_deliver_nothing_to_viewer() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam_a = add_camera(&mut c, &admin, "A");
    let cam_b = add_camera(&mut c, &admin, "B");
    let viewer_a = issue_viewer(&mut c, &admin, &[(&cam_a, true, false)]);

    let (generation, start_rev) = c
        .read(bearer(&viewer_a), "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();

    let tb = id().unwrap();
    let mut end_tb = sample_track(&cam_b, 1_000_000, 2_000_000);
    end_tb.end_us = Some(ts(2_000_000));
    end_tb.end_reason = Some("lost".into());

    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![AnalysisChange::TrackUpsert {
            id: tb.clone(),
            track: sample_track(&cam_b, 1_000_000, 2_000_000),
        }])
    })
    .unwrap();
    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![AnalysisChange::TrackEnd {
            id: tb,
            track: end_tb,
        }])
    })
    .unwrap();

    let events = collect_events(&mut c, bearer(&viewer_a), &generation, start_rev);
    assert!(events.is_empty());

    let null_rows: i64 = c
        .db
        .query_row(
            "SELECT count(*) FROM control_items WHERE kind IN ('track', 'incident') AND value IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(null_rows, 0);
}

#[test]
fn health_analysis_none_transitions_are_not_metrics_only() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = add_camera(&mut c, &admin, "Deck");

    let fixture: Value =
        serde_json::from_str(include_str!("../../sw-api/fixtures/health.json")).unwrap();
    let make_health = |analysis_state: Option<&str>, picture_us: i64| {
        let mut value = fixture["value"].clone();
        value["streams"]["main"]["state"] = "live".into();
        value["streams"]["main"]["last_picture_us"] = picture_us.into();
        let mut health: Health = serde_json::from_value(value).unwrap();
        health.analysis = analysis_state.map(|state| AnalysisHealth {
            state: state.into(),
            since_us: ts(1_000_000),
            delay_p95_us: Some(40_000u64.try_into().unwrap()),
            runs_per_s: 10.0,
            model: Some("rf-detr-small@2026.12.1".into()),
            dropped_writes: 0u64.try_into().unwrap(),
            slowed: None,
            failed_update: None,
            detector: None,
        });
        BTreeMap::from([(cam.clone(), health)])
    };

    let journal_change = |c: &Control, rev: u64| -> Value {
        let raw: String =
            c.db.query_row(
                "SELECT changes FROM control_journal WHERE revision = ?",
                [rev as i64],
                |r| r.get(0),
            )
            .unwrap();
        let mut changes: Vec<Value> = serde_json::from_str(&raw).unwrap();
        changes.remove(0)
    };

    // Initial None -> second None is metrics-only.
    c.authorized(Credential::Owner, "unix", |a| {
        a.publish_health(make_health(None, 1_000))
    })
    .unwrap();
    c.authorized(Credential::Owner, "unix", |a| {
        a.publish_health(make_health(None, 2_000))
    })
    .unwrap();
    let rev_none_2 = c.read(Credential::Owner, "unix", |a| a.revision()).unwrap();
    assert_eq!(journal_change(&c, rev_none_2)["_metrics"], true);

    // None -> Some("starting") is NOT metrics-only.
    c.authorized(Credential::Owner, "unix", |a| {
        a.publish_health(make_health(Some("starting"), 3_000))
    })
    .unwrap();
    let rev_start = c.read(Credential::Owner, "unix", |a| a.revision()).unwrap();
    assert!(journal_change(&c, rev_start).get("_metrics").is_none());

    // Some("starting") -> None is NOT metrics-only.
    c.authorized(Credential::Owner, "unix", |a| {
        a.publish_health(make_health(None, 4_000))
    })
    .unwrap();
    let rev_back_none = c.read(Credential::Owner, "unix", |a| a.revision()).unwrap();
    assert!(journal_change(&c, rev_back_none).get("_metrics").is_none());
}

/// An offline stream whose reason changes is a change of state for the mirror, not a metrics sample:
/// it is never folded into the metrics around it, its entry's version (the health ETag) advances, and `since_us` stays
/// as it was.
#[test]
fn offline_reason_and_recording_edges_are_not_metrics_only() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam = add_camera(&mut c, &admin, "Gate");

    let fixture: Value =
        serde_json::from_str(include_str!("../../sw-api/fixtures/health.json")).unwrap();
    let make_health = |reason: &str, recording: bool| {
        let mut value = fixture["value"].clone();
        value["streams"]["main"]["state"] = "offline".into();
        value["streams"]["main"]["since_us"] = 500.into();
        value["streams"]["main"]["offline_reason"] = reason.into();
        value["streams"]["main"]["recording"] = recording.into();
        let health: Health = serde_json::from_value(value).unwrap();
        BTreeMap::from([(cam.clone(), health)])
    };
    let journal_change = |c: &Control, rev: u64| -> Value {
        let raw: String =
            c.db.query_row(
                "SELECT changes FROM control_journal WHERE revision = ?",
                [rev as i64],
                |r| r.get(0),
            )
            .unwrap();
        let mut changes: Vec<Value> = serde_json::from_str(&raw).unwrap();
        changes.remove(0)
    };
    let publish = |c: &mut Control, reason: &str, recording: bool| {
        c.authorized(Credential::Owner, "unix", |a| {
            a.publish_health(make_health(reason, recording))
        })
        .unwrap();
        let rev = c.read(Credential::Owner, "unix", |a| a.revision()).unwrap();
        journal_change(c, rev)
    };

    publish(&mut c, "timed_out", false);
    let same = publish(&mut c, "timed_out", false);
    assert_eq!(same["_metrics"], true);
    let changed = publish(&mut c, "refused", false);
    assert!(changed.get("_metrics").is_none(), "{changed}");
    let main = &changed["entry"]["resource"]["data"]["streams"]["main"];
    assert_eq!(
        (main["offline_reason"].as_str(), main["since_us"].as_i64()),
        (Some("refused"), Some(500))
    );
    assert!(
        changed["entry"]["version"].as_u64() > same["entry"]["version"].as_u64(),
        "{same} then {changed}"
    );

    let started = publish(&mut c, "refused", true);
    assert!(started.get("_metrics").is_none(), "{started}");
    let stopped = publish(&mut c, "refused", false);
    assert!(stopped.get("_metrics").is_none(), "{stopped}");
}

#[test]
fn analysis_change_partial_eq() {
    let cam = id().unwrap();
    let tid = id().unwrap();
    let iid = id().unwrap();
    let t1 = sample_track(&cam, 1_000_000, 2_000_000);
    let mut t2 = t1.clone();
    t2.max_confidence = 60_000;

    let mut i1 = sample_incident(&cam, 1_000_000, 2_000_000);
    i1.snapshot = Some(sw_api::SnapshotRef {
        id: id().unwrap(),
        at_us: ts(1_500_000),
        widths: vec![320u64.try_into().unwrap()],
        subject: None,
    });
    let mut i2 = i1.clone();
    i2.motion_peak = Some(0.42);
    // A snapshot that gains a subject crop is a different incident value.
    let mut i3 = i1.clone();
    if let Some(snapshot) = i3.snapshot.as_mut() {
        snapshot.subject = Some(sw_api::SubjectCrop {
            region: sw_api::Region {
                x: 0.3,
                y: 0.3,
                width: 0.4,
                height: 0.4,
            },
            widths: vec![256u64.try_into().unwrap()],
        });
    }
    assert_ne!(
        AnalysisChange::IncidentUpsert {
            id: iid.clone(),
            incident: i1.clone(),
        },
        AnalysisChange::IncidentUpsert {
            id: iid.clone(),
            incident: i3,
        }
    );
    // So does one whose detector-ran marker changes.
    let mut i4 = i1.clone();
    i4.detector_ran = Some(false);
    assert_ne!(
        AnalysisChange::IncidentUpsert {
            id: iid.clone(),
            incident: i1.clone(),
        },
        AnalysisChange::IncidentUpsert {
            id: iid.clone(),
            incident: i4,
        }
    );

    assert_eq!(
        AnalysisChange::TrackUpsert {
            id: tid.clone(),
            track: t1.clone(),
        },
        AnalysisChange::TrackUpsert {
            id: tid.clone(),
            track: t1.clone(),
        }
    );
    assert_ne!(
        AnalysisChange::TrackUpsert {
            id: tid.clone(),
            track: t1.clone(),
        },
        AnalysisChange::TrackUpsert {
            id: tid.clone(),
            track: t2,
        }
    );
    assert_ne!(
        AnalysisChange::TrackUpsert {
            id: tid.clone(),
            track: t1.clone(),
        },
        AnalysisChange::TrackEnd { id: tid, track: t1 }
    );
    assert_eq!(
        AnalysisChange::IncidentUpsert {
            id: iid.clone(),
            incident: i1.clone(),
        },
        AnalysisChange::IncidentUpsert {
            id: iid.clone(),
            incident: i1.clone(),
        }
    );
    assert_ne!(
        AnalysisChange::IncidentUpsert {
            id: iid.clone(),
            incident: i1.clone(),
        },
        AnalysisChange::IncidentUpsert {
            id: iid.clone(),
            incident: i2,
        }
    );
    assert_ne!(
        AnalysisChange::IncidentUpsert {
            id: iid.clone(),
            incident: i1.clone(),
        },
        AnalysisChange::IncidentEnd {
            id: iid,
            incident: i1,
        }
    );
}

#[test]
fn upsert_cannot_change_camera() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam_a = add_camera(&mut c, &admin, "A");
    let cam_b = add_camera(&mut c, &admin, "B");

    let tid = id().unwrap();
    let iid = id().unwrap();
    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![
            AnalysisChange::TrackUpsert {
                id: tid.clone(),
                track: sample_track(&cam_a, 1_000_000, 2_000_000),
            },
            AnalysisChange::IncidentUpsert {
                id: iid.clone(),
                incident: sample_incident(&cam_a, 1_000_000, 2_000_000),
            },
        ])
    })
    .unwrap();
    let rev_before = c
        .read(Credential::Owner, "analysis", |a| a.revision())
        .unwrap();

    // Upsert T on B alongside another valid change fails the whole call.
    let extra = id().unwrap();
    let err = c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![
            AnalysisChange::TrackUpsert {
                id: extra.clone(),
                track: sample_track(&cam_a, 1_000_000, 2_000_000),
            },
            AnalysisChange::TrackUpsert {
                id: tid.clone(),
                track: sample_track(&cam_b, 1_000_000, 3_000_000),
            },
        ])
    });
    assert!(matches!(err, Err(Error::Rule("invalid_value"))));

    // Incident upsert on B is also refused.
    let err = c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![AnalysisChange::IncidentUpsert {
            id: iid.clone(),
            incident: sample_incident(&cam_b, 1_000_000, 3_000_000),
        }])
    });
    assert!(matches!(err, Err(Error::Rule("invalid_value"))));

    assert_eq!(
        c.read(Credential::Owner, "analysis", |a| a.revision())
            .unwrap(),
        rev_before
    );
    let (tracks, incidents) = c
        .read(Credential::Owner, "analysis", |a| a.active_analysis())
        .unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].0, tid);
    assert_eq!(tracks[0].1.camera_id, cam_a);
    assert_eq!(incidents.len(), 1);
    assert_eq!(incidents[0].0, iid);
    assert_eq!(incidents[0].1.camera_id, cam_a);
}

#[test]
fn end_cannot_change_camera() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam_a = add_camera(&mut c, &admin, "A");
    let cam_b = add_camera(&mut c, &admin, "B");

    let tid = id().unwrap();
    let iid = id().unwrap();
    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![
            AnalysisChange::TrackUpsert {
                id: tid.clone(),
                track: sample_track(&cam_a, 1_000_000, 2_000_000),
            },
            AnalysisChange::IncidentUpsert {
                id: iid.clone(),
                incident: sample_incident(&cam_a, 1_000_000, 2_000_000),
            },
        ])
    })
    .unwrap();
    let rev_before = c
        .read(Credential::Owner, "analysis", |a| a.revision())
        .unwrap();

    let mut wrong_track = sample_track(&cam_b, 1_000_000, 3_000_000);
    wrong_track.end_us = Some(ts(3_000_000));
    wrong_track.end_reason = Some("lost".into());
    let err = c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![AnalysisChange::TrackEnd {
            id: tid.clone(),
            track: wrong_track,
        }])
    });
    assert!(matches!(err, Err(Error::Rule("invalid_value"))));

    let mut wrong_incident = sample_incident(&cam_b, 1_000_000, 3_000_000);
    wrong_incident.end_us = Some(ts(3_000_000));
    let err = c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![AnalysisChange::IncidentEnd {
            id: iid.clone(),
            incident: wrong_incident,
        }])
    });
    assert!(matches!(err, Err(Error::Rule("invalid_value"))));

    assert_eq!(
        c.read(Credential::Owner, "analysis", |a| a.revision())
            .unwrap(),
        rev_before
    );
    let (tracks, incidents) = c
        .read(Credential::Owner, "analysis", |a| a.active_analysis())
        .unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].0, tid);
    assert_eq!(tracks[0].1.camera_id, cam_a);
    assert_eq!(incidents.len(), 1);
    assert_eq!(incidents[0].0, iid);
    assert_eq!(incidents[0].1.camera_id, cam_a);
}

#[test]
fn reconcile_ignores_supplied_value_with_wrong_camera() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let admin = bootstrap_admin(&mut c);
    let cam_a = add_camera(&mut c, &admin, "A");
    let cam_b = add_camera(&mut c, &admin, "B");
    let viewer_a = issue_viewer(&mut c, &admin, &[(&cam_a, true, false)]);
    let viewer_b = issue_viewer(&mut c, &admin, &[(&cam_b, true, false)]);

    let tid = id().unwrap();
    let iid = id().unwrap();
    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![
            AnalysisChange::TrackUpsert {
                id: tid.clone(),
                track: sample_track(&cam_a, 1_000_000, 22_000_000),
            },
            AnalysisChange::IncidentUpsert {
                id: iid.clone(),
                incident: sample_incident(&cam_a, 1_000_000, 50_000_000),
            },
        ])
    })
    .unwrap();

    let (gen_a, before_reconcile) = c
        .read(bearer(&viewer_a), "local", |a| {
            Ok((a.generation()?, a.revision()?))
        })
        .unwrap();
    let gen_b = c
        .read(bearer(&viewer_b), "local", |a| a.generation())
        .unwrap();

    let mut wrong_track = sample_track(&cam_b, 1_000_000, 30_000_000);
    wrong_track.end_us = Some(ts(30_000_000));
    wrong_track.end_reason = Some("lost".into());

    let mut wrong_incident = sample_incident(&cam_b, 1_000_000, 60_000_000);
    wrong_incident.end_us = Some(ts(70_000_000));

    c.authorized(Credential::Owner, "analysis", |a| {
        a.reconcile_analysis(
            vec![(tid.clone(), wrong_track)],
            vec![(iid.clone(), wrong_incident)],
        )
    })
    .unwrap();

    let (tracks, incidents) = c
        .read(Credential::Owner, "analysis", |a| a.active_analysis())
        .unwrap();
    assert!(tracks.is_empty());
    assert!(incidents.is_empty());

    let events_a = collect_events(&mut c, bearer(&viewer_a), &gen_a, before_reconcile);
    assert_eq!(events_a.len(), 1);
    let Event::Transaction { changes, .. } = &events_a[0] else {
        panic!("expected transaction, got {:?}", events_a[0]);
    };
    assert_eq!(changes.len(), 4);

    match &changes[0] {
        Change::Upsert { entry } => {
            assert_eq!(entry.id, tid);
            match &entry.resource {
                Resource::Track { data } => {
                    assert_eq!(data.camera_id, cam_a);
                    assert_eq!(data.end_us, Some(ts(22_000_000)));
                    assert_eq!(data.end_reason.as_deref(), Some("server_restart"));
                }
                other => panic!("expected terminal track upsert, got {other:?}"),
            }
        }
        other => panic!("expected upsert, got {other:?}"),
    }
    assert!(matches!(
        &changes[1],
        Change::Remove { kind, id } if kind == "track" && id == &tid
    ));
    match &changes[2] {
        Change::Upsert { entry } => {
            assert_eq!(entry.id, iid);
            match &entry.resource {
                Resource::Incident { data } => {
                    assert_eq!(data.camera_id, cam_a);
                    assert_eq!(data.end_us, Some(ts(50_000_000)));
                }
                other => panic!("expected terminal incident upsert, got {other:?}"),
            }
        }
        other => panic!("expected upsert, got {other:?}"),
    }
    assert!(matches!(
        &changes[3],
        Change::Remove { kind, id } if kind == "incident" && id == &iid
    ));

    let events_b = collect_events(&mut c, bearer(&viewer_b), &gen_b, before_reconcile);
    assert!(events_b.is_empty());
}

/// The end the journal published for each incident asked about, read back for the restart's
/// recovery once the entry is gone: an ended entry's terminal upsert, a single end published for an entry never
/// active (a motion incident's), and nothing for an entry still active or never published.
#[test]
fn published_incident_ends_reads_each_end_back_from_the_journal() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    let (x, y, z, never) = (id().unwrap(), id().unwrap(), id().unwrap(), id().unwrap());
    let mut x_end = sample_incident(&cam, 1_000_000, 11_000_000);
    x_end.end_us = Some(ts(16_000_000));
    let mut z_end = sample_incident(&cam, 2_000_000, 12_000_000);
    z_end.end_us = Some(ts(17_000_000));
    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![
            AnalysisChange::IncidentUpsert {
                id: x.clone(),
                incident: sample_incident(&cam, 1_000_000, 10_000_000),
            },
            AnalysisChange::IncidentUpsert {
                id: y.clone(),
                incident: sample_incident(&cam, 1_000_000, 10_000_000),
            },
        ])
    })
    .unwrap();
    c.authorized(Credential::Owner, "analysis", |a| {
        a.publish_analysis(vec![
            AnalysisChange::IncidentEnd {
                id: x.clone(),
                incident: x_end.clone(),
            },
            AnalysisChange::IncidentEnd {
                id: z.clone(),
                incident: z_end.clone(),
            },
        ])
    })
    .unwrap();
    let asked = [x.clone(), y, z.clone(), never].map(|i| (cam.clone(), i));
    let ends = c
        .read(Credential::Owner, "analysis", |a| {
            a.published_incident_ends(&asked)
        })
        .unwrap();
    let ends: BTreeMap<Id, Value> = ends
        .into_iter()
        .map(|(id, i)| (id, serde_json::to_value(i).unwrap()))
        .collect();
    assert_eq!(
        ends,
        BTreeMap::from([
            (x, serde_json::to_value(&x_end).unwrap()),
            (z, serde_json::to_value(&z_end).unwrap()),
        ])
    );
}

/// The last end published for an incident wins, within one transaction (two terminal upserts
/// for one incident in one revision) and across two revisions.
#[test]
fn published_incident_ends_takes_the_last_end() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cam = id().unwrap();
    let (within, across) = (id().unwrap(), id().unwrap());
    let end = |activity_end_us: i64| {
        let mut i = sample_incident(&cam, 1_000_000, activity_end_us);
        i.end_us = Some(ts(activity_end_us + 5_000_000));
        i
    };
    let publish = |c: &mut Control, changes: Vec<AnalysisChange>| {
        c.authorized(Credential::Owner, "analysis", |a| {
            a.publish_analysis(changes)
        })
        .unwrap();
    };
    publish(
        &mut c,
        vec![
            AnalysisChange::IncidentEnd {
                id: within.clone(),
                incident: end(11_000_000),
            },
            AnalysisChange::IncidentEnd {
                id: within.clone(),
                incident: end(12_000_000),
            },
            AnalysisChange::IncidentEnd {
                id: across.clone(),
                incident: end(13_000_000),
            },
        ],
    );
    publish(
        &mut c,
        vec![AnalysisChange::IncidentEnd {
            id: across.clone(),
            incident: end(14_000_000),
        }],
    );
    let asked = [(cam.clone(), within.clone()), (cam.clone(), across.clone())];
    let ends: BTreeMap<Id, i64> = c
        .read(Credential::Owner, "analysis", |a| {
            a.published_incident_ends(&asked)
        })
        .unwrap()
        .into_iter()
        .map(|(id, i)| (id, i64::from(i.activity_end_us)))
        .collect();
    assert_eq!(
        ends,
        BTreeMap::from([(within, 12_000_000), (across, 14_000_000)])
    );
}
