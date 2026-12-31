//! Regression tests for the findings of a second outside review, against the running binary.
use super::review1::*;
use super::{Service, api::Ws};
use serde_json::{Value, json};
use std::time::Duration;
use sw_media::UnitSink;

/// An integration key for one more principal, limited to camera A.
pub fn camera_key(s: &mut Service, owner: &str, name: &str) -> String {
    let session = s.request("GET", "/v0/session", &[("Authorization", owner)], None);
    let key = s.key();
    let r = s.request(
        "POST",
        "/v0/keys",
        &[("Authorization", owner), ("Idempotency-Key", &key)],
        Some(
            &json!({"user_id":session.json["user_id"],"name":name,"expires_us":null,
            "grants":[{"camera_id":CAMERA_A,"live":true,"playback":true}]}),
        ),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    format!("Bearer {}", r.json["token"].as_str().unwrap())
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

/// The boxes directly inside `data`, as (type, whole box, body).
fn boxes(data: &[u8]) -> Vec<(String, &[u8], &[u8])> {
    let mut out = vec![];
    let mut at = 0;
    while at < data.len() {
        let size = u32_at(data, at) as usize;
        assert!(size >= 8 && at + size <= data.len(), "box at {at} overruns");
        let kind = String::from_utf8(data[at + 4..at + 8].to_vec()).unwrap();
        out.push((kind, &data[at..at + size], &data[at + 8..at + size]));
        at += size;
    }
    out
}
fn child<'a>(body: &'a [u8], kind: &str) -> &'a [u8] {
    boxes(body)
        .into_iter()
        .find(|b| b.0 == kind)
        .unwrap_or_else(|| panic!("no {kind} box"))
        .2
}

/// Parse an exported fragmented MP4: `ftyp`, `moov`, then `moof` and `mdat` pairs whose `tfdt` follows on from the
/// previous fragment's `trun` durations and whose `trun` sizes fill the `mdat` exactly. Returns the media timescale and
/// each sample as (decode time, duration, bytes).
pub fn fragments(data: &[u8]) -> (u32, Vec<(u64, u32, Vec<u8>)>) {
    let top = boxes(data);
    assert_eq!(top[0].0, "ftyp");
    assert_eq!(top[1].0, "moov");
    let moov = top[1].2;
    let mdhd = child(child(child(moov, "trak"), "mdia"), "mdhd");
    let timescale = if mdhd[0] == 1 {
        u32_at(mdhd, 20)
    } else {
        u32_at(mdhd, 12)
    };
    let trex = child(child(moov, "mvex"), "trex");
    let (trex_duration, trex_size) = (u32_at(trex, 12), u32_at(trex, 16));
    let pairs = &top[2..];
    assert!(
        !pairs.is_empty() && pairs.len().is_multiple_of(2),
        "unpaired fragments"
    );
    let mut samples: Vec<(u64, u32, Vec<u8>)> = vec![];
    let mut next_decode: Option<u64> = None;
    for pair in pairs.chunks(2) {
        assert_eq!((pair[0].0.as_str(), pair[1].0.as_str()), ("moof", "mdat"));
        let (moof_whole, moof, mdat) = (pair[0].1, pair[0].2, pair[1].2);
        let traf = child(moof, "traf");
        let tfhd = child(traf, "tfhd");
        let flags = u32_at(tfhd, 0) & 0xff_ffff;
        let mut at = 8;
        if flags & 0x1 != 0 {
            at += 8;
        }
        if flags & 0x2 != 0 {
            at += 4;
        }
        let mut default_duration = trex_duration;
        let mut default_size = trex_size;
        if flags & 0x8 != 0 {
            default_duration = u32_at(tfhd, at);
            at += 4;
        }
        if flags & 0x10 != 0 {
            default_size = u32_at(tfhd, at);
        }
        let tfdt = child(traf, "tfdt");
        let decode = if tfdt[0] == 1 {
            u64::from_be_bytes(tfdt[4..12].try_into().unwrap())
        } else {
            u64::from(u32_at(tfdt, 4))
        };
        if let Some(expected) = next_decode {
            assert_eq!(decode, expected, "tfdt does not follow the previous trun");
        }
        let trun = child(traf, "trun");
        let flags = u32_at(trun, 0) & 0xff_ffff;
        let count = u32_at(trun, 4) as usize;
        let mut at = 8;
        if flags & 0x1 != 0 {
            let offset = u32_at(trun, at) as usize;
            assert_eq!(
                offset,
                moof_whole.len() + 8,
                "trun data offset is not the mdat payload"
            );
            at += 4;
        }
        if flags & 0x4 != 0 {
            at += 4;
        }
        let mut payload = 0;
        let mut decode_time = decode;
        for _ in 0..count {
            let mut duration = default_duration;
            let mut size = default_size;
            if flags & 0x100 != 0 {
                duration = u32_at(trun, at);
                at += 4;
            }
            if flags & 0x200 != 0 {
                size = u32_at(trun, at);
                at += 4;
            }
            if flags & 0x400 != 0 {
                at += 4;
            }
            if flags & 0x800 != 0 {
                at += 4;
            }
            let size = size as usize;
            samples.push((
                decode_time,
                duration,
                mdat[payload..payload + size].to_vec(),
            ));
            payload += size;
            decode_time += u64::from(duration);
        }
        assert_eq!(payload, mdat.len(), "trun sizes do not fill the mdat");
        next_decode = Some(decode_time);
    }
    (timescale, samples)
}

fn export(s: &Service, auth: &str, start: i64, end: i64) -> super::api::Reply {
    let path = format!("/v0/cameras/{CAMERA_A}/export?stream=main&start_us={start}&end_us={end}");
    s.request("GET", &path, &[("Authorization", auth)], None)
}

#[test]
fn an_export_starting_inside_a_frame_is_a_complete_fragmented_mp4() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    restricted_key(&mut s, &owner);
    // Three seconds at 20 fps, 100-byte pictures, a key every half second.
    let base = seed_frames(&mut s, CAMERA_A, 1, 60, 100, 10);
    // 1.175 s is inside the picture at 1.15 s; the export starts at the key at 1.0 s.
    let r = export(&s, &owner, base + 1_175_000, base + 2_000_000);
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(
        r.header("Content-Length")
            .unwrap()
            .parse::<usize>()
            .unwrap(),
        r.bytes.len()
    );
    let start: i64 = r.header("X-Start-Us").unwrap().parse().unwrap();
    let end: i64 = r.header("X-End-Us").unwrap().parse().unwrap();
    assert_eq!((start, end), (base + 1_000_000, base + 2_000_000));
    let (timescale, samples) = fragments(&r.bytes);
    assert_eq!(samples.len(), 20);
    let per_picture = u64::from(timescale) / 20;
    assert!(samples.iter().all(|s| u64::from(s.1) == per_picture));
    let (first, last) = (&samples[0], &samples[19]);
    let span = (last.0 + u64::from(last.1) - first.0) * 1_000_000 / u64::from(timescale);
    assert_eq!(span as i64, end - start);
    for (_, _, bytes) in &samples {
        assert_eq!(bytes.len(), 105);
        assert_eq!(&bytes[..5], &[0, 0, 0, 101, 0x65]);
    }
}

#[test]
fn each_documented_export_refusal() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    restricted_key(&mut s, &owner);
    let narrow = avc_parameters(320);
    let base = seed_with(&mut s, CAMERA_A, 100_000_000, |w, base, wide| {
        let mut sequence = 0;
        let mut run = |w: &sw_store::Writer, from: i64, frames: i64, p: &_, gap: bool| {
            if gap {
                w.discontinuity().unwrap();
            }
            for n in 0..frames {
                w.push(picture(
                    p,
                    base,
                    from + n * 50_000,
                    sequence,
                    n % 10 == 0,
                    100,
                ))
                .unwrap();
                sequence += 1;
            }
        };
        // [0, 2 s), a gap, then [10 s, 12 s).
        run(w, base, 40, wide, false);
        run(w, base + 10_000_000, 40, wide, true);
        // [20 s, 21 s) wide, then [21 s, 22 s) narrow, with no gap between them.
        run(w, base + 20_000_000, 20, wide, true);
        run(w, base + 21_000_000, 20, &narrow, false);
        // [30 s, 95 s): long enough to span more than one one-minute segment.
        run(w, base + 30_000_000, 1300, wide, true);
    });
    let refused = |r: super::api::Reply, status: u16, code: &str| {
        assert_eq!(
            (r.status, r.json["code"].as_str()),
            (status, Some(code)),
            "{}",
            r.json
        );
    };
    refused(export(&s, &owner, base, base), 422, "invalid_value");
    refused(
        export(&s, &owner, base, base + 3_600_000_001),
        413,
        "too_large",
    );
    refused(
        export(&s, &owner, base - 20_000_000, base - 10_000_000),
        409,
        "range_gap",
    );
    refused(
        export(&s, &owner, base + 1_000_000, base + 11_000_000),
        409,
        "range_gap",
    );
    refused(
        export(&s, &owner, base + 20_500_000, base + 21_500_000),
        409,
        "format_change",
    );
    // A refusal says its code in X-Error-Code too, and a format change where it is, so a HEAD, which has no body,
    // says both; the range before the change exports.
    let change = (base + 21_000_000).to_string();
    for method in ["GET", "HEAD"] {
        let path = format!(
            "/v0/cameras/{CAMERA_A}/export?stream=main&start_us={}&end_us={}",
            base + 20_500_000,
            base + 21_500_000
        );
        let r = s.request(method, &path, &[("Authorization", owner.as_str())], None);
        assert_eq!(
            (
                r.status,
                r.header("X-Error-Code"),
                r.header("X-Format-Change-Us")
            ),
            (409, Some("format_change"), Some(change.as_str())),
            "{method}"
        );
    }
    let gap = s.request(
        "HEAD",
        &format!(
            "/v0/cameras/{CAMERA_A}/export?stream=main&start_us={}&end_us={}",
            base + 1_000_000,
            base + 11_000_000
        ),
        &[("Authorization", owner.as_str())],
        None,
    );
    assert_eq!(
        (
            gap.status,
            gap.header("X-Error-Code"),
            gap.header("X-Format-Change-Us")
        ),
        (409, Some("range_gap"), None)
    );
    assert_eq!(
        export(&s, &owner, base + 20_500_000, base + 21_000_000).status,
        200
    );
    assert_eq!(
        export(&s, &owner, base + 30_000_000, base + 94_000_000).status,
        200
    );
    // Footage indexed when the export binds but gone when it reads, as when retention prunes it in between.
    s.stop();
    let db = rusqlite::Connection::open(s.dir.path().join("index.db")).unwrap();
    let removed = db
        .execute(
            "DELETE FROM frames WHERE segment=(SELECT id FROM segments ORDER BY wall DESC LIMIT 1)",
            [],
        )
        .unwrap();
    assert!(removed > 0);
    drop(db);
    s.restart(true);
    refused(
        export(&s, &owner, base + 30_000_000, base + 94_000_000),
        410,
        "expired",
    );
}

#[test]
fn an_export_larger_than_the_byte_limit_is_refused() {
    let mut s = Service::with_env(&[("SW_TEST_EXPORT_MAX_BYTES", "4096")]);
    let (_, owner) = s.owner();
    restricted_key(&mut s, &owner);
    let info = s.request(
        "GET",
        "/v0/info",
        &[("Authorization", owner.as_str())],
        None,
    );
    assert_eq!(info.json["limits"]["export_max_bytes"], 4096);
    let base = seed_frames(&mut s, CAMERA_A, 1, 60, 100, 10);
    let r = export(&s, &owner, base, base + 500_000);
    assert_eq!(r.status, 200, "{} {}", r.json, s.log());
    let r = export(&s, &owner, base, base + 2_900_000);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (413, Some("too_large")),
        "{}",
        r.json
    );
}

/// Start an export on a raw connection and read only its headers, so the server holds the export open.
fn hold_export(
    s: &Service,
    auth: &str,
    start: i64,
    end: i64,
) -> tokio_rustls::rustls::StreamOwned<tokio_rustls::rustls::ClientConnection, std::net::TcpStream>
{
    use std::io::{Read, Write};
    let mut tls = s.tls();
    let path = format!("/v0/cameras/{CAMERA_A}/export?stream=main&start_us={start}&end_us={end}");
    tls.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\n\r\n")
            .as_bytes(),
    )
    .unwrap();
    let mut head = vec![];
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        assert_eq!(tls.read(&mut byte).unwrap(), 1);
        head.push(byte[0]);
    }
    assert!(
        head.starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&head)
    );
    tls
}

#[test]
fn exports_are_limited_to_one_per_principal_and_two_overall() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let first = restricted_key(&mut s, &owner);
    let second = camera_key(&mut s, &owner, "Second key");
    // About 25 MiB, far more than the connection buffers hold.
    let base = seed_frames(&mut s, CAMERA_A, 1, 400, 64 * 1024, 10);
    let end = base + 400 * 50_000;
    let held = hold_export(&s, &first, base, end);
    let r = export(&s, &first, base, end);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (429, Some("rate_limited"))
    );
    let _other = hold_export(&s, &second, base, end);
    let r = export(&s, &owner, base, end);
    assert_eq!(
        (r.status, r.json["code"].as_str()),
        (429, Some("rate_limited"))
    );
    // Closing a download gives its slot back.
    drop(held);
    let started = std::time::Instant::now();
    loop {
        let r = export(&s, &owner, base, base + 1_000_000);
        if r.status == 200 {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "slot not released"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn many_sockets_of_a_revoked_device_close_at_once_and_never_throttle_their_address() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let device = admin_device(&mut s, &owner);
    let (_, path) = events(&s, &device);
    let mut sockets: Vec<_> = (0..12)
        .map(|_| {
            let w = s.socket(&path, &device, "sw.events.v0");
            timeout(&w, 10);
            w
        })
        .collect();
    let id = principal(&s, &device);
    let started = std::time::Instant::now();
    let r = s.request(
        "DELETE",
        &format!("/v0/devices/{id}"),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    for w in &mut sockets {
        assert_eq!(close_code(w), Some(1008));
    }
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    // Every client here shares the loopback address: the owner and a newly paired device still sign in.
    assert_eq!(
        s.request("GET", "/v0/session", &[("Authorization", &owner)], None)
            .status,
        200
    );
    let other = admin_device(&mut s, &owner);
    assert_eq!(
        s.request("GET", "/v0/session", &[("Authorization", &other)], None)
            .status,
        200
    );
}

/// A GET on a raw connection that waits up to 20 s, for answers slower than the harness's curl allows. Returns the status and body.
fn slow_get(s: &Service, auth: &str, path: &str) -> (u16, String) {
    slow_request(s, "GET", path, &[("Authorization", auth)], None)
}

/// One request on a raw TLS connection that waits up to 20 s for the answer, past the harness's 5-second limit.
fn slow_request(
    s: &Service,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&serde_json::Value>,
) -> (u16, String) {
    use std::io::{Read, Write};
    let mut tls = s.tls();
    tls.sock
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    head.push_str("\r\n");
    tls.write_all(format!("{head}{body}").as_bytes()).unwrap();
    let mut reply = vec![];
    let _ = tls.read_to_end(&mut reply);
    let text = String::from_utf8_lossy(&reply).to_string();
    let status = text[9..12].parse().unwrap();
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

fn week_lane(n: u16, end: i64) -> serde_json::Value {
    json!({"lane":n,"camera_id":CAMERA_A,"stream":"main","tracks":false,"codecs":["avc"],
        "source":{"kind":"recorded","range":{"start_us":end - 604_800_000_000_i64,"end_us":end}}})
}
fn now_us(s: &Service, auth: &str) -> i64 {
    s.request("GET", "/v0/info", &[("Authorization", auth)], None)
        .json["now_us"]
        .as_i64()
        .unwrap()
}

#[test]
fn a_stalled_drive_refuses_footage_reads_but_not_sign_in_and_a_capped_client_opens_nothing() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    restricted_key(&mut s, &owner);
    let base = seed_frames(&mut s, CAMERA_A, 1, 60, 100, 10);
    let stall = s.dir.path().join("fixture-footage-stall");
    let instances: Vec<String> = (0..5).map(|_| s.key()).collect();
    std::fs::write(&stall, b"").unwrap();
    std::thread::scope(|scope| {
        let pending = scope.spawn(|| {
            let started = std::time::Instant::now();
            let path = format!(
                "/v0/cameras/{CAMERA_A}/export?stream=main&start_us={base}&end_us={}",
                base + 2_000_000
            );
            (slow_get(&s, &owner, &path), started.elapsed())
        });
        std::thread::sleep(Duration::from_millis(500));
        // The control database answers at once while the export waits on the drive.
        let started = std::time::Instant::now();
        assert_eq!(
            s.request("GET", "/v0/session", &[("Authorization", &owner)], None)
                .status,
            200
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        // At four archive instances, a fifth upgrade with a recorded lane is refused before any archive opens.
        let empty = json!({"request":1,"lanes":[]});
        let _held: Vec<_> = instances[..4]
            .iter()
            .map(|instance| {
                s.socket(
                    &media_path(instance, "archive", &empty),
                    &owner,
                    "sw.media.v0",
                )
            })
            .collect();
        let end = now_us(&s, &owner);
        let set = json!({"request":1,"lanes":[week_lane(1, end)]});
        let started = std::time::Instant::now();
        s.refused_at_cap(&media_path(&instances[4], "archive", &set), &owner);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        // The stalled export ends with unavailable after its time limit instead of hanging.
        let ((status, body), took) = pending.join().unwrap();
        assert_eq!(status, 503, "{body}");
        assert!(body.contains("\"unavailable\""), "{body}");
        assert!(
            took >= Duration::from_secs(9) && took < Duration::from_secs(15),
            "{took:?}"
        );
    });
    std::fs::remove_file(&stall).unwrap();
    assert_eq!(export(&s, &owner, base, base + 2_000_000).status, 200);
}

#[test]
fn coverage_on_a_stalled_drive_ends_unavailable_on_time_and_holds_no_control_reader() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    restricted_key(&mut s, &owner);
    let base = seed_frames(&mut s, CAMERA_A, 1, 60, 100, 10);
    let path = format!(
        "/v0/cameras/{CAMERA_A}/coverage?stream=main&start_us={base}&end_us={}",
        base + 2_000_000
    );
    assert_eq!(slow_get(&s, &owner, &path).0, 200);
    let stall = s.dir.path().join("fixture-footage-stall");
    std::fs::write(&stall, b"").unwrap();
    std::thread::scope(|scope| {
        // More coverage requests than there are control database readers wait on the drive at once.
        let pending: Vec<_> = (0..6)
            .map(|_| {
                scope.spawn(|| {
                    let started = std::time::Instant::now();
                    (slow_get(&s, &owner, &path), started.elapsed())
                })
            })
            .collect();
        std::thread::sleep(Duration::from_millis(500));
        // Reads of the control database keep answering at once meanwhile.
        for p in ["/v0/session", "/v0/cameras", "/v0/catalog"] {
            let started = std::time::Instant::now();
            let r = s.request("GET", p, &[("Authorization", &owner)], None);
            assert_eq!(r.status, 200, "{p}");
            assert!(started.elapsed() < Duration::from_secs(1), "{p}");
        }
        // Each coverage request ends with unavailable once the archive's time limit passes, never waits forever.
        for p in pending {
            let ((status, body), took) = p.join().unwrap();
            assert_eq!(status, 503, "{body}");
            assert!(body.contains("\"unavailable\""), "{body}");
            assert!(
                took >= Duration::from_secs(9) && took < Duration::from_secs(15),
                "{took:?}"
            );
        }
    });
    std::fs::remove_file(&stall).unwrap();
    assert_eq!(slow_get(&s, &owner, &path).0, 200);
}

#[test]
fn recorded_bindings_count_against_the_connection_and_installation_budgets() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let first = restricted_key(&mut s, &owner);
    let second = camera_key(&mut s, &owner, "Second key");
    let end = now_us(&s, &owner);
    let set = |count: u16| json!({"request":1,"lanes":(1..=count).map(|n| week_lane(n, end)).collect::<Vec<_>>()});
    // A 7-day binding at one-minute segments is charged 2,646,272 bytes: eleven fit in a connection's 28 MiB.
    let instance = s.key();
    assert_eq!(
        s.try_socket(
            &media_path(&instance, "archive", &set(12)),
            &owner,
            "sw.media.v0"
        )
        .err(),
        Some(429)
    );
    // 256 MiB across the installation holds 101: nine full connections, then two more lanes.
    let mut held = vec![];
    for auth in [&owner, &first, &second] {
        for _ in 0..3 {
            let instance = s.key();
            let mut w = s.socket(
                &media_path(&instance, "archive", &set(11)),
                auth,
                "sw.media.v0",
            );
            timeout(&w, 10);
            assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
            held.push(w);
        }
    }
    let instance = s.key();
    assert_eq!(
        s.try_socket(
            &media_path(&instance, "archive", &set(3)),
            &owner,
            "sw.media.v0"
        )
        .err(),
        Some(429)
    );
    let instance = s.key();
    let mut w = s.socket(
        &media_path(&instance, "archive", &set(2)),
        &first,
        "sw.media.v0",
    );
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    // Closing a connection returns its charge.
    drop(held.pop());
    std::thread::sleep(Duration::from_millis(500));
    let instance = s.key();
    let mut w = s.socket(
        &media_path(&instance, "archive", &set(11)),
        &second,
        "sw.media.v0",
    );
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
}

#[test]
fn a_download_stuck_on_the_drive_gives_its_export_slot_back() {
    use std::io::{Read, Write};
    let mut s = Service::new();
    let (_, owner) = s.owner();
    restricted_key(&mut s, &owner);
    let base = seed_frames(&mut s, CAMERA_A, 1, 400, 64 * 1024, 10);
    let path = format!(
        "/v0/cameras/{CAMERA_A}/export?stream=main&start_us={base}&end_us={}",
        base + 400 * 50_000
    );
    let mut tls = s.tls();
    tls.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {owner}\r\n\r\n")
            .as_bytes(),
    )
    .unwrap();
    let mut received = 0;
    let mut buf = vec![0u8; 64 * 1024];
    while received < 256 * 1024 {
        received += tls.read(&mut buf).unwrap();
    }
    // The drive stops answering while the client keeps reading: the next fragment read is stuck.
    let stall = s.dir.path().join("fixture-footage-stall");
    std::fs::write(&stall, b"").unwrap();
    tls.sock
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let started = std::time::Instant::now();
    while matches!(tls.read(&mut buf), Ok(n) if n > 0) {}
    let ended = started.elapsed();
    assert!(ended < Duration::from_secs(15), "{ended:?}");
    // The slot is free although the read is still stuck: a new export by the same principal is not refused with
    // rate_limited; its own preflight waits on the drive and ends unavailable.
    let (status, body) = slow_get(&s, &owner, &path);
    assert_eq!(status, 503, "{body}");
    std::fs::remove_file(&stall).unwrap();
}

/// Open an archive socket with a browser cookie and one recorded lane over the last hour.
fn browser_archive_socket(s: &mut Service, cookie: &str, owner: &str) -> super::api::Ws {
    let end = now_us(s, owner);
    let set = json!({"request":1,"lanes":[{"lane":1,"camera_id":CAMERA_A,"stream":"main","tracks":false,"codecs":["avc"],
        "source":{"kind":"recorded","range":{"start_us":end - 3_600_000_000_i64,"end_us":end}}}]});
    let instance = s.key();
    let origin = s.origin.clone();
    let mut w = s
        .try_socket_with(
            &media_path(&instance, "archive", &set),
            &[("cookie", cookie), ("origin", &origin)],
            "sw.media.v0",
        )
        .unwrap();
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    w
}
fn send_text(w: &mut super::api::Ws, value: serde_json::Value) {
    w.send(tungstenite::Message::text(value.to_string()))
        .unwrap();
}

#[test]
fn clock_probes_never_keep_a_browser_session_alive() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    restricted_key(&mut s, &owner);
    let cookie = browser(&mut s, &owner);
    // A live socket: live clients send clock probes on their own every ten seconds.
    let instance = s.key();
    let origin = s.origin.clone();
    let mut w = s
        .try_socket_with(
            &media_path(&instance, "live", &json!({"request":1,"lanes":[]})),
            &[("cookie", &cookie), ("origin", &origin)],
            "sw.media.v0",
        )
        .unwrap();
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    let mut archive = browser_archive_socket(&mut s, &cookie, &owner);
    // Probes and rejected commands of each kind every three days, then past seven days since the upgrade: the
    // session has expired. A rejected command is not activity.
    for (probe, days) in [(1, 3), (2, 6)] {
        move_clock_quietly(&s, days);
        send_text(
            &mut w,
            json!({"type":"clock","id":probe,"client_us":1_700_000_000_000_000u64}),
        );
        assert_eq!(next_text(&mut w).unwrap()["type"], "clock");
        let missing = json!({"lane":1,"camera_id":"11111111-1111-4111-8111-111111111111","stream":"main",
            "tracks":false,"codecs":["avc"],"source":{"kind":"live"}});
        send_text(
            &mut w,
            json!({"type":"subscribe","request":10 + probe,"lanes":[missing]}),
        );
        assert_eq!(next_text(&mut w).unwrap()["type"], "rejected");
        // Playback commands go to an archive socket: a missing lane, a credit for another request, too much credit.
        for (n, action) in [
            (1, json!({"lane":9,"action":{"op":"pause"}})),
            (
                2,
                json!({"lane":1,"action":{"op":"credit","for_request":999,"pictures":1}}),
            ),
            (
                3,
                json!({"lane":1,"action":{"op":"credit","for_request":1,"pictures":65}}),
            ),
        ] {
            let mut command = json!({"type":"playback","request":20 + probe * 10 + n});
            command
                .as_object_mut()
                .unwrap()
                .extend(action.as_object().unwrap().clone());
            send_text(&mut archive, command);
            let reply = next_text(&mut archive).unwrap();
            assert_eq!(reply["type"], "rejected", "{reply}");
        }
    }
    move_clock(&s, 7);
    assert_eq!(close_code(&mut w), Some(1008));
    assert_eq!(close_code(&mut archive), Some(1008));
    assert_eq!(
        s.request("GET", "/v0/info", &[("Cookie", &cookie)], None)
            .status,
        401
    );
}

#[test]
fn a_playback_command_keeps_a_browser_session_alive() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    restricted_key(&mut s, &owner);
    let cookie = browser(&mut s, &owner);
    let mut w = browser_archive_socket(&mut s, &cookie, &owner);
    for (request, days) in [(2, 3), (3, 6), (4, 9)] {
        move_clock_quietly(&s, days);
        send_text(
            &mut w,
            json!({"type":"playback","request":request,"lane":1,"action":{"op":"pause"}}),
        );
        let reply = next_text(&mut w).unwrap();
        assert_eq!(reply["type"], "accepted", "{reply}");
    }
    // Twelve days after the upgrade, but three since the last command: still signed in.
    move_clock(&s, 12);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        s.request("GET", "/v0/session", &[("Cookie", &cookie)], None)
            .status,
        200
    );
}

/// Rename `id` `times` times in a row, one commit each.
fn renames(s: &Service, owner: &str, id: &str, times: usize) {
    let path = format!("/v0/cameras/{id}");
    let current = s.request("GET", &path, &[("Authorization", owner)], None);
    let mut version = current.json["version"].as_u64().unwrap();
    let mut value = current.json["value"].clone();
    // The camera's state is read, not written (PUT /cameras/{id} is closed for v0).
    value.as_object_mut().unwrap().remove("state");
    for n in 0..times {
        value["name"] = format!("Renamed {n}").into();
        let r = s.request(
            "PUT",
            &path,
            &[
                ("Authorization", owner),
                ("If-Match", &format!("\"{version}\"")),
            ],
            Some(&value),
        );
        assert_eq!(r.status, 200, "{}", r.json);
        version = r.json["version"].as_u64().unwrap();
    }
}

/// The next event on `w`, or None when nothing arrives within the socket's read timeout.
fn next_event(w: &mut Ws) -> Option<sw_api::Event> {
    match w.read() {
        Ok(message) => Some(serde_json::from_str(message.to_text().unwrap()).unwrap()),
        Err(tungstenite::Error::Io(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            None
        }
        Err(e) => panic!("events socket failed: {e}"),
    }
}

/// The next empty checkpoint on `w`, passing over transactions with visible changes (camera A's health), or None
/// when the socket is quiet.
fn next_checkpoint(w: &mut Ws) -> Option<(u64, u64)> {
    while let Some(event) = next_event(w) {
        if let sw_api::Event::Transaction {
            previous,
            revision,
            changes,
            ..
        } = event
            && changes.is_empty()
        {
            return Some((previous.into(), revision.into()));
        }
    }
    None
}

#[test]
fn catching_up_over_hundreds_of_invisible_transactions_does_not_wait() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let key = restricted_key(&mut s, &owner);
    let (_, path) = events(&s, &key);
    renames(&s, &owner, CAMERA_B, 700);
    rename(&s, &owner, CAMERA_A, "Camera A seen");
    let started = std::time::Instant::now();
    let mut w = s.socket(&path, &key, "sw.events.v0");
    timeout(&w, 8);
    loop {
        let event = next_event(&mut w).expect("the visible rename never arrived");
        if serde_json::to_string(&event)
            .unwrap()
            .contains("Camera A seen")
        {
            break;
        }
    }
    let took = started.elapsed();
    assert!(took < Duration::from_secs(3), "catch-up took {took:?}");
}

#[test]
fn skipped_history_is_checkpointed_on_its_own_timer_and_never_on_an_invisible_change() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let key = restricted_key(&mut s, &owner);
    let (snap, path) = events(&s, &key);
    let mut w = s.socket(&path, &key, "sw.events.v0");
    timeout(&w, 2);
    // Take what is visible (camera A's health) until the socket is quiet.
    let mut sent = u64::from(snap.revision);
    while let Some(event) = next_event(&mut w) {
        if let sw_api::Event::Transaction { revision, .. } = event {
            sent = revision.into();
        }
    }
    let first = |s: &Service| {
        s.request("GET", "/v0/snapshot", &[("Authorization", &owner)], None)
            .json["revision"]
            .as_u64()
            .unwrap()
    };
    rename(&s, &owner, CAMERA_B, "Unseen 1");
    let one = first(&s);
    assert_eq!(next_checkpoint(&mut w), None);
    // Thirteen hours pass with nothing signalled: a slot has passed, and its timer alone sends the checkpoint.
    set_clock(&s, format!("{} quiet", 13 * 3_600_000_000i64));
    let (previous, revision) = next_checkpoint(&mut w).expect("no checkpoint on the timer");
    assert!(
        previous >= sent && revision >= one,
        "{previous} {revision} {one}"
    );
    // A change the viewer cannot see wakes the socket, but no checkpoint follows it before the next slot.
    rename(&s, &owner, CAMERA_B, "Unseen 2");
    let two = first(&s);
    assert_eq!(next_checkpoint(&mut w), None);
    // The next slot acknowledges it, and the cursor never expires.
    set_clock(&s, format!("{} quiet", 26 * 3_600_000_000i64));
    let (previous, later) = next_checkpoint(&mut w).expect("no checkpoint at the next slot");
    assert!(
        previous == revision && later >= two,
        "{previous} {later} {two}"
    );
}

#[test]
fn coverage_cursors_bind_the_limit_the_permissions_and_five_minutes() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let h = [("Authorization", owner.as_str())];
    assert_eq!(
        s.request(
            "PUT",
            &format!("/v0/cameras/{CAMERA_A}"),
            &[h[0], ("If-None-Match", "*")],
            Some(&camera("Camera A")),
        )
        .status,
        201
    );
    let base = seed_runs(&mut s, CAMERA_A, 4);
    let range = format!(
        "/v0/cameras/{CAMERA_A}/coverage?stream=main&start_us={}&end_us={}",
        base - 1_000_000,
        base + 100_000_000
    );
    let first = |s: &Service| {
        let r = s.request("GET", &format!("{range}&limit=1"), &h, None);
        assert_eq!(r.status, 200, "{}", r.json);
        r.json["next_cursor"].as_str().unwrap().to_owned()
    };
    let page = |s: &Service, limit: u32, cursor: &str| {
        let r = s.request(
            "GET",
            &format!("{range}&limit={limit}&cursor={cursor}"),
            &h,
            None,
        );
        (r.status, r.json["code"].as_str().unwrap_or("").to_owned())
    };
    let cursor = first(&s);
    assert_eq!(page(&s, 1, &cursor).0, 200);
    // Another limit is another query.
    assert_eq!(page(&s, 2, &cursor), (400, "invalid_cursor".into()));
    // Five minutes after the first page the pagination has expired.
    set_clock(&s, "301000000 quiet".into());
    assert_eq!(page(&s, 1, &cursor), (410, "expired".into()));
    set_clock(&s, "0 quiet".into());
    // A permission change expires a cursor at once.
    let cursor = first(&s);
    let user = s.request("GET", "/v0/session", &h, None).json["user_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let current = s.request("GET", &format!("/v0/users/{user}"), &h, None);
    let mut value = current.json["value"].clone();
    value["grants"] = json!([{"camera_id":CAMERA_A,"live":true,"playback":true}]);
    let r = s.request(
        "PUT",
        &format!("/v0/users/{user}"),
        &[
            h[0],
            ("If-Match", &format!("\"{}\"", current.json["version"])),
        ],
        Some(&value),
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(page(&s, 1, &cursor), (410, "expired".into()));
}

/// How many files named index.db (with its journal files) the server holds open.
#[cfg(not(target_os = "linux"))]
fn index_handles(s: &Service) -> usize {
    let out = std::process::Command::new("lsof")
        .args(["-n", "-P", "-Fn", "-p", &s.pid().to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.starts_with('n') && l.contains("index.db"))
        .count()
}
/// The same from /proc: a Linux system need not have lsof.
#[cfg(target_os = "linux")]
fn index_handles(s: &Service) -> usize {
    std::fs::read_dir(format!("/proc/{}/fd", s.pid()))
        .unwrap()
        // One closed between the listing and the look isn't held.
        .filter_map(|fd| std::fs::read_link(fd.unwrap().path()).ok())
        .filter(|path| path.to_string_lossy().contains("index.db"))
        .count()
}

#[test]
fn a_paused_lane_holds_no_index_handle_and_pausing_it_again_does_not_keep_it_open() {
    let mut s = Service::with_env(&[("SW_TEST_LANE_IDLE_MS", "3000")]);
    let (_, owner) = s.owner();
    restricted_key(&mut s, &owner);
    let base = seed_runs(&mut s, CAMERA_A, 2);
    let idle = index_handles(&s);
    let lanes: Vec<_> = (1..=8u16)
        .map(|n| json!({"lane":n,"camera_id":CAMERA_A,"stream":"main","tracks":false,"codecs":["avc"],
            "source":{"kind":"recorded","range":{"start_us":base - 1_000_000,"end_us":base + 30_000_000}}}))
        .collect();
    let set = json!({"request":1,"lanes":lanes});
    let instance = s.key();
    let mut w = s.socket(
        &media_path(&instance, "archive", &set),
        &owner,
        "sw.media.v0",
    );
    timeout(&w, 10);
    assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    let bound = index_handles(&s);
    assert!(
        bound >= idle + 8,
        "{idle} handles idle, {bound} with eight bound lanes"
    );
    let mut request = 10;
    for lane in 1..=8 {
        request += 1;
        send_text(
            &mut w,
            json!({"type":"playback","request":request,"lane":lane,"action":{"op":"play","at_us":base,"rate_quarters":4}}),
        );
        assert_eq!(next_text(&mut w).unwrap()["type"], "positioned");
        request += 1;
        send_text(
            &mut w,
            json!({"type":"playback","request":request,"lane":lane,"action":{"op":"pause"}}),
        );
        assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
    }
    let paused = std::time::Instant::now();
    // Each paused lane's connection is closed, which shows as its write-ahead log handle going. SQLite keeps the
    // main file's descriptors of closed connections open for reuse while the recorder's own connections hold their
    // locks, so those are not counted against the lanes.
    let left = index_handles(&s);
    assert!(
        left + 8 <= bound,
        "{idle} handles idle, {bound} with eight bound lanes, {left} with them paused"
    );
    // Pausing lane 1 again and again does not restart its idle time: every lane closes with idle on time.
    let mut closed = vec![];
    timeout(&w, 1);
    while closed.len() < 8 {
        assert!(
            paused.elapsed() < Duration::from_millis(5_500),
            "lanes still open: closed {closed:?}"
        );
        request += 1;
        send_text(
            &mut w,
            json!({"type":"playback","request":request,"lane":1,"action":{"op":"pause"}}),
        );
        loop {
            let message = match w.read() {
                Ok(tungstenite::Message::Text(t)) => {
                    serde_json::from_str::<serde_json::Value>(&t).unwrap()
                }
                Ok(tungstenite::Message::Close(_)) => break,
                Ok(_) => continue,
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                Err(e) => panic!("{e}"),
            };
            match message {
                v if v["type"] == "closed" => {
                    assert_eq!(v["reason"], "idle", "{v}");
                    closed.push(v["lane"].as_u64().unwrap());
                }
                // Lane 1's pause is accepted until it closes, then rejected; keep reading until a second passes.
                v if v["type"] == "accepted" || v["type"] == "rejected" => {}
                v => panic!("unexpected {v}"),
            }
        }
    }
}

const SECOND_LOCATION: &str = "11111111-0000-4000-8000-000000000021";

/// Wait until `/v0/status` reports the second location as `mounted`, with the storage component in `state`.
fn second_location(s: &Service, owner: &str, mounted: bool, state: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let r = s.request("GET", "/v0/status", &[("Authorization", owner)], None);
        let found = r.json["storage"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|v| v["id"] == SECOND_LOCATION)
            .map(|v| v["mounted"] == mounted);
        if r.status == 200 && found == Some(true) && r.json["components"]["storage"] == state {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "storage never became {state}: {}",
            r.json
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The fault `/v0/status` gives the location `id` now (null when it has none), and when it began.
fn fault(s: &Service, owner: &str, id: &str) -> (Value, Value) {
    let r = s.request("GET", "/v0/status", &[("Authorization", owner)], None);
    assert_eq!(r.status, 200, "{}", r.json);
    let row = r.json["storage"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|v| v["id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("no row for {id}: {}", r.json));
    (
        row["fault"]["code"].clone(),
        row["fault"]["since_us"].clone(),
    )
}

#[test]
fn a_location_that_cannot_be_read_leaves_the_others_playing_and_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let mut s = Service::new();
    let (_, owner) = s.owner();
    restricted_key(&mut s, &owner);
    let base = seed_runs(&mut s, CAMERA_A, 3);
    let second = s.dir.path().join("second");
    std::fs::create_dir(&second).unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{SECOND_LOCATION}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Second disk","directory":second.canonicalize().unwrap(),"purpose":"footage","reserve_bytes":1024})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    second_location(&s, &owner, true, "ready");
    // The second location's index can no longer be opened.
    let index = s.dir.path().join(format!("archive-{SECOND_LOCATION}.db"));
    assert!(index.exists());
    let lock =
        |mode| std::fs::set_permissions(&index, std::fs::Permissions::from_mode(mode)).unwrap();
    lock(0o000);
    let h = [("Authorization", owner.as_str())];
    let healthy = |s: &mut Service| {
        let coverage = s.request(
            "GET",
            &format!(
                "/v0/cameras/{CAMERA_A}/coverage?stream=main&start_us={}&end_us={}",
                base - 1_000_000,
                base + 40_000_000
            ),
            &h,
            None,
        );
        assert_eq!(coverage.status, 200, "{}", coverage.json);
        assert_eq!(coverage.json["items"].as_array().unwrap().len(), 3);
        let export = s.request(
            "GET",
            &format!(
                "/v0/cameras/{CAMERA_A}/export?stream=main&start_us={base}&end_us={}",
                base + 900_000
            ),
            &h,
            None,
        );
        assert_eq!(export.status, 200, "{}", export.json);
        let set = json!({"request":1,"lanes":[{"lane":1,"camera_id":CAMERA_A,"stream":"main","tracks":false,"codecs":["avc"],
            "source":{"kind":"recorded","range":{"start_us":base - 1_000_000,"end_us":base + 40_000_000}}}]});
        let instance = s.key();
        let mut w = s.socket(
            &media_path(&instance, "archive", &set),
            &owner,
            "sw.media.v0",
        );
        timeout(&w, 10);
        assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
        send_text(
            &mut w,
            json!({"type":"playback","request":2,"lane":1,"action":{"op":"play","at_us":base,"rate_quarters":4}}),
        );
        assert_eq!(next_text(&mut w).unwrap()["type"], "positioned");
    };
    healthy(&mut s);
    // A restart with the location unreadable still starts, reports it and serves the others.
    s.restart(true);
    second_location(&s, &owner, false, "degraded");
    // Its row says why, since when, and keeps that time while the fault stands.
    let (code, since) = fault(&s, &owner, SECOND_LOCATION);
    assert_eq!(code, "io_error");
    assert!(since.as_i64().is_some_and(|at| at > base), "{since}");
    healthy(&mut s);
    assert_eq!(fault(&s, &owner, SECOND_LOCATION), (code, since));
    let status = s.request("GET", "/v0/status", &h, None).json;
    for row in status["storage"].as_array().unwrap() {
        assert!(
            row["id"] == SECOND_LOCATION || row["fault"].is_null(),
            "{row}"
        );
    }
    assert!(s.log().contains("cannot be opened"), "{}", s.log());
    // Once it can be read again it is opened without a restart.
    lock(0o644);
    second_location(&s, &owner, true, "ready");
    assert_eq!(fault(&s, &owner, SECOND_LOCATION).0, Value::Null);
}

/// Completion: a removed camera whose only footage is on a location that cannot
/// be read (removed after a restart that found it unreadable) stays an incomplete removal, its location `away` in the
/// `removal` entry; once the location reads again, without a restart, its footage is pruned and the removal completes.
/// It replaces the cleanup sweep's retired-camera test.
#[test]
fn a_removal_whose_footage_is_on_an_unreadable_location_waits_for_it() {
    use std::os::unix::fs::PermissionsExt;
    let mut s = Service::with_env(&[("SW_TEST_REMOVAL_SAMPLE_MS", "300")]);
    let (_, owner) = s.owner();
    let h = [("Authorization", owner.as_str())];
    restricted_key(&mut s, &owner);
    let second = s.dir.path().join("second");
    std::fs::create_dir(&second).unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{SECOND_LOCATION}"),
        &[h[0], ("If-None-Match", "*")],
        Some(&json!({"name":"Second disk","directory":second.canonicalize().unwrap(),"purpose":"footage","reserve_bytes":1024})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    second_location(&s, &owner, true, "ready");
    // Camera B's only footage is on the second location.
    let index = s.dir.path().join(format!("archive-{SECOND_LOCATION}.db"));
    let base = seed_into(
        &mut s,
        CAMERA_B,
        2_000_000,
        Some((second.canonicalize().unwrap(), index.clone())),
        |w, base, params| {
            for n in 0..20 {
                w.push(picture(
                    params,
                    base,
                    base + n * 50_000,
                    n as u64,
                    n % 10 == 0,
                    2,
                ))
                .unwrap();
            }
        },
    );
    second_location(&s, &owner, true, "ready");
    let export = |s: &Service| {
        s.request(
            "GET",
            &format!(
                "/v0/cameras/{CAMERA_B}/export?stream=main&start_us={base}&end_us={}",
                base + 900_000
            ),
            &h,
            None,
        )
        .status
    };
    assert_eq!(export(&s), 200);
    // The removal waits while the recorder restarts with the second location unreadable: its footage is neither
    // pruned nor counted as gone.
    let lock =
        |mode| std::fs::set_permissions(&index, std::fs::Permissions::from_mode(mode)).unwrap();
    s.stop();
    lock(0o000);
    s.restart(true);
    second_location(&s, &owner, false, "degraded");
    let key = s.key();
    let r = s.request(
        "POST",
        &format!("/v0/cameras/{CAMERA_B}/remove"),
        &[h[0], ("If-Match", "\"1\""), ("Idempotency-Key", &key)],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.json);
    assert_eq!(export(&s), 404);
    let entry = |s: &Service| {
        s.request("GET", "/v0/snapshot?limit=200", &h, None).json["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["resource"]["kind"] == "removal" && i["id"] == CAMERA_B)
            .map(|i| i["resource"]["data"].clone())
    };
    std::thread::sleep(Duration::from_secs(3));
    let waiting = entry(&s).expect("the removal is incomplete");
    let second_state = |e: &serde_json::Value| {
        e["footage"]["locations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["location_id"] == SECOND_LOCATION)
            .map(|l| l["state"].clone())
    };
    assert_eq!(second_state(&waiting), Some(json!("away")), "{waiting}");
    assert_eq!(waiting["footage"]["at_least"], true, "{waiting}");
    // Readable again, without a restart: the location opens with the removing set, its footage of B is pruned, and
    // the removal completes with its entry gone.
    lock(0o644);
    second_location(&s, &owner, true, "ready");
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    while entry(&s).is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "the removal never completed: {:?}",
            entry(&s)
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let db = rusqlite::Connection::open(&index).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    let left: i64 = db
        .query_row(
            "SELECT count(*) FROM segments WHERE stream LIKE ?",
            [format!("{CAMERA_B}/%")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
}

const INDEX_LOCATION: &str = "11111111-0000-4000-8000-000000000022";

/// An explicit index location whose volume is not mounted leaves an empty mount point alone: no blank index is
/// created there, the footage location is reported, and it opens again once the volume is back.
#[test]
fn an_index_location_whose_volume_is_missing_never_receives_a_blank_index() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    let index = s.dir.path().join("index");
    let second = s.dir.path().join("second");
    std::fs::create_dir(&index).unwrap();
    std::fs::create_dir(&second).unwrap();
    for (id, name, dir, purpose) in [
        (INDEX_LOCATION, "Index disk", &index, "index"),
        (SECOND_LOCATION, "Second disk", &second, "footage"),
    ] {
        let r = s.request(
            "PUT",
            &format!("/v0/storage/{id}"),
            &[("Authorization", &owner), ("If-None-Match", "*")],
            Some(&json!({"name":name,"directory":dir.canonicalize().unwrap(),"purpose":purpose,"reserve_bytes":1024})),
        );
        assert_eq!(r.status, 201, "{}", r.json);
    }
    second_location(&s, &owner, true, "ready");
    let db = index.join(format!("{SECOND_LOCATION}.db"));
    assert!(db.exists());
    // The index volume is unplugged: its mount point is an empty directory.
    s.stop();
    let away = s.dir.path().join("index-unplugged");
    std::fs::rename(&index, &away).unwrap();
    std::fs::create_dir(&index).unwrap();
    s.restart(true);
    second_location(&s, &owner, false, "degraded");
    // The footage location says its index's drive isn't connected, and the index location that it isn't.
    assert_eq!(fault(&s, &owner, SECOND_LOCATION).0, "index_not_mounted");
    assert_eq!(fault(&s, &owner, INDEX_LOCATION).0, "not_mounted");
    // The recorder tries again every five seconds; none of those tries writes to the mount point.
    std::thread::sleep(Duration::from_secs(6));
    let written: Vec<_> = std::fs::read_dir(&index)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(written.is_empty(), "{written:?}");
    assert!(s.log().contains("not mounted"), "{}", s.log());
    // The volume is back: the location opens again without a restart.
    std::fs::remove_dir(&index).unwrap();
    std::fs::rename(&away, &index).unwrap();
    second_location(&s, &owner, true, "ready");
    assert_eq!(fault(&s, &owner, SECOND_LOCATION).0, Value::Null);
}

#[test]
#[ignore = "starts the synthetic RTSP camera simulator"]
fn a_location_that_cannot_be_opened_never_stops_recording_on_the_others() {
    use std::os::unix::fs::PermissionsExt;
    let sim = super::api::Simulator::new(1);
    let mut s = Service::new();
    let (_, owner) = s.owner();
    recording(&mut s, &sim);
    let second = s.dir.path().join("second");
    std::fs::create_dir(&second).unwrap();
    let r = s.request(
        "PUT",
        &format!("/v0/storage/{SECOND_LOCATION}"),
        &[("Authorization", &owner), ("If-None-Match", "*")],
        Some(&json!({"name":"Second disk","directory":second.canonicalize().unwrap(),"purpose":"footage","reserve_bytes":1024})),
    );
    assert_eq!(r.status, 201, "{}", r.json);
    second_location(&s, &owner, true, "ready");
    still_writing(&s);
    // The recorder restarts while the second location cannot be opened: the camera on the first keeps recording.
    let index = s.dir.path().join(format!("archive-{SECOND_LOCATION}.db"));
    let lock =
        |mode| std::fs::set_permissions(&index, std::fs::Permissions::from_mode(mode)).unwrap();
    lock(0o000);
    s.restart(true);
    second_location(&s, &owner, false, "degraded");
    still_writing(&s);
    // Readable again, it is opened while recording carries on.
    lock(0o644);
    second_location(&s, &owner, true, "ready");
    still_writing(&s);
}

/// The time `f` takes.
fn timed<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    let started = std::time::Instant::now();
    let value = f();
    (value, started.elapsed())
}

#[test]
fn reads_and_refused_credentials_never_queue_behind_a_waiting_writer() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    restricted_key(&mut s, &owner);
    // Another connection holds the control database's write lock: every write waits for it.
    let db = rusqlite::Connection::open(s.dir.path().join("config.db")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let s = &s;
    let owner = owner.as_str();
    std::thread::scope(|scope| {
        let writes: Vec<_> = (0..3)
            .map(|n| {
                scope.spawn(move || {
                    slow_request(
                        s,
                        "PUT",
                        &format!("/v0/cameras/11111111-0000-4000-8000-0000000000c{n}"),
                        &[("Authorization", owner), ("If-None-Match", "*")],
                        Some(&camera("Waiting")),
                    )
                    .0
                })
            })
            .collect();
        std::thread::sleep(Duration::from_millis(300));
        let reads: Vec<_> = (0..6)
            .map(|n| {
                scope.spawn(move || {
                    let auth = if n % 2 == 0 {
                        owner.to_owned()
                    } else {
                        format!("Bearer not-a-real-token-{n}")
                    };
                    timed(|| {
                        s.request("GET", "/v0/info", &[("Authorization", &auth)], None)
                            .status
                    })
                })
            })
            .collect();
        for (n, read) in reads.into_iter().enumerate() {
            let (status, took) = read.join().unwrap();
            assert_eq!(status, if n % 2 == 0 { 200 } else { 401 });
            assert!(took < Duration::from_secs(1), "read {n} took {took:?}");
        }
        // Each write waits for the lock and gives up: unavailable, or rate_limited for one that waited its turn too long.
        for write in writes {
            assert!(matches!(write.join().unwrap(), 503 | 429));
        }
    });
    db.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn a_drive_that_stops_answering_bounds_a_storage_change_and_never_blocks_reads() {
    let stall = tempfile::tempdir().unwrap();
    let stall = stall.path().join("stall");
    let mut s = Service::with_env(&[("SW_TEST_DRIVE_STALL", stall.to_str().unwrap())]);
    let (_, owner) = s.owner();
    let location = |s: &Service, n: u8| {
        let dir = s.dir.path().join(format!("drive-{n}"));
        std::fs::create_dir_all(&dir).unwrap();
        (
            format!("/v0/storage/11111111-0000-4000-8000-00000000003{n}"),
            json!({"name":format!("Drive {n}"),"directory":dir.canonicalize().unwrap(),"purpose":"footage","reserve_bytes":1024}),
        )
    };
    std::fs::write(&stall, b"").unwrap();
    let h = [("Authorization", owner.as_str()), ("If-None-Match", "*")];
    let s = &s;
    std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            let (path, body) = location(s, 1);
            timed(|| slow_request(s, "PUT", &path, &h, Some(&body)).0)
        });
        std::thread::sleep(Duration::from_millis(500));
        // Reads carry on meanwhile. (A collection's first page stores its cursor, so it writes and waits.)
        for path in [
            "/v0/info",
            "/v0/defaults",
            "/v0/session",
            "/v0/info",
            "/v0/defaults",
        ] {
            let (status, took) = timed(|| s.request("GET", path, &h[..1], None).status);
            assert_eq!(status, 200);
            assert!(took < Duration::from_secs(1), "read took {took:?}");
        }
        // While the drive work is stuck, another storage change is refused at once.
        let (path, body) = location(s, 2);
        let (status, took) = timed(|| slow_request(s, "PUT", &path, &h, Some(&body)).0);
        assert!(took < Duration::from_secs(7));
        assert_eq!(status, 503);
        let (status, took) = first.join().unwrap();
        assert_eq!(status, 503);
        assert!(
            took < Duration::from_secs(7),
            "the storage change took {took:?}"
        );
    });
    // Once the drive answers again the change goes through.
    std::fs::remove_file(&stall).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let (path, body) = location(s, 1);
    let (status, reply) = slow_request(s, "PUT", &path, &h, Some(&body));
    assert_eq!(status, 201, "{reply}");
}

#[test]
fn one_address_holds_at_most_a_quarter_of_the_connections_before_tls() {
    use std::io::Read;
    let s = Service::new();
    let url = url::Url::parse(&s.origin).unwrap();
    let address = format!("127.0.0.1:{}", url.port().unwrap());
    // 64 connections from one address are held open without a handshake.
    let held: Vec<_> = (0..64)
        .map(|_| std::net::TcpStream::connect(&address).unwrap())
        .collect();
    std::thread::sleep(Duration::from_millis(300));
    // The next is closed at once, before any handshake.
    let mut extra = std::net::TcpStream::connect(&address).unwrap();
    extra
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut byte = [0u8; 1];
    // Closed by the server, not merely silent: end of stream or a reset, never a read timeout.
    let read = extra.read(&mut byte);
    assert!(
        matches!(&read, Ok(0))
            || matches!(&read, Err(e) if !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)),
        "a 65th connection from one address was kept: {read:?}"
    );
    let mut closed = |stream: &mut std::net::TcpStream| {
        stream
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        !matches!(stream.read(&mut byte), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut)
    };
    let mut held = held;
    assert!(!closed(&mut held[0]), "the first connections stay open");
    // Releasing one makes room again.
    drop(held.pop());
    std::thread::sleep(Duration::from_millis(300));
    // Answered (an unauthenticated request gets 401), so the connection was served.
    let r = s.request("GET", "/v0/info", &[], None);
    assert_eq!(r.status, 401);
}

#[test]
fn a_writer_lock_held_for_a_moment_at_start_is_waited_for() {
    let mut s = Service::new();
    let (_, owner) = s.owner();
    restricted_key(&mut s, &owner);
    let base = seed_runs(&mut s, CAMERA_A, 2);
    s.stop();
    // Another process holds the footage location's writer lock for a second as the recorder starts.
    let lock = std::fs::File::options()
        .write(true)
        .open(s.dir.path().join("index.db.writer-lock"))
        .unwrap();
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        drop(lock);
    });
    s.restart(true);
    release.join().unwrap();
    // The location was opened once the lock was free, not skipped for a later attempt.
    let r = s.request(
        "GET",
        &format!(
            "/v0/cameras/{CAMERA_A}/coverage?stream=main&start_us={}&end_us={}",
            base - 1_000_000,
            base + 30_000_000
        ),
        &[("Authorization", &owner)],
        None,
    );
    assert_eq!(r.status, 200, "{} {}", r.json, s.log());
    assert_eq!(r.json["items"].as_array().unwrap().len(), 2);
    assert!(!s.log().contains("cannot be opened"), "{}", s.log());
}

/// Control operations the server has logged so far, with `SW_TEST_TRACE_CONTROL` set.
fn operations(s: &Service) -> usize {
    s.log().matches("control operation: ").count()
}

/// Camera health published once a second concerns only the event sockets: open media sockets do no database work for
/// it. A request without a body costs one control operation.
#[test]
fn health_samples_wake_only_the_event_sockets_and_a_request_authenticates_once() {
    let mut s = Service::with_env(&[
        ("SW_TEST_TRACE_CONTROL", "1"),
        ("SW_TEST_HEALTH_REPUBLISH_MS", "1"),
    ]);
    let (_, owner) = s.owner();
    // A camera on a loopback port where nothing listens: it never connects, and its health is published each second.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let base = format!("rtsp://127.0.0.1:{port}/cam01");
    let added = s.cli(&[
        "camera",
        "add",
        "gate",
        "--main",
        &format!("{base}/main"),
        "--sub",
        &format!("{base}/sub"),
    ]);
    assert!(added.status.success());
    let h = [("Authorization", owner.as_str())];
    let cameras = s.request("GET", "/v0/cameras", &h, None);
    let id = cameras.json["items"][0]["id"].as_str().unwrap().to_owned();
    let health = |s: &Service| {
        let r = s.request("GET", &format!("/v0/cameras/{id}/health"), &h, None);
        (r.status == 200).then(|| r.json["version"].as_u64().unwrap())
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while health(&s).is_none() {
        assert!(std::time::Instant::now() < deadline, "no health published");
        std::thread::sleep(Duration::from_millis(200));
    }
    // A request without a body is one control operation.
    for path in ["/v0/info", "/v0/session", &format!("/v0/cameras/{id}")] {
        let before = operations(&s);
        assert_eq!(s.request("GET", path, &h, None).status, 200, "{path}");
        assert_eq!(operations(&s) - before, 1, "{path}");
    }
    // Four media sockets playing recorded footage of another camera.
    restricted_key(&mut s, &owner);
    let start = seed_runs(&mut s, CAMERA_A, 1);
    let set = json!({"request":1,"lanes":[{"lane":1,"camera_id":CAMERA_A,"stream":"main","tracks":false,"codecs":["avc"],
        "source":{"kind":"recorded","range":{"start_us":start - 1_000_000,"end_us":start + 10_000_000}}}]});
    let mut sockets = vec![];
    for _ in 0..4 {
        let instance = s.key();
        let mut w = s.socket(
            &media_path(&instance, "archive", &set),
            &owner,
            "sw.media.v0",
        );
        timeout(&w, 10);
        assert_eq!(next_text(&mut w).unwrap()["type"], "accepted");
        sockets.push(w);
    }
    std::thread::sleep(Duration::from_secs(1));
    let version = health(&s).unwrap();
    let before = operations(&s);
    std::thread::sleep(Duration::from_secs(4));
    let during = operations(&s) - before;
    let published = health(&s).unwrap() - version;
    assert!(published >= 2, "health published {published} times");
    assert_eq!(
        during, 0,
        "{during} control operations while health was published {published} times"
    );
    // An event socket does read the journal as health is published.
    let (_, path) = events(&s, &owner);
    let mut events = s.socket(&path, &owner, "sw.events.v0");
    timeout(&events, 10);
    let before = operations(&s);
    std::thread::sleep(Duration::from_secs(3));
    assert!(operations(&s) - before >= 2);
    let _ = events.close(None);
    drop(sockets);
}
