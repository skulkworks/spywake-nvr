//! Replays a camera's stored tracks through the track report and the incident grouping, to measure how parked
//! objects are treated: how many sent tracks (IDs) they get, how long they spend not stationary or with no track, how
//! many of their tracks are "moved", and how many incidents they open, and which incidents the other tracks open.
//!
//! The input is a JSON dump of one camera: `start_us`, `end_us`, and `tracks` and `incidents` as
//! `GET /cameras/{id}/tracks?samples=true` and `GET /incidents` return them (samples as `[t_us, x, y, w, h,
//! confidence]` in 16-bit fractions). Nothing here reaches a server; the dump is read from a file.
//!
//! ```text
//! cargo run -p sw-analysis --example still_replay -- DUMP.json --utc-offset -7 \
//!     --place 21:00-04:19@0.69,0.10,0.83,0.22 [--rules old|before|after|both|all] [--list]
//! ```
//!
//! Rule sets: `old` is the report before the still-objects package (no parts and wholes, no taking over of still
//! periods, movement on one weak match); `before` is the report before the still-tracks package (`refind_us` 0: every
//! tracker track is its own sent track); `after` is today's defaults. `both` runs `before` and `after`, `all` all three.
//! Each stored track is fed as one tracker track (key); the IDs the report sends are drawn fresh and mapped back with
//! `Report::track_of`, so a sent track is counted under the stored track of its first key.
//!
//! `--place FROM-TO@X0,Y0,X1,Y1` names a parked object: a track is "parked" when every sample's box centre lies in
//! that box and the track lives within that window of local time (TO the first such time at or after the dump's start,
//! FROM the last such time at or before TO; `--utc-offset` hours from UTC). Give it once per parked object.
//!
//! What the dump cannot give, and what the replay does instead:
//!
//! - It holds the tracker's output, not the detections, so the tracker is not run again: each stored sample is a
//!   matched detection at its time, and every sample at one time is one detector run. The report and incident rules
//!   are downstream of the tracker, so changing them does not change what the tracker would have done.
//! - Stored samples of a track the server held stationary are thinned to one per 5 s unless the box moved more than
//!   0.005. A skipped sample lies within 0.005 of the stored one before it, so it can neither start a
//!   still period nor move a track under either set of rules; it only leaves fewer runs to observe.
//! - Runs with no stored sample are unknown. An empty run is added every whole second, as the steady schedules' 1 Hz
//!   base runs would give (so a track kept unseen ends at `refind_us` even when nothing is detected), and the incident
//!   grouping is also ticked every second, as pictures would.
//! - A track ends 1 s after its last sample (the steady lifetime), and a server restart (tracks ending
//!   `server_restart`) ends every track, closes the open incident and starts a fresh report and grouping, as a
//!   restarted server does. A track is confirmed at its stored `confirmed_us`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::process::ExitCode;

use serde_json::Value;
use sw_analysis::member;
use sw_geom::{ClassCode, Rect, Us};
use sw_incident::{CloseReason, IncidentEvent, IncidentSettings, IncidentState, Incidents, Kind};
use sw_track::{
    report::{EndReason, Lifecycle, Report, ReportSettings, TrackState},
    tracker::{Detection, EndCause, Matched, TrackKey, TrackerUpdate},
};
use uuid::Uuid;

const SEC: Us = 1_000_000;
const ASPECT: f32 = 16.0 / 9.0;
const STRONG: f32 = 0.35;

struct Sample {
    at_us: Us,
    rect: Rect,
    confidence: f32,
}

struct Track {
    id: Uuid,
    class: ClassCode,
    confirmed_us: Option<Us>,
    moved_us: Option<Us>,
    stationary_since_us: Option<Us>,
    end_reason: Option<String>,
    samples: Vec<Sample>,
}

struct Place {
    from_us: Us,
    to_us: Us,
    area: [f32; 4],
}

struct Dump {
    start_us: Us,
    end_us: Us,
    tracks: Vec<Track>,
    pre_roll_us: Us,
    post_roll_us: Us,
    stored_object_incidents: usize,
}

#[derive(Default)]
struct Run {
    matched: Vec<(usize, usize)>,
    ended: Vec<usize>,
    restart: bool,
}

#[derive(Default)]
struct Outcome {
    /// Every replayed sent track's ID, and the stored track of its first key.
    ids: HashMap<Uuid, usize>,
    /// Per place: seconds within its window with 0, 1, and 2 or more live confirmed sent tracks there.
    place_count_s: Vec<[u32; 3]>,
    /// Per place: seconds with live confirmed sent tracks there, all of them kept unseen (with no key left).
    place_unseen_s: Vec<u32>,
    /// Per place: kept unseen tracks found again, and kept tracks ended at `refind_us` or by an overlapping track.
    place_refound: Vec<u32>,
    place_kept_timeout: Vec<u32>,
    place_kept_overlap: Vec<u32>,
    /// Per track (by its first key): replayed `moved_us`, and `stationary_since_us` at its end.
    moved: HashMap<usize, Option<Us>>,
    stationary_at_end: HashMap<usize, Option<Us>>,
    /// Per track: seconds live and confirmed, and of those seconds not stationary.
    live_s: HashMap<usize, u32>,
    moving_s: HashMap<usize, u32>,
    /// Per place: seconds with a live confirmed parked track, and of those seconds with one not stationary.
    place_live_s: Vec<u32>,
    place_unheld_s: Vec<u32>,
    incidents: Vec<IncidentState>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("still_replay: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut path = None;
    let mut offset_h: i64 = 0;
    let mut place_specs = Vec::new();
    let mut rules = String::from("both");
    let mut list = false;
    let mut moved_list = false;
    let mut trace_spec: Option<String> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--utc-offset" => {
                offset_h = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or("--utc-offset needs whole hours")?
            }
            "--place" => place_specs.push(args.next().ok_or("--place needs FROM-TO@X0,Y0,X1,Y1")?),
            "--rules" => rules = args.next().ok_or("--rules needs before, after or both")?,
            "--list" => list = true,
            "--moved" => moved_list = true,
            "--trace" => trace_spec = Some(args.next().ok_or("--trace needs FROM-TO")?),
            _ if path.is_none() => path = Some(arg),
            _ => return Err(format!("unexpected argument {arg}")),
        }
    }
    let path = path.ok_or("give the dump's path")?;
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    let json: Value = serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
    let dump = parse(&json)?;
    let offset_us = offset_h * 3_600 * SEC;
    let places = place_specs
        .iter()
        .map(|spec| parse_place(spec, dump.start_us, offset_us))
        .collect::<Result<Vec<_>, _>>()?;
    let trace = match trace_spec {
        Some(spec) => {
            let (from, to) = spec.split_once('-').ok_or("--trace needs FROM-TO")?;
            Some(window(from, to, dump.start_us, offset_us)?)
        }
        None => None,
    };
    let parked: Vec<Option<usize>> = dump.tracks.iter().map(|t| parked_in(t, &places)).collect();

    println!(
        "{}: {} tracks, {} stored object incidents, pre-roll {} s, post-roll {} s (from the stored incidents)",
        camera_name(&json),
        dump.tracks.len(),
        dump.stored_object_incidents,
        dump.pre_roll_us / SEC,
        dump.post_roll_us / SEC
    );
    // Old: before the still-objects package, which is today's with the part and whole rules, the taking over of
    // still periods, movement on two weak matches and the keeping of still tracks turned off. Before: before the
    // still-tracks package, today's with the keeping of still tracks turned off. Both also leave out the report's part
    // of the stillkeep package (break memory, the join trial and two strong boxes away), which came after them. After:
    // today's defaults. The tracker's still gate and hold play no part here: the tracker tracks are replayed as stored.
    let old = ReportSettings {
        part_inside: f32::INFINITY,
        remember_us: 0,
        moved_weak_samples: 1,
        refind_us: 0,
        remember_break_us: 0,
        join_trial: false,
        stationary_leave_samples: 1,
        ..ReportSettings::default()
    };
    let before = ReportSettings {
        refind_us: 0,
        remember_break_us: 0,
        join_trial: false,
        stationary_leave_samples: 1,
        ..ReportSettings::default()
    };
    let after = ReportSettings::default();
    let chosen: Vec<(&str, ReportSettings)> = match rules.as_str() {
        "old" => vec![("old", old)],
        "before" => vec![("before", before)],
        "after" => vec![("after", after)],
        "both" => vec![("before", before), ("after", after)],
        "all" => vec![("old", old), ("before", before), ("after", after)],
        other => return Err(format!("unknown rules {other}")),
    };
    for (name, settings) in chosen {
        let outcome = replay(&dump, settings, &places, &parked, trace, offset_us);
        report(name, &dump, &places, &parked, &outcome, offset_us, list);
        if moved_list {
            for (i, track) in dump.tracks.iter().enumerate() {
                if parked[i].is_none() {
                    continue;
                }
                if let Some(Some(at)) = outcome.moved.get(&i) {
                    println!(
                        "  moved {} {} after {:.1} s of {:.1} s",
                        hm(track.samples[0].at_us, offset_us),
                        &track.id.to_string()[30..],
                        (at - track.samples[0].at_us) as f64 / 1e6,
                        (track.samples[track.samples.len() - 1].at_us - track.samples[0].at_us)
                            as f64
                            / 1e6
                    );
                }
            }
        }
    }
    Ok(())
}

fn camera_name(json: &Value) -> String {
    json["camera"].as_str().unwrap_or("camera").to_owned()
}

fn frac(v: &Value) -> Result<f32, String> {
    v.as_u64()
        .map(|q| q as f32 / 65_535.0)
        .ok_or_else(|| format!("not a 16-bit fraction: {v}"))
}

fn opt_us(v: &Value) -> Option<Us> {
    v.as_i64()
}

fn parse(json: &Value) -> Result<Dump, String> {
    let start_us = json["start_us"].as_i64().ok_or("no start_us")?;
    let end_us = json["end_us"].as_i64().ok_or("no end_us")?;
    let mut tracks = Vec::new();
    for t in json["tracks"].as_array().ok_or("no tracks")? {
        let id = t["id"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or("a track without an id")?;
        let mut samples = Vec::new();
        for s in t["samples"].as_array().ok_or("a track without samples")? {
            let a = s.as_array().ok_or("a sample that is not an array")?;
            if a.len() != 6 {
                return Err("a sample without six values".into());
            }
            let rect = Rect::new(frac(&a[1])?, frac(&a[2])?, frac(&a[3])?, frac(&a[4])?)
                .map_err(|e| format!("bad box in {id}: {e}"))?;
            samples.push(Sample {
                at_us: a[0].as_i64().ok_or("a sample without a time")?,
                rect,
                confidence: frac(&a[5])?,
            });
        }
        samples.sort_by_key(|s| s.at_us);
        samples.dedup_by_key(|s| s.at_us);
        if samples.is_empty() {
            continue;
        }
        tracks.push(Track {
            id,
            class: t["class"]
                .as_u64()
                .and_then(|c| u16::try_from(c).ok())
                .ok_or("a track without a class")?,
            confirmed_us: opt_us(&t["confirmed_us"]),
            moved_us: opt_us(&t["moved_us"]),
            stationary_since_us: opt_us(&t["stationary_since_us"]),
            end_reason: t["end_reason"].as_str().map(str::to_owned),
            samples,
        });
    }
    let mut pre = HashMap::<Us, usize>::new();
    let mut post = HashMap::<Us, usize>::new();
    let mut stored_object_incidents = 0;
    for i in json["incidents"].as_array().ok_or("no incidents")? {
        if i["kind"].as_str() != Some("object") {
            continue;
        }
        stored_object_incidents += 1;
        if let (Some(s), Some(a)) = (opt_us(&i["start_us"]), opt_us(&i["activity_start_us"])) {
            *pre.entry(a - s).or_default() += 1;
        }
        if let (Some(e), Some(a)) = (opt_us(&i["end_us"]), opt_us(&i["activity_end_us"])) {
            *post.entry(e - a).or_default() += 1;
        }
    }
    let mode = |m: HashMap<Us, usize>| m.into_iter().max_by_key(|&(v, n)| (n, v)).map(|(v, _)| v);
    Ok(Dump {
        start_us,
        end_us,
        tracks,
        pre_roll_us: mode(pre).unwrap_or(5 * SEC),
        post_roll_us: mode(post).unwrap_or(10 * SEC),
        stored_object_incidents,
    })
}

/// `HH:MM` as the first instant at or after `start_us` with that local time.
fn local_time(hm: &str, start_us: Us, offset_us: Us) -> Result<Us, String> {
    let (h, m) = hm
        .split_once(':')
        .ok_or_else(|| format!("{hm} is not HH:MM"))?;
    let h: i64 = h.parse().map_err(|_| format!("{hm} is not HH:MM"))?;
    let m: i64 = m.parse().map_err(|_| format!("{hm} is not HH:MM"))?;
    if !(0..24).contains(&h) || !(0..60).contains(&m) {
        return Err(format!("{hm} is not HH:MM"));
    }
    let day = 86_400 * SEC;
    let local_start = start_us + offset_us;
    let midnight = local_start - local_start.rem_euclid(day);
    let mut at = midnight + (h * 3_600 + m * 60) * SEC;
    if at < local_start {
        at += day;
    }
    Ok(at - offset_us)
}

/// `FROM`-`TO` in local `HH:MM` as the first such window that ends at or after `start_us`: `TO` is the first instant
/// at or after the start with its time, and `FROM` the last one at or before `TO` with its time, so a window may open
/// before the dump does (21:00-04:19 over a dump from 21:20).
fn window(from: &str, to: &str, start_us: Us, offset_us: Us) -> Result<(Us, Us), String> {
    let to_us = local_time(to, start_us, offset_us)?;
    let mut from_us = local_time(from, start_us, offset_us)?;
    while from_us > to_us {
        from_us -= 86_400 * SEC;
    }
    Ok((from_us, to_us))
}

fn parse_place(spec: &str, start_us: Us, offset_us: Us) -> Result<Place, String> {
    let (times, area) = spec
        .split_once('@')
        .ok_or_else(|| format!("{spec}: no @"))?;
    let (from, to) = times
        .split_once('-')
        .ok_or_else(|| format!("{spec}: no FROM-TO"))?;
    let (from_us, to_us) = window(from, to, start_us, offset_us)?;
    let v: Vec<f32> = area
        .split(',')
        .map(|n| n.parse().map_err(|_| format!("{spec}: bad number {n}")))
        .collect::<Result<_, _>>()?;
    let area: [f32; 4] = v.try_into().map_err(|_| format!("{spec}: four numbers"))?;
    Ok(Place {
        from_us,
        to_us,
        area,
    })
}

fn parked_in(track: &Track, places: &[Place]) -> Option<usize> {
    let first = track.samples.first()?.at_us;
    let last = track.samples.last()?.at_us;
    places.iter().position(|p| {
        first >= p.from_us
            && last <= p.to_us
            && track.samples.iter().all(|s| {
                let c = s.rect.centre();
                c.x >= p.area[0] && c.x <= p.area[2] && c.y >= p.area[1] && c.y <= p.area[3]
            })
    })
}

fn incident_settings(dump: &Dump) -> IncidentSettings {
    IncidentSettings {
        pre_roll_us: dump.pre_roll_us,
        post_roll_us: dump.post_roll_us,
        max_len_us: 1_800 * SEC,
        motion_gap_us: 3 * SEC,
        motion_min_us: 2 * SEC,
        motion_max_us: 600 * SEC,
        activity_hold_us: 2 * SEC,
        motion_records: false,
        record_classes: sw_incident::RecordClasses::ANY,
    }
}

fn replay(
    dump: &Dump,
    settings: ReportSettings,
    places: &[Place],
    parked: &[Option<usize>],
    trace: Option<(Us, Us)>,
    trace_offset: Us,
) -> Outcome {
    // Restart instants: tracks ending server_restart whose last samples lie within 30 s of each other.
    let mut restart_lasts: Vec<Us> = dump
        .tracks
        .iter()
        .filter(|t| t.end_reason.as_deref() == Some("server_restart"))
        .filter_map(|t| t.samples.last().map(|s| s.at_us))
        .collect();
    restart_lasts.sort_unstable();
    let mut restarts: Vec<Us> = Vec::new();
    for last in restart_lasts {
        match restarts.last_mut() {
            Some(r) if last - *r <= 30 * SEC => *r = last,
            _ => restarts.push(last),
        }
    }
    let mut runs: BTreeMap<Us, Run> = BTreeMap::new();
    for r in &restarts {
        runs.entry(r + 1).or_default().restart = true;
    }
    for (ti, track) in dump.tracks.iter().enumerate() {
        for (si, s) in track.samples.iter().enumerate() {
            runs.entry(s.at_us).or_default().matched.push((ti, si));
        }
        let restarted = track.end_reason.as_deref() == Some("server_restart");
        if track.end_reason.is_some()
            && !restarted
            && let Some(last) = track.samples.last()
        {
            runs.entry(last.at_us + SEC).or_default().ended.push(ti);
        }
    }
    // A tick every second for the incident grouping and the time measures.
    let first_us = runs.keys().next().copied().unwrap_or(dump.start_us);
    let last_us = runs.keys().next_back().copied().unwrap_or(dump.end_us);
    let mut ticks = Vec::new();
    let mut t = first_us - first_us.rem_euclid(SEC) + SEC;
    while t <= last_us + 60 * SEC {
        ticks.push(t);
        t += SEC;
    }
    for &t in &ticks {
        runs.entry(t).or_default();
    }

    let mut out = Outcome {
        place_live_s: vec![0; places.len()],
        place_unheld_s: vec![0; places.len()],
        place_count_s: vec![[0; 3]; places.len()],
        place_unseen_s: vec![0; places.len()],
        place_refound: vec![0; places.len()],
        place_kept_timeout: vec![0; places.len()],
        place_kept_overlap: vec![0; places.len()],
        ..Outcome::default()
    };
    let mut report = Report::new(settings, ASPECT, Vec::new());
    let mut incidents = Incidents::new(incident_settings(dump));
    let mut by_id: HashMap<Uuid, usize> = HashMap::new();
    let mut next_track: u128 = 1 << 64;
    // The live keys (stored tracks) and the sent track each belongs to now.
    let mut key_id: HashMap<usize, Uuid> = HashMap::new();
    let mut open: HashMap<Uuid, IncidentState> = HashMap::new();

    let collect = |events: Vec<IncidentEvent>,
                   open: &mut HashMap<Uuid, IncidentState>,
                   out: &mut Outcome| {
        for ev in events {
            match ev {
                IncidentEvent::Opened(s) | IncidentEvent::Changed(s) if s.kind == Kind::Object => {
                    open.insert(s.id, s);
                }
                IncidentEvent::Closed(s) if s.kind == Kind::Object => {
                    open.remove(&s.id);
                    out.incidents.push(s);
                }
                _ => {}
            }
        }
    };
    let mut next_incident: u128 = 1;
    let mut incident_id = move || {
        next_incident += 1;
        Uuid::from_u128(next_incident)
    };

    let mut tick_iter = ticks.into_iter().peekable();
    let record_ended = |states: &[TrackState], by_id: &HashMap<Uuid, usize>, out: &mut Outcome| {
        for st in states {
            if let Some(&ti) = by_id.get(&st.id) {
                out.moved.insert(ti, st.moved_us);
                out.stationary_at_end.insert(ti, st.stationary_since_us);
            }
        }
    };
    for (&at_us, run) in &runs {
        while let Some(&tick) = tick_iter.peek() {
            if tick >= at_us {
                break;
            }
            tick_iter.next();
            for st in report.live() {
                let Some(&ti) = by_id.get(&st.id) else {
                    continue;
                };
                if st.confirmed_us.is_none() {
                    continue;
                }
                *out.live_s.entry(ti).or_default() += 1;
                if st.stationary_since_us.is_none() {
                    *out.moving_s.entry(ti).or_default() += 1;
                }
            }
            for (pi, p) in places.iter().enumerate() {
                let live: Vec<&TrackState> = report
                    .live()
                    .into_iter()
                    .filter(|st| {
                        st.confirmed_us.is_some()
                            && by_id.get(&st.id).and_then(|&ti| parked[ti]) == Some(pi)
                    })
                    .collect();
                if tick >= p.from_us && tick <= p.to_us {
                    out.place_count_s[pi][live.len().min(2)] += 1;
                }
                if !live.is_empty() {
                    out.place_live_s[pi] += 1;
                    if live.iter().any(|st| st.stationary_since_us.is_none()) {
                        out.place_unheld_s[pi] += 1;
                    }
                    if live
                        .iter()
                        .all(|st| !key_id.values().any(|id| *id == st.id))
                    {
                        out.place_unseen_s[pi] += 1;
                    }
                }
            }
            let events = incidents.tick(tick);
            collect(events, &mut open, &mut out);
        }
        if run.restart {
            let ended = report.end_all(at_us, EndReason::ServerRestart);
            let states: Vec<TrackState> = ended
                .lifecycle
                .into_iter()
                .filter_map(|l| match l {
                    Lifecycle::Ended(s) => Some(s),
                    _ => None,
                })
                .collect();
            record_ended(&states, &by_id, &mut out);
            let events = incidents.close_all(CloseReason::ServerRestart);
            collect(events, &mut open, &mut out);
            report = Report::new(settings, ASPECT, Vec::new());
            key_id.clear();
            incidents = Incidents::new(incident_settings(dump));
            continue;
        }
        let matched: Vec<Matched> = run
            .matched
            .iter()
            .map(|&(ti, si)| {
                let track = &dump.tracks[ti];
                let s = &track.samples[si];
                let confirmed = track.confirmed_us.is_some_and(|c| s.at_us >= c);
                Matched {
                    key: TrackKey(ti as u64),
                    detection: Detection {
                        rect: s.rect,
                        confidence: s.confidence,
                        class: track.class,
                    },
                    strong: s.confidence >= STRONG,
                    hits: if confirmed { 3 } else { 2 },
                }
            })
            .collect();
        let ended: Vec<(TrackKey, EndCause)> = run
            .ended
            .iter()
            .map(|&ti| (TrackKey(ti as u64), EndCause::Lost))
            .collect();
        let update = TrackerUpdate {
            at_us,
            matched,
            ended,
        };
        // A live track with no key left is kept unseen; it is found again if this run gives it a box.
        let kept: Vec<Uuid> = report
            .live()
            .into_iter()
            .map(|st| st.id)
            .filter(|id| !key_id.values().any(|k| k == id))
            .collect();
        let out_run = report.step(&update, &mut || {
            next_track += 1;
            Uuid::from_u128(next_track)
        });
        for &(ti, _) in &run.matched {
            if let Some(id) = report.track_of(TrackKey(ti as u64)) {
                by_id.entry(id).or_insert(ti);
                key_id.insert(ti, id);
            }
        }
        // A key parted at this run belongs to another track now, or to none until its next strong box.
        key_id.retain(|&ti, id| match report.track_of(TrackKey(ti as u64)) {
            Some(now) => {
                *id = now;
                true
            }
            None => false,
        });
        let place_of = |id: &Uuid| by_id.get(id).and_then(|&ti| parked[ti]);
        for id in &kept {
            let refound = report
                .live()
                .into_iter()
                .any(|st| st.id == *id && st.last_us == at_us);
            if let (true, Some(pi)) = (refound, place_of(id)) {
                out.place_refound[pi] += 1;
            }
        }
        for l in &out_run.lifecycle {
            if let Lifecycle::Ended(st) = l
                && kept.contains(&st.id)
                && let Some(pi) = place_of(&st.id)
            {
                if at_us - st.last_us >= settings.refind_us {
                    out.place_kept_timeout[pi] += 1;
                } else {
                    out.place_kept_overlap[pi] += 1;
                }
            }
        }
        if let Some((from, to)) = trace
            && at_us >= from
            && at_us <= to
        {
            for l in &out_run.lifecycle {
                let (kind, st) = match l {
                    Lifecycle::Started(s) => ("started", s),
                    Lifecycle::Confirmed(s) => ("confirmed", s),
                    Lifecycle::Changed(s) => ("changed", s),
                    Lifecycle::Ended(s) => ("ended", s),
                };
                let r = st.last_rect;
                println!(
                    "    {} {:>9} {} box {:.3}-{:.3} {:.3}-{:.3} moved {:?} still since {:?}",
                    hm(at_us, trace_offset),
                    kind,
                    &st.id.to_string()[30..],
                    r.x,
                    r.right(),
                    r.y,
                    r.bottom(),
                    st.moved_us.map(|m| (m - st.start_us) as f64 / 1e6),
                    st.stationary_since_us.map(|m| (m - at_us) as f64 / 1e6)
                );
            }
        }
        let states: Vec<TrackState> = out_run
            .lifecycle
            .into_iter()
            .filter_map(|l| match l {
                Lifecycle::Ended(s) => Some(s),
                _ => None,
            })
            .collect();
        record_ended(&states, &by_id, &mut out);
        let members: Vec<_> = report
            .live()
            .into_iter()
            .map(|track| member(track, report.seen(track.id)))
            .collect();
        let events = incidents.observe(at_us, &members, &mut incident_id);
        collect(events, &mut open, &mut out);
    }
    for st in report.live() {
        if let Some(&ti) = by_id.get(&st.id) {
            out.moved.insert(ti, st.moved_us);
            out.stationary_at_end.insert(ti, st.stationary_since_us);
        }
    }
    let events = incidents.close_all(CloseReason::ServerRestart);
    collect(events, &mut open, &mut out);
    out.ids = by_id;
    out
}

fn hm(us: Us, offset_us: Us) -> String {
    let s = (us + offset_us).rem_euclid(86_400 * SEC) / SEC;
    format!("{:02}:{:02}:{:02}", s / 3_600, s / 60 % 60, s % 60)
}

fn report(
    name: &str,
    dump: &Dump,
    places: &[Place],
    parked: &[Option<usize>],
    out: &Outcome,
    offset_us: Us,
    list: bool,
) {
    println!("\n== rules: {name}");
    let confirmed: Vec<usize> = (0..dump.tracks.len())
        .filter(|&i| dump.tracks[i].confirmed_us.is_some())
        .collect();
    if name != "after" {
        let moved_same = confirmed
            .iter()
            .filter(|&&i| {
                out.moved.get(&i).copied().flatten().is_some() == dump.tracks[i].moved_us.is_some()
            })
            .count();
        let moved_exact = confirmed
            .iter()
            .filter(|&&i| out.moved.get(&i).copied().flatten() == dump.tracks[i].moved_us)
            .count();
        let still_same = confirmed
            .iter()
            .filter(|&&i| {
                out.stationary_at_end.get(&i).copied().flatten().is_some()
                    == dump.tracks[i].stationary_since_us.is_some()
            })
            .count();
        println!(
            "fidelity against the stored tracks ({} confirmed): moved set or not {} ({} at the same time), \
             stationary at the end {}",
            confirmed.len(),
            moved_same,
            moved_exact,
            still_same
        );
    }
    for (pi, p) in places.iter().enumerate() {
        let tracks: Vec<usize> = confirmed
            .iter()
            .copied()
            .filter(|&i| parked[i] == Some(pi))
            .collect();
        let moved = tracks
            .iter()
            .filter(|&&i| out.moved.get(&i).copied().flatten().is_some())
            .count();
        let live: u32 = tracks
            .iter()
            .map(|i| out.live_s.get(i).copied().unwrap_or(0))
            .sum();
        let moving: u32 = tracks
            .iter()
            .map(|i| out.moving_s.get(i).copied().unwrap_or(0))
            .sum();
        let ids: HashSet<Uuid> = out
            .ids
            .iter()
            .filter(|&(_, &ti)| parked[ti] == Some(pi) && dump.tracks[ti].confirmed_us.is_some())
            .map(|(&id, _)| id)
            .collect();
        let opened = out
            .incidents
            .iter()
            .filter(|s| s.tracks.iter().any(|t| ids.contains(t)))
            .count();
        let only = out
            .incidents
            .iter()
            .filter(|s| s.tracks.iter().all(|t| ids.contains(t)))
            .count();
        println!(
            "place {} {}-{} [{:.3},{:.3},{:.3},{:.3}]: {} confirmed tracks, {} moved; track-seconds {} of which not \
             stationary {} ({:.0}%); seconds with a track there {} of which with one not stationary {} ({:.0}%); \
             incidents with a parked member {}, of parked tracks only {}",
            pi + 1,
            hm(p.from_us, offset_us),
            hm(p.to_us, offset_us),
            p.area[0],
            p.area[1],
            p.area[2],
            p.area[3],
            tracks.len(),
            moved,
            live,
            moving,
            pct(moving, live),
            out.place_live_s[pi],
            out.place_unheld_s[pi],
            pct(out.place_unheld_s[pi], out.place_live_s[pi]),
            opened,
            only
        );
        let [none, one, more] = out.place_count_s[pi];
        let hours = f64::from(none + one + more) / 3_600.0;
        println!(
            "    sent tracks (IDs) {} ({:.0} an hour), {} stored tracks joined into another's ID; seconds in the window \
             with no track {} ({:.1}%), one {} ({:.1}%), two or more {} ({:.1}%); seconds with only kept unseen \
             tracks {}; kept tracks found again {}, ended at refind_us {}, ended by an overlapping new track {}",
            ids.len(),
            ids.len() as f64 / hours.max(1e-9),
            tracks.len().saturating_sub(ids.len()),
            none,
            pct(none, none + one + more),
            one,
            pct(one, none + one + more),
            more,
            pct(more, none + one + more),
            out.place_unseen_s[pi],
            out.place_refound[pi],
            out.place_kept_timeout[pi],
            out.place_kept_overlap[pi]
        );
    }
    let parked_ids: HashSet<Uuid> = out
        .ids
        .iter()
        .filter(|&(_, &ti)| parked[ti].is_some())
        .map(|(&id, _)| id)
        .collect();
    let index = &out.ids;
    let others: Vec<&IncidentState> = out
        .incidents
        .iter()
        .filter(|s| s.tracks.iter().any(|t| !parked_ids.contains(t)))
        .collect();
    println!(
        "object incidents {}: of parked tracks only {}, with another track {}",
        out.incidents.len(),
        out.incidents.len() - others.len(),
        others.len()
    );
    let mut by_hour: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for s in &out.incidents {
        let parked_only = s.tracks.iter().all(|t| parked_ids.contains(t));
        let e = by_hour
            .entry(hm(s.start_us, offset_us)[..2].to_owned())
            .or_default();
        if parked_only {
            e.0 += 1;
        } else {
            e.1 += 1;
        }
    }
    let hours: Vec<String> = by_hour
        .iter()
        .map(|(h, (p, o))| format!("{h}h {p}+{o}"))
        .collect();
    println!("by start hour (parked only + other): {}", hours.join(", "));
    for s in out
        .incidents
        .iter()
        .filter(|s| list || s.tracks.iter().any(|t| !parked_ids.contains(t)))
    {
        let mut cx: f32 = 0.0;
        let mut cy: f32 = 0.0;
        let mut conf: f32 = 0.0;
        let mut n: f32 = 0.0;
        for t in &s.tracks {
            if let Some(track) = index.get(t).map(|&i| &dump.tracks[i]) {
                let c = track.samples[0].rect.centre();
                cx += c.x;
                cy += c.y;
                n += 1.0;
                conf = track
                    .samples
                    .iter()
                    .map(|s| s.confidence)
                    .fold(conf, f32::max);
            }
        }
        let parked_members = s.tracks.iter().filter(|t| parked_ids.contains(t)).count();
        println!(
            "  {} {:>5} s  tracks {:>3} (parked {:>3})  first centre {:.3},{:.3}  max confidence {:.2}  classes {:?}",
            hm(s.start_us, offset_us),
            (s.end_us.unwrap_or(s.start_us) - s.start_us) / SEC,
            s.tracks.len(),
            parked_members,
            cx / n.max(1.0),
            cy / n.max(1.0),
            conf,
            s.classes
        );
    }
}

fn pct(part: u32, whole: u32) -> f64 {
    if whole == 0 {
        0.0
    } else {
        100.0 * f64::from(part) / f64::from(whole)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Us = 3_600 * SEC;
    /// 2026-12-14 21:20:48 local at UTC-7, the start of both of the owner's dumps.
    const START: Us = 1_797_308_448 * SEC;
    const OFFSET: Us = -7 * HOUR;

    fn local(day: i64, h: i64, m: i64) -> Us {
        let local_start = START + OFFSET;
        let midnight = local_start - local_start.rem_euclid(24 * HOUR);
        midnight + day * 24 * HOUR + h * HOUR + m * 60 * SEC - OFFSET
    }

    #[test]
    fn a_time_is_the_first_at_or_after_the_start() {
        assert_eq!(local_time("21:30", START, OFFSET), Ok(local(0, 21, 30)));
        // 09:58 is 11 h 22 min before the start: the next morning, not the one before.
        assert_eq!(local_time("09:58", START, OFFSET), Ok(local(1, 9, 58)));
        assert_eq!(local_time("21:00", START, OFFSET), Ok(local(1, 21, 0)));
        assert!(local_time("24:00", START, OFFSET).is_err());
    }

    #[test]
    fn a_window_is_the_first_that_ends_after_the_start() {
        assert_eq!(
            window("09:58", "10:02", START, OFFSET),
            Ok((local(1, 9, 58), local(1, 10, 2)))
        );
        assert_eq!(
            window("21:00", "04:19", START, OFFSET),
            Ok((local(0, 21, 0), local(1, 4, 19)))
        );
        assert_eq!(
            window("02:20", "02:21", START, OFFSET),
            Ok((local(1, 2, 20), local(1, 2, 21)))
        );
        assert_eq!(
            window("21:00", "21:30", START, OFFSET),
            Ok((local(0, 21, 0), local(0, 21, 30)))
        );
    }
}
