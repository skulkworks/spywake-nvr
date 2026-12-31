//! Gets copies back: every event of a bucket, or of a folder that was downloaded from one, opened with the owner's key and
//! written as ordinary files. It needs nothing of the server that made them.
use crate::{
    Fault,
    age::{self, Identity},
    mp4, names,
    online::EVENTS,
    s3::{Listed, Store},
};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

/// Why copies couldn't be got back.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The store.
    #[error("{0}")]
    Store(#[from] Fault),
    /// The key doesn't open them.
    #[error("this key doesn't open these copies: they were locked with another one")]
    OtherKey,
    /// The folder they are written to, or read from.
    #[error("{0}: {1}")]
    Disk(PathBuf, io::Error),
}

/// Where copies are read from.
pub enum From {
    /// A bucket.
    Store(Store),
    /// A folder downloaded from one.
    Folder(PathBuf),
}

/// What became of an event.
#[derive(Debug, PartialEq, Eq)]
pub enum Got {
    /// Its files are in this folder.
    Written(PathBuf),
    /// So are these, and there is more of it, which isn't in the store or doesn't open with this key.
    Unfinished(PathBuf),
    /// They were there already.
    There,
    /// Some of its files are damaged; what could be opened is in this folder.
    Damaged(PathBuf),
}

/// An event's files in the store, by its folder.
pub type Events = BTreeMap<String, Vec<Listed>>;

fn disk(path: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
    move |e| Error::Disk(path.to_owned(), e)
}

/// The files under `folder`, named from there.
fn walk(folder: &Path, at: &Path, all: &mut Vec<Listed>) -> Result<(), Error> {
    for entry in fs::read_dir(at).map_err(disk(at))? {
        let entry = entry.map_err(disk(at))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(disk(&path))?;
        if kind.is_dir() {
            walk(folder, &path, all)?;
        } else if let Some(name) = path.strip_prefix(folder).ok().and_then(Path::to_str) {
            all.push(Listed {
                name: name.to_owned(),
                size: entry.metadata().map_err(disk(&path))?.len(),
            });
        }
    }
    Ok(())
}

impl From {
    /// The events there, those of `day` (`2026-12-27`) when one is given.
    pub async fn events(&self, day: Option<&str>) -> Result<Events, Error> {
        // A downloaded folder may be a day's or one event's: its own names on this computer say which.
        let mut above = String::new();
        let files = match self {
            Self::Store(store) => {
                store
                    .list(&format!("{EVENTS}{}", day.unwrap_or_default()))
                    .await?
            }
            Self::Folder(folder) => {
                let mut all = vec![];
                walk(folder, folder, &mut all)?;
                let whole = folder.canonicalize().map_err(disk(folder))?;
                above = whole.to_string_lossy().into_owned();
                all
            }
        };
        let mut events = Events::new();
        for file in files.into_iter().filter(|f| f.name.ends_with(".age")) {
            let folder = match (file.name.rsplit_once('/'), above.as_str()) {
                (Some((folder, _)), "") => folder.to_owned(),
                (Some((folder, _)), above) => format!("{above}/{folder}"),
                (None, above) => above.to_owned(),
            };
            if day.is_none_or(|day| folder.contains(day)) {
                events.entry(folder).or_default().push(file);
            }
        }
        Ok(events)
    }

    async fn read(&self, name: &str) -> Result<Vec<u8>, Error> {
        match self {
            Self::Store(store) => {
                // Once more when the line dropped it.
                let answer = match store.get(name).await {
                    Err(Fault::Connect | Fault::Timeout) => store.get(name).await?,
                    other => other?,
                };
                Ok(answer.or_fault()?.body.to_vec())
            }
            Self::Folder(folder) => {
                let path = folder.join(name);
                fs::read(&path).map_err(disk(&path))
            }
        }
    }

    /// Fetches an event, opens it and writes it into a folder of its own under `out`, as a copy on a disk has it.
    pub async fn get(
        &self,
        folder: &str,
        files: &[Listed],
        key: &Identity,
        out: &Path,
    ) -> Result<Got, Error> {
        // Named as the event is in the store, with how many files there were and where they went: a second run leaves out
        // what the first one wrote, and writes an event anew when more of it has arrived since.
        let own = folder.rsplit('/').next().unwrap_or(folder);
        let done = out.join(".fetched").join(own);
        let before = fs::read_to_string(&done).unwrap_or_default();
        let (had, went) = before.split_once('\n').unwrap_or_default();
        if had == files.len().to_string() {
            return Ok(Got::There);
        }
        let went = Some(PathBuf::from(went)).filter(|w| !before.is_empty() && w.is_dir());
        let mut opened: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let (mut damaged, mut other) = (false, false);
        for file in files {
            let base = file.name.rsplit('/').next().unwrap_or(&file.name);
            match key.open(&self.read(&file.name).await?) {
                Ok(plain) => {
                    opened.insert(base.trim_end_matches(".age").to_owned(), plain);
                }
                Err(age::Error::OtherKey) => other = true,
                Err(_) => damaged = true,
            }
        }
        if other && opened.is_empty() {
            return Err(Error::OtherKey);
        }
        let details = newest(&opened, "details-");
        let said: serde_json::Value = details
            .and_then(|(_, text)| serde_json::from_slice(text).ok())
            .unwrap_or_default();
        let mut write: Vec<(String, &[u8])> = vec![];
        if let Some((_, text)) = details {
            write.push(("details.json".into(), text));
        }
        for what in ["picture", "close-up"] {
            if let Some((name, image)) = newest(&opened, &format!("{what}-")) {
                let kind = name.rsplit('.').next().unwrap_or("webp");
                write.push((format!("{what}.{kind}"), image));
            }
        }
        let mut videos = vec![];
        for (part, video) in [("full-", "video"), ("small-", "video-small")] {
            let parts: Vec<Vec<u8>> = opened
                .iter()
                .filter(|(name, _)| name.starts_with(part))
                .map(|(_, mp4)| mp4.clone())
                .collect();
            match mp4::join(&parts) {
                Ok(joined) => videos.extend(joined.into_iter().enumerate().map(|(n, mp4)| {
                    let n = if n == 0 {
                        String::new()
                    } else {
                        format!("-{}", n + 1)
                    };
                    (format!("{video}{n}.mp4"), mp4)
                })),
                Err(_) => damaged = true,
            }
        }
        write.extend(
            videos
                .iter()
                .map(|(name, mp4)| (name.clone(), mp4.as_slice())),
        );

        let to = match went {
            Some(went) => went,
            None => place(folder, &said, out)?,
        };
        for (name, bytes) in write {
            let path = to.join(name);
            fs::write(&path, bytes).map_err(disk(&path))?;
        }
        if damaged {
            return Ok(Got::Damaged(to));
        }
        // It went on while the key was changed: the other key opens the rest, so it isn't done.
        if other {
            return Ok(Got::Unfinished(to));
        }
        let marks = out.join(".fetched");
        fs::create_dir_all(&marks).map_err(disk(&marks))?;
        fs::write(&done, format!("{}\n{}", files.len(), to.display())).map_err(disk(&done))?;
        Ok(match said["complete"].as_bool() {
            Some(true) => Got::Written(to),
            _ => Got::Unfinished(to),
        })
    }
}

/// The last of the files `details-1.json`, `details-2.json`, `details-2-2.json` and so on: that one took the place of the
/// second, which the bucket's lock held on to.
fn newest<'a>(files: &'a BTreeMap<String, Vec<u8>>, what: &str) -> Option<(&'a str, &'a [u8])> {
    let number = |name: &str| {
        let mut parts = name.strip_prefix(what)?.split(['.', '-']);
        let n = parts.next()?.parse::<u32>().ok()?;
        let again = parts.next().and_then(|again| again.parse::<u32>().ok());
        Some((n, again.unwrap_or(1)))
    };
    files
        .iter()
        .filter_map(|(name, bytes)| Some((number(name)?, name.as_str(), bytes.as_slice())))
        .max_by_key(|(n, ..)| *n)
        .map(|(_, name, bytes)| (name, bytes))
}

/// A new folder for an event: `2026-12-27/18-04-33 Driveway, person`, by what its data says.
fn place(folder: &str, said: &serde_json::Value, out: &Path) -> Result<PathBuf, Error> {
    let own = folder.rsplit('/').next().unwrap_or(folder);
    // One event's folder may have been downloaded without its day.
    let day = folder.rsplit('/').nth(1);
    let day = day.filter(|day| day.parse::<jiff::civil::Date>().is_ok());
    let day = day.unwrap_or("events");
    // `18-04-33` of `18-04-33-7f3a91c2`.
    let time = own.get(..8).unwrap_or(own);
    let seen: Vec<&str> = said["seen"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str())
        .collect();
    let name = match said["camera"].as_str() {
        Some(camera) => names::titled(time, camera, &seen),
        None => own.to_owned(),
    };
    let day = out.join(names::plain(day));
    fs::create_dir_all(&day).map_err(disk(&day))?;
    for n in 1..1000 {
        let to = match n {
            1 => day.join(&name),
            n => day.join(format!("{name} {n}")),
        };
        match fs::create_dir(&to) {
            Ok(()) => return Ok(to),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(Error::Disk(to, e)),
        }
    }
    let taken = io::Error::other("every name is taken");
    Err(Error::Disk(day.join(name), taken))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fake_store::{FakeStore, File, Shelf},
        s3::Limit,
    };

    #[tokio::test]
    async fn an_event_comes_back_as_ordinary_files_once_and_again_when_more_of_it_has_arrived() {
        let key = Identity::new().unwrap();
        let store = FakeStore::open(Shelf::default()).unwrap();
        let folder = "events/2026-12-27/18-04-33-7f3a91c2";
        let put = |name: &str, plain: &[u8]| {
            let body = key.recipient().seal(plain).unwrap();
            let name = format!("{folder}/{name}.age");
            store
                .shelf()
                .files
                .insert(name, vec![File { body, lock: None }]);
        };
        put("details-1.json", br#"{"camera":"Drive/way","seen":[]}"#);
        let details = |complete| {
            format!(r#"{{"camera":"Drive/way","seen":["person"],"complete":{complete}}}"#)
        };
        put("details-2.json", details(false).as_bytes());
        put("picture-1.webp", b"first");
        put("picture-10.webp", b"best");
        let from = From::Store(Store::new(store.target(), Limit::new(0)).unwrap());
        let out = tempfile::tempdir().unwrap();
        assert!(from.events(Some("2026-12-28")).await.unwrap().is_empty());
        let events = from.events(None).await.unwrap();
        let (folder, files) = events.iter().next().unwrap();
        let other = Identity::new().unwrap();
        let wrong = from.get(folder, files, &other, out.path()).await;
        assert!(matches!(wrong, Err(Error::OtherKey)));

        let to = out.path().join("2026-12-27/18-04-33 Drive-way, person");
        let got = from.get(folder, files, &key, out.path()).await.unwrap();
        assert_eq!(got, Got::Unfinished(to.clone()));
        assert_eq!(fs::read(to.join("picture.webp")).unwrap(), b"best");
        assert!(to.join("details.json").exists());
        let again = from.get(folder, files, &key, out.path()).await.unwrap();
        assert_eq!(again, Got::There);

        put("details-3.json", details(true).as_bytes());
        let more = from.events(None).await.unwrap();
        let (folder, files) = more.iter().next().unwrap();
        let got = from.get(folder, files, &key, out.path()).await.unwrap();
        assert_eq!(got, Got::Written(to));

        // The bucket's lock held on to a file, so another one took its place.
        put(
            "details-3-2.json",
            br#"{"camera":"Drive/way","seen":["person"],"complete":true,"second":1}"#,
        );
        // One event's folder, downloaded by itself; a part of it is locked with another key.
        let loose = tempfile::tempdir().unwrap();
        let own = loose.path().join("18-04-33-7f3a91c2");
        fs::create_dir(&own).unwrap();
        for (name, file) in &store.shelf().files {
            fs::write(own.join(name.rsplit('/').next().unwrap()), &file[0].body).unwrap();
        }
        let from = From::Folder(own.clone());
        let again = tempfile::tempdir().unwrap();
        let events = from.events(None).await.unwrap();
        let (folder, files) = events.iter().next().unwrap();
        let got = from.get(folder, files, &key, again.path()).await.unwrap();
        let to = again.path().join("events/18-04-33 Drive-way, person");
        assert_eq!(got, Got::Written(to.clone()));
        let said = fs::read_to_string(to.join("details.json")).unwrap();
        assert!(said.contains("second"));
        let sealed = other.recipient().seal(b"newer").unwrap();
        fs::write(own.join("picture-11.webp.age"), sealed).unwrap();
        let events = from.events(None).await.unwrap();
        let (folder, files) = events.iter().next().unwrap();
        let got = from.get(folder, files, &key, again.path()).await.unwrap();
        assert_eq!(got, Got::Unfinished(to));
    }
}
