use super::*;
use crate::{ImageType, Priority};
use base64::Engine as _;
use serde_json::json;

/// 29 December 2026 at 21:59:41 UTC, which is 14:59:41 in Boise.
const AT_US: i64 = 1_798_581_581_000_000;
const TIME: &str = "29 Dec 2026 at 14:59:41 MST";
const TOKEN: &str = "wXk3r9ZqT1m_uB6yHc0-fEoGvN8sLdPjA2iVtR5xQ7K";

fn writer(server: Option<&str>) -> Writer {
    Writer {
        zone: TimeZone::get("America/Boise").unwrap(),
        twelve_hour: false,
        server: server.map(str::to_owned),
    }
}

fn picture(width: u32, height: u32) -> Image {
    Image {
        bytes: include_bytes!("../../../web/src/assets/samples/drive-person.webp")
            .as_slice()
            .into(),
        media_type: ImageType::Webp,
        width,
        height,
    }
}

fn notification(title: &str, event: Value) -> Notification {
    Notification {
        id: "fixture".into(),
        time_us: AT_US,
        title: title.into(),
        body: "Zones: Gate".into(),
        link: Some(
            "https://cameras.example/events?incident=42&day=1"
                .parse()
                .unwrap(),
        ),
        priority: Priority::Normal,
        tags: vec![],
        image: None,
        event,
    }
}

fn person(phase: &str, zones: &[&str]) -> Value {
    json!({"camera_name": "Driveway", "kind": "object", "phase": phase, "zone_names": zones})
}

fn signed_in(device: &str, admin: bool, page: Option<&str>) -> AccountEmail {
    AccountEmail::SignedIn {
        device: device.into(),
        at_us: AT_US,
        home: !admin,
        admin,
        page: page.map(str::to_owned),
    }
}

/// Every kind of email, as `writer` writes it, with the picture that goes with it.
fn every(writer: &Writer) -> Vec<(&'static str, Written, Option<Image>)> {
    let link = |page| format!("https://cameras.example/password/{page}#{TOKEN}");
    let account = |email| writer.account(&email).unwrap();
    let page = Some("https://cameras.example/settings/people/7");
    let alert = |mut n: Notification, image: Option<Image>| {
        n.image = image;
        let written = writer.notification(&n, unix_time(n.time_us).unwrap());
        (written, n.image)
    };
    let (alert_picture, large) = alert(
        notification("person on Driveway", person("start", &["Gate", "Path"])),
        Some(picture(960, 540)),
    );
    let mut bare = notification("car on Driveway ended", person("end", &[]));
    bare.link = None;
    let (alert_bare, _) = alert(bare, None);
    let left = json!({"camera_name": "Porch", "kind": "left_object", "phase": "start", "zone_names": ["Step"], "with_person": true});
    let (left, _) = alert(notification("Left object", left), None);
    let mut test = notification("Test notification", json!({"test": true}));
    test.link = None;
    let (test, _) = alert(test, None);
    let code = AccountEmail::SignInCode {
        code: "482913".into(),
        device: "Safari on iPhone".into(),
    };
    vec![
        (
            "sign-in",
            account(signed_in("Chrome on Mac", true, page)),
            None,
        ),
        (
            "sign-in-words-alone",
            account(signed_in("Kitchen iPad", false, None)),
            None,
        ),
        ("code", account(code), None),
        (
            "set-up",
            account(AccountEmail::SetUpPassword {
                link: link("setup"),
            }),
            None,
        ),
        (
            "reset",
            account(AccountEmail::ResetPassword {
                link: link("reset"),
            }),
            None,
        ),
        ("alert", alert_picture, large),
        ("alert-ended-no-picture", alert_bare, None),
        ("alert-left-object", left, None),
        ("test", test, None),
    ]
}

#[test]
fn every_email_names_the_server_and_writes_its_time_once() {
    for (name, written, _) in every(&writer(Some("Attic Mac"))) {
        for (part, body) in [("text", &written.text), ("html", &written.html)] {
            assert!(
                body.contains("Sent by Attic Mac, a Spywake server."),
                "{name} {part}"
            );
            let timed = !matches!(name, "code" | "set-up" | "reset");
            assert_eq!(
                body.matches("14:59:41").count(),
                usize::from(timed),
                "{name} {part}"
            );
            assert_eq!(
                body.matches(TIME).count(),
                usize::from(timed),
                "{name} {part}"
            );
        }
        assert!(written.subject.chars().count() < 60, "{}", written.subject);
    }
    let subjects = |server| -> Vec<String> {
        let all = every(&writer(server)).into_iter();
        all.map(|(_, written, _)| written.subject).collect()
    };
    assert_eq!(
        subjects(Some("Attic Mac")),
        [
            "New sign-in to Attic Mac",
            "New sign-in to Attic Mac",
            "Your sign-in code for Attic Mac",
            "Set up your password for Attic Mac",
            "Reset your password for Attic Mac",
            "Person · Driveway",
            "Car ended · Driveway",
            "Left object · Porch",
            "Test email from Attic Mac",
        ]
    );
    // A server whose computer has no name.
    assert_eq!(subjects(None)[0], "New sign-in to Spywake");
    let unnamed = &every(&writer(None))[0].1;
    assert!(unnamed.text.contains("Sent by your Spywake server."));
    assert!(!unnamed.text.contains("Server:"));
}

/// Days without a time, so it isn't among those of `every`.
#[test]
fn the_end_of_a_chosen_name_says_what_goes_on() {
    let day = 86_400_000_000;
    let ends = |stops_us| AccountEmail::NameEnds {
        name: "birchwood.spywake.me".into(),
        stops_us,
        kept_until_us: Some(AT_US + 90 * day),
        page: Some("https://birchwood.spywake.me/settings/plus".into()),
    };
    let writer = writer(Some("Attic Mac"));
    let soon = writer.account(&ends(Some(AT_US))).unwrap();
    assert_eq!(soon.subject, "birchwood.spywake.me stops soon");
    let start = "birchwood.spywake.me stops soon\n\nThis server’s Spywake+ subscription has ended, and its own name goes with it. Renew Spywake+ to keep the name.\n\n\
                 Address: birchwood.spywake.me\nServer: Attic Mac\nWorks until: 29 Dec 2026\nKept for you until: 29 Mar 2027\n\n\
                 Recording goes on as before. The server’s automatic address keeps working, and so do the apps.\n\n";
    assert!(soon.text.starts_with(start), "{}", soon.text);
    let gone = writer.account(&ends(None)).unwrap();
    assert_eq!(gone.subject, "birchwood.spywake.me no longer works");
    assert!(!gone.text.contains("Works until"), "{}", gone.text);
}

#[test]
fn the_plain_text_says_everything_by_itself() {
    let all = every(&writer(Some("Attic Mac")));
    let text = |name| &all.iter().find(|each| each.0 == name).unwrap().1.text;
    assert_eq!(
        text("sign-in"),
        "New sign-in\n\nDevice: Chrome on Mac\nServer: Attic Mac\nWhere: Away from home\nTime: 29 Dec 2026 at 14:59:41 MST\n\n\
         If this wasn’t you, open Settings → People and choose your name. Sign the device out there, then set a new password.\n\n\
         Open Settings:\nhttps://cameras.example/settings/people/7\n\n\
         Sent by Attic Mac, a Spywake server. You get this email each time a new device signs in to your account."
    );
    assert!(text("code").contains("Your sign-in code is 482913."));
    assert!(text("set-up").contains(&format!("password/setup#{TOKEN}\n")));
    assert!(text("set-up").contains("Link lasts: 7 days, and works once"));
    assert!(text("reset").contains("Link lasts: 1 hour, and works once"));
    assert!(text("alert").contains("Camera: Driveway\nSeen: Person\nZones: Gate, Path\nTime: "));
    assert!(text("alert-ended-no-picture").contains("Camera: Driveway\nSeen: Car\nEnded: "));
    assert!(text("alert-left-object").contains("Seen: Left object, with a person\nZone: Step\n"));
}

#[test]
fn the_buttons_open_their_pages_and_nothing_else_is_remote() {
    for (name, written, image) in every(&writer(Some("Attic Mac"))) {
        let addresses: &[&str] = match name {
            "sign-in" => &["https://cameras.example/settings/people/7"],
            "set-up" => &[&format!("https://cameras.example/password/setup#{TOKEN}")],
            "reset" => &[&format!("https://cameras.example/password/reset#{TOKEN}")],
            "alert" | "alert-left-object" => {
                &["https://cameras.example/events?incident=42&amp;day=1"]
            }
            _ => &[],
        };
        let mut rest = written.html.clone();
        for address in addresses {
            let link = format!("href=\"{address}\"");
            assert!(rest.contains(&link), "{name}");
            rest = rest.replace(address, "");
        }
        for remote in [
            "http:", "https:", "//", "url(", "@import", "<script", "<link",
        ] {
            assert!(!rest.contains(remote), "{name} has {remote}");
        }
        let shown: Vec<&str> = written
            .html
            .split("src=\"cid:")
            .skip(1)
            .filter_map(|after| after.split('"').next())
            .collect();
        let sent: Vec<&str> = pictures(image.as_ref())
            .iter()
            .map(|file| file.name)
            .collect();
        assert_eq!(shown, sent, "{name}");
    }
}

#[test]
fn names_are_escaped_and_stay_on_their_line() {
    let mark = "<img src=x>\"&\nOpen Settings:";
    let escaped = "&lt;img src=x&gt;&quot;&amp; Open Settings:";
    let writer = writer(Some(mark));
    let event = json!({"camera_name": mark, "phase": "start", "zone_names": [mark]});
    let alert = notification(&format!("person on {mark}"), event);
    for written in [
        writer.account(&signed_in(mark, true, None)).unwrap(),
        writer.notification(&alert, unix_time(AT_US).unwrap()),
        // One whose event has no names keeps its own title and text.
        writer.notification(&notification(mark, Value::Null), unix_time(AT_US).unwrap()),
    ] {
        assert!(!written.html.contains("<img src=x"), "{}", written.html);
        assert!(written.html.contains(escaped), "{}", written.html);
        assert!(
            !written.text.contains("\nOpen Settings:"),
            "{}",
            written.text
        );
        assert!(!written.subject.contains('\n'));
    }
}

#[test]
fn long_names_keep_the_message_small() {
    let long = "name ".repeat(400);
    let writer = writer(Some(&long));
    let written = writer.account(&signed_in(&long, true, None)).unwrap();
    assert!(written.subject.chars().count() < 60, "{}", written.subject);
    // Gmail shows only the first 102 KB of a message.
    assert!(written.html.len() < 20_000, "{}", written.html.len());
    let event = json!({"camera_name": long, "zone_names": [long, long]});
    let alert = writer.notification(&notification("person", event), unix_time(AT_US).unwrap());
    assert!(alert.subject.chars().count() <= MAX_TITLE_CHARS);
    assert!(alert.html.len() < 20_000, "{}", alert.html.len());
}

#[test]
fn a_tall_picture_is_drawn_narrower() {
    assert_eq!(drawn_width(&picture(960, 540)), 550);
    assert_eq!(drawn_width(&picture(300, 600)), 240);
    assert_eq!(drawn_width(&picture(0, 0)), 550);
}

/// Writes every email to `$SW_EMAIL_PAGES` for looking at: the HTML with its pictures put in, the plain text, and the
/// whole message as a mail program gets it.
/// `SW_EMAIL_PAGES=/tmp/emails cargo test -p sw-notify --lib write_every_email -- --ignored`
#[test]
#[ignore = "writes files to look at"]
fn write_every_email() {
    let folder = std::path::PathBuf::from(std::env::var_os("SW_EMAIL_PAGES").unwrap());
    std::fs::create_dir_all(&folder).unwrap();
    let mut all = every(&writer(Some("Attic Mac")));
    let mut twelve = writer(Some("Attic Mac"));
    twelve.twelve_hour = true;
    let written = twelve.account(&signed_in("Chrome on Mac", true, None));
    all.push(("sign-in-12-hour", written.unwrap(), None));
    for (name, written, image) in all {
        let mut page = written.html.clone();
        for file in pictures(image.as_ref()) {
            let bytes = base64::engine::general_purpose::STANDARD.encode(file.bytes);
            let inside = format!("data:{};base64,{bytes}", file.media_type);
            page = page.replace(&format!("cid:{}", file.name), &inside);
        }
        let text = format!("Subject: {}\n\n{}\n", written.subject, written.text);
        std::fs::write(folder.join(format!("{name}.html")), page).unwrap();
        std::fs::write(folder.join(format!("{name}.txt")), text).unwrap();
        let message = crate::email::sample_message(written, image.as_ref());
        std::fs::write(folder.join(format!("{name}.eml")), message).unwrap();
    }
}
