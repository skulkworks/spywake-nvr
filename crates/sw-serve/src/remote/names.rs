pub(crate) mod clips;
pub(super) mod own;
pub(super) mod passes;
pub(super) mod plus;
pub(super) mod push;
pub(super) mod watch;

use super::{Fault, NAMES_DOMAIN, Result, private_load, private_save};
use axum::http::{Method, StatusCode, header};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rcgen::{KeyPair, PKCS_ED25519, PublicKeyData};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{io::ErrorKind, net::Ipv4Addr, path::Path};
use tokio_rustls::rustls::{
    SignatureScheme,
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
    sign::Signer,
};
use url::Url;

pub(crate) struct Names {
    pub client: reqwest::Client,
    pub base: Url,
    public_key: String,
    signer: Box<dyn Signer>,
}

#[derive(Deserialize)]
struct Name {
    id: String,
    #[serde(default)]
    recovery_set: bool,
}

impl Names {
    pub fn open(
        client: &reqwest::Client,
        base: &Url,
        data: &Path,
        registered: bool,
    ) -> Result<Self> {
        let path = data.join(super::INSTALL_KEY);
        let pem: String = match private_load(&path) {
            Ok(pem) => pem,
            Err(Fault::Io(e)) if e.kind() == ErrorKind::NotFound && !registered => {
                let key = KeyPair::generate_for(&PKCS_ED25519).map_err(|_| Fault::State)?;
                let pem = key.serialize_pem();
                private_save(&path, &pem)?;
                pem
            }
            Err(e) => return Err(e),
        };
        let key = KeyPair::from_pem(&pem).map_err(|_| Fault::State)?;
        if key.algorithm() != &PKCS_ED25519 {
            return Err(Fault::State);
        }
        let public_key = URL_SAFE_NO_PAD.encode(key.der_bytes());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let signer = crate::tls::provider()
            .key_provider
            .load_private_key(key)
            .map_err(|_| Fault::State)?
            .choose_scheme(&[SignatureScheme::ED25519])
            .ok_or(Fault::State)?;
        Ok(Self {
            client: client.clone(),
            base: base.clone(),
            public_key,
            signer,
        })
    }

    pub async fn register(&self, code: &Code) -> Result<String> {
        let name = self
            .registration(json!({ "public_key": self.public_key, "recovery_hash": code.hash() }))
            .await?;
        // A lost registration response can leave this key registered with an earlier hash.
        if !name.recovery_set {
            self.rotate(&name.id, code).await?;
        }
        Ok(name.id)
    }

    async fn registration(&self, body: serde_json::Value) -> Result<Name> {
        let response = self
            .client
            .post(self.base.join("/v1/register").map_err(|_| Fault::State)?)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|_| Fault::Names)?;
        if response.status() != StatusCode::OK {
            return Err(Fault::Names);
        }
        let name: Name = reply_json(response, 1024).await?;
        valid_id(&name.id).then_some(name).ok_or(Fault::Names)
    }

    pub async fn rotate(&self, id: &str, code: &Code) -> Result<()> {
        let rotated_at = time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
        self.put(
            id,
            "/recovery",
            json!({ "recovery_hash": code.hash(), "rotated_at": rotated_at }),
        )
        .await
    }

    pub async fn rebind(&self, id: &str, code: &Code, next: &Code) -> Result<()> {
        self.send(
            Method::POST,
            id,
            "/rebind",
            json!({
                "public_key": self.public_key,
                "recovery_secret": URL_SAFE_NO_PAD.encode(code.0),
                "recovery_hash": next.hash(),
            }),
        )
        .await
        .map(|_| ())
    }

    pub async fn owns(&self, id: &str) -> Result<bool> {
        match self
            .send(Method::GET, id, "/owner", serde_json::Value::Null)
            .await
        {
            Ok(_) => Ok(true),
            Err(Fault::Unauthorized) => Ok(false),
            Err(err) => Err(err),
        }
    }

    pub async fn put(&self, id: &str, suffix: &str, body: serde_json::Value) -> Result<()> {
        self.owner_request(Method::PUT, id, suffix, body)
            .await
            .map(|_| ())
    }

    pub async fn lan(&self, id: &str, sequence: u64, address: Option<Ipv4Addr>) -> Result<()> {
        let body = match address {
            Some(address) => json!({ "mode": "lan", "sequence": sequence, "addresses": [address] }),
            None => json!({ "mode": "none", "sequence": sequence }),
        };
        self.put(id, "/dns", body).await
    }

    pub async fn public(&self, id: &str, sequence: u64) -> Result<Ipv4Addr> {
        #[derive(Deserialize)]
        struct Public {
            address: Ipv4Addr,
        }
        let response = self
            .owner_request(
                Method::PUT,
                id,
                "/dns",
                json!({ "mode": "public", "sequence": sequence }),
            )
            .await?;
        Ok(reply_json::<Public>(response, 1024).await?.address)
    }

    async fn owner_request(
        &self,
        method: Method,
        id: &str,
        suffix: &str,
        body: serde_json::Value,
    ) -> Result<reqwest::Response> {
        let result = self.send(method, id, suffix, body).await;
        if matches!(result, Err(Fault::Unauthorized)) && !self.owns(id).await? {
            return Err(Fault::Moved);
        }
        result
    }

    async fn send(
        &self,
        method: Method,
        id: &str,
        suffix: &str,
        body: serde_json::Value,
    ) -> Result<reqwest::Response> {
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        let path = format!("/v1/names/{id}{suffix}");
        let response = self.send_signed(method, &path, body).await?;
        let rebind = suffix == "/rebind";
        match response.status() {
            StatusCode::NO_CONTENT => Ok(response),
            StatusCode::OK if matches!(suffix, "/dns" | "/relay-passes") => Ok(response),
            StatusCode::CONFLICT if suffix == "/relay-passes" => Err(Fault::Stopped),
            StatusCode::PAYMENT_REQUIRED => Err(Fault::NeedsPlus),
            StatusCode::OK | StatusCode::NOT_FOUND if matches!(suffix, "/watch" | "/alive") => {
                Ok(response)
            }
            StatusCode::OK | StatusCode::CONFLICT | StatusCode::NOT_FOUND
                if suffix.starts_with("/clips") =>
            {
                Ok(response)
            }
            // Each of them says something about the key, or the chosen name.
            StatusCode::OK
            | StatusCode::CONFLICT
            | StatusCode::NOT_FOUND
            | StatusCode::UNPROCESSABLE_ENTITY
                if suffix == "/plus" || suffix.starts_with("/own-name") =>
            {
                Ok(response)
            }
            StatusCode::UNAUTHORIZED if rebind => Err(Fault::RecoveryCode),
            StatusCode::UNAUTHORIZED => Err(Fault::Unauthorized),
            StatusCode::TOO_MANY_REQUESTS => Err(Fault::RateLimited(
                response
                    .headers()
                    .get(header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok()?.parse().ok())
                    .unwrap_or(3600),
            )),
            _ => Err(Fault::Names),
        }
    }

    async fn send_signed(
        &self,
        method: Method,
        path: &str,
        body: String,
    ) -> Result<reqwest::Response> {
        let timestamp = time::OffsetDateTime::now_utc().unix_timestamp();
        let hash = URL_SAFE_NO_PAD.encode(Sha256::digest(body.as_bytes()));
        let message = format!("{method}\n{path}\n{timestamp}\n{hash}");
        let signature = self
            .signer
            .sign(message.as_bytes())
            .map_err(|_| Fault::State)?;
        self.client
            .request(method, self.base.join(path).map_err(|_| Fault::State)?)
            .header("x-sw-timestamp", timestamp.to_string())
            .header("x-sw-signature", URL_SAFE_NO_PAD.encode(signature))
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .map_err(|_| Fault::Names)
    }
}

async fn reply_json<T: serde::de::DeserializeOwned>(
    mut response: reqwest::Response,
    most: usize,
) -> Result<T> {
    let mut body = Vec::new();
    while let Some(bytes) = response.chunk().await.map_err(|_| Fault::Names)? {
        if body.len() + bytes.len() > most {
            return Err(Fault::Names);
        }
        body.extend_from_slice(&bytes);
    }
    serde_json::from_slice(&body).map_err(|_| Fault::Names)
}

const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub(crate) struct Code([u8; 16]);

impl Code {
    pub fn generate() -> Result<Self> {
        let mut bytes = [0; 16];
        crate::tls::provider()
            .secure_random
            .fill(&mut bytes)
            .map_err(|_| Fault::State)?;
        Ok(Self(bytes))
    }

    pub fn parse(text: &str) -> Option<Self> {
        if text.len() > 64 {
            return None;
        }
        let mut value = 0_u128;
        let mut digits = 0;
        for byte in text
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace() && *byte != b'-')
        {
            let index = BASE32
                .iter()
                .position(|&c| c == byte.to_ascii_uppercase())?;
            value = value.checked_mul(32)?.checked_add(index as u128)?;
            digits += 1;
        }
        (digits == 26).then(|| Self(value.to_be_bytes()))
    }

    pub fn grouped(&self) -> String {
        let value = u128::from_be_bytes(self.0);
        let mut text = String::with_capacity(32);
        for i in 0..26 {
            if i > 0 && i % 4 == 0 {
                text.push('-');
            }
            text.push(BASE32[((value >> (5 * (25 - i))) & 31) as usize] as char);
        }
        text
    }

    fn hash(&self) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(self.0))
    }
}

pub(super) fn recovery_id(text: &str) -> Option<String> {
    let text = text.trim().to_ascii_lowercase();
    if valid_id(&text) {
        return Some(text);
    }
    let named_id = |host: &str| {
        let (id, domain) = host.split_once('.')?;
        (domain == NAMES_DOMAIN && valid_id(id)).then(|| id.to_owned())
    };
    if let Some(id) = named_id(&text) {
        return Some(id);
    }
    let url = Url::parse(&text).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    named_id(url.host_str()?)
}

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 10
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
}
