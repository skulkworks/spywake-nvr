//! Pulling a model package from the download host: only what the catalogue lists, over
//! anonymous HTTPS, staged beside the models and installed through `models install`'s own end.
use super::catalogue::{Catalogue, Entry, LINUX_ONNX, OsVersion};
use super::ustar;
use crate::analysis::models::{self as installed, Expected, Install};
use anyhow::anyhow;
use sha2::Digest;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The only name the client gives the host.
const USER_AGENT: &str = "spywake";
/// Space the download leaves free beyond twice the archive.
const SPARE: u64 = 1 << 30;
/// How often a pull waiting for another's lock on its package asks again.
const LOCK_POLL: Duration = Duration::from_millis(100);
/// How many times one pull asks again after a transfer that broke with progress made.
const RESUMES: u32 = 5;
/// What the archive of a search package holds.
const SEARCH_TOP: [&str; 4] = [
    "manifest.json",
    sw_vision::SEARCH_PARTS[0],
    sw_vision::SEARCH_PARTS[1],
    sw_vision::SEARCH_PARTS[2],
];
/// The top-level entries the archive of `entry` may hold.
fn top(entry: &Entry) -> &'static [&'static str] {
    if entry.kind == sw_vision::SEARCH {
        &SEARCH_TOP
    } else if entry.kind == sw_vision::enhance::ENHANCE {
        &[
            "manifest.json",
            "model.mlmodelc",
            sw_vision::enhance::NOTICE,
        ]
    } else if entry.platform == LINUX_ONNX {
        &[
            "manifest.json",
            "classes.toml",
            sw_vision::ONNX_FP16,
            sw_vision::ONNX_FP32,
        ]
    } else {
        &["manifest.json", "classes.toml", "model.mlmodelc"]
    }
}

/// Where packages are downloaded from.
#[derive(Clone, Debug)]
pub struct Source {
    /// The base address; each archive is at its entry's path under it. Must end with `/`.
    pub base: url::Url,
    /// The roots the client trusts.
    pub roots: Roots,
}

/// The certificate roots the download client trusts.
#[derive(Clone, Debug)]
pub enum Roots {
    /// The system's, as `sw-notify` and `sw-camera` use them: the real host.
    System,
    /// Only these PEM certificates: a test host.
    Only(Vec<String>),
}

impl Source {
    /// The real host ([`super::catalogue::MODELS_BASE`]) with the system's roots.
    pub fn real() -> anyhow::Result<Source> {
        Ok(Source {
            base: url::Url::parse(super::catalogue::MODELS_BASE)?,
            roots: Roots::System,
        })
    }
}

/// What the pull needs to know of the machine.
#[derive(Clone, Debug)]
pub struct Machine {
    /// The package platform this build runs ([`super::catalogue::this_platform`]).
    pub platform: Option<String>,
    /// The macOS version, when known.
    pub os: Option<OsVersion>,
}

impl Machine {
    /// This machine.
    pub fn this() -> Machine {
        Machine {
            platform: super::catalogue::this_platform().map(str::to_owned),
            os: os_version(),
        }
    }
}

/// What a pull did.
#[derive(Debug, PartialEq, Eq)]
pub enum Pulled {
    /// The package was downloaded and installed as `name@version`.
    Installed(String),
    /// The package was already installed as `name@version` (by [`already`]'s rule); nothing was downloaded.
    AlreadyInstalled(String),
}

/// What kind of failure stopped a pull, which decides when the server tries again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The package cannot be used by this binary on this machine (not in the catalogue for this platform, or a newer
    /// `min_os`): another binary or macOS is needed. Nothing was requested.
    Unsuitable,
    /// The transfer failed or was not possible now (the host could not be reached or answered an error, too little
    /// free space, a local error); a part file is kept for the next pull to resume.
    Transfer,
    /// The host has no such archive: it answers 404. The catalogue is ahead of what was uploaded. Nothing is kept.
    Absent,
    /// What was downloaded, or what is installed in its place, failed a pin or a check; nothing is kept.
    Refused,
    /// The pull was told to stop; a part file is kept for a later pull in this run to resume.
    Cancelled,
}

/// Why a pull did not install: its kind and a one-line reason.
#[derive(Debug)]
pub struct PullError {
    /// What kind of failure it was.
    pub kind: Kind,
    message: String,
}

impl std::fmt::Display for PullError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PullError {}

impl PullError {
    /// A failure of `kind` for `message`.
    pub fn new(kind: Kind, message: impl std::fmt::Display) -> PullError {
        PullError {
            kind,
            message: message.to_string(),
        }
    }
}

fn error(kind: Kind, message: impl std::fmt::Display) -> PullError {
    PullError::new(kind, message)
}

/// Where [`pull_with`] calls its test seam.
#[derive(Debug)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum Seam {
    /// Another pull holds this package's lock; this one waits for it.
    Waiting,
    /// The package is unpacked and checked; the rename into place is next.
    Renaming,
}

/// Pulls `name` (at `version`, or the catalogue's newest for this platform) from `source` into `<data>/models/`, as
/// it says:
///
/// 1. The package must be in `catalogue` for the machine's platform, and its `min_os`, if it has one, no newer than the
///    machine's macOS; both are checked before any request.
/// 2. Under an exclusive lock on `<data>/models/.staging/<platform>@<name>@<version>.lock`, so the command line and the
///    server never fetch one package twice at once, a package already installed by [`already`]'s rule ends the pull
///    with nothing downloaded; anything else at its path is refused.
/// 3. With free space for twice the archive plus 1 GiB, the archive is fetched into `<...>.tar.part` beside the lock,
///    opened once without following a link, resuming from its length with `Range`: a `206` must cover exactly the
///    rest of the archive, and an answer of `200` starts over; a `206` that does not, or a `416`, discards the part and
///    asks once more for the whole archive. Nothing past the catalogue's `size` is accepted.
/// 4. Its length must equal `size` and its SHA-256 the pinned `sha256`; it is unpacked into a fresh directory under
///    `.staging/` (only regular files and directories, no absolute path or `..`, no more than `size` bytes in all);
///    `load_package` checks the package's hash and licence, and its manifest's name, version, hash and licence must
///    be the catalogue's; then it is renamed into `<data>/models/<name>/<version>/` through `models install`'s own end.
///
/// The part file and the unpacked directory are removed after an install, a refusal or an "already installed"; a
/// transfer that fails or is cancelled leaves the part file for the next pull to resume. Blocking: it runs the download
/// on a runtime of its own, so call it from a thread that is not running async tasks. The caller then has the
/// installed models scanned again.
pub fn pull(
    data: &Path,
    catalogue: &Catalogue,
    source: &Source,
    machine: &Machine,
    name: &str,
    version: Option<&str>,
) -> Result<Pulled, PullError> {
    let never = AtomicBool::new(false);
    pull_with(
        data,
        catalogue,
        source,
        machine,
        name,
        version,
        &never,
        &mut |_| {},
    )
}

/// [`pull`], stopping with [`Kind::Cancelled`] once `cancel` is set (it is looked at while waiting for another pull's
/// lock on the package, between reads, while waiting for the host, and just before the rename), with `seam` called at each [`Seam`] (a test's seam).
#[allow(clippy::too_many_arguments)]
pub fn pull_with(
    data: &Path,
    catalogue: &Catalogue,
    source: &Source,
    machine: &Machine,
    name: &str,
    version: Option<&str>,
    cancel: &AtomicBool,
    seam: &mut dyn FnMut(Seam),
) -> Result<Pulled, PullError> {
    let platform = machine.platform.as_deref().ok_or_else(|| {
        error(
            Kind::Unsuitable,
            "no model packages are published for this kind of machine",
        )
    })?;
    let entry = catalogue
        .find(platform, name, version)
        .ok_or_else(|| match version {
            Some(version) => error(
                Kind::Unsuitable,
                format!("{name}@{version} is not in this server's model catalogue for {platform}"),
            ),
            None => error(
                Kind::Unsuitable,
                format!("{name} is not in this server's model catalogue for {platform}"),
            ),
        })?;
    let key = entry.key();
    if let Some(min_os) = &entry.min_os {
        check_os(&key, min_os, machine)?;
    }
    let models = data.join("models");
    let staging = models.join(".staging");
    let local = |e: anyhow::Error| error(Kind::Refused, format!("{key} is refused: {e:#}"));
    installed::real_dir_made(&models).map_err(local)?;
    installed::real_dir_made(&staging).map_err(local)?;
    let stem = stem(entry);
    let lock = StagingLock::acquire(&staging.join(format!("{stem}.lock")), cancel, seam)
        .map_err(|e| error(Kind::Transfer, format!("downloading {key}: {e:#}")))?
        .ok_or_else(|| error(Kind::Cancelled, format!("the pull of {key} was stopped")))?;
    let part = staging.join(format!("{stem}.tar.part"));
    let unpacked = staging.join(format!("{stem}.unpack"));
    let outcome = fetch_and_install(
        data, entry, source, &staging, &part, &unpacked, cancel, seam,
    );
    let _ = std::fs::remove_dir_all(&unpacked);
    if !matches!(outcome, Err(Failure::Transfer(_) | Failure::Cancelled)) {
        let _ = std::fs::remove_file(&part);
    }
    lock.release();
    match outcome {
        Ok(Install::Installed(key)) => Ok(Pulled::Installed(key)),
        Ok(Install::AlreadyInstalled(key)) => Ok(Pulled::AlreadyInstalled(key)),
        Err(Failure::Transfer(e)) => {
            Err(error(Kind::Transfer, format!("downloading {key}: {e:#}")))
        }
        Err(Failure::Absent) => Err(error(
            Kind::Absent,
            format!("downloading {key}: the host answered 404"),
        )),
        Err(Failure::Refused(e)) => Err(error(Kind::Refused, format!("{key} is refused: {e:#}"))),
        Err(Failure::Cancelled) => Err(error(
            Kind::Cancelled,
            format!("the pull of {key} was stopped"),
        )),
    }
}

/// What the names of a pull's files in `.staging/` begin with. `@` joins them: neither a name nor a version may hold one, so
/// each package has its own files.
fn stem(entry: &Entry) -> String {
    format!("{}@{}@{}", entry.platform, entry.name, entry.version)
}

/// How much of `entry`'s archive a pull has fetched so far, in percent.
pub fn percent(data: &Path, entry: &Entry) -> u8 {
    let part = format!("{}.tar.part", stem(entry));
    let part = data.join("models").join(".staging").join(part);
    let have = std::fs::symlink_metadata(part).map_or(0, |m| m.len());
    u8::try_from(have.min(entry.size).saturating_mul(100) / entry.size.max(1)).unwrap_or(100)
}

/// Refuses a package for a newer macOS than the machine's.
fn check_os(key: &str, min_os: &str, machine: &Machine) -> Result<(), PullError> {
    // Only a catalogue checked by `Catalogue::parse` reaches here, so `min_os` parses.
    let min_os = OsVersion::parse(min_os).ok_or_else(|| {
        error(
            Kind::Unsuitable,
            format!("{key}: the catalogue's min_os {min_os:?} is not a version"),
        )
    })?;
    match &machine.os {
        Some(os) if *os >= min_os => Ok(()),
        Some(os) => Err(error(
            Kind::Unsuitable,
            format!("{key} needs macOS {min_os} or later; this Mac runs macOS {os}"),
        )),
        None => Err(error(
            Kind::Unsuitable,
            format!(
                "{key} needs macOS {min_os} or later, and this machine's macOS version is unknown"
            ),
        )),
    }
}

/// Why a pull stopped after its lock: a transfer that may go better next time, or a cancelled one, keeps its part
/// file; a refusal loses it.
enum Failure {
    Transfer(anyhow::Error),
    Absent,
    Refused(anyhow::Error),
    Cancelled,
}

fn refused(e: impl Into<anyhow::Error>) -> Failure {
    Failure::Refused(e.into())
}

fn transfer(e: impl Into<anyhow::Error>) -> Failure {
    Failure::Transfer(e.into())
}

/// Steps 2 to 4 of [`pull`], under the lock.
#[allow(clippy::too_many_arguments)]
fn fetch_and_install(
    data: &Path,
    entry: &Entry,
    source: &Source,
    staging: &Path,
    part: &Path,
    unpacked: &Path,
    cancel: &AtomicBool,
    seam: &mut dyn FnMut(Seam),
) -> Result<Install, Failure> {
    // Checked under the lock: another pull may have installed it while this one waited, and a stale part goes with
    // this pull's own exit.
    if let Some(key) = already(data, entry).map_err(refused)? {
        return Ok(Install::AlreadyInstalled(key));
    }
    let free = fs2::available_space(staging).map_err(|e| {
        transfer(anyhow!(
            "reading the free space in {}: {e}",
            staging.display()
        ))
    })?;
    let needed = entry.size.saturating_mul(2).saturating_add(SPARE);
    if free < needed {
        return Err(transfer(anyhow!(
            "the download needs {needed} bytes free in {} (twice the archive plus 1 GiB); {free} are free",
            staging.display()
        )));
    }
    let url = source
        .base
        .join(&entry.path)
        .map_err(|e| refused(anyhow!("the archive's address: {e}")))?;
    let mut file =
        open_part(part).map_err(|e| transfer(anyhow!("opening {}: {e}", part.display())))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(transfer)?;
    runtime.block_on(download(&mut file, &url, entry.size, source, cancel))?;
    // Step 4, on the same handle: the archive's length and SHA-256, then its unpacking, the package's own checks and
    // the install.
    let reading = |e: std::io::Error| refused(anyhow!("reading the archive: {e}"));
    let length = file.metadata().map_err(reading)?.len();
    if length != entry.size {
        return Err(refused(anyhow!(
            "the archive is {length} bytes where the catalogue gives {}",
            entry.size
        )));
    }
    let sha256 = hash(&mut file).map_err(reading)?;
    if sha256 != entry.sha256 {
        return Err(refused(anyhow!(
            "the archive's SHA-256 is {sha256} where the catalogue gives {}",
            entry.sha256
        )));
    }
    file.rewind().map_err(reading)?;
    let _ = std::fs::remove_dir_all(unpacked);
    std::fs::create_dir(unpacked)
        .map_err(|e| refused(anyhow!("making {}: {e}", unpacked.display())))?;
    ustar::unpack(
        std::io::BufReader::new(&file),
        unpacked,
        top(entry),
        entry.size,
    )
    .map_err(refused)?;
    let manifest = installed::read_own(&unpacked.join("manifest.json"))
        .map_err(|e| refused(anyhow!("the archive's manifest.json: {e}")))?;
    let expected = Expected {
        kind: &entry.kind,
        name: &entry.name,
        version: &entry.version,
        package_sha256: &entry.package_sha256,
        licence: &entry.licence,
    };
    let stop = || cancel.load(Ordering::Acquire);
    let installing = installed::install_staged(
        data,
        unpacked,
        &manifest,
        Some(&expected),
        |e| anyhow!("the package is not usable: {e}"),
        &mut |s: installed::Seam<'_>| {
            if let installed::Seam::Renaming = s {
                seam(Seam::Renaming)
            }
        },
        &stop,
    );
    match installing {
        Ok(done) => Ok(done),
        Err(_) if stop() => Err(Failure::Cancelled),
        Err(e) => Err(refused(e)),
    }
}

/// The package installed as the entry's name and version, by the one rule for "already installed": `identify_package`
/// passes on the installed copy (its files hash to its manifest's hash and its licence is allowed), and that
/// manifest's name, version, package hash and licence are the catalogue entry's. `Some(name@version)` then; `None`
/// when nothing is there; anything else at that path is refused.
fn already(data: &Path, entry: &Entry) -> anyhow::Result<Option<String>> {
    let models = data.join("models");
    if !installed::real_dir(&models)? || !installed::real_dir(&models.join(&entry.name))? {
        return Ok(None);
    }
    let target = models.join(&entry.name).join(&entry.version);
    if !installed::real_dir(&target)? {
        return Ok(None);
    }
    match sw_vision::identify_package(&target) {
        Ok(m)
            if m.kind == entry.kind
                && m.name == entry.name
                && m.version == entry.version
                && m.package_sha256 == entry.package_sha256
                && m.licence == entry.licence =>
        {
            Ok(Some(entry.key()))
        }
        _ => anyhow::bail!(
            "another package is installed as {} in {}; remove that directory first",
            entry.key(),
            target.display()
        ),
    }
}

/// Opens the part file at `part` without following a link, and keeps it only when the handle opened is a regular file
/// with no other name; anything else at that path (a link, a hard link to a file elsewhere, a special file) is
/// removed, as an entry and never through it, and a fresh part made. Every later step uses this one handle.
fn open_part(part: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    for _ in 0..2 {
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(part);
        match opened {
            Ok(file) => {
                let meta = file.metadata()?;
                if meta.is_file() && meta.nlink() == 1 {
                    return Ok(file);
                }
            }
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {}
            Err(e) => return Err(e),
        }
        std::fs::remove_file(part)?;
    }
    Err(std::io::Error::other("the part file could not be made"))
}

/// `fut`, unless `cancel` is set first: it is looked at every 50 ms while `fut` waits.
async fn until_cancelled<T>(
    cancel: &AtomicBool,
    fut: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::pin!(fut);
    loop {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        tokio::select! {
            out = &mut fut => return Some(out),
            _ = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }
}

/// `Content-Range: bytes <start>-<end>/<total>` as three numbers: exactly one such header, each field ASCII digits
/// only (no sign, no spaces); `None` for anything else.
fn content_range(response: &reqwest::Response) -> Option<(u64, u64, u64)> {
    let mut values = response
        .headers()
        .get_all(reqwest::header::CONTENT_RANGE)
        .iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    let number = |field: &str| -> Option<u64> {
        if field.is_empty() || !field.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        field.parse().ok()
    };
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((number(start)?, number(end)?, number(total)?))
}

/// Fetches the archive at `url` into the part `file`, resuming from its length, until it holds `size` bytes. A
/// transfer that breaks after some progress is resumed at once, up to [`RESUMES`] times. A `206` must be exactly
/// `bytes <length>-<size - 1>/<size>`; one that is not, or a `416`, empties the part and asks once more without
/// `Range`. The body is counted, so nothing past what the answer promised (the rest of `size`) is accepted, whether or
/// not it gave a length.
async fn download(
    file: &mut std::fs::File,
    url: &url::Url,
    size: u64,
    source: &Source,
    cancel: &AtomicBool,
) -> Result<(), Failure> {
    let client = client(source).map_err(refused)?;
    let writing = |e: std::io::Error| transfer(anyhow!("writing the part file: {e}"));
    let mut resumes = 0;
    let mut restarted = false;
    loop {
        let mut have = file.metadata().map_err(writing)?.len();
        if have > size {
            // Longer than the archive can be: not a part of it.
            file.set_len(0).map_err(writing)?;
            have = 0;
        }
        if have == size {
            return Ok(());
        }
        let mut request = client.get(url.clone());
        if have > 0 {
            request = request.header(reqwest::header::RANGE, format!("bytes={have}-"));
        }
        let mut response = until_cancelled(cancel, request.send())
            .await
            .ok_or(Failure::Cancelled)?
            .map_err(|e| transfer(anyhow!("{}", plain(&e))))?;
        let status = response.status().as_u16();
        let whole_range = (have, size - 1, size);
        match status {
            206 if have > 0 && content_range(&response) == Some(whole_range) => {
                file.seek(std::io::SeekFrom::End(0)).map_err(writing)?;
            }
            206 | 416 if have > 0 => {
                if restarted {
                    return Err(refused(anyhow!(
                        "the host answered {status} to a resume again after a fresh start"
                    )));
                }
                restarted = true;
                eprintln!("the host answered {status} to a resume from byte {have}; starting over");
                file.set_len(0).map_err(writing)?;
                continue;
            }
            200 => {
                file.set_len(0).map_err(writing)?;
                file.seek(std::io::SeekFrom::Start(0)).map_err(writing)?;
                have = 0;
            }
            404 => return Err(Failure::Absent),
            status => return Err(transfer(anyhow!("the host answered {status}"))),
        }
        let promised = size - have;
        if response
            .content_length()
            .is_some_and(|length| length > promised)
        {
            return Err(refused(anyhow!(
                "the host's archive is longer than the catalogue's {size} bytes"
            )));
        }
        let start = have;
        let broke = loop {
            let Some(next) = until_cancelled(cancel, response.chunk()).await else {
                let _ = file.flush();
                return Err(Failure::Cancelled);
            };
            match next {
                Ok(Some(chunk)) => {
                    let len = chunk.len() as u64;
                    if have.saturating_add(len) > size {
                        return Err(refused(anyhow!(
                            "the host's archive is longer than the catalogue's {size} bytes"
                        )));
                    }
                    file.write_all(&chunk).map_err(writing)?;
                    have += len;
                }
                Ok(None) => break None,
                Err(e) => break Some(plain(&e)),
            }
        };
        file.flush().map_err(writing)?;
        match broke {
            None if have == size => return Ok(()),
            // A whole answer that ends short: the host's archive is not the catalogue's.
            None => {
                return Err(refused(anyhow!(
                    "the host's archive is shorter than the catalogue's {size} bytes"
                )));
            }
            Some(why) if have > start && resumes < RESUMES => {
                resumes += 1;
                eprintln!("the download broke at {have} of {size} bytes ({why}); resuming");
            }
            Some(why) => {
                return Err(transfer(anyhow!(
                    "the download broke at {have} of {size} bytes: {why}"
                )));
            }
        }
    }
}

/// The download client: anonymous HTTPS only, `User-Agent: spywake`, no cookies, no proxy, no redirects and no
/// retries, trusting `source`'s roots. It sends no header but Host, User-Agent, Accept and, when resuming, Range.
fn client(source: &Source) -> anyhow::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60));
    if let Roots::Only(pems) = &source.roots {
        builder = builder.tls_built_in_root_certs(false);
        for pem in pems {
            let root = reqwest::Certificate::from_pem(pem.as_bytes())
                .map_err(|e| anyhow!("a trusted root certificate: {e}"))?;
            builder = builder.add_root_certificate(root);
        }
    }
    builder
        .build()
        .map_err(|e| anyhow!("making the download client: {e}"))
}

/// A transfer error and its causes in one line.
fn plain(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// The SHA-256 of what `file` holds from its start, lowercase hex.
fn hash(file: &mut std::fs::File) -> std::io::Result<String> {
    file.rewind()?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// An exclusive lock on a file in `.staging/`, which its holder removes before letting go. Taking it checks after the
/// lock that the path still names the file locked, so a holder that removed it meanwhile is not mistaken for no one.
struct StagingLock {
    file: std::fs::File,
    path: PathBuf,
}

impl StagingLock {
    /// Waits for the lock at `path`, calling `seam` once when another holds it. It asks again every
    /// [`LOCK_POLL`] and gives up with `None` once `cancel` is set, so a pull waiting behind another can be stopped.
    fn acquire(
        path: &Path,
        cancel: &AtomicBool,
        seam: &mut dyn FnMut(Seam),
    ) -> anyhow::Result<Option<StagingLock>> {
        let mut waited = false;
        loop {
            let file = open_lock(path)?;
            match file.try_lock() {
                Ok(()) => {
                    if still_named(path, &file) {
                        return Ok(Some(StagingLock {
                            file,
                            path: path.to_owned(),
                        }));
                    }
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    if !waited {
                        waited = true;
                        seam(Seam::Waiting);
                    }
                    if cancel.load(Ordering::Acquire) {
                        return Ok(None);
                    }
                    std::thread::sleep(LOCK_POLL);
                }
                Err(std::fs::TryLockError::Error(e)) => {
                    return Err(anyhow!("locking {}: {e}", path.display()));
                }
            }
        }
    }

    /// The lock at `path` when no one holds it; `None` when another does.
    fn try_acquire(path: &Path) -> anyhow::Result<Option<StagingLock>> {
        loop {
            let file = open_lock(path)?;
            match file.try_lock() {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
                Err(std::fs::TryLockError::Error(e)) => {
                    return Err(anyhow!("locking {}: {e}", path.display()));
                }
            }
            if still_named(path, &file) {
                return Ok(Some(StagingLock {
                    file,
                    path: path.to_owned(),
                }));
            }
        }
    }

    /// Removes the lock file, then lets go.
    fn release(self) {
        let _ = std::fs::remove_file(&self.path);
        drop(self.file);
    }
}

fn open_lock(path: &Path) -> anyhow::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| anyhow!("opening the lock {}: {e}", path.display()))
}

/// Whether `path` still names the file `file` has open.
fn still_named(path: &Path, file: &std::fs::File) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::symlink_metadata(path), file.metadata()) {
        (Ok(named), Ok(open)) => named.dev() == open.dev() && named.ino() == open.ino(),
        _ => false,
    }
}

/// Removes what earlier pulls left in `<data>/models/.staging/` (run at every start): for each package's files, it
/// takes that package's lock first (making the lock file if there is none) and removes them only while it holds it. A
/// pull running now (the command line's, beside a starting server) holds its lock, and its files are left alone,
/// whatever the listing showed.
pub fn clean_staging(data: &Path) {
    clean_staging_with(data, &mut || {})
}

/// [`clean_staging`], calling `listed` once the directory is listed (a test's seam).
pub(super) fn clean_staging_with(data: &Path, listed: &mut dyn FnMut()) {
    let staging = data.join("models").join(".staging");
    // Only a real directory: a link there is never followed (and a pull refuses it).
    if !installed::real_dir(&data.join("models")).unwrap_or(false)
        || !installed::real_dir(&staging).unwrap_or(false)
    {
        return;
    }
    let Ok(listing) = std::fs::read_dir(&staging) else {
        return;
    };
    let names: Vec<String> = listing
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    listed();
    let stem = |name: &str| -> String {
        [".lock", ".tar.part", ".unpack"]
            .iter()
            .find_map(|suffix| name.strip_suffix(suffix))
            .unwrap_or(name)
            .to_owned()
    };
    let stems: std::collections::BTreeSet<String> = names.iter().map(|n| stem(n)).collect();
    for each in stems {
        let lock = match StagingLock::try_acquire(&staging.join(format!("{each}.lock"))) {
            Ok(Some(lock)) => lock,
            // A pull holds it now: its files are its own.
            Ok(None) => continue,
            Err(e) => {
                eprintln!("cleaning {}: {e:#}", staging.display());
                continue;
            }
        };
        for name in names
            .iter()
            .filter(|n| stem(n) == each && !n.ends_with(".lock"))
        {
            let path = staging.join(name);
            let removed = match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&path),
                Ok(_) => std::fs::remove_file(&path),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            };
            if let Err(e) = removed {
                eprintln!("removing {}: {e}", path.display());
            }
        }
        lock.release();
    }
}

/// The macOS version, from `kern.osproductversion`.
#[cfg(target_os = "macos")]
fn os_version() -> Option<OsVersion> {
    OsVersion::parse(&sysctl_text(c"kern.osproductversion")?)
}

/// A short text the kernel gives under `name`.
#[cfg(target_os = "macos")]
pub(crate) fn sysctl_text(name: &std::ffi::CStr) -> Option<String> {
    let mut buffer = [0u8; 64];
    let mut len = buffer.len();
    // SAFETY: the name is a NUL-terminated string, and the kernel writes at most `len` bytes into `buffer`, setting
    // `len` to the count written.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return None;
    }
    let text = std::str::from_utf8(buffer.get(..len)?).ok()?;
    Some(text.trim_end_matches('\0').to_owned())
}

#[cfg(not(target_os = "macos"))]
fn os_version() -> Option<OsVersion> {
    None
}
