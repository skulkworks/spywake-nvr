use super::{
    keeper::{Heard, SILENT, Silence},
    proxy::{Verdict, base64, judge},
    *,
};
use std::time::Duration;
use sw_tunnel::{Closed, Link, Tunnel, generate, public, testing::TestRelay};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{Instant, timeout},
};

const SOON: Duration = Duration::from_secs(10);

#[test]
fn a_connection_is_silent_after_three_seconds_without_a_word() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut silence = Silence::new(10, start);
    assert_eq!(silence.check(11, at(1000)), Heard::Alive { again: false });
    assert_eq!(silence.check(11, at(3900)), Heard::Quiet);
    // The network changed. What came before it doesn't count, and the wait goes on from the last word.
    silence.doubt(12);
    assert_eq!(silence.check(12, at(3990)), Heard::Quiet);
    assert_eq!(silence.check(12, at(1000) + SILENT), Heard::Silent);
    assert_eq!(silence.check(13, at(4100)), Heard::Alive { again: true });
    assert_eq!(silence.check(14, at(4200)), Heard::Alive { again: false });
}

#[test]
fn only_a_connect_with_the_password_gets_in() {
    assert_eq!(base64(b"app:x"), "YXBwOng=");
    assert_eq!(base64(b"app:xy"), "YXBwOnh5");
    assert_eq!(base64(b"app:xyz1"), "YXBwOnh5ejE=");
    let right = base64(b"app:secret");
    let ask = |rest: &str| {
        judge(
            format!("CONNECT home:8443 HTTP/1.1\r\nHost: home:8443\r\n{rest}\r\n").as_bytes(),
            &right,
        )
    };
    assert_eq!(
        ask(&format!("proxy-authorization: Basic {right}\r\n")),
        Verdict::Welcome
    );
    assert_eq!(ask(""), Verdict::Password);
    assert_eq!(
        ask("Proxy-Authorization: Basic YXBwOng=\r\n"),
        Verdict::Password
    );
    assert_eq!(judge(b"GET / HTTP/1.1\r\n\r\n", &right), Verdict::Nonsense);
}

/// A server's end that says back what it hears.
async fn home(relay: &TestRelay, secret: [u8; 32], device: Key) -> mpsc::Receiver<Link> {
    let tunnel = Tunnel::open(sw_tunnel::Setup {
        secret: &secret,
        relays: std::slice::from_ref(&relay.relay),
        pass: "",
        trust: relay.trust(),
        relay_only: false,
    });
    let tunnel = tunnel.await.unwrap();
    let (tell, mut links) = mpsc::channel(8);
    tokio::spawn(async move { tunnel.serve(move |key| *key == device, tell).await });
    let (pass, seen) = mpsc::channel(8);
    tokio::spawn(async move {
        while let Some(link) = links.recv().await {
            let _ = pass.send(link.clone()).await;
            tokio::spawn(async move {
                while let Some(stream) = link.accept().await {
                    let (mut from, mut to) = tokio::io::split(stream);
                    tokio::spawn(async move { tokio::io::copy(&mut from, &mut to).await });
                }
            });
        }
    });
    seen
}

fn device(
    relay: &TestRelay,
    secret: [u8; 32],
    server: Key,
    relay_only: bool,
) -> (Away, watch::Receiver<State>) {
    let (tell, states) = watch::channel(State::of(Phase::Connecting));
    let setup = Setup {
        secret,
        server,
        relays: vec![relay.relay.clone()],
        pass: "a pass".into(),
        trust: relay.trust(),
        relay_only,
        user: "app".into(),
        password: "secret".into(),
    };
    let away = Away::open(setup, move |state| {
        tell.send_replace(state);
    })
    .unwrap();
    (away, states)
}

async fn through(away: &Away, password: &str) -> (TcpStream, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", away.port()))
        .await
        .unwrap();
    let pass = base64(format!("app:{password}").as_bytes());
    let ask =
        format!("CONNECT 192.0.2.1:8443 HTTP/1.1\r\nProxy-Authorization: Basic {pass}\r\n\r\n");
    stream.write_all(ask.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(timeout(SOON, stream.read_u8()).await.unwrap().unwrap());
    }
    let status = String::from_utf8(head[9..12].to_vec()).unwrap();
    (stream, status)
}

async fn echoes(stream: &mut TcpStream) -> bool {
    let mut back = [0; 5];
    stream.write_all(b"hello").await.is_ok()
        && matches!(timeout(SOON, stream.read_exact(&mut back)).await, Ok(Ok(_)))
        && &back == b"hello"
}

#[tokio::test(flavor = "multi_thread")]
async fn the_proxy_leads_home_and_ends_with_the_tunnel() {
    let relay = TestRelay::start().await;
    let (server, phone) = (generate(), generate());
    let mut links = home(&relay, server, public(&phone)).await;
    let (away, mut states) = device(&relay, phone, public(&server), false);

    // It may ask before the tunnel is there.
    let asked = Instant::now();
    let (mut stream, status) = through(&away, "secret").await;
    assert_eq!(status, "200");
    // A hundredth of it is usual. Waiting for the relay's own word first took 2 s.
    assert!(asked.elapsed() < Duration::from_millis(1500));
    assert!(echoes(&mut stream).await);
    assert_eq!(through(&away, "guess").await.1, "407");
    timeout(
        SOON,
        states.wait_for(|s| s.phase == Phase::Connected && !s.relayed),
    )
    .await
    .unwrap()
    .unwrap();

    // A move of the device leaves a connection that still works alone.
    away.network_changed();
    let (_, status) = through(&away, "secret").await;
    assert_eq!(status, "200");
    assert!(echoes(&mut stream).await);

    // The server starts its end again: the app's connections end, and new ones work.
    let link = links.recv().await.unwrap();
    link.close(Closed::Restarting);
    assert!(!echoes(&mut stream).await);
    let (mut stream, status) = through(&away, "secret").await;
    assert_eq!(status, "200");
    assert!(echoes(&mut stream).await);

    // Turned off: it says so at once instead of waiting.
    links.recv().await.unwrap().close(Closed::Off);
    timeout(SOON, states.wait_for(|s| s.phase == Phase::Off))
        .await
        .unwrap()
        .unwrap();
    let asked = Instant::now();
    assert_eq!(through(&away, "secret").await.1, "503");
    assert!(asked.elapsed() < Duration::from_secs(2));

    let port = away.port();
    drop(away);
    let gone = async {
        while TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(SOON, gone).await.unwrap();
}

/// RFC 8032's first example, as in the apps' TunnelTests: they write the public half themselves.
#[test]
fn the_public_half_is_the_one_the_apps_write() {
    let hex = |text: &str| -> [u8; 32] {
        std::array::from_fn(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
    };
    let secret = hex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
    let known = hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
    assert_eq!(public(&secret), known);
}

/// The app would call a frozen picture live until its own requests ran out of patience.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_way_is_reported_while_it_lasts() {
    let relay = TestRelay::start().await;
    let (server, phone) = (generate(), generate());
    let _links = home(&relay, server, public(&phone)).await;
    let (_away, mut states) = device(&relay, phone, public(&server), true);
    let there = states.wait_for(|s| s.phase == Phase::Connected);
    timeout(SOON, there).await.unwrap().unwrap();
    relay.stop().await;
    let gone = states.wait_for(|s| s.phase == Phase::Connecting);
    timeout(SOON, gone).await.unwrap().unwrap();
}

/// Without an end to the wait, the app's check of the server hung for as long as its own patience.
#[tokio::test(flavor = "multi_thread")]
async fn a_connection_the_server_has_no_room_for_is_refused_soon() {
    let relay = TestRelay::start().await;
    let (server, phone) = (generate(), generate());
    let _links = home(&relay, server, public(&phone)).await;
    let (away, _states) = device(&relay, phone, public(&server), false);
    let mut taken = Vec::new();
    for _ in 0..64 {
        let (mut stream, status) = through(&away, "secret").await;
        assert_eq!(status, "200");
        assert!(echoes(&mut stream).await);
        taken.push(stream);
    }
    assert_eq!(through(&away, "secret").await.1, "503");
    // The server gives room back in lots of an eighth.
    taken.truncate(50);
    let (mut stream, status) = through(&away, "secret").await;
    assert_eq!(status, "200");
    assert!(echoes(&mut stream).await);
}
