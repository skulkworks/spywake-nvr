//! Detector model packages the server downloads itself ("Pulling a package"): the
//! built-in [`catalogue`], the download and its checks ([`pull`]), and the ustar reader the archives are unpacked with.
//! `spywake models pull` and the server's own pull of its effective model both go through [`pull::pull`], with the
//! catalogue, host and machine of a [`Pulling`]; the install at its end is `models install`'s
//! ([`crate::analysis::models::install_staged`]).
pub mod catalogue;
pub mod pull;
#[cfg(test)]
#[allow(dead_code)]
pub(crate) mod test_host;
#[cfg(test)]
mod tests;
mod ustar;

use catalogue::Catalogue;
use pull::{Machine, Roots, Source};

/// What a pull goes by: the catalogue, the host and the machine.
#[derive(Clone, Debug)]
pub struct Pulling {
    /// The packages that may be downloaded.
    pub catalogue: Catalogue,
    /// Where they are downloaded from.
    pub source: Source,
    /// The platform and macOS version they must suit.
    pub machine: Machine,
}

impl Pulling {
    /// The built-in catalogue, the real host and this machine. In a build with the test hooks, the environment
    /// variable `SW_TEST_MODELS_HOST` may name a TOML file giving a test host instead: `base` (its address), `root_pem`
    /// (the only root the client then trusts) and `catalogue` (the catalogue's text); without it, such a build has an
    /// empty catalogue and pulls nothing.
    pub fn configured() -> anyhow::Result<Pulling> {
        if let Some(pulling) = test_host_pulling()? {
            return Ok(pulling);
        }
        Ok(Pulling {
            catalogue: Catalogue::built_in()?,
            source: Source::real()?,
            machine: Machine::this(),
        })
    }

    /// The entry the server uses when `detector.model` is null: the catalogue's default for this machine's platform.
    pub fn default_model(&self) -> Option<String> {
        let platform = self.machine.platform.as_deref()?;
        self.catalogue.default_for(platform).map(|e| e.key())
    }

    /// Whether the catalogue holds `name@version` for this machine's platform.
    pub fn holds(&self, key: &str) -> bool {
        self.machine
            .platform
            .as_deref()
            .is_some_and(|platform| self.catalogue.find_key(platform, key).is_some())
    }
}

/// The test host a test build was given through `SW_TEST_MODELS_HOST`, or, without one, an empty catalogue (a test build
/// never asks the real host); `None` in a shipped build.
fn test_host_pulling() -> anyhow::Result<Option<Pulling>> {
    if !sw_serve::TEST_HOOKS {
        return Ok(None);
    }
    // Without a test host, a build with the test hooks pulls nothing: its servers run inside the loopback sandbox
    // (and the browser specs' fixture with them), so the real host and its default model must never be asked for.
    let Some(path) = std::env::var_os("SW_TEST_MODELS_HOST") else {
        return Ok(Some(Pulling {
            catalogue: Catalogue::parse("")?,
            source: Source::real()?,
            machine: Machine::this(),
        }));
    };
    #[derive(serde::Deserialize)]
    struct Hook {
        base: String,
        root_pem: String,
        catalogue: String,
    }
    let text = std::fs::read_to_string(&path).map_err(|e| {
        anyhow::anyhow!("SW_TEST_MODELS_HOST names {path:?}, which cannot be read: {e}")
    })?;
    let hook: Hook =
        toml::from_str(&text).map_err(|e| anyhow::anyhow!("SW_TEST_MODELS_HOST: {e}"))?;
    Ok(Some(Pulling {
        catalogue: Catalogue::parse(&hook.catalogue)?,
        source: Source {
            base: url::Url::parse(&hook.base)?,
            roots: Roots::Only(vec![hook.root_pem]),
        },
        machine: Machine::this(),
    }))
}
