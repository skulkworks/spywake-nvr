//! The proxy on the device: HTTP CONNECT with a password, on 127.0.0.1. Whatever address is asked for, it leads to the
//! server and nowhere else.
use crate::keeper::Way;
use std::{net::TcpListener, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional_with_sizes},
    net::TcpStream,
    sync::watch,
    task::JoinSet,
    time::{sleep, timeout},
};

/// How long the app has to say what it wants.
const ASK: Duration = Duration::from_secs(5);
/// How long a connection waits for the tunnel.
const WAIT: Duration = Duration::from_secs(10);
/// How long it waits for a stream in there. The server allows 64, and with all of them taken there is none until one ends.
const OPEN: Duration = Duration::from_secs(3);
const HEAD: usize = 4096;
/// The app's own are at most the tunnel's 64 streams. The rest are strangers.
const AT_ONCE: usize = 128;
const BUFFER: usize = 32 * 1024;

pub(crate) async fn serve(
    listener: TcpListener,
    user: String,
    password: String,
    ways: watch::Receiver<Way>,
) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
        return;
    };
    let expected: Arc<str> = base64(format!("{user}:{password}").as_bytes()).into();
    // Dropped with this future, which ends every connection.
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            incoming = listener.accept() => match incoming {
                Ok((stream, _)) if connections.len() < AT_ONCE => {
                    connections.spawn(connection(stream, expected.clone(), ways.clone()));
                }
                Ok(_) => {}
                // Out of file descriptors, for example. It passes.
                Err(_) => sleep(Duration::from_millis(100)).await,
            },
            Some(_) = connections.join_next() => {}
        }
    }
}

async fn connection(mut app: TcpStream, expected: Arc<str>, mut ways: watch::Receiver<Way>) {
    let _ = app.set_nodelay(true);
    // It may ask without the password first, and again on the same connection.
    let asked = async {
        for _ in 0..3 {
            match request(&mut app)
                .await?
                .as_deref()
                .map(|head| judge(head, &expected))
            {
                Some(Verdict::Welcome) => return Some(()),
                Some(Verdict::Password) => {
                    let answer = b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"tunnel\"\r\nContent-Length: 0\r\n\r\n";
                    app.write_all(answer).await.ok()?;
                }
                _ => {
                    let _ = app.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    return None;
                }
            }
        }
        None
    };
    let Ok(Some(())) = timeout(ASK, asked).await else {
        return;
    };
    let mut link = None;
    if let Ok(Ok(way)) = timeout(WAIT, ways.wait_for(|way| !matches!(way, Way::Waiting))).await
        && let Way::Open(open) = &*way
    {
        link = Some(open.clone());
    }
    let stream = match link {
        Some(link) => timeout(OPEN, link.open()).await.ok().and_then(Result::ok),
        None => None,
    };
    let Some(mut stream) = stream else {
        let _ = app
            .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return;
    };
    if app
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await
        .is_ok()
    {
        let _ = copy_bidirectional_with_sizes(&mut app, &mut stream, BUFFER, BUFFER).await;
    }
}

/// One request's head, without its last empty line. `Some(None)` for one that is too long.
async fn request(app: &mut TcpStream) -> Option<Option<Vec<u8>>> {
    let mut head = Vec::with_capacity(256);
    // Byte by byte, so that nothing behind the head is taken. The app sends nothing there before it has its answer.
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() == HEAD {
            return Some(None);
        }
        head.push(app.read_u8().await.ok()?);
    }
    Some(Some(head))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Welcome,
    Password,
    Nonsense,
}

pub(crate) fn judge(head: &[u8], expected: &str) -> Verdict {
    let Ok(head) = std::str::from_utf8(head) else {
        return Verdict::Nonsense;
    };
    let mut lines = head.split("\r\n");
    if !lines
        .next()
        .is_some_and(|line| line.starts_with("CONNECT "))
    {
        return Verdict::Nonsense;
    }
    let given = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("proxy-authorization"))
        .and_then(|(_, value)| value.trim().split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("basic"))
        .map(|(_, given)| given.trim());
    if given.is_some_and(|given| same(given.as_bytes(), expected.as_bytes())) {
        Verdict::Welcome
    } else {
        Verdict::Password
    }
}

/// Takes the same time wherever the two differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |all, (x, y)| all | (x ^ y)) == 0
}

pub(crate) fn base64(bytes: &[u8]) -> String {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let all =
            group.iter().fold(0u32, |all, b| all << 8 | u32::from(*b)) << (8 * (3 - group.len()));
        for place in 0..4 {
            text.push(if place <= group.len() {
                SIGNS[(all >> (18 - 6 * place)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    text
}
