//! Every email the server sends: its words, and the one design they share.
//!
//! The HTML is tables and inline styles, which is what mail programs agree on. The one style block only adds the dark
//! colours and a narrow card's padding, so a program that drops it still shows the light design. Nothing in it is
//! fetched: the ship and an alert's picture come with the email, and the only addresses are the links a person follows.

use std::fmt::Write as _;
use std::time::SystemTime;

use jiff::tz::TimeZone;
use serde_json::Value;

use crate::clock::{day_text, time_text};
use crate::email::unix_time;
use crate::multipart::File;
use crate::types::{MAX_TITLE_CHARS, SendError};
use crate::{Image, Notification};

/// The sender's name, unless the owner's own setting gives one.
pub(crate) const SENDER: &str = "Spywake";
/// The ship from `brand/Spywake-Color.svg`, drawn at 72 px for a place of 36 and cut to a palette (3 KB).
const SHIP: File<'static> = File {
    name: "spywake.png",
    media_type: "image/png",
    bytes: include_bytes!("ship.png"),
};
/// Width inside the card, in CSS px: 600 less its padding and border.
const INSIDE: u64 = 550;
/// The tallest a picture is drawn: a standing person's crop would otherwise fill two screens.
const TALLEST: u64 = 480;
/// The most characters of one name or list in the message.
const MAX_FACT_CHARS: usize = 300;
/// The most characters of the server's name in a subject.
const MAX_SUBJECT_SERVER_CHARS: usize = 40;

/// The design's colours in the light, from `web/src/ui/tokens.css` turned round; [`DARK`] has that file's own.
const PAGE: &str = "#f2f1ee";
const CARD: &str = "#ffffff";
const LINE: &str = "#e3e1dc";
const TEXT: &str = "#16181c";
const QUIET: &str = "#62656b";
const ACCENT: &str = "#ff7400";
const ACCENT_INK: &str = "#100f18";
const FONT: &str =
    "-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,'Helvetica Neue',Arial,sans-serif";
const DARK: &str = "\
:root{color-scheme:light dark;supported-color-schemes:light dark}\
@media (prefers-color-scheme:dark){\
.page{background:#0b0c0e!important}\
.card{background:#16181c!important;border-color:#2a2e34!important}\
.line{border-color:#2a2e34!important}\
.text{color:#f2f1ee!important}\
.quiet{color:#a2a2a1!important}\
}\
@media (max-width:480px){.card{padding:22px 18px!important}}";

/// An email about somebody's account, sent to their own address. It has no `Debug`: a code or a link is a secret.
pub enum AccountEmail {
    /// A device signed in.
    SignedIn {
        /// What the device calls itself.
        device: String,
        /// When, in microseconds since the Unix epoch.
        at_us: i64,
        /// Whether it was on the home's own network.
        home: bool,
        /// Whether the person is an admin, whose devices and password are in another place in Settings.
        admin: bool,
        /// The page in Settings that signs the device out, when the server has an address that opens it.
        page: Option<String>,
    },
    /// The server's chosen spywake.me name is about to stop, or has.
    NameEnds {
        /// The name as people type it.
        name: String,
        /// When it stops; none when it has.
        stops_us: Option<i64>,
        /// Until when it is kept for the subscription.
        kept_until_us: Option<i64>,
        /// The Spywake+ page in Settings, when the server has an address that opens it.
        page: Option<String>,
    },
    /// The code that finishes a sign-in.
    SignInCode {
        /// The code. A secret.
        code: String,
        /// What the device calls itself.
        device: String,
    },
    /// The link to choose a first password.
    SetUpPassword {
        /// The address with its one-time token. A secret.
        link: String,
    },
    /// The link to choose a new password.
    ResetPassword {
        /// The address with its one-time token. A secret.
        link: String,
    },
}

/// A finished email.
pub(crate) struct Written {
    pub subject: String,
    pub text: String,
    pub html: String,
}

/// The pictures an email's HTML shows, by the names it gives them.
pub(crate) fn pictures(image: Option<&Image>) -> Vec<File<'_>> {
    [SHIP].into_iter().chain(image.map(File::from)).collect()
}

/// What an email says, before it is laid out. All of it is plain text.
#[derive(Default)]
struct Letter {
    subject: String,
    heading: String,
    /// A sign-in code, shown large.
    code: Option<String>,
    paragraph: Option<String>,
    facts: Vec<(&'static str, String)>,
    /// What to do about it, between the facts and the button.
    advice: Option<String>,
    button: Option<Button>,
    /// Why this person gets it, for the footer.
    because: &'static str,
}

struct Button {
    label: &'static str,
    address: String,
    /// Whether the address is written out under the button too.
    written: bool,
}

/// Writes emails for one server.
#[derive(Clone)]
pub(crate) struct Writer {
    pub zone: TimeZone,
    pub twelve_hour: bool,
    /// What the apps and the web call the server.
    pub server: Option<String>,
}

impl Default for Writer {
    fn default() -> Self {
        Self {
            zone: TimeZone::UTC,
            twelve_hour: false,
            server: None,
        }
    }
}

impl Writer {
    /// The email of a notification: a camera's event, or a channel's test.
    pub fn notification(&self, n: &Notification, date: SystemTime) -> Written {
        let letter = if n.event["test"] == Value::Bool(true) {
            self.test(date)
        } else {
            self.alert(n, date)
        };
        self.write(&letter, n.image.as_ref())
    }

    /// An account email.
    pub fn account(&self, email: &AccountEmail) -> Result<Written, SendError> {
        let mut facts = Vec::new();
        let letter = match email {
            AccountEmail::SignedIn {
                device,
                at_us,
                home,
                admin,
                page,
            } => {
                let place = if *home { "At home" } else { "Away from home" };
                facts.push(("Device", device.clone()));
                facts.extend(self.server_fact());
                facts.push(("Where", place.to_owned()));
                facts.push(("Time", self.time(unix_time(*at_us)?)));
                let advice = if *admin {
                    "If this wasn’t you, open Settings → People and choose your name. Sign the device out there, then set a new password."
                } else {
                    "If this wasn’t you, open Settings → Account and sign the device out. Then choose “Forgot password?” on the sign-in page to set a new password."
                };
                Letter {
                    subject: format!("New sign-in to {}", self.short_name()),
                    heading: "New sign-in".into(),
                    facts,
                    advice: Some(advice.into()),
                    button: page.clone().map(|address| Button {
                        label: "Open Settings",
                        address,
                        written: false,
                    }),
                    because: "You get this email each time a new device signs in to your account.",
                    ..Letter::default()
                }
            }
            AccountEmail::NameEnds {
                name,
                stops_us,
                kept_until_us,
                page,
            } => {
                facts.push(("Address", name.clone()));
                facts.extend(self.server_fact());
                if let Some(stops) = stops_us {
                    facts.push(("Works until", self.day(unix_time(*stops)?)));
                }
                if let Some(kept) = kept_until_us {
                    facts.push(("Kept for you until", self.day(unix_time(*kept)?)));
                }
                let (subject, paragraph) = match stops_us {
                    Some(_) => (
                        format!("{name} stops soon"),
                        "This server’s Spywake+ subscription has ended, and its own name goes with it. Renew Spywake+ to keep the name.",
                    ),
                    None => (
                        format!("{name} no longer works"),
                        "This server’s Spywake+ subscription has ended, and its own name with it. Once the same subscription is renewed, the name comes back.",
                    ),
                };
                Letter {
                    heading: subject.clone(),
                    subject,
                    paragraph: Some(paragraph.into()),
                    facts,
                    advice: Some(
                        "Recording goes on as before. The server’s automatic address keeps working, and so do the apps."
                            .into(),
                    ),
                    button: page.clone().map(|address| Button {
                        label: "Open Settings",
                        address,
                        written: false,
                    }),
                    because: "You get this email because you are an admin of this server.",
                    ..Letter::default()
                }
            }
            AccountEmail::SignInCode { code, device } => {
                facts.push(("Device", device.clone()));
                facts.extend(self.server_fact());
                facts.push(("Code lasts", "10 minutes".into()));
                Letter {
                    subject: format!("Your sign-in code for {}", self.short_name()),
                    heading: "Your sign-in code".into(),
                    code: Some(code.clone()),
                    facts,
                    advice: Some(
                        "If you aren’t signing in, somebody else knows your password. Don’t give anyone this code, and change your password."
                            .into(),
                    ),
                    because: "You get this email because somebody entered your email address and password to sign in.",
                    ..Letter::default()
                }
            }
            AccountEmail::SetUpPassword { link } => self.password(
                link,
                "Set up your password",
                "Choose a password to sign in to Spywake.",
                "7 days",
                None,
                "You get this email because an admin of this server sent it to you.",
            ),
            AccountEmail::ResetPassword { link } => self.password(
                link,
                "Reset your password",
                "Choose a new password to sign in to Spywake.",
                "1 hour",
                Some(
                    "If you didn’t ask for this, ignore this email. Your password stays as it is.",
                ),
                "You get this email because somebody asked to reset the password for this address.",
            ),
        };
        Ok(self.write(&letter, None))
    }

    fn password(
        &self,
        link: &str,
        heading: &'static str,
        paragraph: &str,
        lasts: &str,
        advice: Option<&str>,
        because: &'static str,
    ) -> Letter {
        let mut facts = Vec::from_iter(self.server_fact());
        facts.push(("Link lasts", format!("{lasts}, and works once")));
        Letter {
            subject: format!("{heading} for {}", self.short_name()),
            heading: heading.into(),
            paragraph: Some(paragraph.into()),
            facts,
            advice: advice.map(str::to_owned),
            button: Some(Button {
                label: "Choose Password",
                address: link.to_owned(),
                written: true,
            }),
            because,
            ..Letter::default()
        }
    }

    fn test(&self, date: SystemTime) -> Letter {
        let mut facts = Vec::from_iter(self.server_fact());
        facts.push(("Time", self.time(date)));
        Letter {
            subject: format!("Test email from {}", self.short_name()),
            heading: "Email works".into(),
            paragraph: Some("This server can send email to this address.".into()),
            facts,
            because: "You get this email because somebody chose Send Test in Settings → Notifications.",
            ..Letter::default()
        }
    }

    /// The names come from the notification's event, as the webhook's do. One without a camera's name keeps its own
    /// title and text.
    fn alert(&self, n: &Notification, date: SystemTime) -> Letter {
        let ended = n.event["phase"] == "end";
        let mut facts = Vec::new();
        let (subject, heading, paragraph) = match n.event["camera_name"].as_str() {
            Some(camera) if !camera.trim().is_empty() => {
                let title = match n.title.strip_suffix(" ended") {
                    Some(title) if ended => title,
                    _ => &n.title,
                };
                let on = format!(" on {camera}");
                let seen = capital(title.strip_suffix(&on).unwrap_or(title));
                let ending = if ended { " ended" } else { "" };
                let subject = format!("{seen}{ending} · {camera}");
                let heading = format!("{seen}{on}{ending}");
                facts.push(("Camera", camera.to_owned()));
                let with = match n.event["with_person"].as_bool() {
                    Some(true) => ", with a person",
                    _ => "",
                };
                facts.push(("Seen", format!("{seen}{with}")));
                let zones: Vec<&str> = n.event["zone_names"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|zone| !zone.trim().is_empty())
                    .collect();
                if !zones.is_empty() {
                    let label = if zones.len() == 1 { "Zone" } else { "Zones" };
                    facts.push((label, zones.join(", ")));
                }
                (subject, heading, None)
            }
            _ => {
                let body = Some(n.body.clone()).filter(|body| !body.is_empty());
                (capital(&n.title), capital(&n.title), body)
            }
        };
        facts.push((if ended { "Ended" } else { "Time" }, self.time(date)));
        let link = n.link.as_ref().filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
        });
        Letter {
            subject,
            heading,
            paragraph,
            facts,
            button: link.map(|url| Button {
                label: "Open Event",
                address: url.to_string(),
                written: false,
            }),
            because: "You get this email because a rule in Settings → Notifications sends to this address.",
            ..Letter::default()
        }
    }

    fn time(&self, date: SystemTime) -> String {
        time_text(date, &self.zone, self.twelve_hour)
    }

    fn day(&self, date: SystemTime) -> String {
        day_text(date, &self.zone)
    }

    fn server_fact(&self) -> Option<(&'static str, String)> {
        Some(("Server", self.server.clone()?))
    }

    /// The server in a subject.
    fn short_name(&self) -> String {
        match &self.server {
            Some(name) => cut(&one_line(name), MAX_SUBJECT_SERVER_CHARS),
            None => SENDER.to_owned(),
        }
    }

    fn write(&self, letter: &Letter, image: Option<&Image>) -> Written {
        let sent_by = match &self.server {
            Some(name) => format!("Sent by {}, a Spywake server.", one_line(name)),
            None => "Sent by your Spywake server.".to_owned(),
        };
        let facts: Vec<(&str, String)> = letter
            .facts
            .iter()
            .map(|(label, value)| (*label, cut(&one_line(value), MAX_FACT_CHARS)))
            .collect();
        Written {
            subject: cut(&one_line(&letter.subject), MAX_TITLE_CHARS),
            text: plain(letter, &facts, &sent_by),
            html: html(letter, &facts, &sent_by, image),
        }
    }
}

fn plain(letter: &Letter, facts: &[(&str, String)], sent_by: &str) -> String {
    let mut parts = vec![one_line(&letter.heading)];
    if let Some(code) = &letter.code {
        // The apps' and phones' own code finders look for these words.
        parts.push(format!("Your sign-in code is {code}."));
    }
    parts.extend(letter.paragraph.clone());
    let facts: Vec<String> = facts
        .iter()
        .map(|(label, value)| format!("{label}: {value}"))
        .collect();
    parts.push(facts.join("\n"));
    parts.extend(letter.advice.clone());
    if let Some(button) = &letter.button {
        parts.push(format!("{}:\n{}", button.label, button.address));
    }
    parts.push(format!("{sent_by} {}", letter.because));
    parts.join("\n\n")
}

fn html(letter: &Letter, facts: &[(&str, String)], sent_by: &str, image: Option<&Image>) -> String {
    let heading = escape(&one_line(&letter.heading));
    // The line a list of emails shows after the subject.
    let preview = match &letter.code {
        Some(code) => format!("Your sign-in code is {code}."),
        None => facts
            .iter()
            .filter(|(label, _)| !matches!(*label, "Time" | "Ended"))
            .map(|(_, value)| value.as_str())
            .collect::<Vec<_>>()
            .join(" · "),
    };
    let mut card = format!(
        "<h1 class=\"text\" style=\"margin:0;font-size:22px;line-height:28px;font-weight:600;color:{TEXT}\">{heading}</h1>"
    );
    let paragraph = |words: &str| {
        format!(
            "<p class=\"text\" style=\"margin:12px 0 0;font-size:15px;line-height:22px;color:{TEXT}\">{}</p>",
            escape(words).replace('\n', "<br>")
        )
    };
    if let Some(image) = image {
        let width = drawn_width(image);
        let _ = write!(
            card,
            "<img class=\"quiet\" src=\"cid:{}\" width=\"{width}\" alt=\"The camera’s picture\" style=\"display:block;width:100%;max-width:{width}px;height:auto;margin:16px 0 0;border:0;border-radius:8px;font-size:13px;color:{QUIET}\">",
            File::from(image).name
        );
    }
    if let Some(code) = &letter.code {
        let _ = write!(
            card,
            "<p class=\"text\" style=\"margin:14px 0 0;font-size:34px;line-height:42px;font-weight:600;letter-spacing:4px;color:{TEXT}\">{}</p>",
            escape(code)
        );
    }
    if let Some(words) = &letter.paragraph {
        card.push_str(&paragraph(words));
    }
    card.push_str("<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"margin:18px 0 0;width:100%;border-collapse:collapse\">");
    for (label, value) in facts {
        let cell = format!(
            "padding:10px 0;border-top:1px solid {LINE};font-size:15px;line-height:20px;vertical-align:top;text-align:left"
        );
        let _ = write!(
            card,
            "<tr><td class=\"line quiet\" width=\"74\" style=\"{cell};width:74px;padding-right:8px;color:{QUIET}\">{label}</td>\
             <td class=\"line text\" style=\"{cell};word-break:break-word;color:{TEXT}\">{}</td></tr>",
            escape(value)
        );
    }
    card.push_str("</table>");
    if let Some(words) = &letter.advice {
        card.push_str(&paragraph(words));
    }
    if let Some(button) = &letter.button {
        let address = escape(&button.address);
        // Outlook for Windows ignores a link's padding, so there the cell has it.
        let _ = write!(
            card,
            "<table role=\"presentation\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"margin:20px 0 0\"><tr>\
             <td bgcolor=\"{ACCENT}\" style=\"border-radius:8px;background:{ACCENT};mso-padding-alt:11px 20px\">\
             <a href=\"{address}\" style=\"display:inline-block;padding:11px 20px;font-size:15px;line-height:22px;font-weight:600;color:{ACCENT_INK};text-decoration:none\">{}</a>\
             </td></tr></table>",
            button.label
        );
        if button.written {
            let _ = write!(
                card,
                "<p class=\"quiet\" style=\"margin:16px 0 0;font-size:13px;line-height:18px;color:{QUIET}\">Or open this address:<br>\
                 <a class=\"quiet\" href=\"{address}\" style=\"color:{QUIET};word-break:break-all\">{address}</a></p>"
            );
        }
    }
    let table = "role=\"presentation\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\"";
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"color-scheme\" content=\"light dark\"><meta name=\"supported-color-schemes\" content=\"light dark\">\
         <meta name=\"format-detection\" content=\"telephone=no,date=no,address=no,email=no\">\
         <title>{title}</title><style>{DARK}</style></head>\n\
         <body class=\"page\" bgcolor=\"{PAGE}\" style=\"margin:0;padding:0;background:{PAGE}\">\
         <div style=\"display:none;max-height:0;overflow:hidden;mso-hide:all\">{preview}</div>\n\
         <table {table} class=\"page\" width=\"100%\" bgcolor=\"{PAGE}\" style=\"width:100%;background:{PAGE}\"><tr>\
         <td align=\"center\" style=\"padding:24px 12px 32px;font-family:{FONT}\">\n\
         <!--[if mso]><table {table} width=\"600\" align=\"center\"><tr><td style=\"font-family:'Segoe UI',Arial,sans-serif\"><![endif]-->\n\
         <table {table} width=\"100%\" style=\"width:100%;max-width:600px;text-align:left\">\
         <tr><td style=\"padding:0 2px 14px\"><table {table}><tr>\
         <td style=\"padding-right:10px\"><img src=\"cid:{ship}\" width=\"36\" height=\"36\" alt=\"\" style=\"display:block;border:0\"></td>\
         <td class=\"text\" style=\"font-size:17px;line-height:22px;font-weight:600;color:{TEXT}\">Spywake</td></tr></table></td></tr>\n\
         <tr><td class=\"card\" bgcolor=\"{CARD}\" style=\"padding:26px 24px 28px;background:{CARD};border:1px solid {LINE};border-radius:14px\">{card}</td></tr>\n\
         <tr><td class=\"quiet\" style=\"padding:16px 2px 0;font-size:12px;line-height:18px;color:{QUIET}\">{sent_by}<br>{because}</td></tr>\
         </table>\n<!--[if mso]></td></tr></table><![endif]-->\n\
         </td></tr></table></body></html>\n",
        title = escape(&one_line(&letter.subject)),
        preview = escape(&preview),
        ship = SHIP.name,
        sent_by = escape(sent_by),
        because = letter.because,
    )
}

/// How wide a picture is drawn: the whole card, or less for one so tall that it would push everything else away.
fn drawn_width(image: &Image) -> u64 {
    let (width, height) = (u64::from(image.width), u64::from(image.height));
    match (TALLEST * width).checked_div(height) {
        Some(at_tallest) if at_tallest > 0 => at_tallest.min(INSIDE),
        _ => INSIDE,
    }
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A name as one line, so it can't pass for lines of the email's own.
fn one_line(value: &str) -> String {
    let spaced = value.replace(|c: char| c.is_control(), " ");
    spaced.trim().to_owned()
}

/// At most `most` characters, with "…" for the rest.
fn cut(value: &str, most: usize) -> String {
    if value.chars().count() <= most {
        return value.to_owned();
    }
    let kept: String = value.chars().take(most - 1).collect();
    format!("{}…", kept.trim_end())
}

fn capital(value: &str) -> String {
    let mut rest = value.chars();
    match rest.next() {
        Some(first) => first.to_uppercase().chain(rest).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
#[path = "letter_tests.rs"]
mod tests;
