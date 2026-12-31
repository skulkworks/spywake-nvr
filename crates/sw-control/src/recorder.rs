//! The SQLite transaction is the unit of configuration change. TOML is interchange only.
use thiserror::Error;

/// Failure to read or update the recorder's configuration.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Invalid configuration or reference.
    #[error("{0}")]
    Invalid(&'static str),
    /// A database operation failed.
    #[error("configuration database unavailable")]
    Database(#[from] rusqlite::Error),
    /// Configuration could not be serialized.
    #[error("unable to encode configuration")]
    Encoding(#[from] toml::ser::Error),
    /// Stream key failed validation.
    #[error("invalid camera ID")]
    Camera(#[from] sw_media::InvalidCamera),
    /// Footage location check failed.
    #[error("footage volume unavailable")]
    Volume(#[from] sw_store::Error),
}
type Result<T> = std::result::Result<T, ConfigError>;
macro_rules! ensure {
    ($ok:expr,$reason:literal $(,)?) => {
        if !$ok {
            return Err(ConfigError::Invalid($reason));
        }
    };
}

use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};
use sw_media::{StreamKey, StreamKind};

/// Recording behavior of a stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Record all pictures.
    #[default]
    Continuous,
    /// Keep live ingest active without recording.
    Off,
    /// Record around local incident triggers.
    IncidentsOnly,
}

/// Recorder policies in the first storage format.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    /// Optional recording behavior.
    pub mode: Option<Mode>,
    /// Maximum age retained in days.
    pub keep_days: Option<u32>,
    /// Maximum bytes retained.
    pub max_bytes: Option<u64>,
    /// Incident pre-roll in seconds.
    pub pre_seconds: Option<u32>,
    /// Incident post-roll in seconds.
    pub post_seconds: Option<u32>,
}
/// The longest retention whose age in microseconds the API can carry exactly (about 285 years).
pub const MAX_KEEP_DAYS: u32 = (sw_api::MAX_EXACT / 86_400_000_000) as u32;
impl Policy {
    /// Apply a higher-priority set of overrides.
    pub fn overlay(&self, next: &Self) -> Self {
        Self {
            mode: next.mode.or(self.mode),
            keep_days: next.keep_days.or(self.keep_days),
            max_bytes: next.max_bytes.or(self.max_bytes),
            pre_seconds: next.pre_seconds.or(self.pre_seconds),
            post_seconds: next.post_seconds.or(self.post_seconds),
        }
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            self.keep_days.unwrap_or(0) <= MAX_KEEP_DAYS
                // Every byte limit becomes an API setting, so it must be an exact JSON number.
                && self.max_bytes.is_none_or(|n| n <= sw_api::MAX_EXACT as u64)
                && self.pre_seconds.unwrap_or(0) <= 3600
                && self.post_seconds.unwrap_or(0) <= 86400,
            "invalid stream retention or incident interval"
        );
        Ok(())
    }
}
/// One configured RTSP profile.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stream {
    /// Credential-free stream URL.
    pub url: String,
    /// Sparse recording and retention overrides.
    #[serde(default)]
    pub policy: Policy,
}
/// Camera configuration used by the recorder.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Camera {
    /// Stable archive stream prefix.
    pub id: String,
    /// Primary stream.
    pub main: Stream,
    /// Secondary stream.
    pub sub: Stream,
    /// Sparse recording and retention overrides.
    #[serde(default)]
    pub policy: Policy,
}
/// Recorder storage, listener and default policy.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// Configured footage directory.
    pub footage: PathBuf,
    /// SQLite index file.
    pub index: PathBuf,
    /// Default network listen address.
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    /// Target segment duration in seconds.
    #[serde(default = "segment")]
    pub segment_seconds: i64,
    /// Optional aggregate space target.
    pub quota_bytes: Option<u64>,
    /// Default recording policy.
    #[serde(default)]
    pub defaults: Policy,
}
fn segment() -> i64 {
    60
}
fn default_listen() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8765)
}
/// Complete recorder configuration, in the first storage format.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Installation-wide settings.
    pub server: Settings,
    /// Configured cameras.
    #[serde(default)]
    pub cameras: Vec<Camera>,
}
impl Config {
    pub(crate) fn validate(&self) -> Result<()> {
        let s = &self.server;
        ensure!(
            s.footage.is_absolute()
                && s.index.is_absolute()
                && s.listen.ip().is_loopback()
                && s.listen.port() > 0
                && (1..=86400).contains(&s.segment_seconds)
                && s.quota_bytes.is_none_or(|v| v > 0 && v <= i64::MAX as u64),
            "invalid archive locations, quota, segment duration or loopback listener"
        );
        s.defaults.validate()?;
        let mut ids = HashSet::new();
        for camera in &self.cameras {
            StreamKey::new(&camera.id, StreamKind::Main)?;
            ensure!(
                ids.insert(camera.id.to_ascii_lowercase()),
                "duplicate camera ID"
            );
            camera.policy.validate()?;
            for stream in [&camera.main, &camera.sub] {
                stream.policy.validate()?;
                let u = url::Url::parse(&stream.url)
                    .map_err(|_| ConfigError::Invalid("invalid stream URL"))?;
                ensure!(
                    u.scheme() == "rtsp"
                        && u.host().is_some()
                        && u.username().is_empty()
                        && u.password().is_none()
                        && u.fragment().is_none()
                        && crate::policy::clean_query(&u, true, crate::policy::QueryRule::File),
                    "use an RTSP URL with credentials supplied separately and only stream-routing query parameters"
                );
            }
        }
        Ok(())
    }
}
/// Durable recorder settings in the shared control database.
pub struct Database(
    /// Underlying recorder configuration connection.
    pub Connection,
);
impl Database {
    /// Open or initialize the configuration store.
    pub fn open(data: &Path) -> Result<Self> {
        let db = Connection::open(data.join("config.db"))?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("PRAGMA journal_mode=WAL;CREATE TABLE IF NOT EXISTS settings(id INTEGER PRIMARY KEY CHECK(id=1),value TEXT NOT NULL); CREATE TABLE IF NOT EXISTS volumes(path TEXT PRIMARY KEY,tag TEXT NOT NULL); CREATE TABLE IF NOT EXISTS cameras(id TEXT PRIMARY KEY COLLATE NOCASE,value TEXT NOT NULL,secret TEXT);")?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS camera_auth(camera TEXT PRIMARY KEY COLLATE NOCASE, config TEXT NOT NULL, state TEXT NOT NULL);
        CREATE TRIGGER IF NOT EXISTS forget_removed_auth AFTER DELETE ON cameras BEGIN DELETE FROM camera_auth WHERE camera=OLD.id; END;")?;
        let settings = Settings {
            footage: data.join("footage"),
            index: data.join("index.db"),
            listen: default_listen(),
            segment_seconds: segment(),
            quota_bytes: None,
            defaults: Policy::default(),
        };
        db.execute(
            "INSERT OR IGNORE INTO settings VALUES(1,?)",
            [toml::to_string(&settings)?],
        )?;
        Ok(Self(db))
    }
    /// Read and validate one consistent configuration snapshot.
    pub fn load(&self) -> Result<Config> {
        let tx = self.0.unchecked_transaction()?;
        let settings: String = tx.query_row("SELECT value FROM settings", [], |r| r.get(0))?;
        let server = toml::from_str(&settings)
            .ok()
            .ok_or(ConfigError::Invalid("invalid stored server settings"))?;
        let mut cameras = vec![];
        for row in tx
            .prepare("SELECT value FROM cameras ORDER BY id")?
            .query_map([], |r| r.get::<_, String>(0))?
        {
            cameras.push(
                toml::from_str(&row?)
                    .ok()
                    .ok_or(ConfigError::Invalid("invalid stored camera"))?,
            );
        }
        tx.commit()?;
        let cfg = Config { server, cameras };
        cfg.validate()?;
        Ok(cfg)
    }
    /// Atomically replace configuration and return retired vault references.
    pub fn import(&mut self, text: &str) -> Result<Vec<String>> {
        let cfg: Config = toml::from_str(text)
            .ok()
            .ok_or(ConfigError::Invalid("invalid configuration TOML"))?;
        cfg.validate()?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE settings SET value=?",
            [toml::to_string(&cfg.server)?],
        )?;
        tx.execute_batch("CREATE TEMP TABLE imported(id TEXT PRIMARY KEY COLLATE NOCASE)")?;
        for c in cfg.cameras {
            tx.execute("INSERT INTO cameras(id,value) VALUES(?,?) ON CONFLICT(id) DO UPDATE SET value=excluded.value",params![c.id,toml::to_string(&c)?])?;
            tx.execute("INSERT INTO imported VALUES(?)", [c.id])?;
        }
        let removed=tx.prepare("SELECT secret FROM cameras WHERE secret IS NOT NULL AND id NOT IN (SELECT id FROM imported)")?.query_map([],|r|r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        tx.execute_batch(
            "DELETE FROM cameras WHERE id NOT IN (SELECT id FROM imported);DROP TABLE imported;",
        )?;
        tx.commit()?;
        Ok(removed)
    }
    /// Add a camera and optional vault reference.
    #[cfg(test)]
    pub fn add(&self, c: &Camera, secret: Option<&str>) -> Result<()> {
        let cfg = Config {
            server: self.load()?.server,
            cameras: vec![c.clone()],
        };
        cfg.validate()?;
        self.0.execute(
            "INSERT INTO cameras VALUES(?,?,?)",
            params![c.id, toml::to_string(c)?, secret],
        )?;
        Ok(())
    }
    /// Verify or initialize a volume sentinel.
    pub fn initialize_volume(&self, path: &Path) -> Result<()> {
        if let Some(existing) = self.volume(path)? {
            ensure!(
                existing.is_present(path),
                "configured footage volume is absent or has a different identity"
            );
            return Ok(());
        }
        let id = sw_store::initialize(path)?;
        self.0.execute(
            "INSERT INTO volumes VALUES(?,?) ON CONFLICT(path) DO UPDATE SET tag=excluded.tag",
            params![
                path.components()
                    .collect::<PathBuf>()
                    .to_str()
                    .ok_or(ConfigError::Invalid("invalid volume path"))?,
                id.as_str()
            ],
        )?;
        Ok(())
    }
    /// Look up the expected identity for a footage location.
    pub fn volume(&self, path: &Path) -> Result<Option<sw_store::VolumeId>> {
        // Path equality ignores redundant separators and internal "." components. Compare
        // old keys as paths as well, including when the configured drive is unplugged.
        let mut query = self.0.prepare("SELECT path,tag FROM volumes")?;
        let mut rows = query.query([])?;
        let mut found = None;
        while let Some(row) = rows.next()? {
            if Path::new(&row.get::<_, String>(0)?) == path {
                let tag: String = row.get(1)?;
                ensure!(
                    found.as_ref().is_none_or(|old| old == &tag),
                    "conflicting volume identities"
                );
                found = Some(tag);
            }
        }
        Ok(found
            .map(|tag| sw_store::VolumeId::parse(&tag))
            .transpose()?)
    }
    /// Read the local vault reference for a camera.
    pub fn secret(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .0
            .query_row("SELECT secret FROM cameras WHERE id=?", [id], |r| r.get(0))?)
    }
    /// Remove configuration and return its prior vault reference.
    pub fn remove(&self, id: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        self.0
            .query_row(
                "DELETE FROM cameras WHERE id=? RETURNING secret",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(ConfigError::Invalid("unknown camera"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn camera(id: &str) -> Camera {
        let stream = Stream {
            url: "rtsp://localhost/view?channel=1&subtype=0".into(),
            policy: Default::default(),
        };
        Camera {
            id: id.into(),
            main: stream.clone(),
            sub: stream,
            policy: Default::default(),
        }
    }
    #[test]
    fn normalized_volume_paths_include_legacy_keys() {
        let d = tempfile::tempdir().unwrap();
        let db = Database::open(d.path()).unwrap();
        let root = d.path().join("archive");
        std::fs::create_dir(&root).unwrap();
        db.initialize_volume(&root.join("")).unwrap();
        let tag = db.volume(&root).unwrap().unwrap();
        db.0.execute("UPDATE volumes SET path=path || '/./'", [])
            .unwrap();
        assert_eq!(db.volume(&root).unwrap().unwrap().as_str(), tag.as_str());
        assert!(db.volume(&d.path().join("other")).unwrap().is_none());
        db.0.execute(
            "INSERT INTO volumes VALUES(?,?)",
            rusqlite::params![root.to_str().unwrap(), "00000000000000000000000000000000"],
        )
        .unwrap();
        assert!(db.volume(&root).is_err());
        assert!(db.initialize_volume(&root).is_err());
    }
    #[test]
    fn round_trip_is_atomic_and_preserves_local_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open(dir.path()).unwrap();
        db.add(&camera("gate"), Some("login-123")).unwrap();
        let mut cfg = db.load().unwrap();
        let original = toml::to_string(&cfg).unwrap();
        assert!(!original.contains("login-123"));
        cfg.cameras.push(camera("GATE"));
        assert!(db.import(&toml::to_string(&cfg).unwrap()).is_err());
        assert_eq!(toml::to_string(&db.load().unwrap()).unwrap(), original);
        db.import(&original).unwrap();
        assert_eq!(db.secret("gate").unwrap().as_deref(), Some("login-123"));
    }
    /// A stream address saved under the old file rule, which took an empty value for the
    /// routing parameters, still loads; and the file rule takes Dahua's unicast and proto like the API's.
    #[test]
    fn a_configuration_saved_under_the_old_rule_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let mut c = camera("gate");
        c.main.url = "rtsp://localhost/view?profile=".into();
        c.sub.url = "rtsp://localhost/view?channel=1&subtype=1&unicast=true&proto=Onvif".into();
        // Written as the older version wrote it, without today's check.
        db.0.execute(
            "INSERT INTO cameras VALUES(?,?,NULL)",
            rusqlite::params![c.id, toml::to_string(&c).unwrap()],
        )
        .unwrap();
        let cfg = db.load().unwrap();
        assert_eq!(cfg.cameras[0].main.url, "rtsp://localhost/view?profile=");
        c.main.url = "rtsp://localhost/view?profile=&extra=1".into();
        assert!(
            db.add(
                &{
                    let mut d = c.clone();
                    d.id = "yard".into();
                    d
                },
                None
            )
            .is_err()
        );
    }
    #[test]
    fn credential_errors_are_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open(dir.path()).unwrap();
        let mut c = camera("gate");
        for url in [
            "rtsp://user:private-value@localhost/main",
            "rtsp://localhost/main?token=private-value",
        ] {
            c.main.url = url.into();
            let e = db.add(&c, None).unwrap_err();
            assert!(!e.to_string().contains("private-value"));
        }
        assert!(
            !db.import("[bad private-value")
                .unwrap_err()
                .to_string()
                .contains("private-value")
        );
    }
    #[test]
    fn overrides_resolve_independently() {
        let defaults = Policy {
            mode: Some(Mode::Continuous),
            keep_days: Some(14),
            ..Default::default()
        };
        let camera = Policy {
            max_bytes: Some(1_000_000),
            ..Default::default()
        };
        let stream = Policy {
            mode: Some(Mode::Off),
            ..Default::default()
        };
        let result = defaults.overlay(&camera).overlay(&stream);
        assert_eq!(
            (result.mode, result.keep_days, result.max_bytes),
            (Some(Mode::Off), Some(14), Some(1_000_000))
        );
    }
}
