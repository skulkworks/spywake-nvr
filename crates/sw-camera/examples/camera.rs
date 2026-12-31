//! Run with no arguments for the command syntax. Provide credentials through the environment.
use serde::Serialize;
use std::{
    io::{self, Read},
    net::SocketAddr,
    time::Duration,
};
use sw_camera::{
    Error, Login, Result,
    device::Camera,
    discover::{self, Scan},
    plan::{self, Context, Executor, Fleet, Target},
    settings::Settings,
};
use uuid::Uuid;
fn print(v: &impl Serialize) -> Result<()> {
    serde_json::to_writer_pretty(io::stdout().lock(), v).map_err(|_| Error::Storage)?;
    println!();
    Ok(())
}
fn stdin() -> Result<String> {
    let mut s = String::new();
    io::stdin()
        .take(1024 * 1024)
        .read_to_string(&mut s)
        .map_err(|_| Error::Invalid)?;
    Ok(s)
}
fn arg(a: &[String], i: usize) -> Result<&str> {
    a.get(i).map(String::as_str).ok_or(Error::Invalid)
}
#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
fn rtsp_ports(args: impl IntoIterator<Item = String>) -> Result<(Vec<String>, Vec<u16>)> {
    let mut remaining = Vec::new();
    let mut ports = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--rtsp-port" {
            let port: std::num::NonZeroU16 = args
                .next()
                .ok_or(Error::Invalid)?
                .parse()
                .map_err(|_| Error::Invalid)?;
            ports.push(port.get());
        } else {
            remaining.push(arg);
        }
    }
    Ok((remaining, ports))
}
async fn run() -> Result<()> {
    let (mut a, ports) = rtsp_ports(std::env::args().skip(1))?;
    let basic = a.iter().any(|v| v == "--allow-basic");
    let trace = a.iter().any(|v| v == "--trace");
    a.retain(|v| v != "--allow-basic" && v != "--trace");
    if a.is_empty() {
        eprintln!(
            "discover [--multicast-only | LOOPBACK_WS_SOCKET]\nprobe IP:PORT [SECONDS]\nplan IP:PORT PROFILE < desired.json\napply IP:PORT [--real-camera] < review.json\nUse --trace for redacted camera HTTP and RTSP steps on stderr. Use --rtsp-port PORT for each additional RTSP port approved for this camera. Use --allow-basic to permit Basic on the selected camera. Set CAMERA_USERNAME and CAMERA_PASSWORD for authenticated operations."
        );
        return Ok(());
    }
    if a[0] == "discover" {
        let mut opts = Scan::default();
        if let Ok(hosts) = std::env::var("CAMERA_DISCOVERY_HOSTS") {
            opts.allowed = Some(
                hosts
                    .split(',')
                    .map(|s| s.parse().map_err(|_| Error::Invalid))
                    .collect::<Result<_>>()?,
            );
        }
        if let Some(s) = a.get(1) {
            if s == "--multicast-only" {
                opts.subnets.clear();
            } else {
                let ws: SocketAddr = s.parse().map_err(|_| Error::Invalid)?;
                if !ws.ip().is_loopback() {
                    return Err(Error::Invalid);
                }
                opts.ws = Some(ws);
                opts.bonjour = false;
            }
        }
        if a.len() == 1 {
            opts.subnets = discover::local_subnets()?;
        }
        let (tx, rx) = tokio::sync::watch::channel(false);
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = tx.send(true);
        });
        return print(&discover::discover(&opts, rx, |_| {}).await?);
    }
    let addr: SocketAddr = arg(&a, 1)?.parse().map_err(|_| Error::Invalid)?;
    guard(&a, addr)?;
    if !matches!(a[0].as_str(), "probe" | "plan" | "apply") {
        return Err(Error::Invalid);
    }
    let login = Login::new(
        std::env::var("CAMERA_USERNAME").map_err(|_| Error::Invalid)?,
        std::env::var("CAMERA_PASSWORD").map_err(|_| Error::Invalid)?,
    );
    let login = if trace {
        login.trace_to_stderr()
    } else {
        login
    };
    let camera = Camera::connect(addr, if basic { login.allow_basic() } else { login }, None)
        .await?
        .with_approved_rtsp_ports(&ports);
    if a[0] == "probe" {
        let secs = a
            .get(2)
            .map(|s| s.parse())
            .transpose()
            .map_err(|_| Error::Invalid)?
            .unwrap_or(12);
        return print(&camera.probe(Duration::from_secs(secs)).await?);
    }
    // Bind the reviewed example to this exact socket. The server uses durable database IDs.
    use sha1::{Digest, Sha1};
    let mut digest = Sha1::new();
    digest.update(Uuid::NAMESPACE_URL.as_bytes());
    digest.update(addr.to_string());
    let bytes: [u8; 16] = digest.finalize()[..16]
        .try_into()
        .map_err(|_| Error::Invalid)?;
    let id = uuid::Builder::from_sha1_bytes(bytes).into_uuid();
    let fleet = Fleet::from([(
        id,
        Target {
            context: Context {
                version: 1,
                inherited: Settings::new(),
            },
            driver: &camera,
        },
    )]);
    if a[0] == "plan" {
        let desired = serde_json::from_str(&stdin()?).map_err(|_| Error::Invalid)?;
        return print(&plan::preview(&fleet, &[(id, arg(&a, 2)?.to_owned())], &desired).await?);
    }
    let review = serde_json::from_str(&stdin()?).map_err(|_| Error::Invalid)?;
    print(
        &Executor
            .apply(&review, &fleet, Duration::from_secs(12), |_| {})
            .await?,
    )
}

fn guard(a: &[String], addr: SocketAddr) -> Result<()> {
    if a[0] == "apply" && !addr.ip().is_loopback() && !a.iter().any(|v| v == "--real-camera") {
        return Err(Error::Invalid);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeatable_rtsp_port_preserves_positional_arguments() {
        let args = [
            "probe",
            "--rtsp-port",
            "8554",
            "127.0.0.1:80",
            "3",
            "--rtsp-port",
            "9554",
        ];
        let (remaining, ports) = rtsp_ports(args.map(str::to_owned)).unwrap();
        assert_eq!(remaining, ["probe", "127.0.0.1:80", "3"]);
        assert_eq!(ports, [8554, 9554]);
        for value in ["0", "65536", "invalid"] {
            assert_eq!(
                rtsp_ports(["--rtsp-port", value].map(str::to_owned)),
                Err(Error::Invalid)
            );
        }
        assert_eq!(rtsp_ports(["--rtsp-port".to_owned()]), Err(Error::Invalid));
    }
    #[test]
    fn apply_requires_explicit_override_outside_loopback() {
        for (socket, needs_override) in [
            ("127.0.0.1:1", false),
            ("[::1]:1", false),
            ("192.0.2.1:1", true),
            ("[::ffff:127.0.0.1]:1", true),
            ("0.0.0.0:1", true),
        ] {
            let addr = socket.parse().unwrap();
            let mut args = vec!["apply".into(), socket.into()];
            assert_eq!(guard(&args, addr).is_err(), needs_override);
            args.push("--real-camera".into());
            assert!(guard(&args, addr).is_ok());
        }
    }
}
