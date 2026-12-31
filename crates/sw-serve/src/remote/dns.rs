//! Asks the name servers of our names whether they have a new record yet. They are asked directly: a resolver in
//! between would remember for minutes that there was none.

use super::NAMES_DOMAIN;
use simple_dns::{CLASS, Name, Packet, PacketFlag, Question, TYPE, rdata::RData};
use std::{
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    time::{sleep, timeout},
};

/// The name servers the domain is delegated to. If it moves, these no longer get the records, and `everywhere` takes
/// its whole limit, as it does where port 53 is blocked.
const SERVERS: [&str; 4] = [
    "ns-782.awsdns-33.net",
    "ns-351.awsdns-43.com",
    "ns-1184.awsdns-20.org",
    "ns-1762.awsdns-28.co.uk",
];
const EVERY: Duration = Duration::from_secs(2);
const ANSWER: Duration = Duration::from_secs(2);

pub(super) enum Record {
    Address(Ipv4Addr),
    Texts(Vec<String>),
}

/// Waits until every name server has the record at `label` in our domain. False when that takes longer than `limit`.
pub(super) async fn everywhere(label: &str, record: Record, limit: Duration) -> bool {
    timeout(limit, async {
        let mut servers = Vec::new();
        for name in SERVERS {
            let Some(server) = tokio::net::lookup_host((name, 53))
                .await
                .ok()
                .and_then(|mut found| found.find(SocketAddr::is_ipv4))
            else {
                return std::future::pending().await;
            };
            servers.push(server);
        }
        all_have(&servers, &format!("{label}.{NAMES_DOMAIN}"), &record, EVERY).await;
    })
    .await
    .is_ok()
}

pub(super) async fn all_have(servers: &[SocketAddr], name: &str, record: &Record, every: Duration) {
    for server in servers {
        while !has(*server, name, record).await {
            sleep(every).await;
        }
    }
}

async fn has(server: SocketAddr, name: &str, record: &Record) -> bool {
    timeout(ANSWER, ask(server, name, record))
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

async fn ask(server: SocketAddr, name: &str, record: &Record) -> Option<bool> {
    let id = u16::from_be_bytes(uuid::Uuid::new_v4().as_bytes()[..2].try_into().ok()?);
    let mut query = Packet::new_query(id);
    let kind = match record {
        Record::Address(_) => TYPE::A,
        Record::Texts(_) => TYPE::TXT,
    };
    query.questions.push(Question::new(
        Name::new(name).ok()?,
        kind.into(),
        CLASS::IN.into(),
        false,
    ));
    let any: SocketAddr = (Ipv4Addr::UNSPECIFIED, 0).into();
    let socket = UdpSocket::bind(any).await.ok()?;
    // Only this server's packets reach the socket from here on.
    socket.connect(server).await.ok()?;
    socket.send(&query.build_bytes_vec().ok()?).await.ok()?;
    let mut buffer = [0; 4096];
    let length = socket.recv(&mut buffer).await.ok()?;
    let answer = Packet::parse(&buffer[..length]).ok()?;
    // An answer without this flag comes from a resolver that a router put in between.
    if answer.id() != id || !answer.has_flags(PacketFlag::AUTHORITATIVE_ANSWER) {
        return None;
    }
    let mut texts = Vec::new();
    let mut addresses = Vec::new();
    for found in answer.answers {
        match found.rdata {
            RData::A(found) => addresses.push(Ipv4Addr::from(found.address)),
            RData::TXT(found) => texts.push(String::try_from(found).ok()?),
            _ => {}
        }
    }
    Some(match record {
        Record::Address(address) => addresses == [*address],
        Record::Texts(wanted) => wanted.iter().all(|text| texts.contains(text)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use simple_dns::{ResourceRecord, rdata::TXT};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    const NAME: &str = "_acme-challenge.abcdefgh23.spywake.me";

    /// A name server that has the record from its third question on, and how often it was asked.
    async fn server(authoritative: bool) -> (SocketAddr, Arc<AtomicUsize>) {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        tokio::spawn(async move {
            let mut buffer = [0; 512];
            while let Ok((length, from)) = socket.recv_from(&mut buffer).await {
                let query = Packet::parse(&buffer[..length]).unwrap();
                assert!(!query.has_flags(PacketFlag::RECURSION_DESIRED));
                assert_eq!(query.questions[0].qname.to_string(), NAME);
                let mut answer = Packet::new_reply(query.id());
                if authoritative {
                    answer.set_flags(PacketFlag::AUTHORITATIVE_ANSWER);
                }
                let times = count.fetch_add(1, Ordering::SeqCst) + 1;
                for text in ["an older value", "the value"] {
                    if text == "an older value" || times >= 3 {
                        answer.answers.push(ResourceRecord::new(
                            Name::new_unchecked(NAME),
                            CLASS::IN,
                            60,
                            RData::TXT(TXT::new().with_string(text).unwrap()),
                        ));
                    }
                }
                let bytes = answer.build_bytes_vec().unwrap();
                socket.send_to(&bytes, from).await.unwrap();
            }
        });
        (address, asked)
    }

    #[tokio::test]
    async fn waits_until_every_name_server_has_the_record() {
        let record = Record::Texts(vec!["the value".into()]);
        let every = Duration::from_millis(5);
        let (first, first_asked) = server(true).await;
        let (second, second_asked) = server(true).await;
        all_have(&[first, second], NAME, &record, every).await;
        for asked in [first_asked, second_asked] {
            assert_eq!(asked.load(Ordering::SeqCst), 3);
        }
        // A resolver in between has it too, but it doesn't speak for the name servers.
        let (resolver, asked) = server(false).await;
        let servers = [resolver];
        let waiting = all_have(&servers, NAME, &record, every);
        assert!(timeout(Duration::from_millis(300), waiting).await.is_err());
        assert!(asked.load(Ordering::SeqCst) > 3);
    }
}
