//! The results never name a clip's path, folder or camera, nor the user or the host: the real binary is run with
//! `--clips` on a folder of made-up files with distinctive names (only the clip cases, which need no model).

use std::path::Path;
use std::process::Command;

/// A minimal MP4 with one H.264 track of `frames` empty samples at 15 fps, `width`×`height`. VideoToolbox refuses it
/// (no parameter sets), which is fine: the decode case records the errors.
fn mp4(width: u16, height: u16, frames: u32) -> Vec<u8> {
    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }
    let be = |v: u32| v.to_be_bytes();
    let mut entry = vec![0u8; 78];
    entry[6..8].copy_from_slice(&1u16.to_be_bytes());
    entry[24..26].copy_from_slice(&width.to_be_bytes());
    entry[26..28].copy_from_slice(&height.to_be_bytes());
    let stsd = [&[0, 0, 0, 0, 0, 0, 0, 1][..], &boxed(b"avc1", &entry)].concat();
    let stts = [&[0, 0, 0, 0, 0, 0, 0, 1][..], &be(frames), &be(1000)].concat();
    let stsz = [&[0u8; 4][..], &be(8), &be(frames)].concat();
    let stsc = [&[0, 0, 0, 0, 0, 0, 0, 1][..], &be(1), &be(frames), &be(1)].concat();
    let ftyp = boxed(b"ftyp", b"isom\0\0\0\0isom");
    let mdat = boxed(b"mdat", &vec![0u8; 8 * frames as usize]);
    let stco = [&[0, 0, 0, 0, 0, 0, 0, 1][..], &be(ftyp.len() as u32 + 8)].concat();
    let stbl: Vec<u8> = [
        boxed(b"stsd", &stsd),
        boxed(b"stts", &stts),
        boxed(b"stsz", &stsz),
        boxed(b"stsc", &stsc),
        boxed(b"stco", &stco),
    ]
    .concat();
    let mut mdhd = vec![0u8; 24];
    mdhd[12..16].copy_from_slice(&be(15_000));
    mdhd[16..20].copy_from_slice(&be(frames * 1000));
    let mut hdlr = vec![0u8; 24];
    hdlr[8..12].copy_from_slice(b"vide");
    let mdia = [
        boxed(b"mdhd", &mdhd),
        boxed(b"hdlr", &hdlr),
        boxed(b"minf", &boxed(b"stbl", &stbl)),
    ]
    .concat();
    let moov = boxed(b"moov", &boxed(b"trak", &boxed(b"mdia", &mdia)));
    [ftyp, mdat, moov].concat()
}

#[test]
fn results_name_clips_only_by_number_role_resolution_and_duration() {
    let tmp = tempfile::tempdir().unwrap();
    let clips = tmp.path().join("Grandmas-Farmhouse-Footage");
    std::fs::create_dir_all(clips.join("Barn-Door-Camera/main")).unwrap();
    std::fs::create_dir_all(clips.join("Chicken-Coop-Cam")).unwrap();
    std::fs::write(
        clips.join("Barn-Door-Camera/main/Tuesday-Fox-Visit.mp4"),
        mp4(1920, 1080, 30),
    )
    .unwrap();
    std::fs::write(
        clips.join("Chicken-Coop-Cam/Coop-Night_sub.mp4"),
        mp4(640, 360, 45),
    )
    .unwrap();
    std::fs::write(
        clips.join("Chicken-Coop-Cam/Broken-Hen-House.mov"),
        b"not a movie",
    )
    .unwrap();
    let root = tmp.path().join("empty-bundle");
    std::fs::create_dir_all(&root).unwrap();
    let output = tmp.path().join("results.json");
    let status = Command::new(env!("CARGO_BIN_EXE_analysis-bench"))
        .args(["--short", "--only", "decode/clips", "--clips"])
        .arg(&clips)
        .arg("--root")
        .arg(&root)
        .arg("--output")
        .arg(&output)
        .status()
        .unwrap();
    assert!(status.success());
    let text = std::fs::read_to_string(&output).unwrap();
    for private in [
        "Grandmas",
        "Farmhouse",
        "Barn-Door",
        "Tuesday",
        "Fox-Visit",
        "Chicken",
        "Coop",
        "Hen-House",
        "empty-bundle",
        &tmp.path().display().to_string(),
    ] {
        assert!(!text.contains(private), "{private} appears in the results");
    }
    for var in ["USER", "LOGNAME"] {
        if let Ok(name) = std::env::var(var)
            && name.len() >= 3
        {
            assert!(
                !text.contains(&name),
                "the user name appears in the results"
            );
        }
    }
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        v["privacy_redactions"], 0,
        "the bench had to redact something"
    );
    assert_eq!(v["complete"], true);
    let clips = v["clips"].as_array().unwrap();
    let names: Vec<&str> = clips.iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["clip-1", "clip-2", "clip-3"]);
    assert_eq!(clips[0]["role"], "main");
    assert_eq!(
        (clips[0]["width"].as_u64(), clips[0]["duration_s"].as_f64()),
        (Some(1920), Some(2.0))
    );
    assert_eq!(clips[1]["readable"], false);
    assert_eq!(
        (clips[2]["role"].as_str(), clips[2]["height"].as_u64()),
        (Some("sub"), Some(360))
    );
    let cases: Vec<&str> = v["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(cases, ["decode/clips-main", "decode/clips-sub"]);
    // VideoToolbox refuses every unit of these made-up clips: a decode case with no pictures and only errors fails,
    // and keeps its counters.
    for case in v["cases"].as_array().unwrap() {
        assert_eq!(case["status"], "failed", "{case}");
        assert_eq!(
            case["error"],
            "no picture decoded: the decoder refused every unit"
        );
        assert!(
            case["decoders"][0]["errors"].as_u64().unwrap() > 0,
            "{case}"
        );
    }
    // The streams are named by their clip number only.
    let sources: Vec<&str> = v["cases"][0]["decoders"]
        .as_array()
        .map_or(Vec::new(), |d| {
            d.iter()
                .map(|x| x["source"].as_str().unwrap_or(""))
                .collect()
        });
    assert!(sources.iter().all(|s| *s == "clip-1"), "{sources:?}");
    assert!(Path::new(&output).exists());
}

/// A `--clips` folder whose name is also a JSON key or literal (`clips`, `true`) must not change the results: the
/// JSON parses, its keys and fixed fields are intact, and nothing needed redacting.
#[test]
fn a_clips_folder_named_like_a_key_or_literal_leaves_the_json_intact() {
    for folder in ["clips", "true"] {
        let tmp = tempfile::tempdir().unwrap();
        let clips = tmp.path().join(folder);
        std::fs::create_dir_all(&clips).unwrap();
        std::fs::write(clips.join("front_sub.mp4"), mp4(640, 360, 15)).unwrap();
        let root = tmp.path().join("empty-bundle");
        std::fs::create_dir_all(&root).unwrap();
        let output = tmp.path().join("results.json");
        let status = Command::new(env!("CARGO_BIN_EXE_analysis-bench"))
            .args(["--short", "--only", "decode/clips", "--clips"])
            .arg(&clips)
            .arg("--root")
            .arg(&root)
            .arg("--output")
            .arg(&output)
            .status()
            .unwrap();
        assert!(status.success());
        let text = std::fs::read_to_string(&output).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("folder {folder}: the results do not parse: {e}"));
        assert_eq!(v["privacy_redactions"], 0, "folder {folder}");
        assert_eq!(v["complete"], true, "folder {folder}");
        assert_eq!(v["format"], "spywake-analysis-bench/1", "folder {folder}");
        assert!(
            v["machine"]["model"]
                .as_str()
                .is_some_and(|m| !m.contains("redacted"))
        );
        let names: Vec<&str> = v["clips"]
            .as_array()
            .unwrap_or_else(|| panic!("folder {folder}: no clips array"))
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["clip-1"], "folder {folder}");
        assert_eq!(v["cases"][0]["name"], "decode/clips-sub", "folder {folder}");
    }
}
