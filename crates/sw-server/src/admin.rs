//! CLI administration uses the resident owner's Unix socket. Offline edits take the same service lock and call the same handler.
use crate::{config::Database, secrets::FileSecrets};
use anyhow::{Result, anyhow};
use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use sw_control::{Control, Credential, Error as ControlError};

struct AdminError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl AdminError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
    fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, code, message)
    }
    fn from_control(err: ControlError) -> Self {
        match err {
            ControlError::Rule("invalid_camera_key") => Self::invalid(
                "invalid_camera_key",
                "invalid camera key: use only ASCII letters, digits, '-' and '_'; put a display name with spaces in --name",
            ),
            ControlError::Rule("invalid_display_name") => Self::invalid(
                "invalid_display_name",
                "invalid display name: must be 1 to 64 characters after trimming and contain at least one visible character",
            ),
            ControlError::Rule("unprintable_display_name") => Self::invalid(
                "unprintable_display_name",
                "invalid display name: holds a character that cannot be shown (use 1 to 64 visible characters without control, invisible, or direction-changing characters)",
            ),
            ControlError::Rule("invalid_quota_format") => Self::invalid(
                "invalid_quota_format",
                "invalid size: use a whole number followed by MB, GB, or TB with no space (for example 500GB or 2TB), or `none`",
            ),
            ControlError::Rule("quota_too_small") => Self::invalid(
                "quota_too_small",
                "footage cap must be at least 1 GB (or `none` to remove the cap)",
            ),
            ControlError::Rule("quota_too_large") => Self::invalid(
                "quota_too_large",
                format!(
                    "footage cap exceeds the maximum the server accepts ({} bytes)",
                    sw_control::MAX_QUOTA_BYTES
                ),
            ),
            ControlError::Rule("retired_id") => Self::new(
                StatusCode::CONFLICT,
                "retired_id",
                "that camera key belonged to a removed camera and cannot be reused; choose a different key",
            ),
            ControlError::Rule("already_exists") => Self::new(
                StatusCode::CONFLICT,
                "already_exists",
                "a camera with that key already exists; choose a different key or remove it first",
            ),
            ControlError::Rule("not_found") => Self::new(
                StatusCode::NOT_FOUND,
                "not_found",
                "requested item was not found",
            ),
            ControlError::Rule("malformed") => Self::new(
                StatusCode::BAD_REQUEST,
                "malformed",
                "malformed input; check the command arguments or file syntax and try again",
            ),
            ControlError::Rule("invalid_value") => Self::invalid(
                "invalid_value",
                "request refused due to an invalid value; check the arguments and try again",
            ),
            ControlError::Rule("forbidden") => Self::new(
                StatusCode::FORBIDDEN,
                "forbidden",
                "this command requires the server owner account",
            ),
            ControlError::Rule("images_offline") => Self::new(
                StatusCode::CONFLICT,
                "images_offline",
                "the images location is set, changed and removed only with `spywake analysis images move`, with the server stopped",
            ),
            ControlError::Rule("in_use") => Self::new(
                StatusCode::CONFLICT,
                "in_use",
                "resource is still in use; remove references to it first",
            ),
            ControlError::Invalid { message, .. } => Self::invalid("invalid_value", message),
            ControlError::Detail { code, message, .. } => Self::new(
                if code == "malformed" {
                    StatusCode::BAD_REQUEST
                } else {
                    StatusCode::CONFLICT
                },
                code,
                message,
            ),
            ControlError::Rule(code) => Self::invalid(
                code,
                format!(
                    "request refused ({}); check the arguments and try again",
                    code.replace('_', " ")
                ),
            ),
            ControlError::Throttled(seconds) => Self::new(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                format!("too many requests, try again in {seconds} seconds"),
            ),
            ControlError::Stale(_) => Self::new(
                StatusCode::PRECONDITION_FAILED,
                "stale_version",
                "configuration changed while applying the request; run the command again",
            ),
            ControlError::Unavailable => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "server state is temporarily unavailable; try again",
            ),
        }
    }
    fn from_config(err: sw_control::recorder::ConfigError) -> Self {
        use sw_control::recorder::ConfigError;
        match err {
            ConfigError::Camera(_) => Self::invalid(
                "invalid_camera_key",
                "invalid camera key: use only ASCII letters, digits, '-' and '_'; put a display name with spaces in --name",
            ),
            ConfigError::Invalid(reason) => Self::invalid("invalid_value", reason),
            ConfigError::Volume(_) => Self::invalid(
                "invalid_value",
                "footage volume is unavailable; verify the directory exists on its mounted volume",
            ),
            ConfigError::Database(_) | ConfigError::Encoding(_) => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "configuration database is temporarily unavailable; try again",
            ),
        }
    }
}

impl IntoResponse for AdminError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(sw_api::ApiError {
                code: self.code.into(),
                message: self.message,
                field: None,
                current_version: None,
                reason: None,
            }),
        )
            .into_response()
    }
}

impl From<ControlError> for AdminError {
    fn from(err: ControlError) -> Self {
        Self::from_control(err)
    }
}

impl From<sw_control::recorder::ConfigError> for AdminError {
    fn from(err: sw_control::recorder::ConfigError) -> Self {
        Self::from_config(err)
    }
}

impl From<std::io::Error> for AdminError {
    fn from(_: std::io::Error) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "local storage I/O failed; check directory permissions and disk state",
        )
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Admin {
    Add {
        name: String,
        display_name: Option<String>,
        main: String,
        sub: String,
        login: Option<(String, sw_api::Secret)>,
    },
    Rename {
        key: String,
        display_name: String,
    },
    Remove {
        name: String,
    },
    /// What `camera remove --purge` would delete: answers a [`crate::purge::Preview`].
    RemovalCount {
        name: String,
    },
    /// `camera remove --purge` once confirmed: the removal with the camera's version as its If-Match
    /// and `key` as its Idempotency-Key. Answers the receipt.
    Purge {
        name: String,
        version: u64,
        key: String,
    },
    List {
        long: bool,
    },
    Import {
        text: String,
        #[serde(default)]
        replace: bool,
    },
    Export,
    Initialize,
    StorageShow,
    StorageQuota {
        size: String,
        yes: bool,
    },
    /// Scan `<data>/models/` again and record the installed packages (after `spywake models install`).
    ModelsRescan,
    /// What the analysis image directory holds of the store: its marker and how many of the store's packs are there,
    /// missing or short (`spywake analysis images trust`, before it asks).
    ImagesSurvey,
    /// [`Admin::ImagesSurvey`] for a move (`spywake analysis images move`, before it asks): on a data directory with
    /// no analysis store yet, an empty survey of the image directory instead of a refusal, since a move there only
    /// records the location.
    ImagesMoveSurvey,
    /// Write the analysis store's marker into its image directory: the owner's decision that it is the store's
    /// (`spywake analysis images trust`).
    ImagesTrust,
    /// Move the analysis stills to `directory`, made (or kept) the `images` storage location, named `name` when one is
    /// created; with `None`, back to the data directory, removing the location (`spywake analysis images move`).
    /// Only with the server stopped.
    ImagesMove {
        directory: Option<PathBuf>,
        name: Option<String>,
    },
}

/// What [`Admin::ImagesMove`] did.
#[derive(Serialize, Deserialize)]
pub struct ImagesMoved {
    /// The old image directory.
    pub from: PathBuf,
    /// The new one.
    pub to: PathBuf,
    /// Packs copied.
    pub packs: u64,
    /// Bytes copied.
    pub bytes: u64,
    /// Old copies deleted.
    pub removed: u64,
    /// Entries left in the old directory.
    pub left: u64,
    /// Why the old copies were not deleted, when they were not (the move itself is done; running it again deletes
    /// them).
    pub cleanup_error: Option<String>,
    /// A rerun after the switch, which only finished deleting the old copies.
    pub cleanup_only: bool,
    /// The new directory was the old one (through a link): nothing was copied or deleted.
    pub in_place: bool,
    /// The link in the data directory that led to the new location, no longer used: the person removes it.
    pub link: Option<PathBuf>,
    /// A rerun found a move record naming the directory in use as its source: nothing was deleted, and the record was
    /// removed.
    #[serde(default)]
    pub record_dropped: bool,
}

/// What [`Admin::ImagesSurvey`] answers.
#[derive(Serialize, Deserialize)]
pub struct ImagesSurvey {
    /// The image directory.
    pub root: PathBuf,
    /// `none`, `this` (the store's own) or `other` (another store's).
    pub marker: String,
    /// The store's packs there with at least their recorded length.
    pub present: u64,
    /// The store's packs not there.
    pub missing: u64,
    /// The store's packs there but shorter than their recorded length.
    pub short: u64,
}

pub async fn call(data: &Path, request: Admin) -> Result<Vec<u8>> {
    let path = "/local/admin";
    let body = serde_json::to_vec(&request)?;
    // Relative socket names on macOS allow long data directory paths.
    std::env::set_current_dir(data)?;
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data.join("service.lock"))?;
    // The lock is held by a running server, which answers on its socket once it has opened it, or by another offline
    // command, which never opens one and releases the lock when it finishes: wait for either,
    // for at most LOCK_WAIT. A socket that cannot be connected to (one a stopped server left behind, while another
    // offline command holds the lock) is no answer: nothing was sent, so the wait goes on.
    let deadline = tokio::time::Instant::now() + LOCK_WAIT;
    loop {
        match lock.try_lock() {
            Ok(()) => {
                return sw_serve::offline_request(
                    data,
                    router(data.to_owned(), None, None),
                    path,
                    body,
                )
                .await
                .map_err(format_serve_error);
            }
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        let late = tokio::time::Instant::now() >= deadline;
        if late || Path::new("control.sock").exists() {
            let socket = Path::new("control.sock");
            match sw_serve::local_request(data, socket, Method::POST, path, body.clone()).await {
                Err(sw_serve::ServeError::Io(e)) if !late && not_connected(&e) => {}
                result => return result.map_err(format_serve_error),
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Whether a local request failed before it was sent: the socket is gone, or nothing listens on it.
fn not_connected(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
    )
}

/// How long a command waits for `service.lock` held by another command, or for a starting server's socket.
const LOCK_WAIT: Duration = Duration::from_secs(30);

fn format_serve_error(err: sw_serve::ServeError) -> anyhow::Error {
    match err {
        sw_serve::ServeError::Refused { message, .. } => anyhow!("{message}"),
        sw_serve::ServeError::Io(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            anyhow!(
                "the server control socket could not be reached; wait a moment or check `spywake run`"
            )
        }
        sw_serve::ServeError::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            anyhow!("data directory or control socket must be owner-only (0700 / 0600)")
        }
        other => anyhow!("{other}"),
    }
}

pub type LiveDiagnostics = std::sync::Arc<std::sync::RwLock<serde_json::Value>>;

pub fn router(
    data: PathBuf,
    diagnostics: Option<LiveDiagnostics>,
    server: Option<std::sync::Arc<sw_serve::Server>>,
) -> Router {
    let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(4));
    Router::new()
        .route(
            "/local/admin",
            post(
                move |input: Result<Json<Admin>, axum::extract::rejection::JsonRejection>| {
                    let data = data.clone();
                    let slots = slots.clone();
                    let diagnostics = diagnostics.clone();
                    let server = server.clone();
                    async move {
                        let Json(admin) = input.map_err(|_| {
                            AdminError::new(
                                StatusCode::BAD_REQUEST,
                                "malformed",
                                "malformed administration request",
                            )
                        })?;
                        // A removal through the running server is its own: its count reads the open archives and
                        // its commit takes the notification gates.
                        if let Some(server) = server.clone()
                            && matches!(admin, Admin::RemovalCount { .. } | Admin::Purge { .. })
                        {
                            return removal(&data, &server, admin).await;
                        }
                        let slot = slots.try_acquire_owned().map_err(|_| {
                            AdminError::new(
                                StatusCode::TOO_MANY_REQUESTS,
                                "rate_limited",
                                "too many concurrent administration commands; try again",
                            )
                        })?;
                        tokio::task::spawn_blocking(move || {
                            let _slot = slot;
                            execute(&data, admin, diagnostics.as_ref())
                        })
                        .await
                        .map_err(|_| {
                            AdminError::new(
                                StatusCode::SERVICE_UNAVAILABLE,
                                "unavailable",
                                "administration worker unavailable; try again",
                            )
                        })?
                    }
                },
            ),
        )
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
}

/// `camera remove --purge` through the running server, with the server's own count and removal.
async fn removal(
    data: &Path,
    server: &sw_serve::Server,
    command: Admin,
) -> Result<Vec<u8>, AdminError> {
    let name = match &command {
        Admin::RemovalCount { name } | Admin::Purge { name, .. } => name.clone(),
        _ => return Err(AdminError::from_control(ControlError::Rule("not_found"))),
    };
    let dir = data.to_owned();
    let (id, key, display, version, credential) = tokio::task::spawn_blocking(move || {
        let mut c = Control::open(&dir)?;
        let (id, key, display, version) =
            crate::purge::subject(&mut c, &name).map_err(camera_not_found)?;
        let credential = c
            .read(Credential::Owner, "unix", |a| a.camera_credential(&id))
            .map_err(camera_not_found)?;
        Ok::<_, AdminError>((id, key, display, version, credential))
    })
    .await
    .map_err(|_| AdminError::from_control(ControlError::Unavailable))??;
    match command {
        Admin::Purge {
            version: asked,
            key: receipt,
            ..
        } => {
            let receipt = sw_api::Id::try_from(receipt)
                .map_err(|_| AdminError::from_control(ControlError::Rule("malformed")))?;
            let removed = server
                .remove_camera(id, asked, receipt)
                .await
                .map_err(removal_refused)?;
            let dir = data.to_owned();
            tokio::task::spawn_blocking(move || {
                let mut c = Control::open(&dir)?;
                drop_credential(&mut c, &FileSecrets::open(&dir)?, credential)
            })
            .await
            .map_err(|_| AdminError::from_control(ControlError::Unavailable))??;
            Ok(serde_json::to_vec(&removed).map_err(|_| ControlError::Unavailable)?)
        }
        _ => {
            let count = server.removal_count(id.clone()).await?;
            Ok(serde_json::to_vec(&crate::purge::Preview {
                camera_id: id,
                key,
                name: display,
                version,
                count,
            })
            .map_err(|_| ControlError::Unavailable)?)
        }
    }
}

/// After `camera remove --purge`: the removed camera's credential, if no camera names it any more, is deleted with
/// its secret file, as the CLI's `camera remove` did before cameras were removed by their own action (the API's removal
/// leaves credentials alone).
fn drop_credential(
    c: &mut Control,
    vault: &FileSecrets,
    credential: Option<sw_api::Id>,
) -> Result<(), AdminError> {
    let Some(credential) = credential else {
        return Ok(());
    };
    let reference = c.authorized(Credential::Owner, "unix", |a| {
        a.drop_unshared_credential(&credential)
    })?;
    if let Some(r) = reference {
        vault.remove(&r)?;
    }
    Ok(())
}

/// A removal refused: a camera changed since it was counted is asked about again.
fn removal_refused(err: ControlError) -> AdminError {
    match err {
        ControlError::Stale(_) => AdminError::new(
            StatusCode::PRECONDITION_FAILED,
            "stale_version",
            "the camera changed since it was counted, so nothing was removed; run the command again to see the current numbers",
        ),
        other => camera_not_found(other),
    }
}

fn execute(
    data: &Path,
    command: Admin,
    diagnostics: Option<&LiveDiagnostics>,
) -> Result<Vec<u8>, AdminError> {
    if let Admin::ImagesSurvey | Admin::ImagesMoveSurvey | Admin::ImagesTrust = command {
        return images(data, &command, diagnostics.is_some());
    }
    if let Admin::ImagesMove { directory, name } = command {
        return move_images(data, directory.as_deref(), name, diagnostics.is_some());
    }
    if let Admin::ModelsRescan = command {
        // Only the configuration database, where the list is kept: the preamble below (opening the footage index and
        // the secrets, and on a data directory that was never started, creating the footage volume and migrating
        // the recorder settings) is not a model install's to run.
        let mut c = Control::open(data)?;
        let (_, recorded) = crate::analysis::models::rescan(data, |found| {
            let list = found.iter().map(|m| m.model.clone()).collect();
            c.authorized(Credential::Owner, "unix", |a| a.set_installed_models(list))
        });
        recorded?;
        return Ok(vec![]);
    }
    let mut db = Database::open(data)?;
    let mut c = Control::open(data)?;
    let vault = FileSecrets::open(data)?;
    // Legacy bootstrap files can configure the listener, index, and sentinel before first service start.
    if !c.recorder_migrated()? {
        match &command {
            Admin::Import { text, .. }
                if text.parse::<toml::Table>().ok().is_some_and(|t| {
                    !t.contains_key("schema_version") && t.contains_key("server")
                }) =>
            {
                let incoming: sw_control::recorder::Config =
                    toml::from_str(text).map_err(|_| {
                        AdminError::new(
                            StatusCode::BAD_REQUEST,
                            "malformed",
                            "invalid configuration file: check the TOML syntax and try again",
                        )
                    })?;
                // The same cap check as every other way a cap is set.
                sw_control::check_quota(incoming.server.quota_bytes)
                    .map_err(AdminError::from_control)?;
                let existing = db.load()?;
                let keep: std::collections::HashSet<String> = incoming
                    .cameras
                    .iter()
                    .map(|cam| cam.id.to_ascii_lowercase())
                    .collect();
                let mut removed: Vec<String> = existing
                    .cameras
                    .into_iter()
                    .map(|cam| cam.id)
                    .filter(|id| !keep.contains(&id.to_ascii_lowercase()))
                    .collect();
                removed.sort();
                // An import never removes a camera, with or without --replace.
                if !removed.is_empty() {
                    return Err(refused_camera_removal(&removed));
                }
                for r in db.import(text)? {
                    vault.remove(&r)?;
                }
                return Ok(vec![]);
            }
            Admin::Initialize => {
                db.initialize_volume(&db.load()?.server.footage)?;
                return Ok(vec![]);
            }
            _ => {}
        }
        let cfg = db.load()?;
        if cfg.server.footage == data.join("footage") && db.volume(&cfg.server.footage)?.is_none() {
            std::fs::create_dir_all(&cfg.server.footage)?;
            db.initialize_volume(&cfg.server.footage)?;
        }
        c.migrate_recorder(&db, |r| vault.get(r).ok().map(|(user, _)| user))?;
    }
    match command {
        Admin::Add {
            name,
            display_name,
            main,
            sub,
            login,
        } => {
            let credential = login
                .map(|(user, password)| {
                    if password.expose().is_empty() || password.expose().len() > 8192 {
                        return Err(AdminError::invalid(
                            "invalid_value",
                            "invalid camera password: provide a non-empty password of at most 8192 bytes on standard input",
                        ));
                    }
                    let reference = vault.put(&user, password.expose())?;
                    Ok::<_, AdminError>((user, reference))
                })
                .transpose()?;
            let result = c.authorized(Credential::Owner, "unix", |a| {
                a.add_local_camera(
                    &name,
                    display_name.as_deref(),
                    &main,
                    &sub,
                    credential.as_ref().map(|(u, r)| (u.as_str(), r.as_str())),
                )
            });
            if result.is_err()
                && let Some((_, r)) = credential
            {
                let _ = vault.remove(&r);
            }
            result.map_err(|err| match err {
                ControlError::Rule("invalid_value") => AdminError::invalid(
                    "invalid_value",
                    "invalid stream address: use an rtsp:// URL with no embedded username or password and only numeric channel, subtype, stream or profile, unicast=true or false, and proto (letters and digits) as query parameters",
                ),
                other => AdminError::from_control(other),
            })?;
        }
        Admin::Rename { key, display_name } => {
            c.authorized(Credential::Owner, "unix", |a| {
                a.rename_local_camera(&key, &display_name)
            })
            .map_err(camera_not_found)?;
        }
        Admin::Remove { name } => {
            // Refused without --purge, naming the command that removes the camera.
            c.authorized(Credential::Owner, "unix", |a| a.remove_local_camera(&name))
                .map_err(camera_not_found)?;
        }
        Admin::RemovalCount { name } => {
            let (id, key, display, version) =
                crate::purge::subject(&mut c, &name).map_err(camera_not_found)?;
            let (archive, rules) = c
                .read(Credential::Owner, "unix", |a| {
                    let (_, archive, rules) = a.removal_subject(&id)?;
                    Ok((archive, rules))
                })
                .map_err(camera_not_found)?;
            let figures = crate::purge::measure_offline(&mut c, &db.load()?.server, &archive)?;
            let analysis = crate::purge::analysis_offline(data, id.as_str());
            let count = sw_serve::removal::count(&figures, analysis.as_ref(), rules)?;
            return Ok(serde_json::to_vec(&crate::purge::Preview {
                camera_id: id,
                key,
                name: display,
                version,
                count,
            })
            .map_err(|_| ControlError::Unavailable)?);
        }
        Admin::Purge { name, version, key } => {
            let (id, _, _, _) = crate::purge::subject(&mut c, &name).map_err(camera_not_found)?;
            let receipt_key = sw_api::Id::try_from(key)
                .map_err(|_| AdminError::from_control(ControlError::Rule("malformed")))?;
            let archive = c
                .read(Credential::Owner, "unix", |a| Ok(a.removal_subject(&id)?.1))
                .map_err(camera_not_found)?;
            let figures = crate::purge::measure_offline(&mut c, &db.load()?.server, &archive)?;
            let footage = sw_serve::removal::footage_left(&figures)?;
            let target = format!("/v0/cameras/{}/remove", id.as_str());
            let credential = c
                .read(Credential::Owner, "unix", |a| a.camera_credential(&id))
                .map_err(camera_not_found)?;
            let removed = c
                .authorized(Credential::Owner, "unix", |a| {
                    a.remove_camera(
                        &id,
                        sw_control::Condition::Match(version),
                        Some(sw_control::Receipt {
                            key: &receipt_key,
                            method: "POST",
                            target: &target,
                            content_type: "",
                            body: b"",
                        }),
                        footage,
                    )
                })
                .map_err(removal_refused)?;
            drop_credential(&mut c, &vault, credential)?;
            return Ok(serde_json::to_vec(&removed).map_err(|_| ControlError::Unavailable)?);
        }
        Admin::List { long } => {
            if long {
                let rows =
                    c.authorized(Credential::Owner, "unix", |a| a.local_cameras_with_names())?;
                let mut out = String::new();
                for (key, display) in rows {
                    out.push_str(&key);
                    out.push('\t');
                    out.push_str(&sw_control::sanitize_display_name(&display));
                    out.push('\n');
                }
                return Ok(out.into_bytes());
            }
            let names = c.authorized(Credential::Owner, "unix", |a| a.local_cameras())?;
            return Ok(names
                .into_iter()
                .map(|s| s + "\n")
                .collect::<String>()
                .into_bytes());
        }
        Admin::Import { text, replace } => {
            let used_bytes = match storage_info(&mut c, &db, diagnostics)? {
                StorageInfo::Active { used, .. } => used,
                StorageInfo::NoMatchingLocation { .. } => 0,
            };
            let outcome = c
                .authorized(Credential::Owner, "unix", |a| {
                    a.import_local_config(&text, replace, used_bytes)
                })
                .map_err(|err| match err {
                    ControlError::Rule("malformed") => AdminError::new(
                        StatusCode::BAD_REQUEST,
                        "malformed",
                        "invalid configuration file: check the TOML syntax and try again",
                    ),
                    ControlError::Rule("invalid_value") => AdminError::invalid(
                        "invalid_value",
                        "configuration refused: check storage directories, settings, and stream URLs",
                    ),
                    ControlError::Invalid { message, .. } => AdminError::invalid(
                        "invalid_value",
                        format!("configuration refused: {message}"),
                    ),
                    ControlError::Rule("retired_id") => AdminError::new(
                        StatusCode::CONFLICT,
                        "retired_id",
                        "configuration reuses a retired ID; export the current configuration and edit from it",
                    ),
                    other => AdminError::from_control(other),
                })?;
            match outcome {
                sw_control::LocalImport::WouldRemoveCameras(removed) => {
                    return Err(refused_camera_removal(&removed));
                }
                sw_control::LocalImport::WouldRemoveCredentials(creds) => {
                    return Err(refused_credential_removal(&creds));
                }
                sw_control::LocalImport::CameraKeyChanged {
                    camera,
                    current,
                    requested,
                } => {
                    return Err(AdminError::new(
                        StatusCode::CONFLICT,
                        "camera_key_changed",
                        format!(
                            "import cannot change the key of existing camera {} from `{current}` to `{requested}`; keep its existing key",
                            camera.as_str()
                        ),
                    ));
                }
                sw_control::LocalImport::DuplicateCameraKey { key } => {
                    return Err(AdminError::invalid(
                        "duplicate_camera_key",
                        format!(
                            "duplicate camera key `{key}` in [camera_keys]; each camera must have a unique key"
                        ),
                    ));
                }
                sw_control::LocalImport::UnknownCameraKeyTarget { camera, key } => {
                    return Err(AdminError::invalid(
                        "unknown_camera_key_target",
                        format!(
                            "[camera_keys] entry `{key}` refers to camera {}, which is not present in [cameras]",
                            camera.as_str()
                        ),
                    ));
                }
                sw_control::LocalImport::CameraKeyInUse { key, camera } => {
                    return Err(AdminError::new(
                        StatusCode::CONFLICT,
                        "camera_key_in_use",
                        format!(
                            "camera key `{key}` already belongs to live camera {camera}; choose a different key"
                        ),
                    ));
                }
                sw_control::LocalImport::CameraKeyRetired { key } => {
                    return Err(AdminError::new(
                        StatusCode::CONFLICT,
                        "retired_id",
                        format!(
                            "camera key `{key}` belonged to a removed camera and cannot be reused; choose a different key"
                        ),
                    ));
                }
                sw_control::LocalImport::ServerPathChanged { which } => {
                    return Err(AdminError::invalid(
                        "server_paths_changed",
                        format!(
                            "moving footage is not done by config import: [server] {which} path differs from the current server setting"
                        ),
                    ));
                }
                sw_control::LocalImport::QuotaBelowUse { cap, used } => {
                    let remove = used.saturating_sub(cap);
                    return Err(AdminError::invalid(
                        "confirmation_required",
                        format!(
                            "import would lower the footage cap to {} below the {} currently in use and remove about {} of the oldest footage; pass --replace to confirm",
                            format_bytes(cap),
                            format_bytes(used),
                            format_bytes(remove),
                        ),
                    ));
                }
                sw_control::LocalImport::Applied(dropped) => {
                    // A dropped credential's password file goes with it.
                    for r in dropped {
                        vault.remove(&r)?;
                    }
                }
            }
        }
        Admin::Export => {
            return Ok(c
                .authorized(Credential::Owner, "unix", |a| a.export_local_config())?
                .into_bytes());
        }
        Admin::Initialize => {
            let root = db.load()?.server.footage;
            c.authorized(Credential::Owner, "unix", |a| {
                a.initialize_local_volume(&root)
            })
            .map_err(|err| match err {
                ControlError::Rule("invalid_value") => AdminError::invalid(
                    "invalid_value",
                    "could not initialize footage volume: verify the configured footage directory exists on its mounted volume and is empty or already bound to this server",
                ),
                ControlError::Invalid { message, .. } => AdminError::invalid(
                    "invalid_value",
                    format!("could not initialize footage volume: {message}"),
                ),
                other => AdminError::from_control(other),
            })?;
        }
        Admin::StorageShow => {
            let out = match storage_info(&mut c, &db, diagnostics)? {
                StorageInfo::Active { dir, cap, used } => {
                    let cap_text = cap.map(format_bytes).unwrap_or_else(|| "none".to_owned());
                    format!(
                        "directory: {}\ncap: {cap_text}\nused: {}\n",
                        dir.display(),
                        format_bytes(used),
                    )
                }
                StorageInfo::NoMatchingLocation { configured, cap } => {
                    let cap_text = cap.map(format_bytes).unwrap_or_else(|| "none".to_owned());
                    format!(
                        "directory: {} (no configured footage location matches; cap is not active)\ncap: {cap_text}\nused: 0 bytes\n",
                        configured.display(),
                    )
                }
            };
            return Ok(out.into_bytes());
        }
        Admin::StorageQuota { size, yes } => {
            let quota = sw_control::parse_quota(&size).map_err(|err| match err {
                ControlError::Rule("quota_too_large") => AdminError::invalid(
                    "quota_too_large",
                    format!(
                        "footage cap `{size}` is larger than the maximum the server accepts ({} bytes, or 9007199254MB)",
                        sw_control::MAX_QUOTA_BYTES
                    ),
                ),
                other => AdminError::from_control(other),
            })?;
            let used = match storage_info(&mut c, &db, diagnostics)? {
                StorageInfo::Active { used, .. } => used,
                StorageInfo::NoMatchingLocation { .. } => {
                    return Err(AdminError::invalid(
                        "no_matching_location",
                        "no configured footage location matches the server's footage directory; cannot set a footage cap",
                    ));
                }
            };
            if let Some(new_cap) = quota
                && new_cap < used
                && !yes
            {
                let remove = used - new_cap;
                return Err(AdminError::invalid(
                    "confirmation_required",
                    format!(
                        "lowering the footage cap to {} is below the {} currently in use and would remove about {} of the oldest footage; pass --yes to confirm",
                        format_bytes(new_cap),
                        format_bytes(used),
                        format_bytes(remove),
                    ),
                ));
            }
            c.authorized(Credential::Owner, "unix", |a| a.set_local_quota(quota))?;
        }
        // Answered before the preamble, above.
        Admin::ModelsRescan
        | Admin::ImagesSurvey
        | Admin::ImagesMoveSurvey
        | Admin::ImagesTrust
        | Admin::ImagesMove { .. } => {}
    }
    Ok(vec![])
}

/// Answers [`Admin::ImagesSurvey`], [`Admin::ImagesMoveSurvey`] and [`Admin::ImagesTrust`] with the analysis store
/// alone. In the server's process the store is opened at its current version beside the server's own connection; an
/// offline command holds `service.lock`, so it opens the store as the server does at start.
fn images(data: &Path, command: &Admin, in_server: bool) -> Result<Vec<u8>, AdminError> {
    let (db, _) = crate::analysis_config::store_paths(data);
    let no_store = !db.is_file();
    if no_store && !matches!(command, Admin::ImagesMoveSurvey) {
        return Err(AdminError::new(
            StatusCode::NOT_FOUND,
            "no_analysis_store",
            "this data directory has no analysis store yet; there is nothing to trust",
        ));
    }
    let images = Control::open(data)?.read(Credential::Owner, "unix", |a| {
        crate::analysis_config::images(data, a)
    })?;
    let root = images.root.dir.clone();
    if no_store {
        return survey_answer(ImagesSurvey {
            root,
            marker: "none".to_owned(),
            present: 0,
            missing: 0,
            short: 0,
        });
    }
    let mut store = if in_server {
        sw_analysis_store::AnalysisStore::open_current_images(&db, &images.root)
    } else {
        sw_analysis_store::AnalysisStore::open_images(&db, &images.root)
    }
    .map_err(store_error)?;
    match command {
        Admin::ImagesTrust => {
            store.trust_image_directory().map_err(store_error)?;
            let timed_db = crate::analysis_config::timed_store_path(data);
            if timed_db.is_file() {
                let mut timed = sw_analysis_store::TimedStore::open_images(&timed_db, &images.root)
                    .map_err(store_error)?;
                timed.trust_image_directory().map_err(store_error)?;
            }
            Ok(vec![])
        }
        _ => {
            let survey = store.survey_image_directory().map_err(store_error)?;
            let answer = ImagesSurvey {
                root,
                marker: match survey.marker {
                    None => "none",
                    Some(true) => "this",
                    Some(false) => "other",
                }
                .to_owned(),
                present: survey.present,
                missing: survey.missing,
                short: survey.short,
            };
            survey_answer(answer)
        }
    }
}

fn survey_answer(answer: ImagesSurvey) -> Result<Vec<u8>, AdminError> {
    serde_json::to_vec(&answer).map_err(|_| {
        AdminError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the survey could not be encoded",
        )
    })
}

/// An analysis store error, for the owner.
fn store_error(e: sw_analysis_store::StoreError) -> AdminError {
    AdminError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "analysis_store",
        format!("the analysis store could not be read or written: {e}"),
    )
}

/// Answers [`Admin::ImagesMove`], with the server stopped (this command holds `service.lock`, so nothing else writes the
/// store or the configuration meanwhile). It prints which directory the pictures are used from at
/// each step, so a person whose move stopped knows where they are.
///
/// 1. The current image directory must hold the store's marker (or the store no pictures yet), and every pack whole:
///    the survey only reads, and a pack missing or short stops the move, listed (the move never repairs).
/// 2. When the destination is the current directory itself once both are resolved (a link in the data directory to
///    the folder that becomes the location, as on the owner's trial), nothing is copied or deleted: the directory must
///    hold the store's marker, or the store hold no pictures yet (the marker is then published after the location's
///    stamp); the configuration alone changes, and the person is told what to do with the link.
/// 3. Otherwise the destination is claimed (empty or new, or holding this move's own record from an earlier attempt),
///    then, in one configuration transaction, the `images` location set to it (registered and stamped as any location)
///    or removed, the packs and the marker copied and read back, and only then the commit, which is the switch. A new
///    location takes the ID the claim record names (an earlier attempt's), otherwise a new one; an ID that names a
///    registered location is refused (`location_in_use`).
/// 4. Then the old copies the store lists are deleted, the old marker last, and the move record.
///
/// Run again after the switch, when the pictures are already where it was asked to put them and that directory still
/// holds the move record, it finishes the move and says so.
fn move_images(
    data: &Path,
    directory: Option<&Path>,
    name: Option<String>,
    in_server: bool,
) -> Result<Vec<u8>, AdminError> {
    use sw_analysis_store::{AnalysisStore, ImageRoot, StoreError, TimedStore};
    use sw_control::{ResourceKind, recording::ImagesChange};
    if in_server {
        return Err(AdminError::new(
            StatusCode::CONFLICT,
            "server_running",
            "the server is running: stop it, run the move, and start it again (the cameras are not recorded meanwhile)",
        ));
    }
    let (db, data_folder) = crate::analysis_config::store_paths(data);
    let timed_db = crate::analysis_config::timed_store_path(data);
    let mut control = Control::open(data)?;
    let installation = control.installation().clone();
    let current = control.read(Credential::Owner, "unix", |a| {
        crate::analysis_config::images(data, a)
    })?;
    let from = current.root.dir.clone();
    let to_dir = directory.map_or_else(|| data_folder.clone(), Path::to_path_buf);
    let resolved = |p: &Path| std::fs::canonicalize(p).ok();
    let same_place = resolved(&to_dir).is_some() && resolved(&to_dir) == resolved(&from);
    let already = match directory {
        None => current.location.is_none(),
        Some(_) => current.location.is_some() && same_place,
    };
    // A new installation has no store yet: it is made here, with no pictures, as the server would at its start.
    let mut store = AnalysisStore::open_images(&db, &current.root).map_err(store_error)?;
    let mut timed_store = if timed_db.is_file() {
        Some(TimedStore::open_images(&timed_db, &current.root).map_err(store_error)?)
    } else {
        None
    };
    let move_error = |e: StoreError| match e {
        StoreError::InvalidInput(why) => AdminError::invalid("invalid_value", why),
        e => store_error(e),
    };
    println!("the pictures are used from {}", from.display());
    if already {
        let Some(source) = store.staged_move(&from).map_err(store_error)? else {
            return Err(AdminError::invalid(
                "invalid_value",
                format!("the pictures are already in {}", from.display()),
            ));
        };
        // The one mistake that would delete live pictures: a record whose source is the directory in use (resolved,
        // so a link to it counts) is never cleaned up; it goes, and nothing else.
        if resolved(&source).is_some() && resolved(&source) == resolved(&from) {
            store.drop_move_record(&from).map_err(store_error)?;
            return moved_answer(ImagesMoved {
                from: source,
                to: from,
                packs: 0,
                bytes: 0,
                removed: 0,
                left: 0,
                cleanup_error: None,
                cleanup_only: true,
                in_place: false,
                link: None,
                record_dropped: true,
            });
        }
        println!(
            "the move into {} switched already; finishing the cleanup of the old copies in {}",
            from.display(),
            source.display()
        );
        let timed_cleanup = match timed_store.as_ref() {
            Some(timed) => timed.remove_images_from(&source),
            None => Ok(sw_analysis_store::ImageCleanup::default()),
        };
        let cleanup = timed_cleanup.and_then(|tc| {
            store.remove_images_from(&source).map(|mut ac| {
                ac.packs = ac.packs.saturating_add(tc.packs);
                ac
            })
        });
        return moved_answer(ImagesMoved {
            from: source,
            to: from,
            packs: 0,
            bytes: 0,
            removed: cleanup.as_ref().map_or(0, |c| c.packs),
            left: cleanup.as_ref().map_or(0, |c| c.left),
            cleanup_error: cleanup.err().map(|e| e.to_string()),
            cleanup_only: true,
            in_place: false,
            link: None,
            record_dropped: false,
        });
    }
    if (store.holds_pictures().map_err(store_error)?
        && !store.images_marked().map_err(store_error)?)
        || timed_store
            .as_ref()
            .map(|t| Ok::<_, StoreError>(t.holds_pictures()? && !t.images_marked()?))
            .transpose()
            .map_err(store_error)?
            .unwrap_or(false)
    {
        let why = crate::analysis::store::image_wait(&store).map_or_else(
            || format!("{} is not verified", from.display()),
            |w| w.message,
        );
        return Err(AdminError::new(
            StatusCode::CONFLICT,
            "images_away",
            format!("the pictures cannot be moved: {why}"),
        ));
    }
    let mut unsound = store.unsound_packs().map_err(store_error)?;
    if let Some(timed) = timed_store.as_ref() {
        unsound.extend(timed.unsound_packs().map_err(store_error)?);
    }
    if !unsound.is_empty() {
        let mut list: Vec<String> = unsound
            .iter()
            .take(10)
            .map(|p| {
                format!(
                    "{} ({})",
                    p.path,
                    if p.missing { "missing" } else { "short" }
                )
            })
            .collect();
        if unsound.len() > 10 {
            list.push(format!("and {} more", unsound.len() - 10));
        }
        return Err(AdminError::new(
            StatusCode::CONFLICT,
            "images_incomplete",
            format!(
                "{} of the stored packs are missing or shorter than recorded in {}: {}. The move never repairs: start \
                 the server once so its pack check brings the store in line with the files, stop it, and run the \
                 move again",
                unsound.len(),
                from.display(),
                list.join(", ")
            ),
        ));
    }
    // The shortcut commits only a directory that holds the store's marker, or one where it can publish it (a store
    // with no pictures yet): checked before anything is written, so a refusal leaves no stamp.
    let marked_in_place = if same_place {
        match store.check_in_place(&to_dir) {
            Ok(marked) => marked,
            Err(StoreError::ImageVolumeAway(dir)) => return Err(in_place_away(&dir)),
            Err(e) => return Err(store_error(e)),
        }
    } else {
        false
    };
    // The ID of a new `images` location: the one this move's own claim record names (an earlier attempt of the same
    // move, which stamped the directory with it), otherwise a new one. An ID that names a registered location is never
    // taken over. A same-directory move has no record: there, the ID of the one
    // unregistered stamp of this installation in a directory holding the store's marker is an earlier attempt's, and is
    // taken again.
    let location = match (directory, &current.location) {
        (None, _) => None,
        (Some(_), Some(id)) => Some(id.clone()),
        (Some(_), None) => {
            let claimed = if same_place {
                if marked_in_place {
                    left_stamp(&mut control, &to_dir, &installation)?
                } else {
                    None
                }
            } else {
                store
                    .move_record(&to_dir)
                    .map_err(store_error)?
                    .filter(|r| r.source == from)
                    .and_then(|r| r.location)
                    .and_then(|id| sw_api::Id::try_from(id).ok())
            };
            let id = match claimed {
                Some(id) => id,
                None => new_location_id(&installation),
            };
            let registered = control.read(Credential::Owner, "unix", |a| {
                match a.resource(ResourceKind::Storage, &id) {
                    Ok(item) => Ok(Some(item.value)),
                    Err(ControlError::Rule("not_found")) => Ok(None),
                    Err(e) => Err(e),
                }
            })?;
            if let Some(value) = registered {
                return Err(AdminError::new(
                    StatusCode::CONFLICT,
                    "location_in_use",
                    format!(
                        "the move's claim in {} names the storage location {} ({}), which is registered already; \
                         nothing was changed. Give an empty or a new directory",
                        to_dir.display(),
                        id.as_str(),
                        value["name"].as_str().unwrap_or("unnamed")
                    ),
                ));
            }
            Some(id)
        }
    };
    if !same_place {
        store
            .stage_move(&to_dir, location.as_ref().map(sw_api::Id::as_str))
            .map_err(move_error)?;
        println!(
            "claimed {} for the move; the pictures are still used from {}",
            to_dir.display(),
            from.display()
        );
    }
    let mut failed: Option<StoreError> = None;
    let (to, copied) = control
        .authorized(Credential::Owner, "unix", |a| {
            let to = match directory {
                Some(dir) => {
                    let (id, name, reserve) = match &current.location {
                        Some(id) => {
                            let item = a.resource(ResourceKind::Storage, id)?;
                            let storage: sw_api::Storage = serde_json::from_value(item.value)?;
                            (
                                id.clone(),
                                name.clone().unwrap_or(storage.name),
                                storage.reserve_bytes,
                            )
                        }
                        None => (
                            location.clone().ok_or(ControlError::Unavailable)?,
                            name.clone().unwrap_or_else(|| "Images".to_owned()),
                            0u64.try_into()?,
                        ),
                    };
                    let value = sw_api::PutStorage {
                        name,
                        directory: dir.display().to_string(),
                        purpose: sw_api::StoragePurpose::Images,
                        reserve_bytes: reserve,
                    };
                    // The directory is the move's own (claimed, or the pictures' current directory): not empty.
                    a.move_images_location(ImagesChange::Set {
                        id,
                        value,
                        adopt: true,
                    })?;
                    let location = a.images_location()?.ok_or(ControlError::Unavailable)?;
                    ImageRoot::location(&location.directory, &location.stamp, &location.tag)
                }
                None => {
                    let id = current.location.clone().ok_or(ControlError::Unavailable)?;
                    a.move_images_location(ImagesChange::Remove { id })?;
                    ImageRoot::data(&data_folder)
                }
            };
            if same_place {
                // Committed only with the store's marker there: published now for a store that holds no pictures
                // yet, after the location's stamp.
                if let Err(e) = store.mark_in_place(&to.dir, to.stamp.as_ref()) {
                    failed = Some(e);
                    return Err(ControlError::Unavailable);
                }
                if let Some(timed) = timed_store.as_mut()
                    && let Err(e) = timed.mark_in_place(&to.dir, to.stamp.as_ref())
                {
                    failed = Some(e);
                    return Err(ControlError::Unavailable);
                }
                exit_before_switch_hook();
                return Ok((to, sw_analysis_store::ImageCopy::default()));
            }
            println!("copying the pictures into {}", to.dir.display());
            match store.copy_images(&to.dir, to.stamp.as_ref()) {
                Ok(mut copied) => {
                    if let Some(timed) = timed_store.as_ref() {
                        match timed.copy_images(&to.dir, to.stamp.as_ref()) {
                            Ok(timed_copied) => {
                                copied.packs = copied.packs.saturating_add(timed_copied.packs);
                                copied.bytes = copied.bytes.saturating_add(timed_copied.bytes);
                            }
                            Err(e) => {
                                failed = Some(e);
                                return Err(ControlError::Unavailable);
                            }
                        }
                    }
                    exit_before_switch_hook();
                    Ok((to, copied))
                }
                Err(e) => {
                    failed = Some(e);
                    Err(ControlError::Unavailable)
                }
            }
        })
        .map_err(|e| match failed.take() {
            Some(StoreError::InvalidInput(why)) => AdminError::invalid("invalid_value", why),
            Some(StoreError::ImageVolumeAway(dir)) if same_place => in_place_away(&dir),
            Some(e) => AdminError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "analysis_store",
                format!(
                    "the pictures could not be copied; they are still used from {}: {e}",
                    from.display()
                ),
            ),
            None => AdminError::from_control(e),
        })?;
    drop(timed_store);
    drop(store);
    println!(
        "switched: the pictures are used from {} now",
        to.dir.display()
    );
    if same_place {
        // Nothing was copied: the directory is the same. A link in the data directory that led to it is not used any
        // more once the location is set (and is the way to it when the location was removed).
        let link = std::fs::symlink_metadata(&data_folder)
            .is_ok_and(|m| m.file_type().is_symlink())
            .then(|| data_folder.clone());
        return moved_answer(ImagesMoved {
            from,
            to: to.dir,
            packs: 0,
            bytes: 0,
            removed: 0,
            left: 0,
            cleanup_error: None,
            cleanup_only: false,
            in_place: true,
            link: link.filter(|_| directory.is_some()),
            record_dropped: false,
        });
    }
    // The switch has committed: the pictures are at `to` now. The old copies go only once the store finds them all
    // there; a failure here leaves them, and the move record, for a rerun of the same command to delete.
    println!("deleting the old copies in {}", from.display());
    let timed_cleanup = if timed_db.is_file() {
        TimedStore::open_images(&timed_db, &to).and_then(|t| t.remove_images_from(&from))
    } else {
        Ok(sw_analysis_store::ImageCleanup::default())
    };
    let cleanup = timed_cleanup.and_then(|tc| {
        AnalysisStore::open_images(&db, &to)
            .and_then(|mut store| store.remove_images_from(&from))
            .map(|mut ac| {
                ac.packs = ac.packs.saturating_add(tc.packs);
                ac
            })
    });
    moved_answer(ImagesMoved {
        from,
        to: to.dir,
        packs: copied.packs,
        bytes: copied.bytes,
        removed: cleanup.as_ref().map_or(0, |c| c.packs),
        left: cleanup.as_ref().map_or(0, |c| c.left),
        cleanup_error: cleanup.err().map(|e| e.to_string()),
        cleanup_only: false,
        in_place: false,
        link: None,
        record_dropped: false,
    })
}

fn moved_answer(answer: ImagesMoved) -> Result<Vec<u8>, AdminError> {
    serde_json::to_vec(&answer).map_err(|_| {
        AdminError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the answer could not be encoded",
        )
    })
}

/// Test builds only: the move ends here, its configuration transaction open, the location's files and the marker
/// written but the switch not committed, as a move killed at that moment (`SW_TEST_MOVE_EXIT_BEFORE_SWITCH`).
fn exit_before_switch_hook() {
    if sw_serve::TEST_HOOKS && std::env::var_os("SW_TEST_MOVE_EXIT_BEFORE_SWITCH").is_some() {
        std::process::exit(3);
    }
}

/// For a same-directory move, the ID an interrupted attempt stamped `dir` with: the one stamp of this installation
/// (`.sw-location-<installation>-<id>`) whose ID names no registered storage location. A stamp whose ID
/// is registered is refused with `location_in_use`, and more than one unregistered stamp with `ambiguous_stamps`,
/// naming them; nothing is deleted.
fn left_stamp(
    control: &mut Control,
    dir: &Path,
    installation: &sw_api::Id,
) -> Result<Option<sw_api::Id>, AdminError> {
    let prefix = format!(".sw-location-{}-", installation.as_str());
    let mut stamps: Vec<(String, sw_api::Id)> = std::fs::read_dir(dir)
        .map_err(|e| {
            AdminError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "analysis_store",
                format!("{} could not be read: {e}", dir.display()),
            )
        })?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let id = sw_api::Id::try_from(name.strip_prefix(&prefix)?.to_owned()).ok()?;
            Some((name, id))
        })
        .collect();
    stamps.sort_by(|a, b| a.0.cmp(&b.0));
    let mut unregistered = Vec::new();
    for (name, id) in stamps {
        let registered = control.read(Credential::Owner, "unix", |a| {
            match a.resource(sw_control::ResourceKind::Storage, &id) {
                Ok(_) => Ok(true),
                Err(ControlError::Rule("not_found")) => Ok(false),
                Err(e) => Err(e),
            }
        })?;
        if registered {
            return Err(AdminError::new(
                StatusCode::CONFLICT,
                "location_in_use",
                format!(
                    "{} holds the stamp of the registered storage location {} ({name}); nothing was changed",
                    dir.display(),
                    id.as_str()
                ),
            ));
        }
        unregistered.push((name, id));
    }
    if unregistered.len() > 1 {
        let names: Vec<&str> = unregistered.iter().map(|(n, _)| n.as_str()).collect();
        return Err(AdminError::new(
            StatusCode::CONFLICT,
            "ambiguous_stamps",
            format!(
                "{} holds more than one location stamp from earlier attempts ({}); nothing was changed or deleted",
                dir.display(),
                names.join(", ")
            ),
        ));
    }
    Ok(unregistered.pop().map(|(_, id)| id))
}

/// The refusal of a same-directory move whose directory lacks the store's marker.
fn in_place_away(dir: &Path) -> AdminError {
    AdminError::new(
        StatusCode::CONFLICT,
        "images_away",
        format!(
            "the pictures cannot be moved: {} does not hold this analysis store's marker; nothing was changed",
            dir.display()
        ),
    )
}

/// A new storage location ID.
fn new_location_id(installation: &sw_api::Id) -> sw_api::Id {
    sw_api::Id::try_from(uuid::Uuid::new_v4().hyphenated().to_string())
        .unwrap_or_else(|_| installation.clone())
}

fn camera_not_found(err: ControlError) -> AdminError {
    match err {
        ControlError::Rule("not_found") => AdminError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "unknown camera; run `spywake camera list` to see configured cameras",
        ),
        other => AdminError::from_control(other),
    }
}

fn refused_camera_removal(keys: &[String]) -> AdminError {
    let noun = if keys.len() == 1 { "camera" } else { "cameras" };
    AdminError::new(
        StatusCode::CONFLICT,
        "use_remove_action",
        format!(
            "import leaves out {} {noun} ({}) and an import never removes a camera; remove each first with `spywake camera remove --purge <key>`, which deletes its footage and events",
            keys.len(),
            keys.join(", "),
        ),
    )
}

fn refused_credential_removal(creds: &[sw_control::DroppedCredential]) -> AdminError {
    let noun = if creds.len() == 1 {
        "credential"
    } else {
        "credentials"
    };
    let details: Vec<String> = creds
        .iter()
        .map(|c| {
            if c.cameras.is_empty() {
                c.name.clone()
            } else {
                format!("{} (used by {})", c.name, c.cameras.join(", "))
            }
        })
        .collect();
    AdminError::new(
        StatusCode::CONFLICT,
        "credential_removal_refused",
        format!(
            "import would remove {} {noun} ({}); pass --replace to allow removing credentials and their stored passwords",
            creds.len(),
            details.join("; "),
        ),
    )
}

enum StorageInfo {
    Active {
        dir: PathBuf,
        cap: Option<u64>,
        used: u64,
    },
    NoMatchingLocation {
        configured: PathBuf,
        cap: Option<u64>,
    },
}

fn storage_info(
    control: &mut Control,
    db: &Database,
    diagnostics: Option<&LiveDiagnostics>,
) -> Result<StorageInfo, AdminError> {
    let settings = db.load()?.server;
    let Some(location) = control.read(Credential::Owner, "unix", |a| {
        a.capped_storage_location(&settings)
    })?
    else {
        return Ok(StorageInfo::NoMatchingLocation {
            configured: settings.footage,
            cap: settings.quota_bytes,
        });
    };
    let live_used = diagnostics.and_then(|diag| {
        let value = diag.read().ok()?;
        let list = value.get("storage")?.as_array()?;
        let expected = location.root.to_str()?;
        list.iter().find_map(|entry| {
            let matches_path = entry.get("footage_path").and_then(|v| v.as_str()) == Some(expected);
            let online = entry.get("online").and_then(|v| v.as_bool()) == Some(true);
            (matches_path && online)
                .then(|| entry.get("used_bytes").and_then(|v| v.as_u64()))
                .flatten()
        })
    });
    let used = match live_used {
        Some(bytes) => bytes,
        None => index_used_bytes(&location.index)?,
    };
    Ok(StorageInfo::Active {
        dir: location.root,
        cap: location.quota_bytes,
        used,
    })
}

fn index_used_bytes(index: &Path) -> Result<u64, AdminError> {
    if !index.exists() {
        return Ok(0);
    }
    let conn = rusqlite::Connection::open_with_flags(
        index,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| {
        AdminError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "could not read the footage index; try again",
        )
    })?;
    let _ = conn.busy_timeout(Duration::from_secs(3));
    let has_segments: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='segments')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if !has_segments {
        return Ok(0);
    }
    let bytes: i64 = conn
        .query_row("SELECT coalesce(sum(bytes), 0) FROM segments", [], |r| {
            r.get(0)
        })
        .map_err(|_| {
            AdminError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "could not read footage usage from the index; try again",
            )
        })?;
    Ok(u64::try_from(bytes).unwrap_or(0))
}

fn format_bytes(bytes: u64) -> String {
    const TB: u64 = 1_000_000_000_000;
    const GB: u64 = 1_000_000_000;
    const MB: u64 = 1_000_000;
    if bytes >= TB && bytes.is_multiple_of(TB) {
        format!("{} TB ({bytes} bytes)", bytes / TB)
    } else if bytes >= TB {
        format!("{:.2} TB ({bytes} bytes)", bytes as f64 / TB as f64)
    } else if bytes >= GB && bytes.is_multiple_of(GB) {
        format!("{} GB ({bytes} bytes)", bytes / GB)
    } else if bytes >= GB {
        format!("{:.2} GB ({bytes} bytes)", bytes as f64 / GB as f64)
    } else if bytes >= MB && bytes.is_multiple_of(MB) {
        format!("{} MB ({bytes} bytes)", bytes / MB)
    } else if bytes >= MB {
        format!("{:.2} MB ({bytes} bytes)", bytes as f64 / MB as f64)
    } else {
        format!("{bytes} bytes")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_not_found_does_not_claim_unknown_camera() {
        let err = AdminError::from_control(ControlError::Rule("not_found"));
        assert!(
            !err.message.to_ascii_lowercase().contains("camera"),
            "{}",
            err.message
        );
        let cam_err = camera_not_found(ControlError::Rule("not_found"));
        assert!(
            cam_err.message.contains("unknown camera"),
            "{}",
            cam_err.message
        );
    }
}
