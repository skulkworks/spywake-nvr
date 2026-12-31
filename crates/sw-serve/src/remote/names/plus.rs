//! Spywake+ keys at the names service.
use super::{Names, reply_json};
use crate::remote::{Fault, Result};
use axum::http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sw_api::PlusStatus;

/// What the service answers about a key.
pub(crate) enum Answer {
    Known(Standing),
    /// Another server has the key: its number, when it is one of ours.
    Elsewhere(Option<String>),
    /// The shop doesn't know the key, or it is for something else.
    Unknown,
    /// The service can't take keys yet.
    NotOffered,
}

/// How a key stands, in Unix seconds.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Standing {
    pub status: PlusStatus,
    pub until: Option<i64>,
    pub works_until: i64,
}

const MAX_REPLY: usize = 1024;

/// Whether alerts and relay passes need Spywake+, or `None` when the service has no such thing. Says nothing about who
/// asks.
pub(crate) async fn required(client: &reqwest::Client, base: &url::Url) -> Result<Option<bool>> {
    #[derive(Deserialize)]
    struct Required {
        required: bool,
    }
    let address = base.join("v1/plus").map_err(|_| Fault::State)?;
    let response = client.get(address).send().await.map_err(|_| Fault::Names)?;
    match response.status() {
        StatusCode::OK => reply_json::<Required>(response, MAX_REPLY)
            .await
            .map(|answer| Some(answer.required)),
        StatusCode::NOT_FOUND => Ok(None),
        _ => Err(Fault::Names),
    }
}

impl Names {
    /// Check a key and take its seat for this server; with `take`, from the server that has it.
    pub async fn plus(&self, id: &str, key: &str, take: bool) -> Result<Answer> {
        #[derive(Deserialize)]
        struct Elsewhere {
            server: Option<String>,
        }
        let mut body = json!({ "key": key });
        if take {
            body["move"] = true.into();
        }
        let response = self.owner_request(Method::POST, id, "/plus", body).await?;
        match response.status() {
            StatusCode::OK => reply_json(response, MAX_REPLY).await.map(Answer::Known),
            StatusCode::CONFLICT => {
                let Elsewhere { server } = reply_json(response, MAX_REPLY).await?;
                Ok(Answer::Elsewhere(server.filter(|id| super::valid_id(id))))
            }
            StatusCode::UNPROCESSABLE_ENTITY => Ok(Answer::Unknown),
            StatusCode::NOT_FOUND => Ok(Answer::NotOffered),
            _ => Err(Fault::Names),
        }
    }

    /// Give the key's seat back.
    pub async fn give_back_plus(&self, id: &str, key: &str) -> Result<()> {
        let body = json!({ "key": key });
        let response = self
            .owner_request(Method::DELETE, id, "/plus", body)
            .await?;
        match response.status() {
            // Without the shop there is no seat.
            StatusCode::NO_CONTENT | StatusCode::NOT_FOUND => Ok(()),
            _ => Err(Fault::Names),
        }
    }
}
