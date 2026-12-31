//! Provisional loopback measurements. Every fixture and generated archive is owned by a TempDir.
use super::{Service, api, media_socket, ws_json};
use serde_json::{Value, json};
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
const DAY_CAMERA: &str = "eeeeeeee-0000-4000-8000-000000000050";
const MAIN_CAMERA: &str = "eeeeeeee-0000-4000-8000-000000000051";
fn load() -> Vec<f64> {
    let mut load = [0.; 3];
    // getloadavg writes at most three doubles into this stack allocation.
    assert_eq!(unsafe { libc::getloadavg(load.as_mut_ptr(), 3) }, 3);
    load.to_vec()
}
fn metric(value: Value) -> Value {
    json!({"value":value,"load_1_5_15":load()})
}
fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.
}
fn stats(mut samples: Vec<f64>) -> Value {
    samples.sort_by(f64::total_cmp);
    json!({"samples":samples.len(),"median":samples[samples.len()/2],"p95":samples[(samples.len()*95).div_ceil(100)-1],"max":samples.last()})
}
fn write(w: &mut api::Ws, v: Value) {
    w.send(tungstenite::Message::text(v.to_string())).unwrap();
}
fn live(s: &Service, auth: &str, ids: &[String], count: usize, instance: &str) -> (api::Ws, f64) {
    let lanes=(0..count).map(|i|json!({"lane":i+1,"camera_id":ids[i%ids.len()],"stream":if i%2==0{"sub"}else{"main"},"source":{"kind":"live"},"tracks":false,"codecs":["avc","hevc"]})).collect::<Vec<_>>();
    let mut w = media_socket(s, auth, "live", &json!({"request":1,"lanes":[]}), instance);
    ws_json(&mut w);
    let start = Instant::now();
    write(
        &mut w,
        json!({"type":"subscribe","request":2,"lanes":lanes}),
    );
    assert_eq!(ws_json(&mut w)["type"], "accepted");
    loop {
        let msg = w.read().unwrap();
        if msg.is_binary()
            && matches!(sw_wire::Record::decode(msg.into_data()).unwrap().payload,sw_wire::Payload::Picture(p) if p.reset)
        {
            break;
        }
    }
    (w, ms(start))
}
fn day(s: &Service) -> (i64, i64, i64) {
    copies(s, "sub", DAY_CAMERA, 86_400_000_000)
}
/// An archive for `camera`'s main stream that repeats the longest clean recorded segment of the simulator's `profile`
/// streams back to back until it spans `span_us`. Returns its start, end and picture count.
fn copies(s: &Service, profile: &str, camera: &str, span_us: i64) -> (i64, i64, i64) {
    use rusqlite::{Connection, params};
    let root = s.dir.path().join("footage");
    let mut db = Connection::open(s.dir.path().join("index.db")).unwrap();
    let (source,path,wall,end):(i64,String,i64,i64)=db.query_row("SELECT id,path,wall,end_us FROM segments WHERE stream LIKE 'cam%/'||?1 AND clean=1 AND end_us>wall+1000000 ORDER BY end_us-wall DESC LIMIT 1",[profile],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    let (count, first): (i64, i64) = db
        .query_row(
            "SELECT count(*),min(seq) FROM frames WHERE segment=?",
            [source],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let span = end - wall;
    let n = (span_us + span - 1) / span;
    let base = end - n * span;
    let stream = format!("{camera}/main");
    for chunk in (0..n).step_by(100) {
        let tx = db.transaction().unwrap();
        for i in chunk..(chunk + 100).min(n) {
            let start = base + i * span;
            let date = time::OffsetDateTime::from_unix_timestamp(start / 1_000_000)
                .unwrap()
                .date()
                .to_string();
            let rel = format!("{stream}/{date}/{start}_0~s{}.mp4", i * count);
            let dest = root.join(&rel);
            fs::create_dir_all(dest.parent().unwrap()).unwrap();
            fs::hard_link(root.join(&path), &dest).unwrap();
            tx.execute("INSERT INTO segments(stream,path,wall,rtp,bytes,clean,end_us,format_id,incident) SELECT ?1,?2,?3,rtp,bytes,1,?4,format_id,0 FROM segments WHERE id=?5",params![stream,rel,start,start+span,source]).unwrap();
            tx.execute("INSERT INTO frames(segment,off,size,tick,wall,duration,key,seq,byte_end) SELECT ?1,off,size,tick,wall+?2,duration,key,seq+?3,byte_end FROM frames WHERE segment=?4",params![tx.last_insert_rowid(),start-wall,i*count-first,source]).unwrap();
        }
        tx.commit().unwrap();
    }
    (base, end, n * count)
}
/// The server's processor use, in percent of one core, sampled once a second `n` times.
fn cpu(s: &Service, auth: &str, n: usize) -> Vec<f64> {
    (0..n)
        .map(|_| {
            std::thread::sleep(Duration::from_secs(1));
            let r = s.request("GET", "/v0/status", &[("Authorization", auth)], None);
            r.json["cpu_percent"].as_f64().unwrap()
        })
        .collect()
}
fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}
/// Time to build `count` picture records of `size` bytes each, as the server does once per viewer for each picture.
fn copy_seconds(count: usize, size: usize) -> f64 {
    let data: sw_wire::Picture = sw_wire::Picture {
        sequence: 1,
        pts_us: 1_700_000_000_000_000,
        dts_us: 1_700_000_000_000_000,
        arrival_us: 1_700_000_000_000_000,
        capture_us: None,
        age_us: 0,
        key: false,
        reset: false,
        still: false,
        live_edge: true,
        codec: sw_wire::Codec::Hevc,
        width: 1920,
        height: 1080,
        config: Vec::new().into(),
        data: vec![7u8; size.max(1)].into(),
    };
    let options = sw_wire::LaneOptions {
        avc: true,
        hevc: true,
        ..Default::default()
    };
    let t = Instant::now();
    for _ in 0..count {
        let record = sw_wire::Record {
            lane: 1,
            epoch: 1,
            payload: sw_wire::Payload::Picture(data.clone()),
        };
        std::hint::black_box(record.encode_for(options).unwrap());
    }
    t.elapsed().as_secs_f64()
}
/// Twenty viewers, four on each of five devices, each watching all ten main streams live. Each picture is copied once per
/// viewer; this measures what that costs.
fn fan_out(s: &mut Service, auth: &str, ids: &[String]) -> Value {
    use std::sync::atomic::AtomicU64;
    let idle = cpu(s, auth, 5);
    // The owner's device and four more: a source address may redeem five invitations, and the owner used one.
    let mut devices = vec![auth.to_owned()];
    devices.extend((0..4).map(|_| super::review1::admin_device(s, auth)));
    let stop = Arc::new(AtomicBool::new(false));
    let records = Arc::new(AtomicU64::new(0));
    let bytes = Arc::new(AtomicU64::new(0));
    let mut readers = vec![];
    for viewer in 0..20 {
        let lanes = ids
            .iter()
            .take(10)
            .enumerate()
            .map(|(i, id)| json!({"lane":i+1,"camera_id":id,"stream":"main","source":{"kind":"live"},"tracks":false,"codecs":["avc","hevc"]}))
            .collect::<Vec<_>>();
        let instance = s.key();
        let mut w = media_socket(
            s,
            &devices[viewer / 4],
            "live",
            &json!({"request":1,"lanes":lanes}),
            &instance,
        );
        assert_eq!(ws_json(&mut w)["type"], "accepted");
        let (stop, records, bytes) = (stop.clone(), records.clone(), bytes.clone());
        readers.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let Ok(msg) = w.read() else { break };
                if msg.is_binary() {
                    records.fetch_add(1, Ordering::Relaxed);
                    bytes.fetch_add(msg.len() as u64, Ordering::Relaxed);
                }
            }
        }));
    }
    std::thread::sleep(Duration::from_secs(2));
    let (r0, b0, t) = (
        records.load(Ordering::Relaxed),
        bytes.load(Ordering::Relaxed),
        Instant::now(),
    );
    let busy = cpu(s, auth, 5);
    let seconds = t.elapsed().as_secs_f64();
    let per_second = (records.load(Ordering::Relaxed) - r0) as f64 / seconds;
    let bytes_per_second = (bytes.load(Ordering::Relaxed) - b0) as f64 / seconds;
    stop.store(true, Ordering::Relaxed);
    for r in readers {
        let _ = r.join();
    }
    let size = (bytes_per_second / per_second.max(1.)) as usize;
    let copy = copy_seconds(per_second as usize, size);
    json!({"viewers":20,"main_streams":10,"cpu_percent_one_core_recording_only":stats(idle.clone()),
        "cpu_percent_one_core_with_viewers":stats(busy.clone()),"added_cpu_percent_one_core":median(busy)-median(idle),
        "records_per_second":per_second,"bytes_per_second":bytes_per_second,"mean_record_bytes":size,
        "copy_cpu_percent_one_core":copy*100.})
}
/// One viewer playing `camera`'s recorded main stream at normal speed for ten seconds, granting credit as the
/// pictures' own times pass. Returns the server's processor use before and during, and what was delivered.
fn paced_play(s: &mut Service, auth: &str, camera: &str, base: i64, end: i64) -> Value {
    let idle = cpu(s, auth, 5);
    let instance = s.key();
    let mut w = media_socket(
        s,
        auth,
        "archive",
        &json!({"request":1,"lanes":[{"lane":1,"camera_id":camera,"stream":"main","source":{"kind":"recorded","range":{"start_us":base,"end_us":end}},"tracks":false,"codecs":["avc","hevc"]}]}),
        &instance,
    );
    assert_eq!(ws_json(&mut w)["type"], "accepted");
    write(
        &mut w,
        json!({"type":"playback","lane":1,"request":2,"action":{"op":"play","at_us":base + 1_000_000,"rate_quarters":4}}),
    );
    let r = ws_json(&mut w);
    assert_eq!(r["type"], "positioned", "{r}");
    let start = Instant::now();
    let mut seq = 2;
    let (mut outstanding, mut replies, mut pictures, mut bytes) = (0u64, 0u64, 0u64, 0u64);
    let mut first: Option<i64> = None;
    let mut last = 0i64;
    let mut busy = vec![];
    let mut sampled = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        let ahead = first.is_none_or(|f| last - f <= start.elapsed().as_micros() as i64 + 200_000);
        if outstanding == 0 && replies == 0 && ahead {
            seq += 1;
            write(
                &mut w,
                json!({"type":"playback","lane":1,"request":seq,"action":{"op":"credit","for_request":2,"pictures":4}}),
            );
            outstanding += 4;
            replies += 1;
        }
        if outstanding == 0 && replies == 0 {
            std::thread::sleep(Duration::from_millis(5));
        } else {
            let msg = w.read().unwrap();
            if msg.is_binary() {
                bytes += msg.len() as u64;
                if let sw_wire::Payload::Picture(p) =
                    sw_wire::Record::decode(msg.into_data()).unwrap().payload
                {
                    outstanding = outstanding.saturating_sub(1);
                    pictures += 1;
                    first.get_or_insert(p.pts_us);
                    last = p.pts_us;
                }
            } else if msg.is_text() {
                let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
                // Anything but a credit's acceptance or a gap (a rejection, the lane closing) would stall the loop.
                match v["type"].as_str() {
                    Some("accepted") => replies -= 1,
                    Some("gap") => {}
                    _ => panic!("unexpected reply during paced play: {v}"),
                }
            }
        }
        if sampled.elapsed() >= Duration::from_secs(1) {
            sampled = Instant::now();
            let r = s.request("GET", "/v0/status", &[("Authorization", auth)], None);
            busy.push(r.json["cpu_percent"].as_f64().unwrap());
        }
    }
    let seconds = start.elapsed().as_secs_f64();
    json!({"cpu_percent_one_core_idle":stats(idle.clone()),"cpu_percent_one_core_playing":stats(busy.clone()),
        "added_cpu_percent_one_core":median(busy)-median(idle),"pictures_per_second":pictures as f64/seconds,
        "bytes_per_second":bytes as f64/seconds,"footage_seconds_played":(last-first.unwrap_or(last)) as f64/1e6})
}
fn wall_us() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as i64
}
/// The live lane's pictures as (pts_us, sequence, server clock when received), read on their own thread.
fn live_pictures(mut w: api::Ws) -> std::sync::mpsc::Receiver<(i64, u64, i64)> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(msg) = w.read() {
            if msg.is_binary()
                && let Ok(record) = sw_wire::Record::decode(msg.into_data())
                && let sw_wire::Payload::Picture(p) = record.payload
                && tx.send((p.pts_us, p.sequence, wall_us())).is_err()
            {
                break;
            }
        }
    });
    rx
}
/// The seam between live and recorded, on `camera`'s main stream while it records. Times are on one clock:
/// the server and the client share this machine's, and a picture's pts_us is its arrival on the server's timeline.
/// - arrival to playable: from a live picture's pts_us until a new recorded binding seeks exactly onto it. Attempts
///   start once the live lane delivers the picture, so this includes live delivery, reported as live_delivery_ms.
/// - archive upgrade to first picture: from opening the TLS connection of a new archive socket, with its binding in
///   the upgrade, through play and one credit, to the first picture.
/// - following edge: from pts_us to the delivery of each live_edge picture of a following binding.
fn seam(s: &mut Service, auth: &str, camera: &str) -> Value {
    let recorded = |lane: u64, start: i64, end: i64, follow: bool| json!({"lane":lane,"camera_id":camera,"stream":"main","source":{"kind":"recorded","range":{"start_us":start,"end_us":end},"follow":follow},"tracks":false,"codecs":["avc","hevc"]});
    let live_instance = s.key();
    let archive_instance = s.key();
    let mut live = media_socket(
        s,
        auth,
        "live",
        &json!({"request":1,"lanes":[{"lane":1,"camera_id":camera,"stream":"main","source":{"kind":"live"},"tracks":false,"codecs":["avc","hevc"]}]}),
        &live_instance,
    );
    assert_eq!(ws_json(&mut live)["type"], "accepted");
    let pictures = live_pictures(live);
    let mut archive = media_socket(
        s,
        auth,
        "archive",
        &json!({"request":1,"lanes":[]}),
        &archive_instance,
    );
    assert_eq!(ws_json(&mut archive)["type"], "accepted");
    let (mut playable, mut live_delivery) = (vec![], vec![]);
    let (mut attempts, mut request, mut lane) = (0u64, 1u64, 1u64);
    for _ in 0..20 {
        // Each attempt costs two commands of the socket's 64 a second; the pause keeps the bucket full.
        std::thread::sleep(Duration::from_millis(500));
        while pictures.try_recv().is_ok() {}
        let (pts, sequence, received) = pictures.recv().unwrap();
        live_delivery.push((received - pts) as f64 / 1000.);
        loop {
            attempts += 1;
            // A new lane number each time, so every attempt is a new binding.
            lane = 3 - lane;
            request += 1;
            write(
                &mut archive,
                json!({"type":"subscribe","request":request,"lanes":[recorded(lane, pts - 1_000_000, pts + 1_000_000, false)]}),
            );
            let r = ws_json(&mut archive);
            assert_eq!(r["type"], "accepted", "{r}");
            request += 1;
            write(
                &mut archive,
                json!({"type":"playback","lane":lane,"request":request,"action":{"op":"seek","at_us":pts}}),
            );
            let r = ws_json(&mut archive);
            if r["type"] == "positioned" && r["sequence"] == sequence {
                break;
            }
        }
        playable.push((wall_us() - pts) as f64 / 1000.);
    }
    drop(archive);
    let mut first = vec![];
    for _ in 0..10 {
        let start = wall_us() - 20_000_000;
        let t = Instant::now();
        let mut w = media_socket(
            s,
            auth,
            "archive",
            &json!({"request":1,"lanes":[recorded(1, start, start + 10_000_000, false)]}),
            &archive_instance,
        );
        assert_eq!(ws_json(&mut w)["type"], "accepted");
        write(
            &mut w,
            json!({"type":"playback","lane":1,"request":2,"action":{"op":"play","at_us":start,"rate_quarters":4}}),
        );
        write(
            &mut w,
            json!({"type":"playback","lane":1,"request":3,"action":{"op":"credit","for_request":2,"pictures":1}}),
        );
        loop {
            let msg = w.read().unwrap();
            if msg.is_binary()
                && matches!(
                    sw_wire::Record::decode(msg.into_data()).unwrap().payload,
                    sw_wire::Payload::Picture(_)
                )
            {
                break;
            }
        }
        first.push(ms(t));
    }
    let start = wall_us() - 2_000_000;
    let mut w = media_socket(
        s,
        auth,
        "archive",
        &json!({"request":1,"lanes":[recorded(1, start, start + 3_600_000_000, true)]}),
        &archive_instance,
    );
    assert_eq!(ws_json(&mut w)["type"], "accepted");
    write(
        &mut w,
        json!({"type":"playback","lane":1,"request":2,"action":{"op":"play","at_us":start,"rate_quarters":16}}),
    );
    write(
        &mut w,
        json!({"type":"playback","lane":1,"request":3,"action":{"op":"credit","for_request":2,"pictures":64}}),
    );
    while pictures.try_recv().is_ok() {}
    let (mut edge, mut delivered, mut request) = (vec![], 0u64, 3u64);
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(10) {
        let msg = w.read().unwrap();
        if msg.is_binary() {
            if let sw_wire::Payload::Picture(p) =
                sw_wire::Record::decode(msg.into_data()).unwrap().payload
            {
                if p.live_edge {
                    edge.push((wall_us() - p.pts_us) as f64 / 1000.);
                }
                delivered += 1;
                if delivered % 32 == 0 {
                    request += 1;
                    write(
                        &mut w,
                        json!({"type":"playback","lane":1,"request":request,"action":{"op":"credit","for_request":2,"pictures":32}}),
                    );
                }
            }
        } else if msg.is_text() {
            let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
            assert!(
                matches!(v["type"].as_str(), Some("accepted" | "positioned")),
                "{v}"
            );
        }
    }
    let live_during = pictures
        .try_iter()
        .map(|(pts, _, received)| (received - pts) as f64 / 1000.)
        .collect::<Vec<_>>();
    json!({
        "arrival_to_playable_new_binding_ms": stats(playable),
        "binding_attempts_per_sample": attempts as f64 / 20.,
        "live_delivery_ms": stats(live_delivery),
        "archive_upgrade_to_first_picture_ms": stats(first),
        "following_edge_ingest_to_delivery_ms": stats(edge),
        "live_ingest_to_delivery_ms_same_window": stats(live_during),
    })
}
#[test]
#[ignore = "runs ten synthetic cameras and builds a day-long archive"]
fn server_benchmark() {
    let output = std::env::var_os("SW_BENCH_JSON")
        .map(std::path::PathBuf::from)
        .expect("set SW_BENCH_JSON to an absolute output path");
    assert!(output.is_absolute());
    let mut results = json!({"profile":if cfg!(debug_assertions){"debug"}else{"release"},"source":"loopback camsim mixed profiles","start_load":load()});
    let mut s = Service::new();
    let (_, auth) = s.owner();
    let h = [("Authorization", auth.as_str())];
    let sim = api::Simulator::new(10);
    for n in 1..=10 {
        let id = format!("cam{n:02}");
        let base = format!("rtsp://127.0.0.1:{}/{id}", sim.port);
        assert!(
            s.cli(&[
                "camera",
                "add",
                &id,
                "--main",
                &format!("{base}/main"),
                "--sub",
                &format!("{base}/sub")
            ])
            .status
            .success()
        );
    }
    let deadline = Instant::now() + Duration::from_secs(100);
    loop {
        let status = s.request("GET", "/v0/status", &h, None);
        let cameras = status.json["cameras"].as_array().unwrap();
        if cameras.len() == 10
            && cameras.iter().all(|c| {
                ["main", "sub"]
                    .iter()
                    .all(|p| c["value"]["streams"][p]["state"] == "live")
            })
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "ten simulator cameras did not all become live"
        );
        std::thread::sleep(Duration::from_millis(300));
    }
    let ids = s.request("GET", "/v0/catalog", &h, None).json["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    for count in [1, 8, 32] {
        let instance = s.key();
        let (mut w, first) = live(&s, &auth, &ids, count, &instance);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let reader = std::thread::spawn(move || {
            let mut pictures = 0;
            while !flag.load(Ordering::Relaxed) {
                let Ok(msg) = w.read() else { break };
                if msg.is_binary() {
                    pictures += 1;
                }
            }
            pictures
        });
        let mut cpu = vec![];
        let mut rss = vec![];
        for _ in 0..5 {
            std::thread::sleep(Duration::from_secs(1));
            let r = s.request("GET", "/v0/status", &h, None);
            cpu.push(r.json["cpu_percent"].as_f64().unwrap());
            rss.push(r.json["memory_bytes"].as_f64().unwrap());
        }
        stop.store(true, Ordering::Relaxed);
        results["live"][count.to_string()] = metric(
            json!({"subscribe_to_reset_picture_ms":first,"cpu_percent_one_core":stats(cpu),"rss_bytes":stats(rss),"binary_records":reader.join().unwrap()}),
        );
    }
    results["live_fan_out"] = metric(fan_out(&mut s, &auth, &ids));
    let stalled_id = s.key();
    let (stalled, _) = live(&s, &auth, &ids, 32, &stalled_id);
    let storm_id = s.key();
    let mut flood = media_socket(
        &s,
        &auth,
        "live",
        &json!({"request":1,"lanes":[]}),
        &storm_id,
    );
    ws_json(&mut flood);
    // The flooding client sends playback commands at the socket's limit (64 a second, the bucket's refill rate) on
    // a fixed schedule for the whole probe: it reaches that rate before the probe starts and keeps it until the
    // probe's result appears. Only commands sent inside that window are counted.
    let stop = Arc::new(AtomicBool::new(false));
    let sent = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let limited = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (flag, count, refused) = (stop.clone(), sent.clone(), limited.clone());
    let flooder = std::thread::spawn(move || {
        let period = Duration::from_secs_f64(1. / 64.);
        let start = Instant::now();
        let mut q: u64 = 2;
        while !flag.load(Ordering::Relaxed) {
            let msg = json!({"type":"playback","request":q,"lane":1,"action":{"op":"pause"}});
            if flood
                .send(tungstenite::Message::text(msg.to_string()))
                .is_err()
            {
                return Err(format!("the socket closed after {} commands", q - 2));
            }
            count.fetch_add(1, Ordering::Relaxed);
            match flood.read() {
                Ok(tungstenite::Message::Text(t)) if t.contains("rate_limited") => {
                    refused.fetch_add(1, Ordering::Relaxed);
                }
                Ok(_) => {}
                Err(_) => return Err(format!("the socket closed after {} commands", q - 1)),
            }
            q += 1;
            let next = start + period * u32::try_from(q - 2).unwrap_or(u32::MAX);
            if let Some(wait) = next.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
        }
        Ok(())
    });
    std::thread::sleep(Duration::from_secs(1));
    let (from, at) = (sent.load(Ordering::Relaxed), Instant::now());
    fs::write(s.dir.path().join("measure-peer"), []).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let times = loop {
        if let Ok(v) = fs::read(s.dir.path().join("peer.json")) {
            break serde_json::from_slice::<Vec<f64>>(&v).unwrap();
        }
        assert!(Instant::now() < deadline, "peer measurement timed out");
        std::thread::sleep(Duration::from_millis(1));
    };
    let (commands, window) = (sent.load(Ordering::Relaxed) - from, at.elapsed());
    stop.store(true, Ordering::Relaxed);
    flooder.join().unwrap().unwrap();
    drop(stalled);
    results["peer_append_ms"] = metric(json!({
        "distribution": stats(times),
        "client_commands_during_probe": commands,
        "client_commands_per_second": commands as f64 / window.as_secs_f64(),
        "client_commands_rate_limited": limited.load(Ordering::Relaxed),
        "probe_ms": window.as_secs_f64() * 1000.,
        "unread_lanes": 32,
    }));
    results["seam"] = metric(seam(&mut s, &auth, &ids[0]));
    for i in 0..40 {
        let id = match i {
            39 => DAY_CAMERA.to_owned(),
            38 => MAIN_CAMERA.to_owned(),
            _ => s.key(),
        };
        let v = json!({"name":format!("Fixture {i}"),"enabled":true,"endpoints":{"main":null,"sub":null},"settings":{"main":[],"sub":[]}});
        assert_eq!(
            s.request(
                "PUT",
                &format!("/v0/cameras/{id}"),
                &[h[0], ("If-None-Match", "*")],
                Some(&v)
            )
            .status,
            201
        );
    }
    let t = Instant::now();
    let mut bytes = 0;
    let mut items = 0;
    let mut path = "/v0/snapshot?limit=200".to_string();
    loop {
        let r = s.request("GET", &path, &h, None);
        bytes += r.bytes.len();
        items += r.json["items"].as_array().unwrap().len();
        if let Some(cursor) = r.json["next_cursor"].as_str() {
            path = format!("/v0/snapshot?limit=200&cursor={cursor}");
        } else {
            break;
        }
    }
    results["snapshot_50"] = metric(json!({"bytes":bytes,"items":items,"milliseconds":ms(t)}));
    s.stop();
    drop(sim);
    let (base, end, frames) = day(&s);
    let (main_base, main_end, _) = copies(&s, "main", MAIN_CAMERA, 600_000_000);
    // Remove the original synthetic cameras before reopening the service.
    for i in 1..=10 {
        s.purge_camera(&format!("cam{i:02}"));
    }
    s.restart(true);
    let instance = s.key();
    let mut archive = media_socket(
        &s,
        &auth,
        "archive",
        &json!({"request":1,"lanes":[{"lane":1,"camera_id":DAY_CAMERA,"stream":"main","source":{"kind":"recorded","range":{"start_us":base,"end_us":end}},"tracks":false,"codecs":["avc","hevc"]}]}),
        &instance,
    );
    ws_json(&mut archive);
    let mut seq = 1;
    let mut seek = vec![];
    let mut step = vec![];
    let mut scrub = vec![];
    for i in 1..=20 {
        let at = base + (end - base) * i / 21;
        let mut origin = (0, 0);
        for op in ["seek", "step", "scrub"] {
            seq += 1;
            let a = match op {
                "seek" => json!({"op":op,"at_us":at}),
                "scrub" => json!({"op":op,"at_us":at}),
                _ => {
                    json!({"op":"step","direction":"forward","from_us":origin.0,"sequence":origin.1})
                }
            };
            let t = Instant::now();
            write(
                &mut archive,
                json!({"type":"playback","lane":1,"request":seq,"action":a}),
            );
            let r = ws_json(&mut archive);
            assert_eq!(r["type"], "positioned", "{r}");
            origin = (
                r["target_us"].as_i64().unwrap(),
                r["sequence"].as_u64().unwrap(),
            );
            let count = r["preroll_pictures"].as_u64().unwrap() + 1;
            let positioned = seq;
            let mut got = 0;
            while got < count {
                let grant = (count - got).min(64);
                if op != "scrub" {
                    seq += 1;
                    write(
                        &mut archive,
                        json!({"type":"playback","lane":1,"request":seq,"action":{"op":"credit","for_request":positioned,"pictures":grant}}),
                    );
                    assert_eq!(ws_json(&mut archive)["type"], "accepted");
                }
                let stop = got + grant;
                while got < stop {
                    let m = archive.read().unwrap();
                    if m.is_binary()
                        && matches!(
                            sw_wire::Record::decode(m.into_data()).unwrap().payload,
                            sw_wire::Payload::Picture(_)
                        )
                    {
                        got += 1;
                    }
                }
            }
            match op {
                "seek" => seek.push(ms(t)),
                "step" => step.push(ms(t)),
                _ => scrub.push(ms(t)),
            }
            std::thread::sleep(Duration::from_millis(35));
        }
    }
    let started = Instant::now();
    let mut previews = 0u64;
    while started.elapsed() < Duration::from_secs(5) {
        let tick = Instant::now();
        seq += 1;
        let at = base + (end - base) * (1 + (previews as i64 * 73) % 997) / 998;
        write(
            &mut archive,
            json!({"type":"playback","lane":1,"request":seq,"action":{"op":"scrub","at_us":at}}),
        );
        let r = ws_json(&mut archive);
        if r["error"]["code"] == "rate_limited" {
            std::thread::sleep(Duration::from_millis(32));
            continue;
        }
        assert_eq!(r["type"], "positioned", "{r}");
        loop {
            let m = archive.read().unwrap();
            if m.is_binary()
                && matches!(
                    sw_wire::Record::decode(m.into_data()).unwrap().payload,
                    sw_wire::Payload::Picture(_)
                )
            {
                break;
            }
        }
        previews += 1;
        std::thread::sleep(Duration::from_secs_f64(1. / 64.).saturating_sub(tick.elapsed()));
    }
    let preview_rate = previews as f64 / started.elapsed().as_secs_f64();
    results["archive"] = metric(
        json!({"duration_us":end-base,"frames":frames,"seek_through_picture_ms":stats(seek),"step_through_picture_ms":stats(step),"scrub_picture_ms":stats(scrub),"scrub_pictures_per_second":preview_rate}),
    );
    drop(archive);
    results["recorded_main_normal_speed"] =
        metric(paced_play(&mut s, &auth, MAIN_CAMERA, main_base, main_end));
    fs::write(output, serde_json::to_vec_pretty(&results).unwrap()).unwrap();
}
