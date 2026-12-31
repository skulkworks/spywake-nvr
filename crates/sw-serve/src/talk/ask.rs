//! Whether a camera has a speaker, and the way to it.
//!
//! **Never on a connection that records:** a camera without a speaker may answer the question with 404. And never with a
//! login of our own accord while the camera isn't live, since only then is it known that it still takes that login.
use super::voice::{Way, choose};
use crate::Shared;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use sw_api::{Id, SpeakerHealth};
use sw_camera::{
    Error as Camera, Login,
    talk::{BackChannel, Unanswered, outputs},
};
use sw_control::{Credential, Error, Result, SpeakerTarget};
use tokio::time::{Instant, timeout};
use url::Url;

/// A camera that couldn't be reached is asked again after this long.
const AGAIN: Duration = Duration::from_secs(300);
/// How often to look while a camera waits to be asked, and otherwise.
const LOOK: Duration = Duration::from_secs(5);
const LOOK_SELDOM: Duration = Duration::from_secs(600);
/// The longest a question waits behind the recorder's own logins.
const TURN: Duration = Duration::from_secs(10);

/// Sends a login through the camera's gate, so that it counts as the recorder's own do, or none where it has none. `ask`
/// also says whether the camera took the login: one that never asked for it has said nothing about it.
async fn with_login<T, F: Future<Output = std::result::Result<(T, bool), Unanswered>>>(
    shared: &Arc<Shared>,
    target: &SpeakerTarget,
    basic: bool,
    ask: impl FnOnce(Option<Login>) -> F,
) -> sw_camera::Result<T> {
    if target.missing_login {
        return Err(Camera::Offline);
    }
    let Some(reference) = &target.credential else {
        return ask(None).await.map(|(t, _)| t).map_err(|e| e.error);
    };
    let (secrets, reference) = (shared.secrets.clone(), reference.clone());
    let (username, password) = tokio::task::spawn_blocking(move || secrets.get(&reference))
        .await
        .map_err(|_| Camera::Offline)?
        .map_err(|_| Camera::Offline)?;
    let gate = shared
        .recorder
        .configured_gate(&target.archive_name, &target.login)
        .await
        .ok_or(Camera::Offline)?;
    let turn = timeout(TURN, gate.attempt())
        .await
        .map_err(|_| Camera::Offline)?
        .map_err(|_| Camera::Offline)?;
    let login = Login::new(username, password);
    let login = if basic { login.allow_basic() } else { login };
    let answer = ask(Some(login)).await;
    match &answer {
        Ok((_, false))
        | Err(Unanswered {
            login_sent: false, ..
        }) => turn.not_refused(),
        Err(no) => crate::http::setup::settle(turn, &sw_camera::Result::<()>::Err(no.error)),
        Ok(_) => turn.accepted(),
    }
    answer.map(|(t, _)| t).map_err(|no| no.error)
}

/// Whether Basic is allowed over RTSP: the recorder logs in to the same address so. Over HTTP nothing here does.
const RTSP_BASIC: bool = true;

/// Opens a camera's speaker, or says why not in the talk socket's words.
pub(super) async fn open(
    shared: &Arc<Shared>,
    target: &SpeakerTarget,
) -> std::result::Result<Way, &'static str> {
    let url = Url::parse(&target.url).map_err(|_| "camera")?;
    // All of it in one turn: a camera may ask for the login only when its speaker is opened.
    let opened = with_login(shared, target, RTSP_BASIC, |login| async move {
        let way = BackChannel::ask(&url, login).await?;
        let Some((format, codec)) = choose(&way.formats).map(|(f, c)| (f.clone(), c)) else {
            let accepted = way.login_accepted();
            way.close().await;
            return Ok((None, accepted));
        };
        let speaker = way.open(&format).await?;
        let accepted = speaker.login_accepted();
        Ok((Some((speaker, codec)), accepted))
    });
    let opened = opened.await.map_err(|_| "camera")?;
    let (speaker, codec) = opened.ok_or("no_speaker")?;
    let encoder = sw_talk::Encoder::new(codec).map_err(|_| "unavailable")?;
    Ok(Way::new(speaker, encoder))
}

/// The names people know the formats by.
fn names(formats: &[sw_camera::talk::Format]) -> Vec<String> {
    let mut names: Vec<String> = vec![];
    for format in formats {
        let name = match format.encoding.as_str() {
            "MPEG4-GENERIC" | "MP4A-LATM" => "AAC",
            "PCMA" | "PCMU" => "G.711",
            g726 if g726.contains("G726") => "G.726",
            // The camera's own word, which must not be a long story.
            other => other.get(..other.len().min(24)).unwrap_or("?"),
        };
        if !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    }
    names
}

/// What the answers mean. `outputs` is what a Dahua-made camera says of its sound outputs itself, where it was asked.
fn told(formats: &[sw_camera::talk::Format], outputs: Option<u32>) -> SpeakerHealth {
    let (state, reason) = match (formats, outputs) {
        // It offers a way to talk, and has nothing to say it with.
        (_, Some(0)) | ([], None) => ("no", None),
        ([], Some(_)) => ("unsupported", Some("no_track")),
        _ if choose(formats).is_none() => ("unsupported", Some("format")),
        _ => ("yes", None),
    };
    SpeakerHealth {
        state: state.into(),
        offered: names(formats),
        reason: reason.map(Into::into),
        turned_off: None,
    }
}

/// Asks a camera. None when it couldn't be reached. Nothing sounds.
async fn question(shared: &Arc<Shared>, target: &SpeakerTarget) -> Option<SpeakerHealth> {
    let url = Url::parse(&target.url).ok()?;
    let asked = with_login(shared, target, RTSP_BASIC, |login| async move {
        let way = BackChannel::ask(&url, login).await?;
        let answer = (way.formats.clone(), way.login_accepted());
        way.close().await;
        Ok(answer)
    });
    let formats = match asked.await {
        Ok(formats) => formats,
        Err(Camera::Refused | Camera::NoCredential | Camera::BasicOnly) => {
            return Some(SpeakerHealth {
                state: "refused".into(),
                offered: vec![],
                reason: Some("login".into()),
                turned_off: None,
            });
        }
        Err(_) => return None,
    };
    let dahua = target.management.as_ref().filter(|(_, d)| d == "dahua");
    let outputs = match dahua.and_then(|(url, _)| Url::parse(url).ok()) {
        Some(url) => {
            // Its answer says nothing of the login: that was settled with the question before.
            let asked = with_login(shared, target, false, |login| async move {
                Ok((outputs(&url, login).await?, false))
            });
            asked.await.ok().flatten()
        }
        None => None,
    };
    Some(told(&formats, outputs))
}

/// Asks a camera and keeps its answer. None when it couldn't be reached.
async fn learn(shared: &Arc<Shared>, target: &SpeakerTarget) -> Result<Option<SpeakerHealth>> {
    let Some(speaker) = question(shared, target).await else {
        return Ok(None);
    };
    let (id, address, found) = (
        target.camera.clone(),
        target.address.clone(),
        speaker.clone(),
    );
    shared
        .database(move |c| {
            c.authorized(Credential::Owner, "server", |a| {
                a.speaker_found(&id, &address, &found)
            })
        })
        .await?;
    shared.recorder.journal_grew();
    Ok(Some(speaker))
}

/// `POST /v0/cameras/{id}/speaker/check`: asks now, and answers as the camera's health does.
pub(crate) async fn check(shared: &Arc<Shared>, camera: &Id) -> Result<SpeakerHealth> {
    let id = camera.clone();
    let target = shared
        .read(move |c| c.read(Credential::Owner, "server", |a| a.speaker_target(&id)))
        .await?;
    let answer = match target {
        Some(target) => learn(shared, &target).await?,
        None => None,
    };
    let id = camera.clone();
    let known = shared
        .read(move |c| c.read(Credential::Owner, "server", |a| a.speaker(&id)))
        .await?;
    Ok(match answer {
        Some(_) => known,
        // What was known stays in its health. This answer is about now.
        None => SpeakerHealth {
            state: "unknown".into(),
            offered: vec![],
            reason: None,
            ..known
        },
    })
}

/// Asks every camera once that is live and hasn't been asked at its address with its login, one at a time.
pub(crate) async fn all(shared: &Arc<Shared>) {
    // The tests count what a server asks of a camera, so there only the ones about this want it.
    if crate::TEST_HOOKS && std::env::var_os("SW_TEST_SPEAKERS").is_none() {
        return std::future::pending().await;
    }
    let mut access = shared.recorder.access();
    let mut tried: BTreeMap<String, Instant> = BTreeMap::new();
    loop {
        let targets = shared
            .read(|c| c.read(Credential::Owner, "server", |a| a.speaker_targets()))
            .await;
        let waiting: Vec<_> = targets
            .unwrap_or_default()
            .into_iter()
            .filter(|t| !t.known && !t.missing_login)
            .collect();
        tried.retain(|address, _| waiting.iter().any(|t| t.address == *address));
        for target in &waiting {
            let live = shared
                .recorder
                .monitors(&target.archive_name)
                .iter()
                .any(|lane| lane.status().state == sw_ingest::State::Live);
            let rest = tried
                .get(&target.address)
                .is_some_and(|at| at.elapsed() < AGAIN);
            if !live || rest {
                continue;
            }
            match learn(shared, target).await {
                Ok(Some(_)) => {}
                Ok(None) => {
                    tried.insert(target.address.clone(), Instant::now());
                }
                Err(e) => {
                    if !matches!(e, Error::Unavailable) {
                        eprintln!("what a camera said of its speaker could not be kept: {e}");
                    }
                    tried.insert(target.address.clone(), Instant::now());
                }
            }
        }
        let wait = if waiting.is_empty() {
            LOOK_SELDOM
        } else {
            LOOK
        };
        tokio::select! {
            changed = access.changed() => if changed.is_err() { return },
            () = tokio::time::sleep(wait) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_camera_says_is_put_into_one_word() {
        let format = |name: &str, rate| sw_camera::talk::Format::new(name, rate, 1, false, 96);
        let g711 = [format("PCMA", 8_000), format("PCMU", 8_000)];
        let g726 = [format("G726-32", 8_000)];
        let said = |formats: &[_], outputs| {
            let told = told(formats, outputs);
            (told.state, told.reason, told.offered.join(" "))
        };
        let is = |state: &str, reason: Option<&str>, offered: &str| {
            (
                state.to_owned(),
                reason.map(String::from),
                offered.to_owned(),
            )
        };
        assert_eq!(said(&g711, None), is("yes", None, "G.711"));
        assert_eq!(said(&g711, Some(1)), is("yes", None, "G.711"));
        assert_eq!(said(&g711, Some(0)), is("no", None, "G.711"));
        assert_eq!(
            said(&g726, None),
            is("unsupported", Some("format"), "G.726")
        );
        assert_eq!(said(&[], Some(1)), is("unsupported", Some("no_track"), ""));
        assert_eq!(said(&[], None), is("no", None, ""));
    }
}
