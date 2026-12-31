//! Credentials live in private files referenced by opaque names in SQLite; sw-control owns the files so the API and
//! the recorder share one store.
use anyhow::{Result, anyhow};
use std::path::Path;
pub use sw_control::secrets::FileSecrets;
/// What the recorder needs of the store: reading a login.
pub trait SecretStore {
    fn get(&self, reference: &str) -> Result<(String, String)>;
}
pub fn private_dir(dir: &Path) -> Result<()> {
    sw_control::secrets::private_dir(dir)
        .map_err(|_| anyhow!("data and credential directories must be owner-only (0700)"))
}
impl SecretStore for FileSecrets {
    fn get(&self, r: &str) -> Result<(String, String)> {
        FileSecrets::get(self, r).map_err(|_| anyhow!("credential file unavailable or unsafe"))
    }
}
