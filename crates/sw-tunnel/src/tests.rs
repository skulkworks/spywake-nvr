use super::{testing::TestRelay, *};
use std::net::Ipv4Addr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SOON: Duration = Duration::from_secs(8);

async fn end(relay: &TestRelay, secret: &[u8; 32], relay_only: bool) -> Tunnel {
    Tunnel::open(Setup {
        secret,
        relays: std::slice::from_ref(&relay.relay),
        pass: "",
        trust: relay.trust(),
        relay_only,
    })
    .await
    .unwrap()
}

async fn ready(tunnel: &Tunnel) {
    let (done, mut wait) = tokio::sync::watch::channel(false);
    tokio::select! {
        () = tunnel.watch_relay(|state| { done.send_replace(state == RelayState::Connected); }) => {}
        _ = wait.wait_for(|done| *done) => {}
        () = tokio::time::sleep(SOON) => panic!("not at the relay"),
    }
}

/// A server that knows `device`, and what arrives at it.
async fn serving(tunnel: Tunnel, device: Key) -> (Arc<Tunnel>, mpsc::Receiver<Link>) {
    let tunnel = Arc::new(tunnel);
    let (tell, links) = mpsc::channel(8);
    let server = tunnel.clone();
    tokio::spawn(async move { server.serve(move |key| *key == device, tell).await });
    (tunnel, links)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_known_key_gets_a_stream_and_a_stranger_is_refused_both_ways_in() {
    let relay = TestRelay::start().await;
    let (home, phone, stranger) = (generate(), generate(), generate());
    let server = end(&relay, &home, false).await;
    ready(&server).await;
    let port = server
        .endpoint
        .bound_sockets()
        .iter()
        .find(|a| a.is_ipv4())
        .unwrap()
        .port();
    let (_server, mut links) = serving(server, public(&phone)).await;

    let device = end(&relay, &phone, true).await;
    let link = timeout(SOON, device.connect(&public(&home)))
        .await
        .unwrap()
        .unwrap();
    let mut out = link.open().await.unwrap();
    out.write_all(b"hello").await.unwrap();
    let arrived = links.recv().await.unwrap();
    assert_eq!(*arrived.key(), public(&phone));
    assert!(*arrived.relayed().borrow());
    let mut there = arrived.accept().await.unwrap();
    let mut said = [0; 5];
    there.read_exact(&mut said).await.unwrap();
    assert_eq!(&said, b"hello");

    // Over the relay a stranger isn't even greeted.
    let other = end(&relay, &stranger, true).await;
    assert!(
        timeout(SOON, other.connect(&public(&home)))
            .await
            .unwrap()
            .is_err()
    );
    // Straight to the UDP port it can prove its key, and is cut off at once.
    let other = end(&relay, &stranger, false).await;
    let straight = EndpointAddr::from_parts(
        EndpointId::from_bytes(&public(&home)).unwrap(),
        [TransportAddr::Ip((Ipv4Addr::LOCALHOST, port).into())],
    );
    let link = timeout(SOON, other.connect_to(straight))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        timeout(SOON, link.closed()).await.unwrap(),
        Some(Closed::Unknown as u64)
    );
    assert!(links.try_recv().is_err());

    // Cutting a live connection ends its streams.
    arrived.close(Closed::Unknown);
    assert_eq!(there.read(&mut said).await.map_err(|_| ()), Err(()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_direct_path_is_noticed() {
    let relay = TestRelay::start().await;
    let (home, phone) = (generate(), generate());
    let server = end(&relay, &home, false).await;
    ready(&server).await;
    let (_server, mut links) = serving(server, public(&phone)).await;
    let device = end(&relay, &phone, false).await;
    let _link = device.connect(&public(&home)).await.unwrap();
    let arrived = links.recv().await.unwrap();
    timeout(SOON, arrived.relayed().wait_for(|relayed| !*relayed))
        .await
        .unwrap()
        .unwrap();
}
