//! Clips sent with a link, at the names service.
use super::{Names, reply_json};
use crate::remote::{Fault, Result};
use axum::http::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};

/// What the service has of this server's clips.
#[derive(Clone, Deserialize)]
pub(crate) struct Clips {
    pub clips: Vec<Clip>,
    pub limits: Limits,
    pub used: Used,
}

/// One of them. Its number is half of the link, so it has no `Debug`.
#[derive(Clone, Deserialize)]
pub(crate) struct Clip {
    pub clip: String,
    pub stops_at: i64,
    pub opened: u64,
    pub last_opened_at: Option<i64>,
}

/// How much there may be at a time, and a day.
#[derive(Clone, Copy, Debug, Deserialize)]
pub(crate) struct Limits {
    pub clips: u64,
    pub bytes: u64,
    pub clip_bytes: u64,
    pub a_day: u64,
}

/// How much of it is taken.
#[derive(Clone, Copy, Debug, Deserialize)]
pub(crate) struct Used {
    pub clips: u64,
    pub bytes: u64,
    pub today: u64,
}

/// A clip the service waits for, and what lets this server send it. It has no `Debug`.
#[derive(Deserialize)]
pub(crate) struct NewClip {
    pub clip: String,
    pub upload: String,
    pub stops_at: i64,
}

/// What the service said to a new clip.
pub(crate) enum Begun {
    Clip(NewClip),
    /// A limit was reached, and which one.
    Limit(String),
}

/// 50 clips take about 8 KB.
const MAX_LIST: usize = 64 * 1024;
const MAX_REPLY: usize = 4 * 1024;

/// A part of a link, as the service makes them: nothing that could lead an address somewhere else.
fn plain(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl Names {
    /// This server's clips, or `None` while nothing like that is offered to it.
    pub async fn clips(&self, id: &str) -> Result<Option<Clips>> {
        let response = self
            .owner_request(Method::GET, id, "/clips", Value::Null)
            .await?;
        match response.status() {
            StatusCode::OK => reply_json(response, MAX_LIST).await.map(Some),
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(Fault::Names),
        }
    }

    /// Announces a clip by the sizes of its locked files. `None` while it isn't offered.
    pub async fn begin_clip(&self, id: &str, days: u8, files: Value) -> Result<Option<Begun>> {
        #[derive(Deserialize)]
        struct Why {
            why: String,
        }
        let body = json!({ "days": days, "files": files });
        let response = self.owner_request(Method::POST, id, "/clips", body).await?;
        match response.status() {
            StatusCode::OK => {
                let new: NewClip = reply_json(response, MAX_REPLY).await?;
                let good = plain(&new.clip, 22) && plain(&new.upload, 43) && new.stops_at > 0;
                let begun = good.then_some(Begun::Clip(new)).ok_or(Fault::Names)?;
                Ok(Some(begun))
            }
            StatusCode::CONFLICT => {
                let Why { why } = reply_json(response, MAX_REPLY).await?;
                Ok(Some(Begun::Limit(why)))
            }
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(Fault::Names),
        }
    }

    /// A file has been sent. The pieces to send again, none when it is whole, or `None` when the clip has gone.
    pub async fn clip_done(&self, id: &str, clip: &str, file: &str) -> Result<Option<Vec<u32>>> {
        #[derive(Deserialize)]
        struct Missing {
            missing: Vec<u32>,
        }
        let path = format!("/clips/{clip}/done");
        let response = self
            .owner_request(Method::POST, id, &path, json!({ "file": file }))
            .await?;
        match response.status() {
            StatusCode::NO_CONTENT => Ok(Some(vec![])),
            StatusCode::CONFLICT => {
                let Missing { missing } = reply_json(response, MAX_REPLY).await?;
                // A refusal that names none would have this server ask for ever.
                (!missing.is_empty())
                    .then_some(Some(missing))
                    .ok_or(Fault::Names)
            }
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(Fault::Names),
        }
    }

    /// Ends a clip, whether it is still there or not. False while nothing like that is offered to this server.
    pub async fn end_clip(&self, id: &str, clip: &str) -> Result<bool> {
        let path = format!("/clips/{clip}");
        let response = self
            .owner_request(Method::DELETE, id, &path, Value::Null)
            .await?;
        match response.status() {
            StatusCode::NO_CONTENT => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            _ => Err(Fault::Names),
        }
    }
}
