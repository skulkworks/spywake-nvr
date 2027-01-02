//! Recorder and authenticated API service lifecycle.
use crate::{config::Database, engine::Engine, record::Trigger, secrets::SecretStore};
use anyhow::{Context, Result};
use axum::{
    Json, Router,
    routing::{get, post},
};
use std::{path::Path, time::Duration};
use tokio::sync::{mpsc, oneshot};

#[derive(serde::Serialize, serde::Deserialize)]
pub enum Command {
    Incident { stream: String, action: Trigger },
    Retry { camera: String },
}

// Unix socket addresses have a short platform-specific path limit. Both service
// commands are dedicated processes. All configured paths have been made absolute.
fn control_path(data: &Path) -> Result<&'static Path> {
    std::env::set_current_dir(data)?;
    Ok(Path::new("control.sock"))
}

pub async fn send_command(data: &Path, cmd: Command) -> Result<()> {
    sw_serve::local_request(
        data,
        control_path(data)?,
        axum::http::Method::POST,
        "/local/command",
        serde_json::to_vec(&cmd)?,
    )
    .await
    .map_err(|err| format_local_error("/local/command", err))?;
    Ok(())
}

pub async fn local(
    data: &Path,
    method: axum::http::Method,
    path: &str,
    body: Vec<u8>,
) -> Result<Vec<u8>> {
    sw_serve::local_request(data, control_path(data)?, method, path, body)
        .await
        .map_err(|err| format_local_error(path, err))
}

fn format_local_error(path: &str, err: sw_serve::ServeError) -> anyhow::Error {
    match err {
        sw_serve::ServeError::Io(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            anyhow::anyhow!(
                "the server is not running for this data directory; start it with `spywake run` first"
            )
        }
        sw_serve::ServeError::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            anyhow::anyhow!("data directory or control socket must be owner-only (0700 / 0600)")
        }
        sw_serve::ServeError::Refused { code, message, .. } => {
            let text = match (path, code.as_deref()) {
                ("/local/bootstrap", Some("already_issued")) => {
                    "initial setup is already complete; run `spywake invite` to create a new sign-in code"
                        .to_owned()
                }
                ("/local/invite", Some("not_found")) => {
                    "initial setup has not been run yet; run `spywake setup` first".to_owned()
                }
                ("/local/invite", Some("invalid_value")) => {
                    "invitation lifetime must be between 1 and 60 minutes".to_owned()
                }
                ("/local/next-pins", Some("malformed" | "invalid_value")) => {
                    "invalid SPKI pin hashes: pass up to four distinct base64 SHA-256 SPKI hashes, or none to withdraw staged pins"
                        .to_owned()
                }
                ("/v0/status" | "/local/status", Some("unavailable")) => {
                    "server status is not ready yet; try again in a moment".to_owned()
                }
                (_, Some("forbidden")) => {
                    "this command requires the server owner account".to_owned()
                }
                (_, Some("rate_limited")) => {
                    "the server is busy; wait a moment and try again".to_owned()
                }
                (_, Some("unavailable")) => {
                    "the server is temporarily unavailable; try again".to_owned()
                }
                _ => message,
            };
            anyhow::anyhow!("{text}")
        }
        other => anyhow::anyhow!("{other}"),
    }
}

pub async fn run(
    data: &Path,
    db: &Database,
    secrets: &impl SecretStore,
    listen: Option<std::net::SocketAddr>,
    origin: Option<&str>,
    demo: bool,
) -> Result<()> {
    // The Mac's own time zone. Only a test build's hook can name an invalid one, which stops the start here.
    let timezone = crate::analysis::timezone()?;
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let ownership = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data.join("service.lock"))?;
    ownership
        .try_lock()
        .context("the server is already running for this data directory")?;
    let cfg = db.load()?;
    let s = &cfg.server;
    if s.footage == data.join("footage") && db.volume(&s.footage)?.is_none() {
        std::fs::create_dir_all(&s.footage)?;
        db.initialize_volume(&s.footage)?;
    }
    let mut control = sw_control::Control::open(data)?;
    control.migrate_recorder(db, |reference| {
        secrets.get(reference).ok().map(|(username, _)| username)
    })?;
    let api = std::sync::Arc::new(
        sw_serve::Server::bind(
            data,
            control_path(data)?,
            listen.unwrap_or(s.listen),
            origin,
        )
        .await?,
    );
    api.set_timezone(timezone.clone());
    let computer = if demo {
        eprintln!(
            "started as a demo: anybody who can reach this server may watch every camera and recording on it"
        );
        api.be_a_demo().await;
        // What everybody sees, instead of what the rented computer is called.
        Some("Demo Home".to_owned())
    } else {
        crate::computer_name::read()
    };
    api.set_computer_name(computer.clone());
    api.set_playable_maker(crate::playable::maker());
    // Each camera's recent frame, where this platform has a decoder.
    if let Some(maker) = crate::frames::maker(data.to_owned()) {
        api.set_frame_maker(maker);
    }
    // Notification delivery: links go to the server's own origin, already checked at bind.
    let delivery = crate::notify::Delivery::start(
        data,
        api.origin(),
        crate::analysis::zone(&timezone),
        computer,
    )?;
    delivery.set_plus_refused(api.plus_refused());
    delivery.set_own_origin(api.own_origin());
    api.set_notify_test(delivery.test_hook());
    // Copies of events elsewhere: threads of its own, which nothing here waits for.
    let backup = crate::backup::Backup::start(data, crate::analysis::zone(&timezone), &api)?;
    api.set_account_sign_in(delivery.account_mail_hook(), crate::account_lan::contains);
    api.set_channel_removal(delivery.removal_hook());
    api.set_camera_removal(delivery.camera_removal_hook());
    // A camera without an archive mapping (a configuration made before mappings existed) cannot be counted
    // or removed: said once at start.
    for camera in control.read(sw_control::Credential::Owner, "unix", |a| {
        a.unmapped_cameras()
    })? {
        eprintln!(
            "camera {} has no archive mapping, so its footage cannot be located: it can't be counted or removed (archive_unmapped)",
            camera.as_str()
        );
    }
    drop(control);
    let mut engine = Engine::new(data, s.clone(), api.recorder())?;
    engine.attach_overlays(crate::overlays::Overlays::new(api.clone()));
    engine.attach_backup(backup.shared());
    let purges = api.clone();
    engine.attach_purges(std::sync::Arc::new(move |camera: &str| {
        purges.purge_state(camera)
    }));
    // Before the API serves anything and before the recorder applies its first configuration: the analysis store is
    // checked and recovered and the mirror reconciled; analysis itself starts on its own thread once the first poll
    // hands it the lanes.
    let zone = crate::analysis::zone(&timezone);
    let analysis =
        crate::analysis::Analysis::prepare(data, s, api.clone(), timezone, delivery.clone())?;
    // Trying a change on a day that has been: it only reads, and nothing it finds can reach the delivery above.
    let checks = crate::checks::Checks::new(analysis.equipment());
    let trials = crate::trials::Maker::new(s.clone(), zone, checks.clone());
    let trials = std::sync::Arc::new(trials);
    api.set_trials(trials.clone());
    let analysis = crate::analysis::AnalysisHandle::spawn(analysis)?;
    let looks = crate::look_again::LookAgain::start(
        data.to_owned(),
        trials.clone(),
        checks.clone(),
        analysis.images_hand(),
        api.recorder(),
    );
    api.set_reruns(std::sync::Arc::new(looks.clone()));
    let timed = crate::timed_stills::TimedStills::start(api.clone(), analysis.images_hand());
    engine.attach_analysis(analysis);
    engine.attach_timed_stills(timed);
    if let Err(error) = engine.poll(data, db, secrets).await {
        // A start that fails after the first poll opened archives stops them within the bound, as a stop does.
        if let Err(stopping) = engine.finish().await {
            eprintln!("stopping after a failed start: {stopping:#}");
        }
        return Err(error);
    }
    let (commands, mut receive) =
        mpsc::channel::<(Command, oneshot::Sender<std::result::Result<(), String>>)>(16);
    let diagnostics = engine.diagnostics.clone();
    let router = Router::new()
        .merge(crate::admin::router(
            data.to_owned(),
            Some(diagnostics.clone()),
            Some(api.clone()),
        ))
        .merge(crate::check_speed::router(
            data.to_owned(),
            trials,
            checks.clone(),
            looks,
        ))
        .route(
            "/local/command",
            post(move |Json(cmd): Json<Command>| {
                let commands = commands.clone();
                async move {
                    let (done, reply) = oneshot::channel();
                    commands.try_send((cmd, done)).map_err(|_| {
                        (
                            axum::http::StatusCode::TOO_MANY_REQUESTS,
                            Json(sw_api::ApiError {
                                code: "rate_limited".into(),
                                message: "too many concurrent commands; try again".into(),
                                field: None,
                                current_version: None,
                                reason: None,
                            }),
                        )
                    })?;
                    match reply.await {
                        Ok(Ok(())) => Ok(axum::http::StatusCode::NO_CONTENT),
                        Ok(Err(message)) => Err((
                            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                            Json(sw_api::ApiError {
                                code: "invalid_value".into(),
                                message,
                                field: None,
                                current_version: None,
                                reason: None,
                            }),
                        )),
                        Err(_) => Err((
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            Json(sw_api::ApiError {
                                code: "unavailable".into(),
                                message: "the server is shutting down".into(),
                                field: None,
                                current_version: None,
                                reason: None,
                            }),
                        )),
                    }
                }
            }),
        )
        .route(
            "/local/status",
            get(move || {
                let diagnostics = diagnostics.clone();
                async move {
                    Json(
                        diagnostics
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone(),
                    )
                }
            }),
        );
    // The API listener is restarted with a growing pause if its task ever ends; recording carries on meanwhile.
    let mut api_job = tokio::spawn(api.clone().run(router.clone()));
    let speakers = tokio::spawn({
        let api = api.clone();
        async move { api.ask_speakers().await }
    });
    let mut api_pause = Duration::from_secs(1);
    let mut api_restart: Option<tokio::time::Instant> = None;
    let launchd_log = std::env::var_os("SW_LAUNCHD_LOG").is_some();
    let mut refresh = tokio::time::interval(Duration::from_millis(250));
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut sample = tokio::time::interval(Duration::from_secs(1));
    sample.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut log = tokio::time::interval(Duration::from_secs(5));
    let mut faults = Faults::default();
    let result = loop {
        // A stop is seen as soon as the step in progress returns, before another tick runs.
        tokio::select! {
            biased;
            _=term.recv()=>break Ok(()),
            _=interrupt.recv()=>break Ok(()),
            result=&mut api_job,if api_restart.is_none()=>{
                eprintln!("API listener ended ({}); recording continues, restarting it in {} s",match result{Ok(())=>"returned".to_owned(),Err(e)=>e.to_string()},api_pause.as_secs());
                api_restart=Some(tokio::time::Instant::now()+api_pause);
            }
            _=async{tokio::time::sleep_until(api_restart.unwrap_or_else(tokio::time::Instant::now)).await},if api_restart.is_some()=>{
                api_restart=None;
                api_pause=(api_pause*2).min(Duration::from_secs(60));
                api_job=tokio::spawn(api.clone().run(router.clone()));
            }
            Some((command,reply))=receive.recv()=>{let _=reply.send(engine.command(command).await.map_err(|e|e.to_string()));}
            _=refresh.tick()=>if let Err(e)=engine.poll(data,db,secrets).await{
                if e.downcast_ref::<crate::engine::StorageFailed>().is_some(){break Err(e);}
                engine.faults=faults.note("applying configuration",&e);
            },
            _=sample.tick()=>if let Err(e)=engine.sample(){engine.faults=faults.note("sampling status",&e);},
            _=log.tick(),if launchd_log=>{if let Err(e)=rotate_log(data){eprintln!("rotating server log: {e}");}}
        }
    };
    speakers.abort();
    backup.stop();
    api.stop_outside_access().await;
    if !api_job.is_finished() {
        api_job.abort();
        let _ = api_job.await;
    }
    checks.stop();
    engine.finish().await?;
    // Deliveries in flight stay pending and are sent again at the next start.
    delivery.stop();
    result
}

/// Control and sampling errors the recorder rides through. Each is retried at the next tick; the log gets the first and then one line a minute with the count.
#[derive(Default)]
struct Faults {
    count: u64,
    logged: Option<std::time::Instant>,
}
impl Faults {
    fn note(&mut self, during: &str, error: &anyhow::Error) -> u64 {
        self.count += 1;
        if self
            .logged
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
        {
            self.logged = Some(std::time::Instant::now());
            eprintln!(
                "server continues after an error while {during} ({} so far): {error:#}",
                self.count
            );
        }
        self.count
    }
}

fn rotate_log(data: &Path) -> std::io::Result<()> {
    rotate_log_to(data, |file| Ok(rustix::stdio::dup2_stderr(file)?))
}
fn rotate_log_to(
    data: &Path,
    redirect: impl FnOnce(&std::fs::File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = data.join("recorder.log");
    match path.metadata() {
        Ok(m) if m.len() < 1024 * 1024 => return Ok(()),
        Ok(_) => std::fs::rename(&path, data.join("recorder.previous.log"))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)?;
    if let Err(e) = redirect(&file) {
        // The old descriptor still points to the backup. Retry opening and redirecting
        // on the next tick, even if the new log would otherwise be below threshold.
        if file.metadata()?.len() == 0 {
            std::fs::remove_file(&path)?;
        }
        return Err(e);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn control_accept_retries_and_failed_worker_reaches_http_before_process_exit() {
        use anyhow::ensure;
        use std::net::TcpListener;
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};
        const ENV: &str = "SW_SERVICE_FAULT_FIXTURE";
        if std::env::var_os("SW_SERVICE_STATUS_FIXTURE").is_some() {
            let root = std::env::current_dir().unwrap();
            let body = tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(local(
                    &root,
                    axum::http::Method::GET,
                    "/local/status",
                    vec![],
                ))
                .unwrap();
            println!("{}", String::from_utf8(body).unwrap());
            return;
        }
        if std::env::var_os("SW_SERVICE_CONTROL_FIXTURE").is_some() {
            let root = std::env::current_dir().unwrap();
            let body = tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(local(
                    &root,
                    axum::http::Method::GET,
                    "/local/status",
                    vec![],
                ))
                .unwrap();
            assert!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap()["storage"].is_array()
            );
            return;
        }
        if let Some(path) = std::env::var_os(ENV) {
            let root = Path::new(&path);
            let db = Database::open(root).unwrap();
            let vault = crate::secrets::FileSecrets::open(root).unwrap();
            let result = tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(run(root, &db, &vault, None, None, false));
            std::process::exit(if result.is_err() { 72 } else { 0 });
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let addr = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let mut db = Database::open(root).unwrap();
        let mut config = db.load().unwrap();
        config.server.listen = addr;
        db.import(&toml::to_string(&config).unwrap()).unwrap();
        std::fs::write(root.join("fixture-fail-accept"), []).unwrap();
        let err = std::fs::File::create(root.join("errors")).unwrap();
        let mut child=Command::new(std::env::current_exe().unwrap())
            .args(["--exact","service::tests::control_accept_retries_and_failed_worker_reaches_http_before_process_exit","--nocapture"])
            .env(ENV,root).stderr(Stdio::from(err)).spawn().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let result = (|| -> Result<()> {
            while root.join("fixture-fail-accept").exists() {
                ensure!(
                    std::time::Instant::now() < deadline,
                    "service did not accept"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            let check=Command::new(std::env::current_exe()?)
                .args(["--exact","service::tests::control_accept_retries_and_failed_worker_reaches_http_before_process_exit","--nocapture"])
                .env("SW_SERVICE_CONTROL_FIXTURE","1").current_dir(root).status()?;
            ensure!(check.success(), "control listener failed to recover");
            std::fs::write(root.join("footage/fixture-stop-maintenance"), [])?;
            loop {
                // Use a separate process because the Unix client uses a relative socket name on macOS.
                let body=Command::new(std::env::current_exe()?).args(["--exact","service::tests::control_accept_retries_and_failed_worker_reaches_http_before_process_exit","--nocapture"]).env("SW_SERVICE_STATUS_FIXTURE","1").current_dir(root).output()?.stdout;
                let body = String::from_utf8_lossy(&body);
                if body.contains("archive-maintenance")
                    && body.contains("\"recording_available\":false")
                {
                    break;
                }
                ensure!(
                    std::time::Instant::now() < deadline,
                    "worker status unavailable"
                );
                std::thread::sleep(Duration::from_millis(15));
            }
            while child.try_wait()?.is_none() {
                ensure!(std::time::Instant::now() < deadline, "service did not exit");
                std::thread::sleep(Duration::from_millis(10));
            }
            ensure!(child.wait()?.code() == Some(72), "unexpected service exit");
            Ok(())
        })();
        if child.try_wait().unwrap().is_none() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result.unwrap();
        assert!(
            std::fs::read_to_string(root.join("errors"))
                .unwrap()
                .contains("fixture accept")
        );
    }
    #[test]
    fn rotation_restores_a_missing_log_and_uses_private_append_mode() {
        use std::io::{Seek, SeekFrom, Write};
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("recorder.log");
        std::fs::write(&log, vec![0x55; 1024 * 1024]).unwrap();
        assert!(
            rotate_log_to(d.path(), |_| Err(std::io::Error::other(
                "fixture redirect failure"
            )))
            .is_err()
        );
        assert_eq!(
            std::fs::metadata(d.path().join("recorder.previous.log"))
                .unwrap()
                .len(),
            1024 * 1024
        );
        rotate_log_to(d.path(), |mut f| {
            f.write_all(b"first")?;
            f.seek(SeekFrom::Start(0))?;
            f.write_all(b"second")
        })
        .unwrap();
        assert_eq!(std::fs::read(&log).unwrap(), b"firstsecond");
        assert_eq!(log.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        rotate_log_to(d.path(), |_| panic!("small log rotated")).unwrap();
    }
}
