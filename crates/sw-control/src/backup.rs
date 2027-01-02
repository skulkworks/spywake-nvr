//! Copies of events (`backup.v1`): which events are copied and the places they go to, as the
//! owner set them. What is waiting and what was copied is the server's own `backup.sqlite` (`sw-backup`), never here.
//!
//! A place is a folder, or a bucket in online storage. That one's key is in a private file referred to from
//! `control_vault`, as a notification channel's settings are, and never in a reply, the journal or a settings file.
//!
//! Both are mirrored to admins and carried by backup schema 2, where a table left out keeps the server's. A place's
//! folder is looked at by whoever takes the request, before the write: nothing here opens it, or asks a store anything.
use super::items::Condition;
use super::resources::next_version;
use super::*;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
};
use sw_api::{
    BACKUP_FOLDER, BACKUP_S3, BackupPlace, BackupPlaceSettings, BackupSettings, Deleted, Item,
    PutBackup,
};

/// The kind of the item that says which events are copied, keyed by the installation ID.
pub(crate) const SETTINGS: &str = "backup";
/// The kind of a place.
pub(crate) const PLACE: &str = "backup_place";
/// Its tables in a settings file.
const TABLES: [&str; 2] = ["backup", "backup_places"];

/// Stores what is copied when nothing was chosen, once.
pub(crate) fn seed(
    tx: &rusqlite::Transaction<'_>,
    installation: &str,
    changes: &mut Vec<Value>,
) -> Result<()> {
    let mut settings = serde_json::to_value(BackupSettings::default())?;
    take(SETTINGS, &mut settings);
    if tx.execute(
        "INSERT OR IGNORE INTO control_items(kind,id,version,value) VALUES(?,?,1,?)",
        params![SETTINGS, installation, serde_json::to_string(&settings)?],
    )? > 0
    {
        changes.push(json!({"op":"upsert","entry":{"id":installation,"version":1,"resource":{"kind":SETTINGS,"data":settings}}}));
    }
    Ok(())
}

/// What says whether copies have sound. It is never in the stored item, as an older server would refuse that whole.
const SOUND: &str = "sound";

fn has_sound(db: &Connection, id: &str) -> Result<bool> {
    let said = db
        .prepare_cached("SELECT sound FROM control_backup_sound WHERE id=?")?
        .query_row([id], |r| r.get(0))
        .optional()?;
    Ok(said.unwrap_or(true))
}

/// Puts whether copies have sound into the settings.
pub(crate) fn fill(db: &Connection, kind: &str, id: &str, value: &mut Value) -> Result<()> {
    if kind == SETTINGS
        && let Some(object) = value.as_object_mut()
    {
        object.insert(SOUND.into(), has_sound(db, id)?.into());
    }
    Ok(())
}

/// Takes it out of the settings before they are stored.
pub(crate) fn take(kind: &str, value: &mut Value) -> Option<bool> {
    match value.as_object_mut() {
        Some(object) if kind == SETTINGS => object.remove(SOUND)?.as_bool(),
        _ => None,
    }
}

/// What an import changes of the copies.
#[derive(Default)]
pub(crate) struct ImportedCopies {
    settings: Option<(u64, BackupSettings)>,
    /// Each place written, or erased when `None`.
    places: Vec<(u64, Id, Option<BackupPlace>)>,
}

impl ImportedCopies {
    pub(crate) fn changes(&self) -> bool {
        self.settings.is_some() || !self.places.is_empty()
    }
}

fn unique<T: Ord>(items: &[T]) -> bool {
    items.iter().collect::<BTreeSet<_>>().len() == items.len()
}

fn refused(message: &str, field: &str) -> Error {
    Error::Detail {
        code: "invalid_value",
        message: message.into(),
        field: Some(field.into()),
    }
}

fn secret_missing() -> Error {
    Error::invalid(
        "secret_missing",
        "Give the storage key too.",
        Some("secret_access_key"),
    )
}

fn check_settings(settings: &BackupSettings, known: impl Fn(&Id) -> Result<bool>) -> Result<()> {
    let classes = &settings.classes;
    if classes.len() > 32
        || !unique(classes)
        || classes.iter().any(|c| !sw_api::valid_class_code(*c))
    {
        return Err(refused(
            "The classes must be class codes, each once, 32 at most.",
            "classes",
        ));
    }
    if settings.cameras.len() > 256 || !unique(&settings.cameras) {
        return Err(refused(
            "The cameras must each be listed once, 256 at most.",
            "cameras",
        ));
    }
    for camera in &settings.cameras {
        if !known(camera)? {
            return Err(refused(
                "One of the cameras isn't on this server.",
                "cameras",
            ));
        }
    }
    Ok(())
}

/// The place as it is stored: its name trimmed, and only what belongs to its kind.
fn check_place(mut place: BackupPlace) -> Result<BackupPlace> {
    let name = place.name.trim();
    if name.is_empty() {
        return Err(Error::invalid(
            "name_empty",
            "Give it a name.",
            Some("name"),
        ));
    }
    if name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(Error::invalid(
            "name_too_long",
            "The name must be plain text of at most 64 characters.",
            Some("name"),
        ));
    }
    place.name = name.to_owned();
    match place.kind.as_str() {
        BACKUP_FOLDER => check_folder(&place.settings)?,
        BACKUP_S3 => place.settings = check_store(place.settings)?,
        _ => {
            return Err(Error::Detail {
                code: "unsupported_feature",
                message: "This server can't copy events to a place of this kind.".into(),
                field: Some("kind".into()),
            });
        }
    }
    if !place
        .settings
        .keep_days
        .is_some_and(|days| (1..=sw_api::MAX_BACKUP_KEEP_DAYS).contains(&days))
    {
        return Err(refused(
            "Copies are kept for 1 to 3650 days.",
            "settings.keep_days",
        ));
    }
    Ok(place)
}

fn check_folder(settings: &BackupPlaceSettings) -> Result<()> {
    let only = BackupPlaceSettings {
        directory: settings.directory.clone(),
        keep_days: settings.keep_days,
        ..Default::default()
    };
    if *settings != only {
        return Err(refused(
            "A folder has a directory and days, and nothing else.",
            "settings",
        ));
    }
    let directory = settings.directory.as_deref().unwrap_or_default();
    super::locations::check_directory(directory).map_err(|e| match e {
        Error::Invalid {
            reason, message, ..
        } => Error::invalid(reason, message, Some("settings.directory")),
        e => e,
    })
}

/// Online storage as it is stored: its address in full, and nothing said of the key, which is for whoever stores it to say.
pub fn check_store(mut settings: BackupPlaceSettings) -> Result<BackupPlaceSettings> {
    if settings.directory.is_some() {
        return Err(refused(
            "Online storage has no directory.",
            "settings.directory",
        ));
    }
    let plain = |text: &Option<String>| text.as_deref().unwrap_or_default().trim().to_owned();
    let word = |text: &str, most: usize| {
        !text.is_empty()
            && text.len() <= most
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
    };
    let bucket = plain(&settings.bucket);
    if !word(&bucket, 100) || bucket.starts_with('.') {
        return Err(Error::invalid(
            "bucket_invalid",
            "Give the bucket's name: letters, digits, hyphens and dots.",
            Some("settings.bucket"),
        ));
    }
    let endpoint = plain(&settings.endpoint);
    settings.endpoint = Some(store_address(&endpoint, &bucket).ok_or_else(|| {
        Error::invalid(
            "endpoint_invalid",
            "This isn't a store's address. It looks like s3.us-west-004.backblazeb2.com.",
            Some("settings.endpoint"),
        )
    })?);
    settings.bucket = Some(bucket);
    let region = plain(&settings.region);
    settings.region = (!region.is_empty()).then_some(region);
    if settings.region.as_deref().is_some_and(|r| !word(r, 64)) {
        return Err(refused("This isn't a region's name.", "settings.region"));
    }
    let key_id = plain(&settings.access_key_id);
    if key_id.is_empty() || key_id.len() > 256 || !key_id.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::invalid(
            "key_id_invalid",
            "Give the storage key's ID.",
            Some("settings.access_key_id"),
        ));
    }
    settings.access_key_id = Some(key_id);
    if settings
        .upload_limit_bps
        .is_some_and(|bps| u64::from(bps) > sw_api::MAX_BACKUP_UPLOAD_BPS)
    {
        return Err(refused(
            "The upload limit is too high.",
            "settings.upload_limit_bps",
        ));
    }
    settings.credential_set = None;
    Ok(settings)
}

/// A store's address with its scheme and nothing behind the name; the bucket behind it, as some companies show it, goes.
/// Without TLS only for a store at home.
fn store_address(text: &str, bucket: &str) -> Option<String> {
    let whole = if text.contains("://") {
        text.to_owned()
    } else {
        format!("https://{text}")
    };
    let url = url::Url::parse(&whole).ok()?;
    let host = url.host_str()?.to_owned();
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let at_home = match bare.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00,
        Err(_) => !host.contains('.') || host.ends_with(".local"),
    };
    let path = url.path().trim_matches('/');
    let fine = match url.scheme() {
        "https" => host.contains('.') || at_home,
        "http" => at_home,
        _ => false,
    };
    if !fine
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(path.is_empty() || path == bucket)
        || whole.len() > 253
    {
        return None;
    }
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{}://{host}{port}", url.scheme()))
}

/// The region a store at `endpoint` signs for, unless the owner named one: `us-west-004` of
/// `s3.us-west-004.backblazeb2.com`, `auto` at Cloudflare R2.
pub fn store_region(endpoint: &str, given: Option<&str>) -> String {
    if let Some(given) = given {
        return given.to_owned();
    }
    let host = endpoint.split("//").nth(1).unwrap_or(endpoint);
    let parts: Vec<&str> = host.split(['.', ':']).collect();
    match parts.as_slice() {
        [.., "r2", "cloudflarestorage", "com"] => "auto",
        ["s3", region, _, _] if region.contains('-') => region,
        _ => "us-east-1",
    }
    .to_owned()
}

/// Two places never share a folder, and neither is inside the other's.
fn check_apart<'a>(places: impl Iterator<Item = &'a BackupPlace>) -> Result<()> {
    let places: Vec<&BackupPlace> = places.collect();
    let folders: Vec<&Path> = places
        .iter()
        .filter_map(|p| p.settings.directory.as_deref())
        .map(Path::new)
        .collect();
    let clash = folders.iter().enumerate().any(|(n, a)| {
        folders[n + 1..]
            .iter()
            .any(|b| a.starts_with(b) || b.starts_with(a))
    });
    if clash {
        return Err(Error::invalid(
            "folder_taken",
            "Copies already go to this folder.",
            Some("settings.directory"),
        ));
    }
    let mut buckets = BTreeSet::new();
    for place in places.iter().filter(|p| p.kind == BACKUP_S3) {
        if !buckets.insert((&place.settings.endpoint, &place.settings.bucket)) {
            return Err(Error::invalid(
                "bucket_taken",
                "Copies already go to this bucket.",
                Some("settings.bucket"),
            ));
        }
    }
    if places.len() > sw_api::MAX_BACKUP_PLACES {
        return Err(refused("There are 8 places already.", "backup_places"));
    }
    Ok(())
}

/// Whether the storage key of `before` still fits `after`.
fn same_login(before: &BackupPlace, after: &BackupPlace) -> bool {
    let login = |p: &BackupPlace| {
        let s = &p.settings;
        (p.kind.clone(), s.endpoint.clone(), s.access_key_id.clone())
    };
    after.kind == BACKUP_S3 && login(before) == login(after)
}

impl Authorized<'_> {
    /// Which events are copied, admin only.
    pub fn backup_settings(&self) -> Result<Item<BackupSettings>> {
        let item = self.resource(ResourceKind::Backup, self.installation)?;
        Ok(Item {
            id: item.id,
            version: item.version,
            value: serde_json::from_value(item.value)?,
        })
    }

    /// Keeps whether copies have sound, where the item that was written says it.
    pub(crate) fn save_copied_sound(&self, id: &Id, sound: Option<bool>) -> Result<()> {
        if let Some(sound) = sound {
            self.tx.execute(
                "INSERT OR REPLACE INTO control_backup_sound VALUES(?,?)",
                params![id.as_str(), sound],
            )?;
        }
        Ok(())
    }

    /// The settings a client sends. One that doesn't know of sound leaves it out, and it stays as it is. Admin only.
    pub fn sent_backup_settings(&self, mut sent: Value) -> Result<BackupSettings> {
        self.admin()?;
        if let Some(object) = sent.as_object_mut()
            && !object.contains_key(SOUND)
        {
            object.insert(
                SOUND.into(),
                has_sound(self.tx, self.installation.as_str())?.into(),
            );
        }
        serde_json::from_value(sent).map_err(|_| Error::Rule("malformed"))
    }

    /// The same for a settings file.
    pub(crate) fn keep_copied_sound(&self, file: &mut toml::Table) -> Result<()> {
        if let Some(settings) = file.get_mut(SETTINGS).and_then(toml::Value::as_table_mut)
            && !settings.contains_key(SOUND)
        {
            let now = has_sound(self.tx, self.installation.as_str())?;
            settings.insert(SOUND.into(), now.into());
        }
        Ok(())
    }

    /// Replace which events are copied, admin only, with the version it was read at.
    pub fn put_backup_settings(
        &mut self,
        condition: Condition,
        settings: BackupSettings,
    ) -> Result<Item<BackupSettings>> {
        self.admin()?;
        let version = self.check(SETTINGS, self.installation, condition)?;
        check_settings(&settings, |id| self.known("camera", id.as_str()))?;
        let current = self.backup_settings()?;
        if current.value == settings {
            return Ok(current);
        }
        let item = self.save(SETTINGS, self.installation, version, settings)?;
        self.bump_config()?;
        Ok(item)
    }

    /// Every place copies go to, admin only.
    pub fn backup_places(&self) -> Result<BTreeMap<Id, BackupPlace>> {
        self.admin()?;
        self.collection(ResourceKind::BackupPlace)
    }

    /// Everything about a write of a place but its folder: the place as [`Authorized::put_backup_place`] would store it, and
    /// the one it replaces. `secret` when it brings a storage key.
    pub fn check_backup_place(
        &self,
        id: &Id,
        condition: Condition,
        place: BackupPlace,
        secret: bool,
    ) -> Result<(BackupPlace, Option<BackupPlace>)> {
        self.admin()?;
        self.check(PLACE, id, condition)?;
        let mut place = check_place(place)?;
        let mut places = self.backup_places()?;
        let before = places.remove(id);
        if before.as_ref().is_some_and(|b| b.kind != place.kind) {
            return Err(refused("A place stays what it is.", "kind"));
        }
        if place.kind == BACKUP_S3 {
            let same = before.as_ref().is_some_and(|b| same_login(b, &place));
            let bucket = |p: &BackupPlace| p.settings.bucket.clone();
            if secret || !same || before.as_ref().map(bucket) != Some(bucket(&place)) {
                // Events go on being sent there after the session that set it up has ended.
                self.full_sign_in()?;
            }
            let kept = same && self.vault_ref(ResourceKind::BackupPlace, id)?.is_some();
            if !secret && !kept {
                return Err(secret_missing());
            }
            place.settings.credential_set = Some(true);
        } else if secret {
            return Err(refused("A folder has no key.", "secret_access_key"));
        }
        check_apart(places.values().chain([&place]))?;
        Ok((place, before))
    }

    /// Create or replace a place, admin only. Its folder was looked at before. `secret` is the reference of a newly written
    /// storage key. Returns the item, and the reference it replaced, which the caller removes after commit.
    pub fn put_backup_place(
        &mut self,
        id: &Id,
        condition: Condition,
        place: BackupPlace,
        secret: Option<&str>,
    ) -> Result<(Item<Value>, Option<String>)> {
        let (place, _) = self.check_backup_place(id, condition, place, secret.is_some())?;
        let version = self.check(PLACE, id, condition)?;
        let mut replaced = None;
        if let Some(reference) = secret {
            replaced = self.vault_ref(ResourceKind::BackupPlace, id)?;
            self.tx.execute(
                "INSERT INTO control_vault VALUES(?,?,?) ON CONFLICT(kind,id) DO UPDATE SET ref=excluded.ref",
                params![PLACE, id.as_str(), reference],
            )?;
        }
        self.save(PLACE, id, version, place)?;
        self.bump_config()?;
        Ok((self.resource(ResourceKind::BackupPlace, id)?, replaced))
    }

    /// Stop copying to a place, admin only. The copies in it stay. Returns the reference of its storage key, for removal
    /// after commit.
    pub fn delete_backup_place(
        &mut self,
        id: &Id,
        condition: Condition,
    ) -> Result<(Deleted, Option<String>)> {
        self.admin()?;
        if matches!(condition, Condition::Create) {
            return Err(Error::Rule("malformed"));
        }
        let version = self.check(PLACE, id, condition)?;
        let reference = self.forget_secret(id)?;
        let deleted = self.erase(PLACE, id, version)?;
        self.bump_config()?;
        Ok((deleted, reference))
    }

    fn forget_secret(&mut self, id: &Id) -> Result<Option<String>> {
        let reference = self.vault_ref(ResourceKind::BackupPlace, id)?;
        self.tx.execute(
            "DELETE FROM control_vault WHERE kind=? AND id=?",
            params![PLACE, id.as_str()],
        )?;
        Ok(reference)
    }

    /// The store to try out for the place `id`, which may be new, and the reference of the key it has when `secret` brings
    /// none. Admin only, with a full sign-in: it makes the server sign in somewhere.
    pub fn test_backup_place(
        &self,
        id: &Id,
        settings: BackupPlaceSettings,
        secret: bool,
    ) -> Result<(BackupPlaceSettings, Option<String>)> {
        self.full_sign_in()?;
        let settings = check_store(settings)?;
        if secret {
            return Ok((settings, None));
        }
        let place = BackupPlace {
            name: String::new(),
            enabled: true,
            kind: BACKUP_S3.into(),
            settings,
        };
        let same = self
            .backup_places()?
            .get(id)
            .is_some_and(|before| same_login(before, &place));
        let reference = match same {
            true => self.vault_ref(ResourceKind::BackupPlace, id)?,
            false => None,
        };
        match reference {
            Some(reference) => Ok((place.settings, Some(reference))),
            None => Err(secret_missing()),
        }
    }

    /// The reference of every place's storage key, admin only.
    pub fn backup_secrets(&self) -> Result<BTreeMap<String, String>> {
        self.admin()?;
        let mut q = self
            .tx
            .prepare("SELECT id,ref FROM control_vault WHERE kind=?")?;
        let refs = q
            .query_map([PLACE], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(refs)
    }

    /// Schema 2's members.
    pub(crate) fn export_copies(&self, backup: &mut PutBackup) -> Result<()> {
        backup.backup = Some(self.backup_settings()?.value);
        let mut places = self.backup_places()?;
        for place in places.values_mut() {
            place.settings.credential_set = None;
        }
        backup.backup_places = Some(places);
        Ok(())
    }

    /// What `next` changes of the copies. Takes its two members out; one it leaves out keeps the server's.
    pub(crate) fn import_copies(&self, next: &mut PutBackup) -> Result<ImportedCopies> {
        let mut plan = ImportedCopies::default();
        if let Some(settings) = next.backup.take() {
            check_settings(&settings, |id| {
                Ok(next.cameras.contains_key(id) || self.known("camera", id.as_str())?)
            })?;
            let now = self.backup_settings()?;
            if now.value != settings {
                plan.settings = Some((next_version(now.version)?, settings));
            }
        }
        let Some(places) = next.backup_places.take() else {
            return Ok(plan);
        };
        let places = places
            .into_iter()
            .map(|(id, place)| Ok((id, check_place(place)?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        check_apart(places.values())?;
        let before = self.backup_places()?;
        let version = |id: &Id| {
            let now = self.raw_item(ResourceKind::BackupPlace, id)?;
            let condition = now.map_or(Condition::Create, |i| Condition::Match(i.version.into()));
            self.check(PLACE, id, condition)
        };
        for id in before.keys().filter(|id| !places.contains_key(*id)) {
            plan.places.push((version(id)?, id.clone(), None));
        }
        for (id, mut place) in places {
            if place.kind == BACKUP_S3 {
                // A file never brings the storage key. The server keeps the one it has for the same login.
                let same = before.get(&id).is_some_and(|b| same_login(b, &place));
                let kept = same && self.vault_ref(ResourceKind::BackupPlace, &id)?.is_some();
                place.settings.credential_set = Some(kept);
            }
            if before.get(&id) == Some(&place) {
                continue;
            }
            // A place erased since the file was made comes back under a new ID: nothing else in a file names it.
            match version(&id) {
                Err(Error::Rule("retired_id")) => plan.places.push((1, super::id()?, Some(place))),
                version => plan.places.push((version?, id, Some(place))),
            }
        }
        Ok(plan)
    }

    pub(crate) fn apply_copies(&mut self, plan: ImportedCopies) -> Result<()> {
        if let Some((version, settings)) = plan.settings {
            self.save(SETTINGS, self.installation, version, settings)?;
        }
        for (version, id, place) in plan.places {
            match place {
                Some(place) => {
                    if place.settings.credential_set != Some(true) {
                        // Its file goes at the next start, as every secret file nothing refers to.
                        self.forget_secret(&id)?;
                    }
                    self.save(PLACE, &id, version, place)?;
                }
                None => {
                    self.forget_secret(&id)?;
                    self.erase(PLACE, &id, version)?;
                }
            }
        }
        Ok(())
    }
}

/// Schemas 0 and 1 don't have them: there they are malformed.
pub(crate) fn refuse_in_old_schema(table: &toml::Table) -> Result<()> {
    match TABLES.iter().find(|name| table.contains_key(**name)) {
        Some(name) => Err(Error::Detail {
            code: "malformed",
            message: "Copies of events are in backup schema 2 only.".into(),
            field: Some((*name).into()),
        }),
        None => Ok(()),
    }
}
