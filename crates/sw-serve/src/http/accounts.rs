//! Password sign-in and account email requests. Secret actions never reserve an idempotency receipt.
use super::*;
use std::net::IpAddr;
use sw_control::accounts::{LinkPurpose, PasswordLink, Place, SignIn, SignedIn};
use sw_notify::AccountEmail;

const SIGN_IN: &str = "/v0/sign-in";
const LOCAL_TICKET: &str = "/v0/sign-in/local-ticket";
const BROWSER_TICKET: &str = "/v0/sign-in/browser-ticket";
pub(super) const MINT_LOCAL_TICKET: &str = "/local/sign-in-link";
const VERIFY: &str = "/v0/sign-in/verify";
const FORGOT: &str = "/v0/password/forgot";
const COMPLETE: &str = "/v0/password/complete";
const SENDER: &str = "/v0/server-settings/account-email";

pub(super) fn routes() -> Router<Arc<Shared>> {
    Router::new()
        .route(SIGN_IN, post(handle))
        .route(VERIFY, post(handle))
        .route(LOCAL_TICKET, post(handle))
        .route(BROWSER_TICKET, post(handle))
        .route(FORGOT, post(handle))
        .route(COMPLETE, post(handle))
        .route(SENDER, put(handle))
        .route("/v0/users/{id}/password", put(handle))
        .route("/v0/users/{id}/password/setup", post(handle))
}

pub(super) fn public(path: &str) -> bool {
    matches!(path, SIGN_IN | VERIFY | LOCAL_TICKET | FORGOT | COMPLETE)
}

pub(super) async fn mint_local_ticket(
    s: Arc<Shared>,
    peer: Peer,
    input: Input,
) -> Result<Response> {
    if !matches!(peer, Peer::Owner) {
        return Err(Error::Rule("forbidden"));
    }
    if !input.body.is_empty() {
        return Err(Error::Rule("malformed"));
    }
    let (ticket, user_id, setup_owner) = s.database(Control::mint_local_ticket).await?;
    Ok(respond(
        StatusCode::CREATED,
        sw_api::LocalSignInLink {
            origin: s.origin.clone(),
            ticket,
            user_id,
            setup_owner,
        },
    ))
}

fn sign_in_email_error(error: Error) -> Error {
    match error {
        Error::Rule("account_email_unavailable") => Error::Rule("sign_in_email_not_configured"),
        error => error,
    }
}

fn user_action(path: &str) -> Option<(&str, &str)> {
    let (id, action) = path.strip_prefix("/v0/users/")?.split_once('/')?;
    matches!(action, "password" | "password/setup").then_some((id, action))
}

pub(super) fn handles(path: &str) -> bool {
    public(path) || matches!(path, SENDER | BROWSER_TICKET) || user_action(path).is_some()
}

fn require_origin(has_origin: bool) -> Result<()> {
    if has_origin {
        Ok(())
    } else {
        Err(Error::Rule("forbidden"))
    }
}

/// Whether the address is this computer's own or one of Tailscale's.
fn own_network(ip: IpAddr) -> bool {
    let tailscale = match ip {
        IpAddr::V4(ip) => ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64,
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    };
    tailscale || ip.is_loopback()
}

/// Whether the caller is on the home's own network. One that came through the tunnel never is, wherever it stands. Nor is
/// one with the router's own address: some routers give it to every caller they let in from outside.
fn from_home(s: &Shared, peer: &Peer) -> bool {
    let Some(ip) = peer.ip().map(|ip| ip.to_canonical()) else {
        return false;
    };
    !own_network(ip)
        && (s.lan_peer.read().unwrap_or_else(|e| e.into_inner()))(ip)
        && !(s.router_peer.read().unwrap_or_else(|e| e.into_inner()))(ip)
}

/// Whether a password alone is enough: from home, at the configured address, or at the server's name while that leads
/// nowhere but to the home. With outside access on, the name always asks for the emailed code.
fn at_home(s: &Shared, peer: &Peer) -> bool {
    let address = match peer {
        Peer::Tls(_) => true,
        Peer::Named { .. } => s.remote.only_at_home(),
        _ => false,
    };
    address && from_home(s, peer)
}

/// The place whose count of an account's failures this caller's belong to. Only the connection decides, never anything
/// the request says, and whoever isn't known to be at home or in the owner's network is a stranger: also somebody at home
/// who uses the server's name while outside access is on, since some routers give callers from outside a home address.
fn place(s: &Shared, peer: &Peer) -> Place {
    if at_home(s, peer) {
        return Place::Home;
    }
    match peer {
        Peer::Tls(ip) | Peer::Named { ip, .. } if own_network(ip.to_canonical()) => {
            Place::OwnNetwork
        }
        _ => Place::Elsewhere,
    }
}

fn link_email(origin: &str, link: &PasswordLink, purpose: LinkPurpose) -> AccountEmail {
    let address = |page| format!("{origin}/password/{page}#{}", link.token.expose());
    match purpose {
        LinkPurpose::Setup => AccountEmail::SetUpPassword {
            link: address("setup"),
        },
        LinkPurpose::Reset => AccountEmail::ResetPassword {
            link: address("reset"),
        },
    }
}

/// The address of a page in Settings for an email's button, on the server's own name or the one it was given; `None`
/// when it has only a number, which a browser warns about and which works only at home.
pub(crate) fn settings_page(origin: &str, segments: &[&str]) -> Option<String> {
    let mut address = url::Url::parse(origin).ok()?;
    match address.host() {
        Some(url::Host::Domain(name)) if name != "localhost" => {}
        _ => return None,
    }
    address
        .path_segments_mut()
        .ok()?
        .clear()
        .push("settings")
        .extend(segments);
    Some(address.into())
}

/// The email that says a device signed in. It never names the address it came from.
async fn signed_in_email(
    s: &Shared,
    user: Id,
    device: String,
    at_us: i64,
    home: bool,
) -> AccountEmail {
    let person = user.clone();
    let admin = s
        .read(move |c| {
            c.read(sw_control::Credential::Owner, "email", |a| {
                Ok(matches!(a.user(&person)?.value.role, sw_api::Role::Admin))
            })
        })
        .await
        .unwrap_or_default();
    let segments: &[&str] = if admin {
        &["people", user.as_str()]
    } else {
        &["account"]
    };
    AccountEmail::SignedIn {
        device,
        at_us,
        home,
        admin,
        page: settings_page(&s.remote.password_origin(&s.origin), segments),
    }
}

fn signed_in(
    s: &Arc<Shared>,
    mail: Option<crate::AccountMail>,
    SignedIn { issued, notice }: SignedIn,
    home: bool,
) -> Result<Response> {
    let item = &issued.response.item.value;
    // The cookie lasts as long as the session: 30 days, or less for one opened from an app.
    let lasts = item.expires_us.map_or(0, |expires| {
        (i64::from(expires) - i64::from(item.created_us)) / 1_000_000
    });
    if let (Some(mail), Some(to)) = (mail, notice) {
        let (s, user, name) = (s.clone(), item.user_id.clone(), item.name.clone());
        let at_us = i64::from(item.created_us);
        tokio::spawn(async move {
            let email = signed_in_email(&s, user, name, at_us, home).await;
            mail(to, email).await
        });
    }
    let mut r = respond(StatusCode::CREATED, issued.response);
    if let Some(secret) = issued.cookie {
        cookie(&mut r, secret.expose(), lasts.try_into().unwrap_or(0))?;
    }
    Ok(r)
}

/// Run a write that may end sessions, and wake the open sockets, in a task of its own: a client that goes away after
/// the commit can't leave an ended session's sockets open.
async fn ending_sessions<T: Send + 'static>(
    s: &Arc<Shared>,
    op: impl FnOnce(&mut Control) -> Result<T> + Send + 'static,
) -> Result<T> {
    let s = s.clone();
    tokio::spawn(async move {
        let done = s.database(op).await?;
        s.recorder.changed();
        Ok(done)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

pub(super) async fn process(
    s: Arc<Shared>,
    peer: Peer,
    proof: Proof,
    input: Input,
) -> Result<Response> {
    // A browser on the server's spywake.me name arrives as a named peer with its own origin.
    let source = match peer.ip() {
        Some(ip) => ip.to_canonical().to_string(),
        None if matches!(peer, Peer::Owner) => return Err(Error::Rule("forbidden")),
        None => peer.source(),
    };
    let origin = peer.origin(&s.origin);
    let has_origin = field(&input.headers, "origin")? == Some(origin);
    let path = input.uri.path();
    if matches!(path, VERIFY | FORGOT | COMPLETE) {
        let source = source.clone();
        let reset = path == FORGOT;
        s.read(move |c| c.check_account_source(&source, reset))
            .await?;
    }
    let mail = s
        .account_mail
        .read()
        .map_err(|_| Error::Unavailable)?
        .clone();
    match path {
        BROWSER_TICKET => {
            if !input.body.is_empty() {
                return Err(Error::Rule("malformed"));
            }
            // The ticket works only at this origin, so an app that came by another address gets none.
            if !crate::transport::names(origin, &input.headers, &input.uri) {
                return Err(Error::Rule("forbidden"));
            }
            let origin = origin.to_owned();
            let (ticket, expires) = s
                .database(move |c| {
                    let (credential, source) = proof.credential()?;
                    c.mint_browser_ticket(credential, &source, &origin)
                })
                .await?;
            Ok(respond(
                StatusCode::CREATED,
                sw_api::BrowserTicket {
                    ticket,
                    expires_us: expires.try_into()?,
                },
            ))
        }
        LOCAL_TICKET => {
            require_origin(has_origin)?;
            let sw_api::RedeemLocalTicket { ticket, name } = input.json()?;
            let cookie = proof
                .token
                .and_then(|(value, cookie)| cookie.then_some(value));
            let origin = origin.to_owned();
            match s
                .database(move |c| {
                    c.redeem_local_ticket(ticket, name, &source, cookie.as_deref(), &origin)
                })
                .await?
            {
                Some(device) => signed_in(&s, mail, device, at_home(&s, &peer)),
                None => Ok(StatusCode::NO_CONTENT.into_response()),
            }
        }
        SIGN_IN => {
            let sw_api::PasswordSignIn {
                email,
                password,
                name,
                delivery,
            } = input.json()?;
            if matches!(delivery, Delivery::Cookie) {
                require_origin(has_origin)?;
            }
            let place = place(&s, &peer);
            let can_mail = mail.is_some();
            let device = name.clone();
            let permit = s
                .password_workers
                .clone()
                .try_acquire_owned()
                .map_err(|_| Error::Throttled(1))?;
            let check = s
                .read(move |c| c.start_password_sign_in(&email, &source, place))
                .await?;
            let checked = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                check.verify(&password)
            })
            .await
            .map_err(|_| Error::Unavailable)??;
            let sign_in = s
                .database(move |c| c.password_sign_in(checked, name, delivery, can_mail))
                .await
                .map_err(sign_in_email_error)?;
            match sign_in {
                SignIn::Home(device) => signed_in(&s, mail, device, true),
                SignIn::Away {
                    to,
                    challenge,
                    code,
                } => {
                    let sender = mail.ok_or(Error::Rule("sign_in_email_not_configured"))?;
                    let email = AccountEmail::SignInCode {
                        code: code.expose().to_owned(),
                        device,
                    };
                    sender(to, email).await.map_err(sign_in_email_error)?;
                    Ok(respond(
                        StatusCode::ACCEPTED,
                        sw_api::SignInChallenge { challenge },
                    ))
                }
            }
        }
        VERIFY => {
            let code = input.json()?;
            let place = place(&s, &peer);
            let device = s
                .database(move |c| c.verify_sign_in(code, &source, place, has_origin))
                .await?;
            signed_in(&s, mail, device, false)
        }
        FORGOT => {
            let request: sw_api::ForgotPassword = input.json()?;
            let link = s
                .database(move |c| c.reset_password(&request.email, &source))
                .await?;
            // Delivery never delays or changes the answer for a known address.
            if let (Some(sender), Some(link)) = (mail, link) {
                let email = link_email(&s.remote.shown_origin(origin), &link, LinkPurpose::Reset);
                tokio::spawn(sender(link.to, email));
            }
            Ok(StatusCode::ACCEPTED.into_response())
        }
        COMPLETE => {
            require_origin(has_origin)?;
            let request = input.json()?;
            let device =
                ending_sessions(&s, move |c| c.complete_password(request, &source)).await?;
            signed_in(&s, mail, device, from_home(&s, &peer))
        }
        SENDER => {
            let choice: sw_api::AccountEmailSender = input.json()?;
            s.database(move |c| {
                proof.authorize(c, |a| a.set_account_email_sender(choice.channel_id))
            })
            .await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        path => {
            let (id, action) = user_action(path).ok_or(Error::Rule("not_found"))?;
            let id = Id::try_from(id.to_owned()).map_err(|_| Error::Rule("malformed"))?;
            if action == "password" {
                let password: sw_api::SetPassword = input.json()?;
                ending_sessions(&s, move |c| {
                    proof.authorize(c, |a| a.set_password(&id, &password.password))
                })
                .await?;
            } else {
                if !input.body.is_empty() {
                    return Err(Error::Rule("malformed"));
                }
                const UNAVAILABLE: Error = Error::Rule("account_email_unavailable");
                let can_mail = mail.is_some();
                let link = s
                    .database(move |c| {
                        proof.authorize(c, |a| {
                            a.full_sign_in()?;
                            if !can_mail {
                                return Err(UNAVAILABLE);
                            }
                            a.setup_password(&id)
                        })
                    })
                    .await?;
                let sender = mail.ok_or(UNAVAILABLE)?;
                let origin = s.remote.password_origin(&s.origin);
                let email = link_email(&origin, &link, LinkPurpose::Setup);
                sender(link.to, email).await?;
            }
            Ok(StatusCode::NO_CONTENT.into_response())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_emails_button_needs_an_address_with_a_name() {
        let page = |origin| settings_page(origin, &["people", "7"]);
        assert_eq!(
            page("https://cameras.example:8443").as_deref(),
            Some("https://cameras.example:8443/settings/people/7")
        );
        for number in [
            "https://192.0.2.7:8443",
            "https://[2001:db8::7]",
            "https://localhost:8443",
        ] {
            assert_eq!(page(number), None, "{number}");
        }
    }
}
