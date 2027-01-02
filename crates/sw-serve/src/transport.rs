use super::*;
use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, Uri, header},
};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use std::{
    fs,
    net::SocketAddr,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream, UnixListener, UnixStream},
    task::JoinSet,
    time::timeout,
};

/// An authenticated observation of burned-in text from a configured camera.
pub struct CameraOverlayRead {
    /// Enabled overlays whose positions are known.
    pub rects: Vec<sw_api::OsdRect>,
    /// Kinds explicitly read back as off.
    pub off: Vec<&'static str>,
}

/// Pending overlay reads by camera and main/sub flag, with the verification time.
pub type OverlayRefreshes = std::collections::BTreeMap<(sw_api::Id, bool), std::time::Instant>;

fn directory(data: &Path) -> Result<(), ServeError> {
    let m = data.symlink_metadata()?;
    if !m.is_dir() || m.mode() & 0o777 != 0o700 || m.uid() != rustix::process::geteuid().as_raw() {
        return Err(ServeError::Io(std::io::ErrorKind::PermissionDenied.into()));
    }
    Ok(())
}
fn socket_file(path: &Path) -> Result<(), ServeError> {
    let m = path.symlink_metadata()?;
    if !m.file_type().is_socket()
        || m.uid() != rustix::process::geteuid().as_raw()
        || m.mode() & 0o777 != 0o600
    {
        return Err(ServeError::Io(std::io::ErrorKind::PermissionDenied.into()));
    }
    Ok(())
}
fn peer(stream: &UnixStream) -> Result<(), ServeError> {
    check_peer_uid(stream.peer_cred()?.uid())
}

fn check_peer_uid(uid: u32) -> Result<(), ServeError> {
    if uid != rustix::process::geteuid().as_raw() {
        return Err(ServeError::Io(std::io::ErrorKind::PermissionDenied.into()));
    }
    Ok(())
}

/// Bound listener pair. The caller holds the exclusive service lock for this data directory.
pub struct Server {
    tcp: TcpListener,
    unix: UnixListener,
    socket: PathBuf,
    data: PathBuf,
    address: SocketAddr,
    origin: url::Url,
    state: Arc<Shared>,
    #[cfg(test)]
    test_peer_uid: Option<u32>,
}

impl Server {
    #[cfg(test)]
    pub(crate) fn remote_for_test(&self) -> Arc<remote::Remote> {
        self.state.remote.clone()
    }

    /// Open TLS and private Unix listeners. A short socket path relative to the data directory supports the platform's sockaddr length limit.
    pub async fn bind(
        data: &Path,
        socket: &Path,
        listen: SocketAddr,
        configured_origin: Option<&str>,
    ) -> Result<Self, ServeError> {
        directory(data)?;
        let socket_parent = socket
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if socket_parent.canonicalize()? != data.canonicalize()? {
            return Err(ServeError::Io(std::io::ErrorKind::PermissionDenied.into()));
        }
        let tcp = TcpListener::bind(listen).await?;
        let address = tcp.local_addr()?;
        let origin = tls::origin(address, configured_origin)?;
        let remote = Arc::new(remote::Remote::load(data, address, &origin));
        let identity = tls::Identity::load(data, address, &origin, Some(remote.clone()))?;
        let mut control = sw_control::Control::open(data)?;
        control.restore_apple(data)?;
        control.clear_opened_sessions()?;
        control.nobody_is_talking()?;
        // Before anything can write one: remove password files no row refers to, and bring every remaining copy of a
        // camera password in line with its credential.
        let secrets = sw_control::secrets::FileSecrets::open(data)?;
        let discoveries = crate::http::setup::Discoveries::new(data);
        let mut vault = None;
        if crate::http::setup::sweep_secrets(&control, &secrets).is_err()
            || crate::http::setup::follow_credentials(
                &mut control,
                &secrets,
                &data.join("camera-vault"),
                &mut vault,
            )
            .is_err()
        {
            eprintln!("camera password files could not all be tidied at start");
        }
        discoveries.set_vault(vault);
        let readers = (0..crate::http::READERS)
            .map(|_| control.reader())
            .collect::<sw_control::Result<Vec<_>>>()?;
        let recorder = Recorder::default();
        #[cfg(feature = "test-fixtures")]
        let live_tracks = crate::live_tracks::fixture::from_env(&recorder);
        #[cfg(not(feature = "test-fixtures"))]
        let live_tracks = None;
        let state = Arc::new(Shared {
            admission: Default::default(),
            exports: Default::default(),
            footage: {
                let footage =
                    crate::footage::Footage::new(crate::footage::THREADS, crate::footage::QUEUE)?;
                #[cfg(feature = "test-fixtures")]
                let footage = footage.stalling_on(data);
                footage
            },
            track_reads: crate::footage::Footage::named(
                crate::media::stored::THREADS,
                crate::media::stored::QUEUE,
                "sw-tracks",
            )?,
            bindings: Default::default(),
            recorder,
            secrets: Arc::new(secrets),
            apple_keys: Default::default(),
            discoveries,
            plans: Default::default(),
            retention: Default::default(),
            trials: crate::http::trials::Trials::new(),
            backups: Default::default(),
            reruns: Default::default(),
            journal: control.journal_head(),
            analysis: RwLock::new(None),
            analysis_available: std::sync::atomic::AtomicBool::new(false),
            searches: Default::default(),
            timezone: RwLock::new("Etc/UTC".to_owned()),
            computer_name: RwLock::new(None),
            notify_test: RwLock::new(None),
            account_mail: RwLock::new(None),
            password_workers: Arc::new(Semaphore::new(2)),
            lan_peer: RwLock::new(|_| false),
            #[cfg(not(test))]
            router_peer: RwLock::new(crate::remote::is_router),
            #[cfg(test)]
            router_peer: RwLock::new(|_| false),
            channel_removal: RwLock::new(None),
            camera_removal: RwLock::new(None),
            live_tracks: RwLock::new(live_tracks),
            frames: Default::default(),
            enhances: Default::default(),
            renditions: Default::default(),
            sockets: Default::default(),
            talks: Default::default(),
            demo: Default::default(),
            waiting: Default::default(),
            clock: tokio::sync::watch::Sender::new(()),
            control: Arc::new(tokio::sync::Mutex::new(control)),
            readers: Arc::new(Mutex::new(readers)),
            read_permits: Arc::new(Semaphore::new(crate::http::READERS)),
            picture_permits: Arc::new(Semaphore::new(crate::http::PICTURE_READERS)),
            picture_waiting: Default::default(),
            identity: RwLock::new(identity),
            remote,
            tunnel: Arc::new(crate::tunnel::Tunnel::load(data)),
            plus: Arc::new(crate::plus::Plus::load(data)),
            down_watch: crate::down_watch::DownWatcher::load(data),
            clip_links: crate::clip_links::ClipLinks::load(data),
            operations: Arc::new(Semaphore::new(16)),
            origin: origin.origin().ascii_serialization(),
            listen: address,
            data: data.to_owned(),
            #[cfg(feature = "test-fixtures")]
            fixtures: data.to_owned(),
        });
        if socket.try_exists()? {
            // Upgrade from the recorder's original socket, whose permissions followed the process umask.
            let m = socket.symlink_metadata()?;
            if !m.file_type().is_socket() || m.uid() != rustix::process::geteuid().as_raw() {
                return Err(ServeError::Io(std::io::ErrorKind::AlreadyExists.into()));
            }
            fs::remove_file(socket)?;
        }
        let unix = UnixListener::bind(socket)?;
        fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
        Ok(Self {
            tcp,
            unix,
            socket: socket.to_owned(),
            data: data.to_owned(),
            state,
            #[cfg(test)]
            test_peer_uid: None,
            address,
            origin,
        })
    }
    /// Handle used by the recorder to publish topology and status.
    pub fn recorder(&self) -> Recorder {
        self.state.recorder.clone()
    }

    /// The burned-in overlay rectangles of a configured camera's main or sub stream, read from the camera through
    /// its login gate as a video plan's reads are (it needs a management address, a credential and the stream's
    /// endpoint). `Err` is a warning code naming why it could not be read.
    pub async fn camera_overlays(
        &self,
        camera: &sw_api::Id,
        stream: sw_api::Profile,
    ) -> Result<CameraOverlayRead, &'static str> {
        crate::http::camera_overlays(&self.state, camera, stream).await
    }

    /// Pending reads shared with the scheduler, so accepting a result sees any intervening write.
    pub fn overlay_refreshes(&self) -> std::sync::MutexGuard<'_, OverlayRefreshes> {
        self.state
            .plans
            .overlay_refresh
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Asks the cameras that haven't been asked whether they have a speaker, for as long as it is polled.
    pub async fn ask_speakers(&self) {
        crate::talk::ask::all(&self.state).await
    }

    /// Attach the analysis store reader and time zone used by the analysis read endpoints.
    pub fn set_analysis(&self, routes: crate::analysis::AnalysisRoutes) {
        *self
            .state
            .analysis
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(routes));
    }

    /// Where the analysis purge of a removed camera stands: `None` when the analysis store
    /// cannot be read (or the server has none), else `None` inside before the sweep removed it, `Some(true)` while
    /// its picture folders are still to be unlinked and `Some(false)` when it is done.
    pub fn purge_state(&self, camera: &str) -> Option<Option<bool>> {
        let routes = self
            .state
            .analysis
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        match (routes.reader)().and_then(|r| r.purge_state(camera)) {
            Ok(state) => Some(state),
            Err(error) => {
                eprintln!("a removed camera's analysis purge could not be read: {error}");
                None
            }
        }
    }

    /// Set whether analysis is available (store ready and at least one detector model installed), controlling whether
    /// `GET /v0/info` lists `analysis.v1`.
    pub fn set_analysis_available(&self, available: bool) {
        self.state
            .analysis_available
            .store(available, std::sync::atomic::Ordering::Release);
    }

    /// Attach what search in words goes by: `GET /v0/info` lists `incidents.search` while it has a model.
    pub fn set_search(&self, search: Arc<dyn crate::search::Search>) {
        let slot = &self.state.searches.search;
        *slot.write().unwrap_or_else(|e| e.into_inner()) = Some(search);
    }

    /// Set the server's IANA time zone, which `GET /v0/info` reports (`Etc/UTC` until this is called), so clients
    /// show times in the zone the server counts its days in.
    pub fn set_timezone(&self, timezone: String) {
        *self
            .state
            .timezone
            .write()
            .unwrap_or_else(|e| e.into_inner()) = timezone;
    }

    /// Make this server a demo: anybody who reaches it may visit it for a day and see all its cameras
    /// (`POST /v0/visits`). Called before [`Server::run`], by the start option and nothing else; there is no way to turn it
    /// on or off while the server runs.
    pub async fn be_a_demo(&self) {
        let visits = self.state.control.lock().await.visits();
        self.state
            .demo
            .get_or_init(|| crate::visits::Demo::new(visits));
    }

    /// Set what the server's computer is called, which `GET /v0/info` reports for clients to name the server by.
    pub fn set_computer_name(&self, name: Option<String>) {
        *self
            .state
            .computer_name
            .write()
            .unwrap_or_else(|e| e.into_inner()) = name;
    }

    /// Install the live analysis that live lanes with `tracks: true` read their camera's track bus from (see
    /// [`crate::live_tracks`]). Replaces any installed before; open lanes take the new one within a second.
    pub fn set_live_tracks(&self, tracks: Arc<dyn crate::LiveTracks>) {
        *self
            .state
            .live_tracks
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(tracks);
    }

    /// Install what decodes and encodes each camera's recent frame (`GET /v0/cameras/{id}/frame`); from then on
    /// `GET /v0/info` lists `cameras.frame`. Without one every frame request answers 409 `no_frame`.
    pub fn set_frame_maker(&self, maker: Arc<dyn crate::FrameMaker>) {
        self.state.frames.set_maker(maker);
    }

    /// Install what enlarges a part of a picture (`/v0/cameras/{id}/enhanced`); from then on `GET /v0/info` lists
    /// `cameras.enhance` and `cameras.enhance_sent`. Without one the request answers `unsupported_feature`.
    pub fn set_enhance_maker(&self, maker: Arc<dyn crate::EnhanceMaker>) {
        self.state.enhances.set_maker(maker);
    }

    /// Install what makes the version of a clip that every browser plays, for clips sent with a link. Without one, or with one
    /// that can't here, only the recording itself is sent.
    pub fn set_playable_maker(&self, maker: Arc<dyn crate::PlayableMaker>) {
        self.state.clip_links.set_maker(maker);
    }

    /// The installed frame maker, when this build has a decoder (`Server::set_frame_maker`).
    pub fn frame_maker(&self) -> Option<Arc<dyn crate::FrameMaker>> {
        self.state.frames.maker()
    }

    /// Acquires a low-priority decoder permit shared with snapshot renditions and bounded below
    /// `frames::DECODERS` so on-demand thumbnails always retain a decoder permit.
    pub async fn acquire_low_priority_decoder(&self) -> Option<crate::LowPriorityPermit> {
        self.state.frames.acquire_low_priority().await
    }

    /// Install what stores a snapshot's main-stream rendition (`GET /v0/snapshots/{id}?width=` above 640); with a
    /// frame maker installed too ([`Server::set_frame_maker`]), `GET /v0/info` lists `snapshots.main` from then on.
    pub fn set_rendition_store(&self, store: crate::RenditionStore) {
        self.state.renditions.set_store(store);
    }

    /// Install what looks again at kept video (/v0/reruns). Until then the routes answer `unavailable` and `GET /v0/info`
    /// doesn't list the capability.
    pub fn set_reruns(&self, maker: std::sync::Arc<dyn crate::RerunMaker>) {
        let mut reruns = self.state.reruns.write().unwrap_or_else(|e| e.into_inner());
        *reruns = Some(maker);
    }

    /// Install what works trials out (POST /v0/trials). Until then the route answers `unavailable` and `GET /v0/info`
    /// doesn't list its capability.
    pub fn set_trials(&self, maker: std::sync::Arc<dyn crate::TrialMaker>) {
        *self
            .state
            .trials
            .maker
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(maker);
    }

    /// Install what makes the copies of events: `GET /v0/info` lists `backup.v1` from then on.
    pub fn set_backups(&self, backups: Arc<dyn crate::Backups>) {
        *self
            .state
            .backups
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(backups);
    }

    /// The exact HTTPS origin clients use, checked when the server was bound (https, a host, no user name or password,
    /// no path): the base of the links notifications carry.
    pub fn origin(&self) -> url::Url {
        self.origin.clone()
    }

    /// The chosen spywake.me address, for links that people get, while it works.
    pub fn own_origin(&self) -> Arc<dyn Fn() -> Option<url::Url> + Send + Sync> {
        let remote = self.state.remote.clone();
        Arc::new(move || remote.own_origin()?.parse().ok())
    }

    /// Install what `POST /v0/notification-channels/{id}/test` sends through. Until then that route answers
    /// `unavailable`.
    pub fn set_notify_test(&self, test: crate::NotifyTest) {
        *self
            .state
            .notify_test
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(test);
    }

    /// Configure direct account mail and the listener's LAN address check.
    pub fn set_account_sign_in(
        &self,
        mail: crate::AccountMail,
        lan_peer: fn(std::net::IpAddr) -> bool,
    ) {
        *self
            .state
            .account_mail
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(mail);
        *self
            .state
            .lan_peer
            .write()
            .unwrap_or_else(|e| e.into_inner()) = lan_peer;
    }

    /// What to call when the push relay refuses an alert because this server has no Spywake+.
    pub fn plus_refused(&self) -> Arc<dyn Fn() + Send + Sync> {
        let plus = self.state.plus.clone();
        Arc::new(move || plus.refused())
    }

    /// Install what a notification channel's removal takes around its commit.
    pub fn set_channel_removal(&self, removal: crate::ChannelRemoval) {
        *self
            .state
            .channel_removal
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(removal);
    }

    /// The removal count of a camera for the server's owner (`spywake camera remove --purge`).
    pub async fn removal_count(&self, id: sw_api::Id) -> sw_control::Result<sw_api::RemovalCount> {
        crate::http::removal::count_for(&self.state, crate::http::removal::Caller::Owner, id).await
    }

    /// Removes a camera for the server's owner (`spywake camera remove --purge`), through the same code
    /// as POST /cameras/{id}/remove, with the camera's version as its If-Match and `key` as its Idempotency-Key.
    pub async fn remove_camera(
        &self,
        id: sw_api::Id,
        version: u64,
        key: sw_api::Id,
    ) -> sw_control::Result<sw_api::Removed> {
        let state = self.state.clone();
        let target = format!("/v0/cameras/{}/remove", id.as_str());
        tokio::spawn(async move {
            crate::http::removal::remove_for(
                &state,
                crate::http::removal::Caller::Owner,
                id,
                Ok(sw_control::Condition::Match(version)),
                crate::http::removal::Request {
                    key,
                    target,
                    content_type: String::new(),
                },
            )
            .await
        })
        .await
        .map_err(|_| sw_control::Error::Unavailable)?
    }

    /// Install what a camera's removal takes around its commit.
    pub fn set_camera_removal(&self, removal: crate::removal::CameraRemoval) {
        *self
            .state
            .camera_removal
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(removal);
    }

    #[cfg(test)]
    pub(crate) fn shared(&self) -> Arc<Shared> {
        self.state.clone()
    }
}

/// The public `/v0` router served by both listeners.
pub(crate) fn public_router(state: Arc<Shared>) -> Router {
    let routes = match state.demo.get() {
        Some(_) => http::routes().merge(http::demo_routes()),
        None => http::routes(),
    };
    routes
        .with_state(state.clone())
        .method_not_allowed_fallback(|| async {
            http::error(sw_control::Error::Rule("method_not_allowed"))
        })
        .fallback(|| async { http::error(sw_control::Error::Rule("not_found")) })
        // Around all of them, and whatever is added to them.
        .layer(axum::middleware::from_fn_with_state(
            state,
            crate::visits::gate,
        ))
}

impl Server {
    /// Release the automatic router mapping and tell connected apps, and our service when it waits for signs of life,
    /// goodbye during clean shutdown.
    pub async fn stop_outside_access(&self) {
        tokio::join!(
            self.state.remote.stop_outside(),
            self.state.tunnel.say_goodbye(),
            self.state.down_watch.say_goodbye(&self.state.remote)
        );
    }

    /// Serve both transports until the task is dropped. Accept and certificate reload failures are logged and retried, never returned, so a listener fault cannot end the recorder.
    /// Local extensions run only after private directory, socket, and peer ownership checks. The caller may call this again on the same server if the task ends.
    pub async fn run(self: Arc<Self>, local: Router) {
        let public = public_router(self.state.clone());
        // Local extensions (CLI administration) write on their own control connection; wake the sockets after each successful write.
        // A local write may also change a credential, so the copies of camera passwords follow it.
        let state = self.state.clone();
        let local = local.layer(axum::middleware::from_fn(
            move |req: Request<Body>, next: axum::middleware::Next| {
                let state = state.clone();
                async move {
                    let write = !matches!(*req.method(), Method::GET | Method::HEAD);
                    let response = next.run(req).await;
                    if write && response.status().is_success() {
                        crate::http::setup::follow(&state).await;
                        state.recorder.changed();
                    }
                    response
                }
            },
        ));
        let local = public
            .clone()
            .merge(http::local_routes().with_state(self.state.clone()))
            .merge(local)
            .layer(Extension(Peer::Owner));
        // The HTTPS listener also serves the browser application (when embedded), after the API's routes; the owner's
        // Unix socket does not, as no browser can reach it.
        let remote = self.state.remote.clone();
        let browser =
            public
                .clone()
                .merge(crate::web::routes())
                .layer(axum::middleware::from_fn_with_state(
                    remote,
                    check_named_host,
                ));
        let connections = Arc::new(Semaphore::new(CONNECTIONS));
        let per_address = PerAddress::default();
        let locals = Arc::new(Semaphore::new(16));
        let mut tasks = JoinSet::new();
        // In a task of its own, so that nothing it does holds the listener up.
        tasks.spawn(self.state.tunnel.clone().run(self.state.clone()));
        let state = self.state.clone();
        tasks.spawn(async move { state.plus.run(&state.remote).await });
        tasks.spawn(crate::own_name::run(self.state.clone()));
        tasks.spawn(crate::down_watch::run(self.state.clone()));
        tasks.spawn(crate::clip_links::run(self.state.clone()));
        let mut renewal = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(3600),
            Duration::from_secs(3600),
        );
        let remote = self.state.remote.run();
        let outside = self.state.remote.run_outside();
        tokio::pin!(remote, outside);
        loop {
            tokio::select! {
                _ = &mut remote => unreachable!("remote upkeep runs until the listener exits"),
                _ = &mut outside => unreachable!("outside upkeep runs until the listener exits"),
                r=async{
                    #[cfg(feature="test-fixtures")]
                    if fs::remove_file(self.data.join("fixture-fail-tcp-accept")).is_ok(){return Err(std::io::Error::other("fixture TCP accept"));}
                    #[cfg(feature="test-fixtures")]
                    if fs::remove_file(self.data.join("fixture-panic-listener")).is_ok(){panic!("fixture listener panic");}
                    accept(&self.tcp).await
                }=>{
                    // Aborted connections and descriptor exhaustion are ordinary: log, pause, keep serving.
                    let (stream,addr)=match r{
                        Ok(connection)=>connection,
                        Err(error)=>{eprintln!("API accept: {error}");tokio::time::sleep(Duration::from_millis(100)).await;continue;}
                    };
                    // One address holds at most a quarter of the connections, checked before the TLS handshake.
                    let ip = addr.ip();
                    let Some(held)=per_address.claim(Holder::Address(ip)) else {continue;};
                    let Ok(slot)=connections.clone().try_acquire_owned() else {continue;};
                    let serving = secured(&self.state, stream, browser.clone(), move |named| match named {
                        Some((origin, spki)) => Peer::Named { ip, origin, spki },
                        None => Peer::Tls(ip),
                    });
                    tasks.spawn(async move{let _held=(slot,held);serving.await;});
                }
                // A stream from a known device: a connection like any other, counted against the device's key.
                arrival=self.state.tunnel.arrival()=>{
                    let crate::tunnel::Arrival { stream, key, relayed, busy } = arrival;
                    let Some(held)=per_address.claim(Holder::Device(key)) else {continue;};
                    let Ok(slot)=connections.clone().try_acquire_owned() else {continue;};
                    let serving = secured(&self.state, stream, browser.clone(), move |named| {
                        Peer::Tunnel { key, relayed, named }
                    });
                    tasks.spawn(async move{let _held=(slot,held,busy);serving.await;});
                }
                r=async{
                    #[cfg(feature="test-fixtures")]
                    if fs::remove_file(self.data.join("fixture-fail-accept")).is_ok(){return Err(std::io::Error::other("fixture accept"));}
                    self.unix.accept().await
                }=>{
                    let (stream,_)=match r{
                        Ok(connection)=>connection,
                        Err(error)=>{eprintln!("local control accept: {error}");tokio::time::sleep(Duration::from_millis(100)).await;continue;}
                    };
                    let checked = peer(&stream);
                    #[cfg(test)]
                    let checked = checked.and_then(|()| self.test_peer_uid.map_or(Ok(()), check_peer_uid));
                    if checked.is_err(){continue;}
                    let Ok(slot)=locals.clone().try_acquire_owned() else{continue;};
                    let router=local.clone();
                    tasks.spawn(async move{let _slot=slot;serve(stream,router).await;});
                }
                _=renewal.tick()=>self.reload().await,
                _=fixture_reload(&self.data)=>self.reload().await,
                (offset,clock,signal)=fixture_clock(&self.data)=>{
                    #[cfg(feature="test-fixtures")]
                    {
                        sw_control::set_clock_offset(offset);
                        // Removed once the offset is set, so a test that sees the file go knows the clock has moved.
                        let _=fs::remove_file(self.data.join("fixture-clock"));
                        if clock{self.state.clock.send_replace(());}
                        if signal{self.state.recorder.changed();}
                    }
                    let _=(offset,clock,signal);
                }
                Some(_)=tasks.join_next()=>{}
            }
        }
    }
}

/// The next TCP connection. Its small writes go out at once: held back until the last one is acknowledged, as TCP does by
/// itself, the first answer after the TLS handshake waits a whole round trip behind the handshake's own last bytes.
/// Records of video that are ready together are already one write (`media::WRITE_TOGETHER`).
async fn accept(listener: &TcpListener) -> std::io::Result<(TcpStream, SocketAddr)> {
    let (stream, address) = listener.accept().await?;
    // A connection that is gone already shows itself at its first read.
    let _ = stream.set_nodelay(true);
    Ok((stream, address))
}

/// The TLS handshake and then the API and the browser application, on whatever carries the connection. `who` is given
/// the name's origin and pin when the other side asked for the name.
fn secured<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    state: &Shared,
    stream: T,
    browser: Router,
    who: impl FnOnce(Option<(String, sw_api::SpkiSha256)>) -> Peer + Send + 'static,
) -> impl Future<Output = ()> + Send + 'static {
    let tls = state
        .identity
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .acceptor
        .clone();
    let remote = state.remote.clone();
    async move {
        if let Ok(Ok(tls)) = timeout(Duration::from_secs(5), tls.accept(stream)).await {
            let named = tls
                .get_ref()
                .1
                .server_name()
                .and_then(|host| remote.origin_for(host));
            serve(tls, browser.layer(Extension(who(named)))).await;
        }
    }
}

// Only TLS connections that selected the named identity may use its browser origin. A name chosen by somebody is refused
// unless it is this server's now, also on a connection from the time when it was: it may soon be another home's.
async fn check_named_host(
    axum::extract::State(remote): axum::extract::State<Arc<remote::Remote>>,
    Extension(peer): Extension<Peer>,
    request: Request<Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let (headers, uri) = (request.headers(), request.uri());
    if (peer.named()).is_some_and(|(origin, _)| !names(origin, headers, uri))
        || refused_host(&remote, headers, uri)
    {
        return http::error(sw_control::Error::Rule("forbidden"));
    }
    next.run(request).await
}

/// Whether a request is for a host this server mustn't answer as.
fn refused_host(remote: &remote::Remote, headers: &HeaderMap, uri: &Uri) -> bool {
    let hosts = headers.get_all(header::HOST).iter();
    let hosts = hosts.filter_map(|value| value.to_str().ok());
    hosts
        .chain(uri.authority().map(|authority| authority.as_str()))
        .any(|host| {
            let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
            remote.refuses(name)
        })
}

/// Whether a request names this origin's authority, once and nothing else.
pub(crate) fn names(origin: &str, headers: &HeaderMap, uri: &Uri) -> bool {
    let authority = origin.strip_prefix("https://").unwrap_or(origin);
    let mut hosts = headers.get_all(header::HOST).iter();
    hosts
        .next()
        .and_then(|value| value.to_str().ok())
        .is_some_and(|host| host.eq_ignore_ascii_case(authority))
        && hosts.next().is_none()
        && uri
            .authority()
            .is_none_or(|value| value.as_str().eq_ignore_ascii_case(authority))
}

/// TCP connections the API serves at once.
const CONNECTIONS: usize = 256;
/// Connections one source address may hold: a quarter of the total, so one address cannot take every slot while a
/// household behind one address is never refused.
const PER_ADDRESS: usize = CONNECTIONS / 4;

/// Whom a connection is counted against: a source address, or a device's key for what comes through the tunnel.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Holder {
    Address(std::net::IpAddr),
    Device(sw_control::tunnel_keys::Key),
}

/// Open connections by holder.
#[derive(Clone, Default)]
struct PerAddress(Arc<std::sync::Mutex<std::collections::HashMap<Holder, usize>>>);
/// One connection counted against its holder until dropped.
struct Held(PerAddress, Holder);
impl PerAddress {
    fn claim(&self, holder: Holder) -> Option<Held> {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let n = map.entry(holder).or_default();
        if *n >= PER_ADDRESS {
            return None;
        }
        *n += 1;
        Some(Held(self.clone(), holder))
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        let mut map = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = map.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                map.remove(&self.1);
            }
        }
    }
}

impl Server {
    /// Reload or renew the TLS identity. On any failure keep serving with the identity in use and try again at the next tick.
    async fn reload(&self) {
        let data = self.data.clone();
        let origin = self.origin.clone();
        let address = self.address;
        let remote = self.state.remote.clone();
        let next = tokio::task::spawn_blocking(move || {
            #[cfg(feature = "test-fixtures")]
            if fs::read(data.join("fixture-reload")).is_ok_and(|v| v == b"fail") {
                return Err(ServeError::Identity);
            }
            tls::Identity::load(&data, address, &origin, Some(remote))
        })
        .await;
        match next {
            Ok(Ok(identity)) => {
                *self
                    .state
                    .identity
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = identity
            }
            Ok(Err(error)) => eprintln!("TLS identity reload kept the current identity: {error}"),
            Err(error) => eprintln!("TLS identity reload kept the current identity: {error}"),
        }
        #[cfg(feature = "test-fixtures")]
        let _ = fs::remove_file(self.data.join("fixture-reload"));
    }
}

/// Test builds reload when a `fixture-reload` file appears (its content `fail` injects a failure); otherwise never completes.
async fn fixture_reload(_data: &Path) {
    #[cfg(feature = "test-fixtures")]
    loop {
        if _data.join("fixture-reload").exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    #[cfg(not(feature = "test-fixtures"))]
    std::future::pending::<()>().await
}

/// Test builds move the control clock when a `fixture-clock` file holding an offset in microseconds appears. It
/// signals the clock step and a change; ` quiet` after the offset signals only the clock step, and ` silent` signals
/// nothing, as a real step of the wall clock in the shipped build does. Otherwise never completes. Returns the offset
/// and whether to signal the step and a change.
async fn fixture_clock(_data: &Path) -> (i64, bool, bool) {
    #[cfg(feature = "test-fixtures")]
    loop {
        let path = _data.join("fixture-clock");
        if let Ok(text) = fs::read_to_string(&path) {
            let text = text.trim();
            let (offset, clock, change) = if let Some(o) = text.strip_suffix(" quiet") {
                (o, true, false)
            } else if let Some(o) = text.strip_suffix(" silent") {
                (o, false, false)
            } else {
                (text, true, true)
            };
            if let Ok(offset) = offset.parse() {
                return (offset, clock, change);
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    #[cfg(not(feature = "test-fixtures"))]
    std::future::pending::<(i64, bool, bool)>().await
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket);
    }
}

async fn serve<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(io: T, app: Router) {
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(5))
        .max_buf_size(32 * 1024);
    let _ = builder
        .serve_connection(
            TokioIo::new(crate::deadline::Deadline::new(io)),
            TowerToHyperService::new(app),
        )
        .with_upgrades()
        .await;
}

/// Send one local CLI request after verifying recorder ownership, with a bounded response and deadline.
pub async fn local_request(
    data: &Path,
    socket: &Path,
    method: Method,
    path: &str,
    body: Vec<u8>,
) -> Result<Vec<u8>, ServeError> {
    directory(data)?;
    socket_file(socket)?;
    let stream = UnixStream::connect(socket).await?;
    peer(&stream)?;
    timeout(Duration::from_secs(8), async {
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| ServeError::Local)?;
        let task = tokio::spawn(conn);
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "localhost")
            .header(header::CONNECTION, "close")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .map_err(|_| ServeError::Local)?;
        let response = sender
            .send_request(req)
            .await
            .map_err(|_| ServeError::Local)?;
        let status = response.status();
        let bytes = to_bytes(Body::new(response.into_body()), 2 * 1024 * 1024)
            .await
            .map_err(|_| ServeError::Local)?;
        drop(sender);
        let _ = task.await;
        if !status.is_success() {
            if let Ok(api) = serde_json::from_slice::<sw_api::ApiError>(&bytes) {
                return Err(ServeError::Refused {
                    status: status.as_u16(),
                    code: Some(api.code),
                    message: api.message,
                });
            }
            let message = std::str::from_utf8(&bytes)
                .ok()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("request refused (HTTP {})", status.as_u16()));
            return Err(ServeError::Refused {
                status: status.as_u16(),
                code: None,
                message,
            });
        }
        Ok(bytes.to_vec())
    })
    .await
    .map_err(|_| ServeError::Local)?
}

/// Execute one offline administration exchange while the caller holds the installation service lock.
/// Both ends use the same owner-checked HTTP-over-Unix transport as the resident service.
pub async fn offline_request(
    data: &Path,
    router: Router,
    path: &str,
    body: Vec<u8>,
) -> Result<Vec<u8>, ServeError> {
    directory(data)?;
    if Path::new(".").canonicalize()? != data.canonicalize()? {
        return Err(ServeError::Local);
    }
    let private = tempfile::tempdir_in(".")?;
    fs::set_permissions(private.path(), fs::Permissions::from_mode(0o700))?;
    let socket = private.path().join("admin.sock");
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    let server = async {
        let (stream, _) = listener.accept().await?;
        peer(&stream)?;
        serve(stream, router.layer(Extension(Peer::Owner))).await;
        Ok::<(), ServeError>(())
    };
    let (response, ()) = tokio::try_join!(
        local_request(data, &socket, Method::POST, path, body),
        server
    )?;
    // The command may have changed a credential; with the service stopped, nothing else holds the camera vault.
    let mut control = sw_control::Control::open(data)?;
    let secrets = sw_control::secrets::FileSecrets::open(data)?;
    if crate::http::setup::follow_credentials(
        &mut control,
        &secrets,
        &data.join("camera-vault"),
        &mut None,
    )
    .is_err()
    {
        eprintln!("copies of a changed camera password could not all be brought in line");
    }
    Ok(response)
}

#[cfg(test)]
mod local_ticket_tests {
    use super::*;

    #[tokio::test]
    async fn an_accepted_connection_sends_small_answers_at_once() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (stream, _) = accept(&listener).await.unwrap();
        assert!(stream.nodelay().unwrap());
    }

    #[tokio::test]
    async fn owner_uid_can_mint_a_local_ticket_and_another_uid_is_rejected() {
        let other_uid = rustix::process::geteuid().as_raw() ^ 1;
        for uid in [None, Some(other_uid)] {
            let dir = tempfile::tempdir().unwrap();
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
            let socket = dir.path().join("control.sock");
            let mut server =
                Server::bind(dir.path(), &socket, "127.0.0.1:0".parse().unwrap(), None)
                    .await
                    .unwrap();
            server.test_peer_uid = uid;
            let job = tokio::spawn(Arc::new(server).run(Router::new()));
            let request = |path| local_request(dir.path(), &socket, Method::POST, path, vec![]);
            if uid.is_none() {
                request("/local/bootstrap").await.unwrap();
                let bytes = request("/local/sign-in-link").await.unwrap();
                let link: sw_api::LocalSignInLink = serde_json::from_slice(&bytes).unwrap();
                assert!(link.setup_owner);
                assert_eq!(link.ticket.expose().len(), 43);
            } else {
                assert!(matches!(
                    request("/local/sign-in-link").await,
                    Err(ServeError::Local)
                ));
            }
            job.abort();
            let _ = job.await;
        }
    }
}
