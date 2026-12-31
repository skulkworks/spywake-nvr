//! `spywake backup fetch`: gets the copies out of online storage, or out of a folder downloaded from it, and writes them as
//! ordinary files. It works on any computer: it needs the two keys and nothing of the server that made the copies.
use anyhow::{Context, Result, bail, ensure};
use rustix::termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr};
use std::{
    io::{self, BufRead, IsTerminal, Write},
    path::PathBuf,
};
use sw_backup::{
    age::Identity,
    fetch::{From, Got},
    s3::{Limit, Store, Target},
};

/// What `backup fetch` is told.
#[derive(clap::Args)]
pub struct Fetch {
    /// Where the events are written: a new or an existing folder. What an earlier run wrote there is left out.
    to: PathBuf,
    /// The store's address, like s3.us-west-004.backblazeb2.com.
    #[arg(long, required_unless_present = "folder", requires_all = ["bucket", "key_id"])]
    endpoint: Option<String>,
    /// The bucket.
    #[arg(long)]
    bucket: Option<String>,
    /// The storage key's ID. The key itself is asked for.
    #[arg(long)]
    key_id: Option<String>,
    /// The store's region, when its address doesn't name it.
    #[arg(long)]
    region: Option<String>,
    /// A folder downloaded from the bucket, instead of the bucket itself.
    #[arg(long, conflicts_with_all = ["endpoint", "bucket", "key_id", "region"])]
    folder: Option<PathBuf>,
    /// Only this day's events, like 2026-12-27.
    #[arg(long)]
    day: Option<jiff::civil::Date>,
}

/// Gives the terminal its echo back.
struct Quiet(rustix::termios::Termios);
impl Drop for Quiet {
    fn drop(&mut self) {
        let _ = tcsetattr(io::stdin(), OptionalActions::Now, &self.0);
        eprintln!();
    }
}

/// Asks for a key: not shown at a terminal, otherwise the next line of standard input.
fn ask(what: &str) -> Result<String> {
    let mut line = String::new();
    let _quiet = if io::stdin().is_terminal() {
        eprint!("{what}: ");
        io::stderr().flush()?;
        let before = tcgetattr(io::stdin())?;
        let mut hidden = before.clone();
        hidden.local_modes.remove(LocalModes::ECHO);
        tcsetattr(io::stdin(), OptionalActions::Now, &hidden)?;
        Some(Quiet(before))
    } else {
        None
    };
    io::stdin().lock().read_line(&mut line)?;
    let line = line.trim().to_owned();
    ensure!(
        !line.is_empty(),
        "{what} is missing: type it, or give it on standard input"
    );
    Ok(line)
}

/// Fetches, saying what it does on standard error.
pub async fn run(args: Fetch) -> Result<()> {
    let from = match (args.folder, args.endpoint, args.bucket, args.key_id) {
        (Some(folder), ..) => From::Folder(folder),
        (None, Some(endpoint), Some(bucket), Some(key_id)) => {
            let settings = sw_control::backup::check_store(sw_api::BackupPlaceSettings {
                endpoint: Some(endpoint),
                bucket: Some(bucket),
                access_key_id: Some(key_id),
                region: args.region,
                ..Default::default()
            })
            .map_err(|e| match e {
                sw_control::Error::Invalid { message, .. } => anyhow::anyhow!(message),
                e => e.into(),
            })?;
            let target: Target = super::target(&settings, ask("Storage key")?)
                .context("the store's address, bucket and key ID are needed")?;
            From::Store(Store::new(target, Limit::new(0))?)
        }
        _ => bail!("give the store with --endpoint, --bucket and --key-id, or a --folder"),
    };
    let key = Identity::parse(&ask("Backup key")?)?;
    let day = args.day.map(|day| day.to_string());
    let events = from.events(day.as_deref()).await?;
    let events: Vec<_> = events
        .iter()
        .filter(|(folder, _)| !folder.ends_with("setup-test"))
        .collect();
    ensure!(!events.is_empty(), "there are no copies there");
    let (mut written, mut unfinished, mut there, mut damaged) = (0, 0, 0, 0);
    let mut other = 0;
    for (n, (folder, files)) in events.iter().enumerate() {
        let got = match from.get(folder, files, &key, &args.to).await {
            Err(sw_backup::fetch::Error::OtherKey) => {
                other += 1;
                continue;
            }
            got => got?,
        };
        let (count, to, but) = match got {
            Got::There => {
                there += 1;
                continue;
            }
            Got::Written(to) => (&mut written, to, ""),
            Got::Unfinished(to) => (&mut unfinished, to, ", but only part of it is there"),
            Got::Damaged(to) => (&mut damaged, to, ", but some of it is damaged"),
        };
        *count += 1;
        eprintln!("{} of {}: {}{but}", n + 1, events.len(), to.display());
    }
    eprintln!(
        "{written} written, {unfinished} only in part, {there} there already, {damaged} damaged."
    );
    ensure!(
        other < events.len(),
        "this key doesn't open these copies: they were locked with another one"
    );
    if other > 0 {
        eprintln!("{other} locked with another key: run this again with that one.");
    }
    ensure!(damaged == 0, "some events couldn't be opened completely");
    Ok(())
}
