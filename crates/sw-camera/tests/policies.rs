use std::{
    cell::Cell,
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant},
};
use sw_camera::{
    Error, Login, Profile,
    device::choose,
    measure::{Measurement, warnings},
    settings::{Field, Settings, Value},
    vault::{Credential, FileSecrets, MemorySecrets, Secrets, Vault},
};
use uuid::Uuid;

fn entry(n: u128) -> Credential {
    Credential {
        id: Uuid::from_u128(n),
        name: format!("record-{n}"),
        username: "fixture".into(),
    }
}
#[tokio::test]
async fn aliases_budget_edits_and_positive_ordering() {
    let mut vault = Vault::new(MemorySecrets::default());
    vault.policy(Duration::from_millis(12), 2);
    for (n, p) in [(1, "a"), (2, "a"), (3, "b"), (4, "c")] {
        vault.put(entry(n), Some(p)).unwrap();
    }
    let first = Uuid::new_v4();
    let calls = Cell::new(0);
    let start = Instant::now();
    let reject = |_: Login| {
        calls.set(calls.get() + 1);
        async { Err(Error::Refused) }
    };
    assert_eq!(
        vault.authenticate("cam", first, None, reject).await,
        Err(Error::Refused)
    );
    assert_eq!(calls.get(), 2);
    assert!(start.elapsed() >= Duration::from_millis(11));
    assert_eq!(
        vault.authenticate("cam", first, None, reject).await,
        Err(Error::Refused)
    );
    assert_eq!(calls.get(), 2);
    let mut renamed = entry(1);
    renamed.name = "renamed".into();
    vault.put(renamed, None).unwrap();
    assert_eq!(
        vault
            .authenticate("cam", Uuid::new_v4(), Some(Uuid::from_u128(2)), reject)
            .await,
        Err(Error::Refused)
    );
    assert_eq!(calls.get(), 2);
    assert_eq!(
        vault
            .authenticate("cam", Uuid::new_v4(), None, |_| async { Ok(()) })
            .await
            .unwrap(),
        Uuid::from_u128(4)
    );
    assert_eq!(vault.list()[0].id, Uuid::from_u128(4));
    vault.put(entry(1), Some("changed")).unwrap();
    let renewed = vault
        .authenticate("cam", Uuid::new_v4(), Some(Uuid::from_u128(1)), |_| async {
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(renewed, Uuid::from_u128(1));
    assert_eq!(
        format!("{:?}", vault.login(renewed).unwrap()),
        "Login([redacted])"
    );
    assert!(
        !serde_json::to_string(&vault.list())
            .unwrap()
            .contains("changed")
    );
    vault.delete(renewed).unwrap();
    assert_eq!(vault.login(renewed).unwrap_err(), Error::Invalid);
}
#[tokio::test]
async fn durable_refusal_lockout_and_interruption() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("vault");
    let scan = Uuid::new_v4();
    let mut vault = Vault::open_file(&dir).unwrap();
    vault.policy(Duration::ZERO, 2);
    assert!(Vault::open_file(&dir).is_err());
    vault.put(entry(1), Some("private-one")).unwrap();
    vault.put(entry(2), Some("private-two")).unwrap();
    assert_eq!(
        vault
            .authenticate("cam", scan, Some(Uuid::from_u128(1)), |_| async {
                Err(Error::Refused)
            })
            .await,
        Err(Error::Refused)
    );
    drop(vault);
    // Older catalogs had confirmed refusals but no pending reservation field.
    let path = dir.join("catalog.json");
    let mut legacy: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for state in legacy["states"].as_object_mut().unwrap().values_mut() {
        assert!(state.as_object_mut().unwrap().remove("pending").is_some());
    }
    std::fs::write(path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let mut vault = Vault::open_file(&dir).unwrap();
    vault.policy(Duration::ZERO, 2);
    assert_eq!(
        vault
            .authenticate("cam", Uuid::new_v4(), Some(Uuid::from_u128(1)), |_| async {
                panic!("refused pair was retried")
            })
            .await,
        Err(Error::Refused)
    );
    assert_eq!(
        vault
            .authenticate("cam", scan, None, |_| async { Err(Error::Locked) })
            .await,
        Err(Error::Locked)
    );
    drop(vault);
    let mut vault = Vault::open_file(&dir).unwrap();
    assert_eq!(
        vault
            .authenticate("cam", Uuid::new_v4(), None, |_| async {
                panic!("locked account was retried")
            })
            .await,
        Err(Error::Locked)
    );
    vault.unlock("cam").unwrap();
    vault.finish_scan(scan).unwrap();
    vault.policy(Duration::ZERO, 2);
    assert!(
        tokio::time::timeout(
            Duration::from_millis(30),
            vault.authenticate("new", Uuid::new_v4(), None, |_| std::future::pending())
        )
        .await
        .is_err()
    );
    drop(vault);
    let mut vault = Vault::open_file(&dir).unwrap();
    assert_eq!(
        vault
            .authenticate("new", Uuid::new_v4(), None, |_| async {
                panic!("in-flight reservation lost")
            })
            .await,
        Err(Error::Locked)
    );
    let catalog = std::fs::read_to_string(dir.join("catalog.json")).unwrap();
    assert!(!catalog.contains("private-"));
}
#[test]
fn owner_only_files_and_symlink_rejection() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("store");
    let mut store = FileSecrets::open(&path).unwrap();
    let id = Uuid::new_v4();
    store.put(id, "old").unwrap();
    store.put(id, "updated").unwrap();
    assert_eq!(store.get(id).unwrap(), "updated");
    let file = path.join(id.to_string());
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(store.get(id), Err(Error::Storage));
    store.delete(id).unwrap();
    std::os::unix::fs::symlink(tmp.path(), &file).unwrap();
    assert_eq!(store.get(id), Err(Error::Storage));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(FileSecrets::open(&path).is_err());
}
fn profile(token: &str, w: u32, h: u32) -> Profile {
    Profile {
        token: token.into(),
        encoder: token.into(),
        uri: Some(format!("rtsp://127.0.0.1/{token}").parse().unwrap()),
        settings: Settings::from([
            (Field::Codec, Value::Text("H265".into())),
            (Field::Resolution, Value::Size([w, h])),
        ]),
        source: Some("sensor".into()),
        source_configuration: Some("source".into()),
    }
}
#[test]
fn choose_distinct_usable_stream_and_warn_from_wire() {
    let main = profile("main", 3840, 2160);
    let sd = profile("low", 704, 480);
    let high = profile("high", 1920, 1080);
    let medium = profile("medium", 1280, 720);
    let mut duplicate = main.clone();
    duplicate.token = "alias".into();
    let choice = choose(&[sd, main, high, medium, duplicate]);
    assert_eq!(choice.sub.as_deref(), Some("medium"));
    assert!(choose(&[profile("only", 1280, 720)]).sub.is_none());
    let s = Settings::from([
        (Field::Fps, Value::Number(20.)),
        (Field::GopFrames, Value::Number(80.)),
        (Field::CapKbps, Value::Number(7168.)),
    ]);
    let m = Measurement {
        fps: Some(15.),
        codec: "H264".into(),
        largest_key_bytes: Some(3_900_000),
        bitrate_bps: Some(7_000_000),
        longest_key_interval_us: Some(12_000_000),
        median_key_interval_us: Some(5_000_000),
        ..Default::default()
    };
    assert_eq!(
        warnings(&s, &m, true, Some(-5_000_001)),
        [
            "irregular_keys",
            "skipped_keys",
            "bitrate_cap_low",
            "hevc_available",
            "fps_mismatch",
            "clock_skew"
        ]
    );
    for (median, fps, warn) in [
        (4_005_000, Some(20.0), false),
        (4_030_000, Some(20.0), false),
        (4_050_000, Some(20.0), false),
        (4_050_001, Some(20.0), true),
        (4_040_001, Some(25.0), true),
        (5_000_000, None, false),
        (5_000_000, Some(0.0), false),
    ] {
        let sample = Measurement {
            median_key_interval_us: Some(median),
            fps,
            ..Default::default()
        };
        assert_eq!(
            warnings(&s, &sample, false, None).contains(&"irregular_keys"),
            warn
        );
    }
    assert!(warnings(&Settings::new(), &Measurement::default(), false, None).is_empty());
}

#[tokio::test]
async fn unknown_attempts_spend_no_refusal_and_owner_can_recover_one_pair() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let id = Uuid::from_u128(1);
    let scan = Uuid::new_v4();
    let mut v = Vault::open_file(&path).unwrap();
    v.policy(Duration::ZERO, 1);
    v.put(entry(1), Some("fixture")).unwrap();
    assert_eq!(
        v.authenticate("cam", scan, Some(id), |_| async { Err(Error::Protocol) })
            .await,
        Err(Error::Protocol)
    );
    assert!(
        tokio::time::timeout(
            Duration::from_millis(10),
            v.authenticate("cam", scan, Some(id), |_| std::future::pending())
        )
        .await
        .is_err()
    );
    drop(v);
    let mut v = Vault::open_file(&path).unwrap();
    v.policy(Duration::ZERO, 1);
    v.unlock("cam").unwrap();
    assert_eq!(
        v.authenticate("cam", scan, Some(id), |_| async { Ok(()) })
            .await,
        Ok(id)
    );
    assert_eq!(
        v.authenticate("cam", scan, Some(id), |_| async { Err(Error::Refused) })
            .await,
        Err(Error::Refused)
    );
    v.clear_refused("cam", id).unwrap();
    assert_eq!(
        v.authenticate("cam", Uuid::new_v4(), Some(id), |_| async { Ok(()) })
            .await,
        Ok(id)
    );
}

#[test]
fn registry_and_offered_stream_states_match_the_contract() {
    use sw_api::StreamState;
    let registry = include_str!("../../../docs/api.md");
    for code in [
        "irregular_keys",
        "skipped_keys",
        "bitrate_cap_low",
        "hevc_available",
        "no_sub",
        "sub_under_480",
        "sub_under_720",
        "clock_skew",
        "fps_mismatch",
        "overlays_unaligned",
    ] {
        assert!(
            registry.lines().any(|l| l.starts_with("| ")
                && l.split('|')
                    .nth(1)
                    .unwrap()
                    .split('/')
                    .any(|s| s.trim() == code)),
            "{code}"
        );
    }
    for (state, expected) in [
        (StreamState::Live, "live"),
        (StreamState::Refused, "refused"),
        (StreamState::Stalled, "stalled"),
        (StreamState::Offline, "offline"),
        (StreamState::Unsupported, "unsupported"),
    ] {
        assert_eq!(serde_json::to_value(state).unwrap(), expected);
    }
}

#[test]
fn key_heavy_gop_and_incomplete_windows_use_the_picture_timeline() {
    use sw_camera::measure::{HealthWindow, Picture};
    let mut w = HealthWindow::default();
    let add = |w: &mut HealthWindow, s: i64, bytes, key| {
        w.observe(Picture {
            pts_us: s * 1_000_000,
            received_us: s * 1_000_000,
            bytes,
            key,
        })
    };
    add(&mut w, 0, 1000, true);
    add(&mut w, 1, 100, false);
    assert_eq!(
        w.measurement("H264", None, 1_000_000).bitrate_bps,
        Some(4400)
    );
    add(&mut w, 2, 2000, true);
    add(&mut w, 3, 200, false);
    let m = w.measurement("H264", None, 60_000_000);
    assert_eq!(m.bitrate_bps, Some(4400));
    assert_eq!(m.open_key_interval_us, Some(1_000_000));
    let mut w = HealthWindow::default();
    add(&mut w, 0, 100, false);
    add(&mut w, 9, 100, false);
    let m = w.measurement("H264", None, 10_000_000);
    let s = Settings::from([
        (Field::GopFrames, Value::Number(80.)),
        (Field::Fps, Value::Number(20.)),
    ]);
    assert_eq!(m.open_key_interval_us, Some(9_000_000));
    assert!(warnings(&s, &m, false, None).contains(&"skipped_keys"));
    assert!(!warnings(&s, &m, false, Some(5_000_000)).contains(&"clock_skew"));
}

#[tokio::test]
async fn a_separate_secret_backend_reopens_the_same_journal() {
    #[derive(Clone, Default)]
    struct Shared(std::sync::Arc<std::sync::Mutex<MemorySecrets>>);
    impl Secrets for Shared {
        fn get(&self, id: Uuid) -> sw_camera::Result<String> {
            self.0.lock().unwrap().get(id)
        }
        fn put(&mut self, id: Uuid, v: &str) -> sw_camera::Result<()> {
            self.0.lock().unwrap().put(id, v)
        }
        fn delete(&mut self, id: Uuid) -> sw_camera::Result<()> {
            self.0.lock().unwrap().delete(id)
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("catalog");
    let backend = Shared::default();
    let mut vault = Vault::open(&dir, backend.clone()).unwrap();
    let scan = Uuid::new_v4();
    let id = Uuid::from_u128(1);
    assert!(Vault::open(&dir, backend.clone()).is_err());
    vault.put(entry(1), Some("fixture-secret")).unwrap();
    assert_eq!(
        vault
            .authenticate("cam", scan, Some(id), |_| async { Err(Error::Refused) })
            .await,
        Err(Error::Refused)
    );
    drop(vault);
    let mut vault = Vault::open(&dir, backend).unwrap();
    assert_eq!(vault.list()[0].id, id);
    assert_eq!(
        vault
            .authenticate("cam", scan, Some(id), |_| async { panic!("journal lost") })
            .await,
        Err(Error::Refused)
    );
    assert!(
        !std::fs::read_to_string(dir.join("catalog.json"))
            .unwrap()
            .contains("fixture-secret")
    );
}

#[tokio::test]
async fn failed_journal_save_preserves_reservations_and_refusals() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("vault");
    let moved = tmp.path().join("moved");
    let mut v = Vault::open(&dir, MemorySecrets::default()).unwrap();
    v.policy(Duration::ZERO, 2);
    let id = Uuid::from_u128(1);
    let scan = Uuid::new_v4();
    v.put(entry(1), Some("fixture")).unwrap();
    std::fs::rename(&dir, &moved).unwrap();
    assert_eq!(
        v.authenticate("cam", scan, Some(id), |_| async {
            panic!("reservation was not saved")
        })
        .await,
        Err(Error::Storage)
    );
    std::fs::rename(&moved, &dir).unwrap();
    assert_eq!(
        v.authenticate("cam", scan, Some(id), |_| async { Err(Error::Refused) })
            .await,
        Err(Error::Refused)
    );
    std::fs::rename(&dir, &moved).unwrap();
    assert_eq!(v.clear_refused("cam", id), Err(Error::Storage));
    assert_eq!(
        v.authenticate("cam", scan, Some(id), |_| async { panic!("lost refusal") })
            .await,
        Err(Error::Refused)
    );
    std::fs::rename(&moved, &dir).unwrap();
}

/// A login entered for one camera is tried there alone, and its refusal is recorded against
/// that camera exactly as a saved pair's is: the same entry is never sent to it again, and a saved pair with the same
/// account and password counts as refused there too. Another camera may still be sent it.
#[tokio::test]
async fn an_entered_login_is_tried_alone_and_its_refusal_is_kept_like_a_saved_pairs() {
    let mut vault = Vault::new(MemorySecrets::default());
    vault.policy(Duration::from_millis(1), 2);
    vault.put(entry(1), Some("saved")).unwrap();
    let calls = Cell::new(0);
    let reject = |_: Login| {
        calls.set(calls.get() + 1);
        async { Err(Error::Refused) }
    };
    let entered = || Login::new("fixture".into(), "typed".into());
    assert_eq!(
        vault
            .authenticate_entered("cam", Uuid::new_v4(), entered(), reject)
            .await,
        Err(Error::Refused)
    );
    // Only the entered login was sent, not the saved one.
    assert_eq!(calls.get(), 1);
    assert_eq!(
        vault
            .authenticate_entered("cam", Uuid::new_v4(), entered(), reject)
            .await,
        Err(Error::Refused)
    );
    assert_eq!(calls.get(), 1, "a refused entry was sent again");
    // Saved later with the same account and password, it is the same refused pair at this camera.
    vault.put(entry(2), Some("typed")).unwrap();
    assert_eq!(
        vault
            .authenticate("cam", Uuid::new_v4(), Some(Uuid::from_u128(2)), reject)
            .await,
        Err(Error::Refused)
    );
    assert_eq!(calls.get(), 1);
    // Another camera is its own.
    assert_eq!(
        vault
            .authenticate_entered("other", Uuid::new_v4(), entered(), |_| async { Ok(()) })
            .await,
        Ok(())
    );
}

/// The vault's keyed digest is the same for the same data in one vault, and its key is the
/// vault's own: another vault gives another digest, and neither is the data's plain SHA-256.
#[test]
fn a_keyed_digest_is_keyed_with_the_vaults_own_salt() {
    use sha2::Digest;
    let (one, two) = (
        Vault::new(MemorySecrets::default()),
        Vault::new(MemorySecrets::default()),
    );
    let data = b"{\"login\":{\"password\":\"typed\"}}";
    assert_eq!(one.keyed_digest(data), one.keyed_digest(data));
    assert_ne!(one.keyed_digest(data), two.keyed_digest(data));
    assert_ne!(one.keyed_digest(data), one.keyed_digest(b"other"));
    let plain: [u8; 32] = sha2::Sha256::digest(data).into();
    assert_ne!(one.keyed_digest(data), plain);
    // A durable vault keeps its key from the moment it is opened, before anything else is written to it.
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("vault");
    let first = Vault::open_file(&dir).unwrap().keyed_digest(data);
    assert_eq!(Vault::open_file(&dir).unwrap().keyed_digest(data), first);
}

/// A password file the vault wrote whose catalog entry was never saved (the catalog update
/// failed, or the process stopped between them) is removed when the vault next opens, with any temporary file a
/// stopped write left behind; the saved pairs' files stay.
#[test]
fn a_password_file_no_catalog_entry_refers_to_is_removed_when_the_vault_opens() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("vault");
    let mut vault = Vault::open_file(&dir).unwrap();
    vault.put(entry(1), Some("kept-secret")).unwrap();
    drop(vault);
    let pairs = dir.join("pairs");
    FileSecrets::open(&pairs)
        .unwrap()
        .put(Uuid::from_u128(99), "stray-secret")
        .unwrap();
    std::fs::write(pairs.join(".tmpStray1"), "half-written").unwrap();
    let files = |pairs: &std::path::Path| {
        let mut names: Vec<String> = std::fs::read_dir(pairs)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(files(&pairs).len(), 3);
    let vault = Vault::open_file(&dir).unwrap();
    assert_eq!(files(&pairs).len(), 1, "{:?}", files(&pairs));
    assert!(format!("{:?}", vault.login(Uuid::from_u128(1)).unwrap()).contains("redacted"));
    assert!(vault.login(Uuid::from_u128(1)).is_ok());
}
