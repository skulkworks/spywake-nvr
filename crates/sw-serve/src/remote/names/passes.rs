//! Relay passes.
use super::{Names, reply_json};
use crate::remote::{Fault, Result, now};
use axum::http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use sw_api::PeerRelay;

/// What the names service gave for this server and its devices.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Passes {
    pub server: String,
    /// Each device key's pass.
    pub devices: BTreeMap<String, String>,
    /// Unix seconds.
    pub expires_at: i64,
    pub renew_at: i64,
    pub relays: Vec<PeerRelay>,
}

/// Whether we run a relay at all, so that watching from away can be offered. Says nothing about who asks.
pub(crate) async fn relays_offered(client: &reqwest::Client, base: &url::Url) -> Result<bool> {
    #[derive(Deserialize)]
    struct Offered {
        relays: Vec<PeerRelay>,
    }
    let address = base.join("v1/relays").map_err(|_| Fault::State)?;
    let response = client.get(address).send().await.map_err(|_| Fault::Names)?;
    match response.status() {
        StatusCode::OK => {
            let offered: Offered = reply_json(response, MAX_REPLY).await?;
            Ok(!offered.relays.is_empty())
        }
        StatusCode::NOT_FOUND => Ok(false),
        _ => Err(Fault::Names),
    }
}

/// Twenty-one passes with their keys are about 5 KB.
const MAX_REPLY: usize = 16 * 1024;

impl Names {
    /// Passes for the server's key and these device keys. `start` lifts an earlier stop. All the service is told is keys.
    pub async fn passes(
        &self,
        id: &str,
        server: &str,
        devices: &[String],
        start: bool,
    ) -> Result<Passes> {
        let mut body = json!({ "server": server, "devices": devices });
        if start {
            body["start"] = Value::Bool(true);
        }
        let response = self
            .owner_request(Method::POST, id, "/relay-passes", body)
            .await?;
        if response.status() != StatusCode::OK {
            return Err(Fault::Names);
        }
        let passes: Passes = reply_json(response, MAX_REPLY).await?;
        let usable = passes.expires_at > now()
            && !passes.relays.is_empty()
            && devices.iter().all(|key| passes.devices.contains_key(key));
        usable.then_some(passes).ok_or(Fault::Names)
    }

    /// No more passes until the next `start`.
    pub async fn stop_passes(&self, id: &str) -> Result<()> {
        self.owner_request(Method::DELETE, id, "/relay-passes", Value::Null)
            .await
            .map(|_| ())
    }

    /// This installation's number, given now if it has none: no name in the DNS, no certificate, no recovery code.
    pub async fn register_quietly(&self) -> Result<String> {
        self.registration(json!({ "public_key": self.public_key }))
            .await
            .map(|name| name.id)
    }
}
