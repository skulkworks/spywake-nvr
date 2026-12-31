//! Tracks on live lanes across the socket, against the server's stand-in analysis (`SW_TEST_FAKE_TRACKS`, a test
//! hook in `sw-serve`) until the analysis runtime runs inside the server: one person box per sub-stream picture,
//! at that picture's time, a new track every 20 pictures.
use super::Service;
use super::review1::{footage_bytes, media_path, media_record, next_text, timeout};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use sw_wire::{Payload, TrackOp};

/// One Tracks record's entries: track id, and true for measured or false for end.
type Entries = Vec<([u8; 16], bool)>;

#[derive(Default)]
struct Lane {
    epoch: u32,
    timing: Option<(u32, u32)>,
    /// Pictures sent in the current epoch, the reset key included.
    pictures: usize,
    last_track_us: Option<i64>,
    /// (sample time, entries) of every Tracks record after a seed.
    records: Vec<(i64, Entries)>,
    ended: BTreeSet<[u8; 16]>,
    /// An operation 3 was seen in any epoch.
    saw_end: bool,
}

#[test]
#[ignore = "starts the synthetic RTSP camera simulator"]
fn live_lanes_carry_tracks_after_their_reset_key_and_only_when_asked() {
    let sim = super::api::Simulator::new(1);
    let mut s = Service::with_env(&[("SW_TEST_FAKE_TRACKS", "sub")]);
    let (_, owner) = s.owner();
    // A camera added through the API, so its archive name is its id: the stand-in analysis finds its pictures by
    // the id lanes look cameras up by.
    let id = "00000000-0000-4000-8000-0000000000d7";
    let base = format!("rtsp://127.0.0.1:{}/cam01", sim.port);
    let r = s.request(
        "PUT",
        &format!("/v0/cameras/{id}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Gate","enabled":true,"endpoints":{"main":format!("{base}/main"),"sub":format!("{base}/sub")},"settings":{"main":[],"sub":[]}})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(40);
    while footage_bytes(&s) == 0 {
        assert!(std::time::Instant::now() < deadline, "no footage written");
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let lane = |n: u16, stream: &str, tracks: bool| json!({"lane":n,"camera_id":id,"stream":stream,"source":{"kind":"live"},"tracks":tracks,"codecs":["avc","hevc"]});
    // The analysed stream with tracks, the same without, and the other stream (same view) with tracks.
    let set =
        json!({"request":1,"lanes":[lane(1,"sub",true),lane(2,"sub",false),lane(3,"main",true)]});
    let instance = s.key();
    let mut w = s.socket(&media_path(&instance, "live", &set), &owner, "sw.media.v0");
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    let mut lanes: BTreeMap<u16, Lane> = BTreeMap::new();
    let mut read = 0;
    while lanes.get(&1).is_none_or(|l| l.records.len() < 60)
        || lanes.get(&3).is_none_or(|l| l.records.len() < 60)
    {
        read += 1;
        assert!(read < 20_000, "too few track records");
        let record = media_record(&mut w);
        let l = lanes.entry(record.lane).or_default();
        match record.payload {
            Payload::Sound(_) => panic!("sound on a lane that did not ask"),
            Payload::Timing {
                detector_period_us,
                analysis_delay_us,
            } => {
                assert!(record.epoch > l.epoch);
                l.epoch = record.epoch;
                l.timing = Some((detector_period_us, analysis_delay_us));
                l.pictures = 0;
                l.last_track_us = None;
                l.ended.clear();
                let expected = if record.lane == 2 {
                    (0, 0)
                } else {
                    (100_000, 120_000)
                };
                assert_eq!((detector_period_us, analysis_delay_us), expected);
            }
            Payload::Picture(p) => {
                assert_eq!(record.epoch, l.epoch);
                assert_eq!(p.reset, l.pictures == 0, "a reset key opens each epoch");
                l.pictures += 1;
            }
            Payload::Tracks { sample_us, entries } => {
                assert_ne!(record.lane, 2, "tracks on a lane that did not ask");
                assert_eq!(record.epoch, l.epoch, "tracks before their epoch's Timing");
                assert!(l.pictures > 0, "tracks before the reset key");
                assert!(
                    l.last_track_us.is_none_or(|t| t <= sample_us),
                    "track time went back"
                );
                l.last_track_us = Some(sample_us);
                // Track records take turns with pictures, so a batch may arrive before a picture of its time that
                // is still queued (the client queues it); docs/api.md asks only that times never go back, as checked.
                let mut seen = Vec::new();
                for t in entries {
                    match t.op {
                        TrackOp::Measured(b) => {
                            assert!(!l.ended.contains(&t.id), "an ended track measured again");
                            assert_eq!(b.class, 1);
                            seen.push((t.id, true));
                        }
                        TrackOp::End => {
                            l.ended.insert(t.id);
                            l.saw_end = true;
                            seen.push((t.id, false));
                        }
                        other => panic!("operation {other:?} from a v1 server"),
                    }
                }
                l.records.push((sample_us, seen));
            }
        }
    }
    let lane1 = &lanes[&1];
    assert!(
        lanes
            .get(&2)
            .is_some_and(|l| l.pictures > 0 && l.records.is_empty())
    );
    assert!(lane1.saw_end, "no operation 3 in 60 records");
    // The main lane carries the sub stream's boxes at the same sample times (zero offset, same view).
    let on1: BTreeMap<i64, &Entries> = lane1.records.iter().map(|(t, e)| (*t, e)).collect();
    let common = lanes[&3]
        .records
        .iter()
        .filter(|(t, e)| on1.get(t).is_some_and(|e1| *e1 == e))
        .count();
    assert!(
        common >= 30,
        "only {common} records the same on both streams"
    );
}
