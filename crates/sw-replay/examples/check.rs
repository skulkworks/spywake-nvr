//! An unchanged replay against what is stored, for every camera of a store: `check DB FROM_US TO_US`. Prints JSON, with
//! what differs and how long it took. Reads the database only.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Instant;

use sw_analysis_store::StoreReader;
use sw_incident::{IncidentSettings, RecordClasses};
use sw_replay::{Day, How, Unknown, regroup};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [db, from, to] = args.as_slice() else {
        return Err("check DB FROM_US TO_US".into());
    };
    let (from, to): (i64, i64) = (from.parse()?, to.parse()?);
    let reader = StoreReader::open(Path::new(db), Path::new("/nonexistent"))?;
    // The events' own pre-roll and post-roll, which is what the camera had.
    let all = reader.incidents(&sw_analysis_store::IncidentQuery {
        start_us: Some(from),
        end_us: Some(to),
        kinds: vec!["object".into()],
        ..Default::default()
    })?;
    let mut rolls = BTreeMap::new();
    for r in all
        .0
        .iter()
        .filter(|r| r.row.end_reason.as_deref() == Some("ended"))
    {
        let post = r.row.end_us.unwrap_or(0) - r.row.activity_end_us;
        rolls.insert(
            r.row.camera.clone(),
            (r.row.activity_start_us - r.row.start_us, post),
        );
    }
    for (camera, (pre, post)) in rolls {
        let t = Instant::now();
        let day = Day::new(reader.day(&camera, from, to)?, 0.35);
        let read = t.elapsed();
        let how = How::as_it_was(IncidentSettings {
            pre_roll_us: pre,
            post_roll_us: post,
            max_len_us: 1_800_000_000,
            motion_gap_us: 3_000_000,
            motion_min_us: 2_000_000,
            motion_max_us: 600_000_000,
            activity_hold_us: 2_000_000,
            motion_records: false,
            record_classes: RecordClasses::ANY,
        });
        let t = Instant::now();
        let got = regroup(&day, &how, Unknown::Passes);
        let took = t.elapsed();
        let tracks = |v: &[uuid::Uuid]| v.iter().copied().collect::<BTreeSet<_>>();
        let got: Vec<_> = got
            .iter()
            .map(|e| &e.state)
            .filter(|s| s.activity_start_us >= from && s.activity_start_us < to)
            .map(|s| {
                (
                    (s.start_us, s.activity_start_us, s.activity_end_us, s.end_us),
                    tracks(&s.tracks),
                    s.classes.clone(),
                    s.zones.iter().map(|z| z.to_string()).collect::<Vec<_>>(),
                )
            })
            .collect();
        let want: Vec<_> = day
            .stored
            .iter()
            .filter(|s| s.kind == "object")
            .map(|s| {
                (
                    (s.start_us, s.activity_start_us, s.activity_end_us, s.end_us),
                    tracks(&s.tracks),
                    s.classes.iter().map(|c| c.0).collect::<Vec<_>>(),
                    s.zones.clone(),
                )
            })
            .collect();
        let differ: Vec<String> = want
            .iter()
            .filter(|w| !got.contains(w))
            .map(|w| format!("\"stored {:?} {:?}\"", w.0, w.2))
            .chain(
                got.iter()
                    .filter(|g| !want.contains(g))
                    .map(|g| format!("\"replayed {:?} {:?}\"", g.0, g.2)),
            )
            .collect();
        println!(
            "{{\"camera\":\"{}\",\"stored\":{},\"same\":{},\"differ\":[{}],\"tracks\":{},\"samples\":{},\"breaks\":{},\"read_ms\":{:.1},\"replay_ms\":{:.1}}}",
            &camera[..8.min(camera.len())],
            want.len(),
            want.iter().filter(|w| got.contains(w)).count(),
            differ.join(","),
            day.tracks.len(),
            day.tracks.iter().map(|t| t.samples.len()).sum::<usize>(),
            day.breaks.len(),
            read.as_secs_f64() * 1e3,
            took.as_secs_f64() * 1e3,
        );
    }
    Ok(())
}
