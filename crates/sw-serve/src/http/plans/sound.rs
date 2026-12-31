//! `GET` and `PUT /v0/cameras/{id}/sound-levels` (capability `cameras.sound_levels`): a camera's own microphone volume,
//! noise reduction and speaker volume, read from it when asked and changed one at a time with a read-back. Nothing is
//! stored here. No plan is needed: nothing about the video changes, so there is nothing to review, measure or restore.
use super::*;
use sw_api::SoundLevels;
use sw_camera::{Error as CameraError, sound::Level};

/// Longest a camera may take to accept a connection before it counts as away.
const KNOCK: Duration = Duration::from_secs(2);

fn unavailable(message: &str) -> Error {
    Error::Detail {
        code: "camera_unavailable",
        message: message.into(),
        field: None,
    }
}

fn silent() -> Error {
    unavailable("The camera isn’t answering.")
}

fn refused() -> Error {
    Error::Detail {
        code: "camera_refused",
        message: "The camera didn’t accept this.".into(),
        field: None,
    }
}

fn place(levels: &mut SoundLevels, level: Level) -> &mut Option<u8> {
    match level {
        Level::Microphone => &mut levels.microphone,
        Level::NoiseReduction => &mut levels.noise_reduction,
        Level::Speaker => &mut levels.speaker,
    }
}

/// The one setting a write names.
fn wanted(mut body: SoundLevels) -> Result<(Level, u8)> {
    let mut named = Level::ALL
        .into_iter()
        .filter_map(|level| Some((level, place(&mut body, level).take()?)));
    match (named.next(), named.next()) {
        (Some((level, value)), None) if value <= 100 => Ok((level, value)),
        _ => Err(Error::Rule("invalid_value")),
    }
}

/// How the server reaches the camera; admin only.
async fn subject(s: &Arc<Shared>, proof: &Proof, raw: &str) -> Result<Reach> {
    let id = super::super::path_id(s, proof, raw).await?;
    let proof = proof.clone();
    s.read(move |c| {
        proof.read_only(c, |a| {
            let now = a.plan_camera(&id, None, &Profile::Main)?;
            reach(&id, now, &Profile::Main)
        })
    })
    .await
}

/// How long the server stays signed in to a camera after it was last asked something here. Whoever listens tries one
/// setting after another, and signing in anew takes seconds: the camera vault keeps them apart on purpose.
const KEEP: Duration = Duration::from_secs(60);

/// Where a session leads. One made for another address, login or password is never used.
#[derive(Clone, PartialEq)]
struct To {
    management: Option<(SocketAddr, url::Url)>,
    endpoint: Option<url::Url>,
    credential: Option<uuid::Uuid>,
    login: String,
}

/// A camera the server is signed in to.
struct Session {
    to: To,
    camera: Arc<Camera>,
    channel: u32,
    /// The settings it has answered with.
    has: Mutex<SoundLevels>,
    used: Mutex<std::time::Instant>,
}

/// The sessions kept for a while, in memory only.
#[derive(Default)]
pub(crate) struct Kept(Mutex<HashMap<uuid::Uuid, Arc<Session>>>);

impl Kept {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<uuid::Uuid, Arc<Session>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn find(&self, camera: uuid::Uuid, to: &To) -> Option<Arc<Session>> {
        let mut map = self.map();
        let session = map.get(&camera)?.clone();
        if session.to == *to && session.idle() < KEEP {
            return Some(session);
        }
        map.remove(&camera);
        None
    }

    fn forget(&self, camera: uuid::Uuid, session: &Arc<Session>) {
        let mut map = self.map();
        if map.get(&camera).is_some_and(|s| Arc::ptr_eq(s, session)) {
            map.remove(&camera);
        }
    }
}

impl Session {
    fn idle(&self) -> Duration {
        let used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        used.elapsed()
    }

    /// Used now, with this answer.
    fn answered(&self, levels: &SoundLevels) {
        *self.used.lock().unwrap_or_else(|e| e.into_inner()) = std::time::Instant::now();
        let mut has = self.has.lock().unwrap_or_else(|e| e.into_inner());
        let mut levels = levels.clone();
        for level in Level::ALL {
            if let Some(value) = place(&mut levels, level).take() {
                *place(&mut has, level) = Some(value);
            }
        }
    }

    /// The settings to ask for, those it has answered with first: a camera that knows the login answers the first request
    /// of each use, which is what shows that it still does.
    fn first(&self, wanted: &[Level]) -> Option<Vec<Level>> {
        let mut has = self.has.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (mut order, rest): (Vec<_>, Vec<_>) = wanted
            .iter()
            .partition(|level| place(&mut has, **level).is_some());
        if order.is_empty() {
            return None;
        }
        order.extend(rest);
        Some(order)
    }
}

/// Sign out by letting go of the session, once nobody has used it for [`KEEP`].
fn keep(s: &Arc<Shared>, id: uuid::Uuid, session: Arc<Session>) {
    s.plans.sound.map().insert(id, session.clone());
    let (s, session) = (Arc::downgrade(s), Arc::downgrade(&session));
    tokio::spawn(async move {
        while let Some(left) = session.upgrade().map(|k| KEEP.saturating_sub(k.idle())) {
            if left.is_zero() {
                if let (Some(s), Some(session)) = (s.upgrade(), session.upgrade()) {
                    s.plans.sound.forget(id, &session);
                }
                return;
            }
            tokio::time::sleep(left).await;
        }
    });
}

/// What to do at the camera: read these settings, or change one.
#[derive(Clone)]
enum Work {
    Read(Vec<Level>),
    Set(Level, u8),
}

impl Work {
    async fn run(self, camera: &Camera, channel: u32) -> sw_camera::Result<SoundLevels> {
        let mut levels = SoundLevels::default();
        match self {
            Self::Read(wanted) => {
                for level in wanted {
                    *place(&mut levels, level) = camera.sound_level(channel, level).await?;
                }
            }
            Self::Set(level, value) => {
                let now = camera.set_sound_level(channel, level, value).await?;
                *place(&mut levels, level) = Some(now);
            }
        }
        Ok(levels)
    }
}

/// Whether an error is the camera's answer about the setting, or its silence: it has accepted the login just now.
fn about_the_setting(camera: &Camera, e: CameraError) -> bool {
    camera.login_proven()
        && matches!(
            e,
            CameraError::Unsupported | CameraError::Protocol | CameraError::Offline
        )
}

fn said(e: CameraError) -> Error {
    match e {
        CameraError::Offline => silent(),
        _ => refused(),
    }
}

fn no_login() -> Error {
    unavailable("The server can’t sign in to the camera. Check its login in Connection.")
}

/// `work` in a session kept from before; `None` when there is none to use, and it takes signing in. Every use is one
/// login for the camera's gate, as any other: nothing is sent while the gate has a refusal, and one met here counts, is
/// recorded with the vault, and ends the session.
async fn once_more(
    s: &Arc<Shared>,
    r: &Reach,
    to: &To,
    work: &Work,
) -> Option<Result<SoundLevels>> {
    let session = s.plans.sound.find(r.uuid, to)?;
    let work = match work {
        Work::Read(wanted) => Work::Read(session.first(wanted)?),
        Work::Set(level, _) => {
            session.first(&[*level])?;
            work.clone()
        }
    };
    let gate = s
        .recorder
        .configured_gate(&r.archive_name, &r.login)
        .await?;
    let attempt = match tokio::time::timeout(RESERVATION_WAIT, gate.attempt()).await {
        Ok(Ok(attempt)) => attempt,
        _ => {
            s.plans.sound.forget(r.uuid, &session);
            return Some(Err(no_login()));
        }
    };
    // It has to accept the login again, or what it says next would be taken for its word on the setting.
    session.camera.doubt_login();
    let result = tokio::time::timeout(CAMERA_WORK, work.run(&session.camera, session.channel))
        .await
        .unwrap_or(Err(CameraError::LoginUnknown));
    let answer = match result {
        Ok(levels) => {
            attempt.accepted();
            session.answered(&levels);
            return Some(Ok(levels));
        }
        Err(e) if about_the_setting(&session.camera, e) => {
            attempt.accepted();
            if e != CameraError::Offline {
                return Some(Err(said(e)));
            }
            Some(Err(silent()))
        }
        Err(CameraError::Offline) => {
            // The connection broke before the login was sent: sign in anew, if the camera is there.
            attempt.not_refused();
            None
        }
        Err(e) => {
            super::super::setup::settle(attempt, &Err::<(), _>(e));
            if matches!(e, CameraError::Refused | CameraError::Locked) {
                record_refusal(s, r, e).await;
            }
            Some(Err(no_login()))
        }
    };
    s.plans.sound.forget(r.uuid, &session);
    answer
}

/// The vault learns of a refusal it didn't send the login for. Nothing is sent.
async fn record_refusal(s: &Arc<Shared>, r: &Reach, e: CameraError) {
    let (key, credential) = (r.vault_key.clone(), r.credential);
    let recorded = with_vault(s, async move |_, vault, scan| {
        let refused = move |_| async move { Err(e) };
        let _ = vault.authenticate(&key, scan, credential, refused).await;
    });
    if recorded.await.is_err() {
        eprintln!("a camera's refusal of a login could not be recorded with the vault");
    }
}

/// `work` at the camera, in the session kept from before or a new one. A camera that accepts no connection is found out
/// first, with nothing held that other cameras wait for and no login spent on it. What the camera then says to `work` is
/// about the setting: the login has been accepted by then, and is settled as accepted. `Ok(None)` for a camera that can't
/// have these settings.
///
/// It runs in a task of its own: a client that goes away while the camera is asked would otherwise leave the login's
/// outcome unknown, which the gate counts as a refusal. The request only waits for the task's answer.
async fn at_camera(s: &Arc<Shared>, r: Reach, work: Work) -> Result<Option<SoundLevels>> {
    let s = s.clone();
    tokio::spawn(async move { at_camera_task(&s, r, work).await })
        .await
        .map_err(|_| Error::Unavailable)?
}

async fn at_camera_task(s: &Arc<Shared>, r: Reach, work: Work) -> Result<Option<SoundLevels>> {
    let (Some((address, _)), Some(endpoint), Some(_)) =
        (r.management.clone(), r.endpoint.clone(), r.credential)
    else {
        return Ok(None);
    };
    let to = To {
        management: r.management.clone(),
        endpoint: r.endpoint.clone(),
        credential: r.credential,
        login: r.login.clone(),
    };
    if let Some(answer) = once_more(s, &r, &to, &work).await {
        return answer.map(Some);
    }
    let knock = tokio::time::timeout(KNOCK, tokio::net::TcpStream::connect(address));
    if !matches!(knock.await, Ok(Ok(_))) {
        return Err(silent());
    }
    let id = r.uuid;
    let answer = with_vault(s, async move |s, vault, scan| {
        connected(s, vault, scan, &r, false, move |camera, _| {
            let (work, endpoint) = (work.clone(), endpoint.clone());
            async move {
                let channel = camera.sound_channel(&endpoint).await?;
                match work.run(&camera, channel).await {
                    Err(e) if about_the_setting(&camera, e) => Ok(Err(e)),
                    other => other.map(|levels| Ok((levels, camera, channel))),
                }
            }
        })
        .await
    })
    .await?;
    match answer {
        Ok(Ok((levels, camera, channel))) => {
            if camera.login_proven() {
                let session = Session {
                    to,
                    camera,
                    channel,
                    has: Mutex::new(levels.clone()),
                    used: Mutex::new(std::time::Instant::now()),
                };
                keep(s, id, Arc::new(session));
            }
            Ok(Some(levels))
        }
        Ok(Err(e)) => Err(said(e)),
        Err("unsupported_camera" | "stream_not_found") => Ok(None),
        Err("camera_unavailable" | "camera_error") => Err(silent()),
        Err(_) => Err(no_login()),
    }
}

/// GET: what the camera answered with, and nothing for a setting it doesn't have.
pub(in crate::http) async fn levels(s: Arc<Shared>, proof: Proof, raw: &str) -> Result<Response> {
    let r = subject(&s, &proof, raw).await?;
    let read = at_camera(&s, r, Work::Read(Level::ALL.into())).await?;
    Ok(Json(read.unwrap_or_default()).into_response())
}

/// PUT: change one setting, and answer with it as the camera has it then.
pub(in crate::http) async fn set_level(
    s: Arc<Shared>,
    proof: Proof,
    input: Input,
    raw: &str,
) -> Result<Response> {
    let r = subject(&s, &proof, raw).await?;
    let (level, value) = wanted(input.json()?)?;
    let now = at_camera(&s, r, Work::Set(level, value)).await?;
    Ok(Json(now.ok_or_else(refused)?).into_response())
}
