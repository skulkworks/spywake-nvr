//! The chosen name of this server's subscription at the names service.
use super::{Names, reply_json};
use crate::remote::{Fault, Result};
use axum::http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sw_api::{OwnNameCheck, OwnNameReason};

/// What the service says about the name, in Unix seconds.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Chosen {
    pub name: Option<String>,
    pub state: Option<Progress>,
    /// When it stops, once the subscription has ended.
    pub stops_at: Option<i64>,
    pub kept_until: Option<i64>,
    /// From when a name can be chosen again; none for now.
    pub change_from: Option<i64>,
    /// The end of the first day, and from when it is possible again after that.
    pub correct_until: Option<i64>,
    pub change_from_then: Option<i64>,
    pub kept: Vec<Kept>,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub(crate) struct Kept {
    pub name: String,
    pub until: i64,
}

/// How far the service is with a name.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Progress {
    DnsFailed,
    /// It leads to this server.
    Ready,
    /// The subscription is over.
    Stopped,
    #[serde(other)]
    SettingUp,
}

/// What came of asking for a name.
pub(crate) enum Choice {
    Done(Chosen),
    NotAllowed(OwnNameReason),
    Taken,
    /// From when it is possible again.
    TooSoon(i64),
    /// The service has no such names yet.
    NotOffered,
}

const PATH: &str = "/own-name";
const MAX_REPLY: usize = 8 * 1024;

impl Names {
    /// The name the subscription has, or `None` when the service has no such thing yet.
    pub async fn own(&self, id: &str) -> Result<Option<Chosen>> {
        let response = self
            .owner_request(Method::GET, id, PATH, Value::Null)
            .await?;
        match response.status() {
            StatusCode::OK => reply_json(response, MAX_REPLY).await.map(Some),
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(Fault::Names),
        }
    }

    pub async fn check_own(&self, id: &str, name: &str) -> Result<Option<OwnNameCheck>> {
        let body = json!({ "name": name });
        let response = self
            .owner_request(Method::POST, id, "/own-name/check", body)
            .await?;
        match response.status() {
            StatusCode::OK => reply_json(response, MAX_REPLY).await.map(Some),
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(Fault::Names),
        }
    }

    pub async fn choose_own(&self, id: &str, name: &str) -> Result<Choice> {
        #[derive(Deserialize)]
        #[serde(tag = "result", rename_all = "snake_case")]
        enum Refused {
            NotAllowed { reason: OwnNameReason },
            Taken,
            TooSoon { change_from: i64 },
        }
        let body = json!({ "name": name });
        let response = self.owner_request(Method::PUT, id, PATH, body).await?;
        Ok(match response.status() {
            StatusCode::OK => Choice::Done(reply_json(response, MAX_REPLY).await?),
            StatusCode::CONFLICT => match reply_json(response, MAX_REPLY).await? {
                Refused::NotAllowed { reason } => Choice::NotAllowed(reason),
                Refused::Taken => Choice::Taken,
                Refused::TooSoon { change_from } => Choice::TooSoon(change_from),
            },
            StatusCode::NOT_FOUND => Choice::NotOffered,
            _ => return Err(Fault::Names),
        })
    }

    pub async fn give_up_own(&self, id: &str, name: &str) -> Result<Chosen> {
        let body = json!({ "name": name });
        let response = self.owner_request(Method::DELETE, id, PATH, body).await?;
        match response.status() {
            StatusCode::OK => reply_json(response, MAX_REPLY).await,
            _ => Err(Fault::Names),
        }
    }

    /// The certificate authority's question about the chosen name. `Changed` when the name isn't this server's now.
    pub async fn own_challenge(&self, id: &str, name: &str, values: &[String]) -> Result<()> {
        let body = json!({ "name": name, "values": values });
        let response = self
            .owner_request(Method::PUT, id, "/own-name/acme", body)
            .await?;
        match response.status() {
            StatusCode::NO_CONTENT => Ok(()),
            StatusCode::CONFLICT => Err(Fault::Changed),
            _ => Err(Fault::Names),
        }
    }
}
