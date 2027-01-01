//! "Email when this server is down" at the names service.
use super::{Names, reply_json};
use crate::remote::{Fault, Result};
use axum::http::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};

/// Whom the service writes to. It has no `Debug`, since an address is nobody else's business.
#[derive(Clone, Deserialize)]
pub(crate) struct Watched {
    pub addresses: Vec<WatchedAddress>,
}

#[derive(Clone, Deserialize)]
pub(crate) struct WatchedAddress {
    pub address: String,
    pub confirmed: bool,
    /// Without `confirmed`: a link is on its way that still works.
    #[serde(default)]
    pub waiting: bool,
}

/// What the emails say of this server: what it is called, and the time zone their times are in.
#[derive(Clone, PartialEq, Default)]
pub(crate) struct About {
    pub name: String,
    pub zone: String,
}

const PATH: &str = "/watch";
const MAX_REPLY: usize = 4 * 1024;

/// Whether the service can send these emails at all. Says nothing about who asks.
pub(crate) async fn offered(client: &reqwest::Client, base: &url::Url) -> Result<bool> {
    let address = base.join("v1/watch").map_err(|_| Fault::State)?;
    let response = client.get(address).send().await.map_err(|_| Fault::Names)?;
    match response.status() {
        StatusCode::OK => Ok(true),
        StatusCode::NOT_FOUND => Ok(false),
        _ => Err(Fault::Names),
    }
}

impl Names {
    /// How it stands, or `None` when it is off there.
    pub async fn watched(&self, id: &str) -> Result<Option<Watched>> {
        let response = self
            .owner_request(Method::GET, id, PATH, Value::Null)
            .await?;
        reply(response).await
    }

    /// Switch it on or change whom it writes to. `again` gets another link to confirm.
    pub async fn watch(
        &self,
        id: &str,
        about: &About,
        addresses: &[String],
        again: Option<&str>,
    ) -> Result<Option<Watched>> {
        let mut body = json!({ "name": about.name, "zone": about.zone, "addresses": addresses });
        if let Some(again) = again {
            body["again"] = again.into();
        }
        reply(self.owner_request(Method::PUT, id, PATH, body).await?).await
    }

    /// Switch it off, which deletes everything about it there.
    pub async fn unwatch(&self, id: &str) -> Result<()> {
        let response = self
            .owner_request(Method::DELETE, id, PATH, Value::Null)
            .await?;
        match response.status() {
            StatusCode::NO_CONTENT | StatusCode::NOT_FOUND => Ok(()),
            _ => Err(Fault::Names),
        }
    }

    /// The sign of life, with what is new about the server, or the goodbye. False when nobody there waits for one.
    pub async fn alive(&self, id: &str, news: Option<&About>, leaving: bool) -> Result<bool> {
        let mut body = json!({});
        if let Some(About { name, zone }) = news {
            body = json!({ "name": name, "zone": zone });
        }
        if leaving {
            body["leaving"] = true.into();
        }
        let response = self.owner_request(Method::POST, id, "/alive", body).await?;
        match response.status() {
            StatusCode::NO_CONTENT => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            _ => Err(Fault::Names),
        }
    }
}

async fn reply(response: reqwest::Response) -> Result<Option<Watched>> {
    match response.status() {
        StatusCode::OK => reply_json(response, MAX_REPLY).await.map(Some),
        StatusCode::NOT_FOUND => Ok(None),
        _ => Err(Fault::Names),
    }
}
