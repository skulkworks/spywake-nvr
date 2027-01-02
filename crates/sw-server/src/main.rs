//! Local administration and continuous recorder service.
use sw_control::recorder as config;
mod account_lan;
mod admin;
mod analysis;
mod analysis_config;
mod background;
mod backup;
#[cfg(feature = "benchmark-fixture")]
mod benchmark_fixture;
mod camera_boxes;
mod camera_events;
mod check_speed;
mod checks;
mod computer_name;
mod decoding;
mod engine;
mod enhance;
mod footage;
mod frames;
mod giving_way;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod heap;
mod kept_video;
mod location_faults;
mod look_again;
#[cfg(any(target_os = "macos", test))]
mod mac_network;
mod model_pull;
mod notify;
mod overlays;
mod playable;
mod purge;
mod push;
mod record;
mod replay;
mod search;
mod secrets;
mod service;
mod telemetry;
mod timed_stills;
mod trials;
use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use config::Database;
use secrets::FileSecrets;
use std::{
    fs,
    io::{IsTerminal, Read, Write},
    path::PathBuf,
};

#[derive(Parser)]
#[command(
    name = "spywake",
    about = "Record camera video and administer the local server",
    version = sw_serve::BUILD
)]
struct Cli {
    /// Private configuration and credential directory.
    #[arg(long, global = true, default_value = "data")]
    data_dir: PathBuf,
    /// Resolve the signed Mac app's configured server directory at login.
    #[cfg(target_os = "macos")]
    #[arg(long, hide = true)]
    mac_app_data_dir: bool,
    /// Validate the two Mac app network fields without opening the server directory.
    #[cfg(target_os = "macos")]
    #[arg(long, hide = true, num_args = 2, allow_hyphen_values = true)]
    validate_mac_network: Option<Vec<String>>,
    /// Try the graphics card with a model package (its directory) in fp16 or fp32 and print what was found. The server
    /// starts itself with this, so that a broken graphics driver ends that process and not the server.
    #[cfg(target_os = "linux")]
    #[arg(long, hide = true, num_args = 2)]
    detector_trial: Option<Vec<PathBuf>>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}
// Parsed once per command: the size of its largest variant (the replay's options) does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Cmd {
    /// Start the server in the foreground.
    Run {
        /// Override the configured TLS listen address. Port zero selects a free port.
        #[arg(long)]
        listen: Option<std::net::SocketAddr>,
        /// Exact public HTTPS origin, required for a wildcard listen address.
        #[arg(long)]
        origin: Option<String>,
        /// Make this server a public demo: anybody who can reach it may watch every camera and recording on it, without
        /// an account. Never use it on a server with cameras of your own.
        #[arg(long)]
        demo: bool,
    },
    /// Print the initial owner invitation and certificate fingerprint to the terminal.
    Setup,
    /// Print a new single-use owner invitation and certificate fingerprint to the terminal.
    Invite {
        /// Invitation lifetime in minutes (1 to 60).
        #[arg(long, default_value_t = 10)]
        minutes: u32,
    },
    /// Print a one-time browser sign-in link from the running server.
    SignInLink {
        /// Use the server's spywake.me name once that works. Until then it is the configured address.
        #[arg(long)]
        name: bool,
    },
    /// Give the running server a free spywake.me name, or take the name out of use.
    Name {
        #[arg(value_enum)]
        state: NameSwitch,
    },
    /// Replace staged successor SPKI hashes (pass no hashes to withdraw them).
    StagePins { hashes: Vec<String> },
    /// Manage configured cameras.
    Camera {
        #[command(subcommand)]
        action: CameraCmd,
    },
    /// Import or export the complete configuration.
    Config {
        #[command(subcommand)]
        action: ConfigCmd,
    },
    /// Inspect footage storage and change the footage cap.
    Storage {
        #[command(subcommand)]
        action: StorageCmd,
    },
    /// Read JSON from the running server.
    Status {
        /// Include server diagnostic counters in their original format.
        #[arg(long)]
        diagnostic: bool,
        /// Include the analysis light and the current HTTPS origin for the Mac server app.
        #[arg(long, hide = true, conflicts_with = "diagnostic")]
        app: bool,
    },
    /// Mark the configured, existing footage directory on its mounted volume.
    InitVolume,
    /// Change incident recording on a camera/main or camera/sub stream.
    Trigger {
        stream: String,
        #[arg(value_enum)]
        action: record::Trigger,
    },
    /// Try analysis settings on stored footage, and manage the analysis image directory.
    Analysis {
        #[command(subcommand)]
        action: AnalysisCmd,
    },
    /// Test native phone and Mac notifications.
    Push {
        #[command(subcommand)]
        action: push::PushCmd,
    },
    /// Get copies of events back from online storage.
    Backup {
        #[command(subcommand)]
        action: BackupCmd,
    },
    /// Install or download detector model packages for analysis.
    Models {
        #[command(subcommand)]
        action: ModelsCmd,
    },
}
#[derive(Subcommand)]
enum BackupCmd {
    /// Fetch every event of a bucket, open it with the backup key and write it as ordinary files. It works on any
    /// computer, without the server that made the copies, and carries on where an earlier run stopped. Asks for the
    /// storage key and the backup key; without a terminal they are the first two lines of standard input.
    Fetch(backup::fetch::Fetch),
}
#[derive(Subcommand)]
enum ModelsCmd {
    /// Check a model package directory and install it under the data directory. A running server scans its models
    /// again and can use the package at once; a stopped one records it and uses it when it starts.
    Install {
        /// The package: manifest.json, classes.toml and the model (model.mlmodelc/, or on Linux the two ONNX files).
        dir: PathBuf,
    },
    /// Download a model package listed in this server's built-in catalogue, check it and install it, as install does.
    /// Only packages in the catalogue for this kind of computer can be pulled.
    Pull {
        /// The model as name or name@version; without a version, the catalogue's newest for this kind of computer.
        model: String,
    },
}
// Parsed once per command: the size of its largest variant does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum AnalysisCmd {
    /// Run the analysis over stored footage into a new replay run, with chosen settings, and compare it with the live
    /// run over the same hours. Runs beside the server at low priority; Ctrl-C ends it early and keeps what it wrote.
    Replay(replay::ReplayArgs),
    /// Measure how fast a video check goes on this machine and what it costs live detection, and print the numbers as
    /// JSON. The running server measures itself in about a minute: it looks at an hour of its own video and keeps nothing.
    CheckSpeed(check_speed::SpeedArgs),
    /// Manage the directory analysis stores its pictures in.
    Images {
        #[command(subcommand)]
        action: ImagesCmd,
    },
}
#[derive(Subcommand)]
enum ImagesCmd {
    /// Mark the configured image directory as this analysis store's, after showing how many of the store's pictures
    /// it holds and asking. Use it when analysis waits because the directory is mounted but not recognised (its marker
    /// lost, or a store from before the marker whose pictures were not found); pictures, retention and the pack check
    /// resume at their next try.
    Trust {
        /// Do not ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
    /// Move the stored pictures (preview stills and snapshots) to another directory, which becomes the `images`
    /// storage location, or back to the data directory. Run it with the server stopped. The pictures are copied and
    /// read back, the location switched, and only then the old copies deleted; a move stopped before the switch leaves
    /// the pictures where they were, and one stopped after it is finished by running it again.
    Move {
        /// The new directory: an empty or a new one (on the footage drive, say), one an unfinished move of these
        /// pictures claimed, or the directory they are in already through a link (then nothing is copied).
        #[arg(required_unless_present = "to_data_directory")]
        directory: Option<PathBuf>,
        /// Move them back to the data directory and remove the `images` location.
        #[arg(long, conflicts_with = "directory")]
        to_data_directory: bool,
        /// The name of a new `images` location (default "Images"); a location already there keeps its name.
        #[arg(long)]
        name: Option<String>,
        /// Do not ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
}
#[derive(Subcommand)]
enum CameraCmd {
    /// Add a camera. With --username, supply the password on standard input.
    Add {
        /// Camera key used for footage folders (ASCII letters, digits, '-' and '_').
        id: String,
        /// Display name shown to clients (1 to 64 characters, defaults to the key).
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        main: String,
        #[arg(long)]
        sub: String,
        #[arg(long)]
        username: Option<String>,
    },
    /// Change a camera's display name without changing its key or footage folders.
    Rename {
        /// Camera key.
        id: String,
        /// New display name (1 to 64 characters).
        name: String,
    },
    /// Resume login attempts after correcting a camera account.
    Retry { id: String },
    /// List configured cameras.
    List {
        /// Print each camera's key, a tab, and its display name.
        #[arg(long)]
        long: bool,
    },
    /// Remove a camera with --purge, which deletes its footage and events; without it, says how.
    Remove {
        id: String,
        /// Remove the camera and delete its footage and events: shows what would be deleted and asks first.
        #[arg(long)]
        purge: bool,
    },
}
#[derive(Subcommand)]
enum ConfigCmd {
    /// Export the complete configuration as TOML (to a new file or standard output).
    Export { file: Option<PathBuf> },
    /// Import a configuration TOML file.
    Import {
        file: PathBuf,
        /// Allow the import to drop credentials and lower the footage cap. An import never removes a camera.
        #[arg(long)]
        replace: bool,
    },
}
#[derive(Clone, Copy, clap::ValueEnum)]
enum NameSwitch {
    On,
    Off,
}
#[derive(Subcommand)]
enum StorageCmd {
    /// Print the footage directory, the current cap, and the bytes in use.
    Show,
    /// Set or clear the footage cap (for example 80GB, 2TB, or none).
    Quota {
        /// Whole number with MB, GB, or TB (powers of 1000, no space), or none.
        #[arg(allow_hyphen_values = true)]
        size: String,
        /// Confirm lowering the cap below the bytes currently in use.
        #[arg(long)]
        yes: bool,
    },
}

fn main() {
    // A process that only reads and writes one place's copies.
    match backup::run_if_asked() {
        Ok(false) => {}
        Ok(true) => return,
        Err(error) => {
            eprintln!("backup helper: {error:#}");
            std::process::exit(1);
        }
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    heap::hold_less();
    // SAFETY: nothing has been started yet, so this is the only thread.
    #[cfg(target_os = "linux")]
    unsafe {
        sw_vision::linux::silence_onnx_runtime()
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("could not start the runtime: {err}");
            std::process::exit(1);
        }
    };
    let result = runtime.block_on(dispatch());
    // Blocking work still running once the command has finished (a picture read stalled on a drive that does not
    // answer) is given a moment, not waited for.
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    if let Err(err) = result {
        let message = err.to_string().replace(['\r', '\n'], " ");
        eprintln!("{message}");
        std::process::exit(1);
    }
}

/// The card's trial, in the process started for it: it ends with the server, and a crash leaves no core file.
#[cfg(target_os = "linux")]
fn detector_trial(package: &std::path::Path, precision: &std::path::Path) -> Result<()> {
    use rustix::process::{Resource, Rlimit, Signal};
    let precision = precision
        .to_str()
        .and_then(sw_vision::linux::Precision::parse)
        .context("the precision must be fp16 or fp32")?;
    rustix::process::set_parent_process_death_signal(Some(Signal::KILL))?;
    // One byte, not none: the kernel then leaves out the program that collects cores too. Where not even that much is
    // allowed (a service with LimitCORE=0), this fails and the limit stays.
    let one = Rlimit {
        current: Some(1),
        maximum: Some(1),
    };
    let _ = rustix::process::setrlimit(Resource::Core, one);
    sw_vision::linux::run_trial(package, precision);
    Ok(())
}

async fn dispatch() -> Result<()> {
    let cli = Cli::parse();
    #[cfg(target_os = "macos")]
    if let Some([listen, origin]) = cli.validate_mac_network.as_deref() {
        if let Err(error) = mac_network::validate(listen, origin) {
            println!("{error}");
        }
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if let Some([package, precision]) = cli.detector_trial.as_deref() {
        return detector_trial(package, precision);
    }
    // Needs no server, so none is set up for it.
    if let Some(Cmd::Backup {
        action: BackupCmd::Fetch(fetch),
    }) = cli.cmd
    {
        return backup::fetch::run(fetch).await;
    }
    let data_dir = cli.data_dir;
    #[cfg(target_os = "macos")]
    let data_dir = if cli.mac_app_data_dir {
        mac_app_data_dir()?
    } else {
        data_dir
    };
    secrets::private_dir(&data_dir)?;
    let data = data_dir
        .canonicalize()
        .context("could not resolve the data directory path")?;

    match cli.cmd.unwrap_or(Cmd::Run {
        listen: None,
        origin: None,
        demo: false,
    }) {
        Cmd::Run {
            listen,
            origin,
            demo,
        } => {
            #[cfg(target_os = "macos")]
            let (listen, origin) = if cli.mac_app_data_dir {
                mac_network::resolve(listen, origin, mac_app_default).inspect_err(|error| {
                    // The LaunchAgent has no terminal. Send the same startup error to the macOS log.
                    let _ = std::process::Command::new("/usr/bin/logger")
                        .args([
                            "-t",
                            "com.spywake.server",
                            "-p",
                            "daemon.err",
                            &error.to_string(),
                        ])
                        .status();
                })?
            } else {
                (listen, origin)
            };
            let db = Database::open(&data)?;
            let vault = FileSecrets::open(&data)?;
            service::run(&data, &db, &vault, listen, origin.as_deref(), demo).await?
        }
        // Done above.
        Cmd::Backup { .. } => {}
        Cmd::Push { action } => action.run(&data, std::io::stdout()).await?,
        Cmd::Setup => {
            let response =
                service::local(&data, axum::http::Method::POST, "/local/bootstrap", vec![]).await?;
            std::io::stdout().write_all(&response)?;
            println!();
        }
        Cmd::Invite { minutes } => {
            ensure!(
                (1..=60).contains(&minutes),
                "invitation lifetime must be between 1 and 60 minutes"
            );
            let response = service::local(
                &data,
                axum::http::Method::POST,
                "/local/invite",
                serde_json::to_vec(&serde_json::json!({ "minutes": minutes }))?,
            )
            .await?;
            std::io::stdout().write_all(&response)?;
            println!();
        }
        Cmd::Name { state } => {
            let body = serde_json::json!({ "enabled": matches!(state, NameSwitch::On) });
            let body = serde_json::to_vec(&body)?;
            service::local(&data, axum::http::Method::PUT, "/local/name", body).await?;
        }
        Cmd::SignInLink { name } => {
            let response = service::local(
                &data,
                axum::http::Method::POST,
                "/local/sign-in-link",
                vec![],
            )
            .await?;
            let link: sw_api::LocalSignInLink = serde_json::from_slice(&response)
                .context("the server returned an invalid sign-in link")?;
            let named = if name {
                named_origin(&data).await
            } else {
                None
            };
            println!(
                "{}/sign-in#ticket={}",
                named.unwrap_or(link.origin),
                link.ticket.expose()
            );
        }
        Cmd::StagePins { hashes } => {
            service::local(
                &data,
                axum::http::Method::PUT,
                "/local/next-pins",
                serde_json::to_vec(&hashes)?,
            )
            .await?;
        }
        Cmd::Trigger { stream, action } => {
            service::send_command(&data, service::Command::Incident { stream, action }).await?
        }
        Cmd::Camera { action } => match action {
            CameraCmd::Add {
                id,
                name,
                main,
                sub,
                username,
            } => {
                let login = username
                    .map(|name| -> Result<_> {
                        let mut password = String::new();
                        std::io::stdin().take(8193).read_to_string(&mut password)?;
                        let password = password.trim_end_matches(['\r', '\n']);
                        ensure!(
                            !password.is_empty() && password.len() <= 8192,
                            "invalid camera password: provide a non-empty password of at most 8192 bytes on standard input"
                        );
                        Ok((name, password.to_owned().into()))
                    })
                    .transpose()?;
                admin::call(
                    &data,
                    admin::Admin::Add {
                        name: id,
                        display_name: name,
                        main,
                        sub,
                        login,
                    },
                )
                .await?;
            }
            CameraCmd::Rename { id, name } => {
                admin::call(
                    &data,
                    admin::Admin::Rename {
                        key: id,
                        display_name: name,
                    },
                )
                .await?;
            }
            CameraCmd::Retry { id } => {
                service::send_command(&data, service::Command::Retry { camera: id }).await?
            }
            CameraCmd::List { long } => {
                std::io::stdout()
                    .write_all(&admin::call(&data, admin::Admin::List { long }).await?)?;
            }
            CameraCmd::Remove { id, purge: true } => purge::run(&data, &id).await?,
            CameraCmd::Remove { id, purge: false } => {
                admin::call(&data, admin::Admin::Remove { name: id }).await?;
            }
        },
        Cmd::Config { action } => match action {
            ConfigCmd::Import { file, replace } => {
                let input = fs::File::open(&file).context(
                    "could not open configuration file; check that the path exists and is readable",
                )?;
                let text = read_config(input)?;
                admin::call(&data, admin::Admin::Import { text, replace }).await?;
            }
            ConfigCmd::Export { file } => {
                let mut file = file
                    .map(|path| {
                        fs::File::create_new(path).map_err(|e| {
                            if e.kind() == std::io::ErrorKind::AlreadyExists {
                                anyhow::anyhow!(
                                    "export file already exists; choose a new file path or omit it to write to standard output"
                                )
                            } else {
                                anyhow::anyhow!(
                                    "could not create export file; check the directory and permissions"
                                )
                            }
                        })
                    })
                    .transpose()?;
                let bytes = admin::call(&data, admin::Admin::Export).await?;
                if let Some(f) = file.as_mut() {
                    f.write_all(&bytes)?;
                } else {
                    std::io::stdout().write_all(&bytes)?;
                }
            }
        },
        Cmd::Storage { action } => match action {
            StorageCmd::Show => {
                std::io::stdout()
                    .write_all(&admin::call(&data, admin::Admin::StorageShow).await?)?;
            }
            StorageCmd::Quota { size, yes } => {
                admin::call(&data, admin::Admin::StorageQuota { size, yes }).await?;
            }
        },
        Cmd::InitVolume => {
            admin::call(&data, admin::Admin::Initialize).await?;
        }
        Cmd::Analysis {
            action: AnalysisCmd::Replay(args),
        } => {
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let flag = std::sync::Arc::clone(&stop);
            let mut task = tokio::task::spawn_blocking(move || replay::run(&data, args, flag));
            let printed = tokio::select! {
                done = &mut task => done,
                _ = tokio::signal::ctrl_c() => {
                    stop.store(true, std::sync::atomic::Ordering::Release);
                    eprintln!("stopping the replay: its run is ended and what it wrote is kept");
                    task.await
                }
            }
            .context("the replay stopped unexpectedly")??;
            std::io::stdout().write_all(printed.text.as_bytes())?;
            if let Some(why) = printed.incomplete {
                anyhow::bail!(why);
            }
        }
        Cmd::Analysis {
            action: AnalysisCmd::CheckSpeed(args),
        } => {
            let report = check_speed::run(&data, args).await?;
            std::io::stdout().write_all(report.as_bytes())?;
        }
        Cmd::Analysis {
            action:
                AnalysisCmd::Images {
                    action: ImagesCmd::Trust { yes },
                },
        } => {
            let survey: admin::ImagesSurvey =
                serde_json::from_slice(&admin::call(&data, admin::Admin::ImagesSurvey).await?)?;
            print!("{}", images_survey_text(&survey));
            if !yes {
                ensure!(
                    std::io::stdin().is_terminal(),
                    "pass --yes to trust the image directory without being asked"
                );
                print!(
                    "Mark {} as this analysis store's image directory? [y/N] ",
                    survey.root.display()
                );
                std::io::stdout().flush()?;
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                if !matches!(answer.trim(), "y" | "Y" | "yes" | "Yes") {
                    println!("nothing changed");
                    return Ok(());
                }
            }
            admin::call(&data, admin::Admin::ImagesTrust).await?;
            println!(
                "{} is marked as this analysis store's image directory; analysis uses it again at its next check",
                survey.root.display()
            );
        }
        Cmd::Analysis {
            action:
                AnalysisCmd::Images {
                    action:
                        ImagesCmd::Move {
                            directory,
                            to_data_directory: _,
                            name,
                            yes,
                        },
                },
        } => {
            // A relative path is the caller's: made absolute before the first admin call, which runs in the data
            // directory.
            let directory = directory.map(std::path::absolute).transpose()?;
            let survey: admin::ImagesSurvey =
                serde_json::from_slice(&admin::call(&data, admin::Admin::ImagesMoveSurvey).await?)?;
            let target = directory.as_ref().map_or_else(
                || "the data directory".to_owned(),
                |d| d.display().to_string(),
            );
            println!(
                "pictures now in: {}\nthis store's image packs there: {} present, {} missing, {} shorter than recorded\nmove them to: {target}",
                survey.root.display(),
                survey.present,
                survey.missing,
                survey.short
            );
            if !yes {
                ensure!(
                    std::io::stdin().is_terminal(),
                    "pass --yes to move the pictures without being asked"
                );
                print!("Move the pictures? The server must be stopped. [y/N] ");
                std::io::stdout().flush()?;
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                if !matches!(answer.trim(), "y" | "Y" | "yes" | "Yes") {
                    println!("nothing changed");
                    return Ok(());
                }
            }
            let moved: admin::ImagesMoved = serde_json::from_slice(
                &admin::call(&data, admin::Admin::ImagesMove { directory, name }).await?,
            )?;
            if moved.in_place {
                println!(
                    "nothing was copied: {} is the directory the pictures were already in",
                    moved.to.display()
                );
                match &moved.link {
                    Some(link) => println!(
                        "the link {} is not used any more: remove it (rm {}) before starting the server",
                        link.display(),
                        link.display()
                    ),
                    None => println!(
                        "keep any link that leads to it: it is how the pictures are reached now"
                    ),
                }
                return Ok(());
            }
            if moved.record_dropped {
                println!(
                    "the move record in {} named the directory in use as the old copies' place ({}); nothing was deleted, and the record was removed",
                    moved.to.display(),
                    moved.from.display()
                );
                return Ok(());
            }
            if moved.cleanup_only {
                println!("the move had switched already");
            } else {
                println!(
                    "moved {} packs ({} bytes) from {} to {}",
                    moved.packs,
                    moved.bytes,
                    moved.from.display(),
                    moved.to.display()
                );
            }
            // "Finished" only when the cleanup ran to its end: an old directory that could not be reached, or a
            // cleanup stopped part way, keeps the move record for the same command to finish.
            match moved.cleanup_error {
                None => println!(
                    "finished deleting the old copies: {} deleted; {} other entries are left in {}",
                    moved.removed,
                    moved.left,
                    moved.from.display()
                ),
                Some(why) => println!(
                    "the old copies in {} could not all be deleted ({} deleted this run): {why}\nthe pictures are used from {} now. Run the same command again once {} can be reached to finish deleting them",
                    moved.from.display(),
                    moved.removed,
                    moved.to.display(),
                    moved.from.display()
                ),
            }
        }
        Cmd::Models {
            action: ModelsCmd::Install { dir },
        } => {
            let done = analysis::models::install(&data, &dir)?;
            admin::call(&data, admin::Admin::ModelsRescan).await?;
            match done {
                analysis::models::Install::Installed(key) => println!("installed {key}"),
                analysis::models::Install::AlreadyInstalled(key) => {
                    println!("{key} is already installed")
                }
            }
        }
        Cmd::Models {
            action: ModelsCmd::Pull { model },
        } => {
            let (name, version) = match model.split_once('@') {
                Some((name, version)) => (name.to_owned(), Some(version.to_owned())),
                None => (model.clone(), None),
            };
            let pulling = model_pull::Pulling::configured()?;
            let at = data.clone();
            // The pull blocks (it runs its download on a runtime of its own), so it runs on a thread of its own.
            let (send, done) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                let _ = send.send(model_pull::pull::pull(
                    &at,
                    &pulling.catalogue,
                    &pulling.source,
                    &pulling.machine,
                    &name,
                    version.as_deref(),
                ));
            });
            let pulled = done.await.context("the pull stopped")??;
            admin::call(&data, admin::Admin::ModelsRescan).await?;
            match pulled {
                model_pull::pull::Pulled::Installed(key) => println!("installed {key}"),
                model_pull::pull::Pulled::AlreadyInstalled(key) => {
                    println!("{key} is already installed")
                }
            }
        }
        Cmd::Status { app: true, .. } => {
            println!("{}", app_status(&data).await?);
        }
        Cmd::Status { diagnostic, .. } => {
            let body = service::local(
                &data,
                axum::http::Method::GET,
                if diagnostic {
                    "/local/status"
                } else {
                    "/v0/status"
                },
                vec![],
            )
            .await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::from_slice::<serde_json::Value>(&body)?)?
            );
        }
    }
    Ok(())
}

/// Read the same defaults domain as the app without rewriting the signed LaunchAgent plist.
#[cfg(target_os = "macos")]
fn mac_app_default(key: &str) -> Result<Option<String>> {
    let output = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "com.spywake.server.app", key])
        .output()
        .with_context(|| format!("could not read {key}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let value = String::from_utf8(output.stdout).with_context(|| format!("{key} is not UTF-8"))?;
    Ok(Some(value.strip_suffix('\n').unwrap_or(&value).to_owned()))
}

#[cfg(target_os = "macos")]
fn mac_app_data_dir() -> Result<PathBuf> {
    let home = std::env::home_dir().context("could not determine the macOS home directory")?;
    let Some(value) = mac_app_default("DataDirectory")? else {
        return Ok(home.join("Library/Application Support/Spywake Server"));
    };
    let value = value.trim_end_matches('\n');
    let path = match value.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(value),
    };
    ensure!(path.is_absolute(), "DataDirectory must be an absolute path");
    Ok(path)
}

/// The address with the server's name, while its certificate and its published address work together. The chosen name
/// where there is one.
async fn named_origin(data: &std::path::Path) -> Option<String> {
    let path = "/v0/connection";
    let body = service::local(data, axum::http::Method::GET, path, vec![]).await;
    let connection: sw_api::ConnectionDescriptor = serde_json::from_slice(&body.ok()?).ok()?;
    let automatic = origin_of(connection.named.as_ref()?);
    Some(own_origin(data).await.unwrap_or(automatic))
}

async fn own_origin(data: &std::path::Path) -> Option<String> {
    let body = service::local(data, axum::http::Method::GET, "/v0/own-name", vec![]).await;
    let own: sw_api::OwnName = serde_json::from_slice(&body.ok()?).ok()?;
    let ready = own.state == Some(sw_api::OwnNameState::Ready);
    let url = own.url.filter(|_| ready)?;
    Some(url.trim_end_matches('/').to_owned())
}

fn origin_of(named: &sw_api::NamedConnection) -> String {
    match named.port {
        443 => format!("https://{}", named.host),
        port => format!("https://{}:{port}", named.host),
    }
}

/// The app uses the same owner-checked Unix socket transport as the other status commands.
async fn app_status(data: &std::path::Path) -> Result<serde_json::Value> {
    use axum::http::Method;
    let status = service::local(data, Method::GET, "/v0/status", vec![]);
    let diagnostics = service::local(data, Method::GET, "/local/status", vec![]);
    let connection = service::local(data, Method::GET, "/v0/connection", vec![]);
    let invitations = service::local(data, Method::GET, "/local/invitations", vec![]);
    let name = service::local(data, Method::GET, "/v0/remote-access", vec![]);
    let (status, diagnostics, connection, invitations, name, own) = tokio::join!(
        status,
        diagnostics,
        connection,
        invitations,
        name,
        own_origin(data)
    );
    let status: serde_json::Value = serde_json::from_slice(&status?)?;
    let diagnostics: Option<serde_json::Value> = diagnostics
        .ok()
        .and_then(|body| serde_json::from_slice(&body).ok());
    let connection: Option<sw_api::ConnectionDescriptor> = connection
        .ok()
        .and_then(|body| serde_json::from_slice(&body).ok());
    let invitations: Option<serde_json::Value> = invitations
        .ok()
        .and_then(|body| serde_json::from_slice(&body).ok());
    let name: Option<sw_api::RemoteAccess> = name
        .ok()
        .and_then(|body| serde_json::from_slice(&body).ok());
    let named = connection.as_ref().and_then(|found| found.named.as_ref());
    let name = name.map(|name| {
        serde_json::json!({
            "enabled": name.enabled,
            "unavailable": name.unavailable_reason.is_some(),
            "published": name.lan_addresses_reported == Some(true),
            "origin": named.map(|named| own.unwrap_or_else(|| origin_of(named))),
        })
    });
    Ok(serde_json::json!({
        "status": status,
        "analysis": diagnostics.as_ref().and_then(|body| body.get("analysis")),
        "origin": connection.map(|connection| connection.direct_origin),
        "invitations": invitations,
        "name": name,
    }))
}

/// What the image directory holds of the analysis store, for the owner to decide whether to trust it.
fn images_survey_text(survey: &admin::ImagesSurvey) -> String {
    let marker = match survey.marker.as_str() {
        "this" => "this store's",
        "other" => "another analysis store's",
        _ => "none",
    };
    format!(
        "image directory: {}\nmarker: {marker}\nthis store's image packs: {} present, {} missing, {} shorter than recorded\n",
        survey.root.display(),
        survey.present,
        survey.missing,
        survey.short
    )
}

fn read_config(input: impl Read) -> Result<String> {
    const LIMIT: u64 = 2 * 1024 * 1024;
    let mut bytes = Vec::new();
    input.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "configuration exceeds 2 MiB");
    String::from_utf8(bytes)
        .ok()
        .context("configuration is not UTF-8")
}

#[cfg(test)]
mod import_tests {
    use super::*;
    use clap::CommandFactory;
    #[test]
    fn bounded_redacted_config_input() {
        assert!(read_config(std::io::repeat(1)).is_err());
        assert!(
            read_config(&[0xff, 0x66][..])
                .unwrap_err()
                .to_string()
                .contains("UTF-8")
        );
    }
    #[test]
    fn cli_help_tree_never_says_recorder() {
        fn check(cmd: &mut clap::Command) {
            let help = cmd.render_long_help().to_string();
            assert!(
                !help.to_ascii_lowercase().contains("recorder"),
                "command `{}` help contains 'recorder':\n{help}",
                cmd.get_name()
            );
            for sub in cmd.get_subcommands_mut() {
                check(sub);
            }
        }
        let mut root = Cli::command();
        check(&mut root);
    }
}
