//! Watching from away in the apps: a device's own tunnel keys, and the settings page's switch, reset and test.
use super::*;
use crate::tunnel::read_key;
use sw_control::tunnel_keys::DeviceKeys;

/// PUT: the calling app's keys.
pub(super) const KEYS: &str = "/v0/connection/peer";
/// GET and PUT for the switch; the actions are below it.
pub(super) const ACCESS: &str = "/v0/remote-access/peer";
const RESET: &str = "/v0/remote-access/peer/reset";
pub(super) const TEST: &str = "/v0/remote-access/peer/test";

/// How long an app that sent its keys waits for their passes. It gets the rest of the answer in any case.
const PASS_WAIT: Duration = Duration::from_secs(8);

pub(super) fn routes() -> Router<Arc<Shared>> {
    Router::new()
        .route(KEYS, put(handle))
        .route(ACCESS, get(handle).put(handle))
        .route(RESET, post(handle))
        .route(TEST, post(handle))
}

/// The calling app sends its public keys. They count from the moment this answers.
pub(super) async fn keys(s: Arc<Shared>, proof: Proof, input: Input) -> Result<Response> {
    if proof.cookie() {
        return Err(Error::Rule("forbidden"));
    }
    let auth = proof.clone();
    s.read(move |c| auth.read_only(c, |a| route_allowed(a, KEYS, &Method::PUT)))
        .await?;
    if !s.tunnel.enabled() {
        return Err(crate::tunnel::off());
    }
    let sw_api::PutPeerKeys { app, notifications } = input.json()?;
    let read = |text: String, field: &str| {
        read_key(&text)
            .filter(|key| !s.tunnel.is_own_key(key))
            .ok_or_else(|| Error::Invalid {
                reason: "tunnel_key",
                message: "That is not a public tunnel key.".into(),
                field: Some(field.to_owned()),
            })
    };
    let app = read(app, "app")?;
    let notifications = notifications
        .map(|key| read(key, "notifications"))
        .transpose()?;
    // In a task of its own: an app that goes away after the commit still gets its passes made.
    tokio::spawn(async move {
        s.database(move |c| proof.authorize(c, |a| a.set_tunnel_keys(app, notifications)))
            .await?;
        s.recorder.changed();
        let keys = DeviceKeys {
            app: Some(app),
            notifications,
        };
        s.tunnel.wait_for_passes(keys, PASS_WAIT).await;
        let peer = s.tunnel.connection(keys).ok_or_else(crate::tunnel::off)?;
        Ok(Json(peer).into_response())
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

/// The settings page's switch and the reset. Administrators only (`route_allowed`).
pub(super) fn access(s: &Shared, i: &Input, a: &mut Authorized<'_>) -> Result<Response> {
    match (i.method.as_str(), i.uri.path()) {
        ("PUT", ACCESS) => {
            a.full_sign_in()?;
            let sw_api::PutPeerAccess { enabled } = i.json()?;
            s.tunnel.configure(enabled, precondition(&i.headers)?)?;
        }
        ("POST", RESET) => {
            a.clear_tunnel_keys()?;
            s.tunnel.reset(precondition(&i.headers)?)?;
        }
        _ => return Err(Error::Rule("not_found")),
    }
    let status = s.tunnel.status(a.tunnel_devices()?)?;
    let version = u64::from(status.version).to_string();
    Ok(([("x-resource-version", version)], Json(status)).into_response())
}

/// GET for the settings page, which first finds out whether there is a relay to offer.
pub(super) async fn read(s: Arc<Shared>, proof: Proof) -> Result<Response> {
    let devices = move |c: &mut sw_control::Control| {
        proof.read_only(c, |a| {
            a.admin()?;
            a.tunnel_devices()
        })
    };
    let devices = s.read(devices).await?;
    s.tunnel.look_for_offer(&s.remote).await;
    Ok(Json(s.tunnel.status(devices)?).into_response())
}

/// Through the relay and back.
pub(super) async fn test(s: Arc<Shared>, proof: Proof) -> Result<Response> {
    s.read(move |c| proof.read_only(c, |a| a.admin())).await?;
    let result = s.tunnel.test(&s).await?;
    Ok(Json(sw_api::PeerTest { result }).into_response())
}
