//! Keeps the chosen spywake.me name going: asks the names service which one the subscription has, gets its certificate, and
//! writes to the administrators when it is about to end. What it knows is in `remote::own`.
//!
//! It runs beside everything else. Nothing waits for it, and whatever goes wrong here leaves the automatic name as it is.

use crate::{
    Shared,
    remote::{Ending, Issuing, Retry},
};
use std::{sync::Arc, time::Duration};
use sw_notify::AccountEmail;
use tokio::time::Instant;

/// How often the clock is looked at: a name stops on a date, also on a computer that slept.
const LOOK: Duration = Duration::from_secs(60);
/// Between two questions while a name is on its way, at first and after `QUICK` of them.
const SOON: Duration = Duration::from_secs(5);
const QUICK: u32 = 24;
/// After a change, for what comes of it.
const AT_ONCE: Duration = Duration::from_secs(1);
/// Otherwise the answer to the daily question about the key is what makes it ask, and this only makes sure.
const REGULAR: Duration = Duration::from_secs(12 * 3600);

pub(crate) async fn run(shared: Arc<Shared>) {
    let (remote, plus) = (&shared.remote, &shared.plus);
    let mut key = plus.changed();
    let mut settings = remote.settings_changed();
    let mut own = remote.own_changed();
    // For the certificate, which a change interrupts. Looked at by nothing else.
    let mut interrupt = remote.own_changed();
    let (mut asking, mut mailing) = (Retry::default(), Retry::default());
    let mut issuing = Issuing::default();
    let mut next = Instant::now();
    let mut quick = 0;
    loop {
        if next <= Instant::now() && asking.due(Instant::now()) {
            match remote.ask_own(plus.has_key()).await {
                Ok(on_its_way) => {
                    asking = Retry::default();
                    let wait = match on_its_way {
                        true if quick < QUICK => SOON,
                        true => LOOK,
                        false => REGULAR,
                    };
                    quick = if on_its_way { quick + 1 } else { 0 };
                    next = Instant::now() + wait;
                }
                // Said on the page; a name in use goes on.
                Err(fault) => {
                    asking.failed_by(&fault, Instant::now());
                    next = asking.next().unwrap_or(next);
                }
            }
        }
        if (remote.own_certificate(&mut issuing, &mut interrupt)).await {
            next = next.min(Instant::now() + AT_ONCE);
        }
        if mailing.due(Instant::now())
            && let Some(ending) = remote.own_ending()
        {
            if tell(&shared, &ending).await {
                remote.own_told(&ending);
                mailing = Retry::default();
            } else {
                mailing.failed(Instant::now());
            }
        }
        let wake = next
            .max(Instant::now() + Duration::from_millis(100))
            .min(Instant::now() + LOOK);
        tokio::select! {
            _ = key.changed() => { next = Instant::now(); asking = Retry::default(); }
            _ = settings.changed() => { next = Instant::now(); asking = Retry::default(); }
            // The next question soon tells how far the service is with it. A name from another computer may be known only
            // now that this one has its number.
            _ = own.changed() => { quick = 0; next = next.min(Instant::now() + AT_ONCE); }
            () = tokio::time::sleep_until(wake) => {}
        }
    }
}

/// Writes to every administrator with an email address, as about a new sign-in. False when nobody could be written to, for
/// a later try: email may be set up in the meantime.
async fn tell(shared: &Shared, ending: &Ending) -> bool {
    let mail = shared
        .account_mail
        .read()
        .ok()
        .and_then(|mail| mail.clone());
    let Some(mail) = mail else { return false };
    let Ok(people) = shared.read(|c| c.account_admins()).await else {
        return false;
    };
    let origin = shared.remote.password_origin(&shared.origin);
    let us = |seconds: Option<i64>| seconds.and_then(|at| at.checked_mul(1_000_000));
    let mut told = false;
    for to in people {
        let email = AccountEmail::NameEnds {
            name: crate::remote::domain(&ending.name),
            stops_us: us(ending.stops),
            kept_until_us: us(ending.kept_until),
            page: crate::http::settings_page(&origin, &["plus"]),
        };
        told |= mail(to, email).await.is_ok();
    }
    told
}
