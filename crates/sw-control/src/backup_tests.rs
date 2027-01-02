//! Copies of events in the control database: what is copied when nothing was chosen, who may change it, the checks of a
//! place, and the settings file.
use super::*;
use sw_api::{BackupPlace, BackupPlaceSettings, BackupSettings};

fn owner<T>(c: &mut Control, op: impl FnOnce(&mut Authorized<'_>) -> Result<T>) -> Result<T> {
    c.authorized(Credential::Owner, "unix", op)
}

fn place(name: &str, directory: &str) -> BackupPlace {
    BackupPlace {
        name: name.into(),
        enabled: true,
        kind: sw_api::BACKUP_FOLDER.into(),
        settings: BackupPlaceSettings {
            directory: Some(directory.into()),
            keep_days: Some(90),
            ..Default::default()
        },
    }
}

fn store(endpoint: &str, bucket: &str) -> BackupPlace {
    BackupPlace {
        name: "Cloud".into(),
        enabled: true,
        kind: sw_api::BACKUP_S3.into(),
        settings: BackupPlaceSettings {
            keep_days: Some(90),
            endpoint: Some(endpoint.into()),
            bucket: Some(bucket.into()),
            access_key_id: Some("key-id".into()),
            ..Default::default()
        },
    }
}

fn code(e: Error) -> (&'static str, Option<&'static str>) {
    (e.code().unwrap_or("unavailable"), e.reason())
}

#[test]
fn people_vehicles_and_animals_of_every_camera_are_copied_until_the_owner_says_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let item = owner(&mut c, |a| a.backup_settings()).unwrap();
    assert_eq!(item.value, BackupSettings::default());
    assert_eq!(item.value.classes, [1, 2, 3]);
    assert!(!item.value.motion && !item.value.left_objects && item.value.cameras.is_empty());

    let write = |c: &mut Control, settings: BackupSettings, version: u64| {
        owner(c, |a| {
            a.put_backup_settings(Condition::Match(version), settings)
        })
    };
    let motion = BackupSettings {
        motion: true,
        ..item.value
    };
    let saved = write(&mut c, motion.clone(), 1).unwrap();
    assert_eq!((u64::from(saved.version), &saved.value), (2, &motion));
    assert!(matches!(
        write(&mut c, motion.clone(), 1),
        Err(Error::Stale(Some(2)))
    ));
    for bad in [
        BackupSettings {
            classes: vec![1, 1],
            ..motion.clone()
        },
        BackupSettings {
            classes: vec![100],
            ..motion.clone()
        },
        BackupSettings {
            cameras: vec![id().unwrap()],
            ..motion.clone()
        },
    ] {
        assert_eq!(code(write(&mut c, bad, 2).unwrap_err()).0, "invalid_value");
    }
}

#[test]
fn a_place_is_checked_before_it_is_stored_and_none_shares_a_folder() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let (first, second) = (id().unwrap(), id().unwrap());
    let put = |c: &mut Control, id: &Id, condition, place| {
        owner(c, |a| a.put_backup_place(id, condition, place, None))
    };
    put(
        &mut c,
        &first,
        Condition::Create,
        place(" Backup disk ", "/Volumes/Backup/Events"),
    )
    .unwrap();
    let stored = owner(&mut c, |a| a.backup_places()).unwrap();
    assert_eq!(stored[&first].name, "Backup disk");

    let mut refusal = |id: &Id, p: BackupPlace| {
        let condition = Condition::Create;
        code(put(&mut c, id, condition, p).unwrap_err())
    };
    // The same folder, one inside it and one around it.
    for taken in [
        "/Volumes/Backup/Events",
        "/Volumes/Backup/Events/More",
        "/Volumes/Backup",
    ] {
        assert_eq!(
            refusal(&second, place("Two", taken)),
            ("invalid_value", Some("folder_taken"))
        );
    }
    assert_eq!(
        refusal(&second, place("Two", "Events")).1,
        Some("not_absolute")
    );
    assert_eq!(
        refusal(&second, place(" ", "/Volumes/B/E")).1,
        Some("name_empty")
    );
    let mut cloud = place("Cloud", "/Volumes/B/E");
    cloud.kind = "sftp".into();
    assert_eq!(refusal(&second, cloud).0, "unsupported_feature");
    let mut never = place("Two", "/Volumes/B/E");
    never.settings.keep_days = Some(0);
    assert_eq!(refusal(&second, never).0, "invalid_value");

    // Erased, its folder is free again and its ID never is.
    owner(&mut c, |a| {
        a.delete_backup_place(&first, Condition::Match(1))
    })
    .unwrap();
    put(
        &mut c,
        &second,
        Condition::Create,
        place("Two", "/Volumes/Backup/Events"),
    )
    .unwrap();
}

#[test]
fn the_settings_file_carries_the_copies_and_keeps_what_it_leaves_out() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let disk = id().unwrap();
    owner(&mut c, |a| {
        a.put_backup_place(
            &disk,
            Condition::Create,
            place("Disk", "/Volumes/Backup/Events"),
            None,
        )?;
        a.put_backup_settings(
            Condition::Match(1),
            BackupSettings {
                classes: vec![1],
                ..Default::default()
            },
        )
    })
    .unwrap();
    let export = |c: &mut Control, schema| owner(c, |a| a.export_config_schema(schema)).unwrap().1;
    let import = |c: &mut Control, table: &toml::Table| {
        let text = toml::to_string(table).unwrap();
        owner(c, |a| {
            let version = a.config_version()?;
            a.import_config(Condition::Match(version), &text)
                .map(|_| ())
        })
    };
    let now = |c: &mut Control| {
        owner(c, |a| Ok((a.backup_settings()?.value, a.backup_places()?))).unwrap()
    };
    assert!(!export(&mut c, 1).contains("backup"));
    let before = now(&mut c);
    let file: toml::Table = toml::from_str(&export(&mut c, 2)).unwrap();

    // Left out: kept. In an old schema: refused.
    let mut without = file.clone();
    without.remove("backup");
    without.remove("backup_places");
    import(&mut c, &without).unwrap();
    assert_eq!(now(&mut c), before);
    let mut old = file.clone();
    old.insert("schema_version".into(), toml::Value::Integer(1));
    assert_eq!(code(import(&mut c, &old).unwrap_err()).0, "malformed");

    // An empty list erases the place, and the first file brings it back under another ID.
    let mut none = file.clone();
    none.insert(
        "backup_places".into(),
        toml::Value::Table(toml::Table::new()),
    );
    import(&mut c, &none).unwrap();
    assert!(now(&mut c).1.is_empty());
    import(&mut c, &file).unwrap();
    let after = now(&mut c);
    assert_eq!(after.0, before.0);
    let (new, back) = after.1.into_iter().next().unwrap();
    assert!(new != disk && back == before.1[&disk]);
}

#[test]
fn copies_have_sound_unless_somebody_said_no_and_an_older_server_reads_the_settings() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let sound = |c: &mut Control| owner(c, |a| Ok(a.backup_settings()?.value.sound)).unwrap();
    let stored = |c: &Control| -> String {
        let sql = "SELECT value FROM control_items WHERE kind='backup'";
        c.db.query_row(sql, [], |r| r.get(0)).unwrap()
    };
    let send = |c: &mut Control, version, sent: serde_json::Value| {
        owner(c, |a| {
            let settings = a.sent_backup_settings(sent)?;
            a.put_backup_settings(Condition::Match(version), settings)
        })
    };
    assert!(sound(&mut c) && !stored(&c).contains("sound"));

    let mut sent = serde_json::to_value(BackupSettings::default()).unwrap();
    sent["sound"] = false.into();
    let item = send(&mut c, 1, sent.clone()).unwrap();
    assert_eq!((u64::from(item.version), item.value.sound), (2, false));
    // Nothing of it where an older server looks, and a client that doesn't know of it changes nothing.
    assert!(!sound(&mut c) && !stored(&c).contains("sound"));
    sent.as_object_mut().unwrap().remove("sound");
    sent["motion"] = true.into();
    assert!(!send(&mut c, 2, sent.clone()).unwrap().value.sound);
    sent["sound"] = "yes".into();
    assert_eq!(code(send(&mut c, 3, sent).unwrap_err()).0, "malformed");

    // A settings file brings it along, and one from before keeps what the server has.
    let file = owner(&mut c, |a| a.export_config_schema(2)).unwrap().1;
    let mut file: toml::Table = toml::from_str(&file).unwrap();
    let mut import = |said: Option<bool>| {
        let settings = file["backup"].as_table_mut().unwrap();
        settings.remove("sound");
        settings.extend(said.map(|said| ("sound".into(), said.into())));
        let text = toml::to_string(&file).unwrap();
        owner(&mut c, |a| {
            let version = a.config_version()?;
            a.import_config(Condition::Match(version), &text)?;
            Ok(a.backup_settings()?.value.sound)
        })
        .unwrap()
    };
    assert!(!import(None) && import(Some(true)) && import(None) && !import(Some(false)));
}

#[test]
fn a_folder_is_opened_as_the_drive_takes_its_name_and_never_through_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(base.join("Caf\u{e9}/copies")).unwrap();
    std::os::unix::fs::symlink(base.join("Caf\u{e9}"), base.join("link")).unwrap();
    assert!(open_folder(&base.join("Caf\u{e9}/copies")).is_ok());
    #[cfg(target_os = "macos")]
    assert!(open_folder(&base.join("cafe\u{301}/Copies")).is_ok());
    for through in ["link", "link/copies"] {
        let refused = open_folder(&base.join(through)).unwrap_err();
        assert_eq!(refused.reason(), Some("folder_link"), "{through}");
    }
}

#[test]
fn a_storage_key_stays_with_its_login_and_leaves_in_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::open(dir.path()).unwrap();
    let cloud = id().unwrap();
    let b2 = "s3.us-west-004.backblazeb2.com";
    let mut put = |version: Option<u64>, place: BackupPlace, secret: Option<&str>| {
        let condition = version.map_or(Condition::Create, Condition::Match);
        owner(&mut c, |a| {
            a.put_backup_place(&cloud, condition, place, secret)
        })
    };
    let missing = put(None, store(b2, "mine"), None).unwrap_err();
    assert_eq!(missing.reason(), Some("secret_missing"));
    let (item, _) = put(None, store(b2, "mine"), Some("backup-one")).unwrap();
    assert_eq!(item.value["settings"]["endpoint"], format!("https://{b2}"));
    assert_eq!(item.value["settings"]["credential_set"], true);

    // Another bucket of the same account keeps it, another store or key doesn't.
    let (item, replaced) = put(Some(1), store(b2, "other"), None).unwrap();
    assert_eq!((u64::from(item.version), replaced), (2, None));
    let elsewhere = put(Some(2), store("s3.example.net", "other"), None).unwrap_err();
    assert_eq!(elsewhere.reason(), Some("secret_missing"));
    let (_, replaced) = put(Some(2), store(b2, "other"), Some("backup-two")).unwrap();
    assert_eq!(replaced.as_deref(), Some("backup-one"));

    let file = owner(&mut c, |a| a.export_config_schema(2)).unwrap().1;
    assert!(file.contains("backblazeb2") && !file.contains("backup-two"));
    assert!(!file.contains("credential_set"));
    let import = |c: &mut Control, text: &str| {
        owner(c, |a| {
            let version = a.config_version()?;
            a.import_config(Condition::Match(version), text).map(|_| ())
        })
    };
    let secrets = |c: &mut Control| owner(c, |a| a.backup_secrets()).unwrap();
    import(&mut c, &file).unwrap();
    assert_eq!(secrets(&mut c)[cloud.as_str()], "backup-two");
    import(&mut c, &file.replace("key-id", "another")).unwrap();
    assert!(secrets(&mut c).is_empty());
    let places = owner(&mut c, |a| a.backup_places()).unwrap();
    assert_eq!(places[&cloud].settings.credential_set, Some(false));
}

#[test]
fn a_stores_address_is_taken_as_companies_show_it() {
    let address = |endpoint: &str| {
        let settings = store(endpoint, "mine").settings;
        super::backup::check_store(settings).map(|s| s.endpoint.unwrap())
    };
    for (given, wanted) in [
        (
            "https://abc.r2.cloudflarestorage.com/mine",
            "https://abc.r2.cloudflarestorage.com",
        ),
        (
            " s3.eu-central-003.backblazeb2.com/ ",
            "https://s3.eu-central-003.backblazeb2.com",
        ),
        ("http://192.168.1.4:9000", "http://192.168.1.4:9000"),
    ] {
        assert_eq!(address(given).unwrap(), wanted);
    }
    for bad in [
        "",
        "http://s3.example.com",
        "https://me:x@s3.example.com",
        "s3.example.com/else",
        "ftp://a.b",
    ] {
        assert_eq!(
            address(bad).unwrap_err().reason(),
            Some("endpoint_invalid"),
            "{bad}"
        );
    }
    let region = |endpoint| super::backup::store_region(endpoint, None);
    assert_eq!(
        region("https://s3.us-west-004.backblazeb2.com"),
        "us-west-004"
    );
    assert_eq!(region("https://abc.r2.cloudflarestorage.com"), "auto");
    assert_eq!(region("http://192.168.1.4:9000"), "us-east-1");
    assert_eq!(
        super::backup::store_region("https://s3.example.com", Some("x")),
        "x"
    );
}
