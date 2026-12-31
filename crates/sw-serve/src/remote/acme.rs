use super::{Fault, Result, dns, names::Names, private_load, private_save};
use axum::{
    body::{Body, to_bytes},
    http::{Request, Response},
};
use instant_acme::{
    Account, AccountCredentials, AuthorizationStatus, BodyWrapper, BytesResponse, ChallengeType,
    HttpClient, Identifier, NewAccount, NewOrder, OrderStatus, RetryPolicy,
};
use rcgen::{CertificateParams, DistinguishedName, KeyPair, PKCS_ECDSA_P256_SHA256};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{future::Future, io::ErrorKind, path::Path, pin::Pin, time::Duration};
use tokio::{sync::watch, time::Instant};
use url::Url;

/// Route 53 has a change on all its servers within 60 seconds, as a rule.
const PROPAGATION: Duration = Duration::from_secs(90);
/// Each of our name servers stands in many places and we ask the nearest. The CA also asks from others.
const ELSEWHERE: Duration = Duration::from_secs(10);

struct AcmeHttp {
    client: reqwest::Client,
    origin: url::Origin,
}

impl HttpClient for AcmeHttp {
    fn request(
        &self,
        request: Request<BodyWrapper<axum::body::Bytes>>,
    ) -> Pin<Box<dyn Future<Output = std::result::Result<BytesResponse, instant_acme::Error>> + Send>>
    {
        let client = self.client.clone();
        let origin = self.origin.clone();
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let url = Url::parse(&parts.uri.to_string()).map_err(|_| "invalid ACME endpoint")?;
            if url.origin() != origin || !url.username().is_empty() || url.password().is_some() {
                return Err("ACME endpoint is outside its directory origin".into());
            }
            let mut response = client
                .request(parts.method, url)
                .headers(parts.headers)
                .body(
                    to_bytes(Body::new(body), 256 * 1024)
                        .await
                        .map_err(|e| instant_acme::Error::Other(Box::new(e)))?,
                )
                .send()
                .await
                .map_err(|e| instant_acme::Error::Other(Box::new(e)))?;
            let mut out = Response::builder().status(response.status());
            if let Some(headers) = out.headers_mut() {
                *headers = response.headers().clone();
            }
            let mut body = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|e| instant_acme::Error::Other(Box::new(e)))?
            {
                if body.len() + chunk.len() > 256 * 1024 {
                    return Err("ACME response exceeds the size limit".into());
                }
                body.extend_from_slice(&chunk);
            }
            Ok(out.body(Body::from(body))?.into())
        })
    }
}

#[derive(Serialize, Deserialize)]
struct SavedAccount {
    directory: Url,
    credentials: AccountCredentials,
}

async fn account(client: &reqwest::Client, directory: &Url, data: &Path) -> Result<Account> {
    let builder = Account::builder_with_http(Box::new(AcmeHttp {
        client: client.clone(),
        origin: directory.origin(),
    }));
    let path = data.join("names-acme-account.json");
    match private_load::<SavedAccount>(&path) {
        Ok(account) if account.directory == *directory => {
            return builder
                .from_credentials(account.credentials)
                .await
                .map_err(acme_error);
        }
        Ok(_) => {}
        Err(Fault::Io(e)) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let (account, credentials) = builder
        .create(
            &NewAccount {
                contact: &[],
                terms_of_service_agreed: true,
                only_return_existing: false,
            },
            directory.to_string(),
            None,
        )
        .await
        .map_err(acme_error)?;
    private_save(
        &path,
        &SavedAccount {
            directory: directory.clone(),
            credentials,
        },
    )?;
    Ok(account)
}

pub(super) fn certificate_key(data: &Path) -> Result<KeyPair> {
    let path = data.join("names-cert-key.json");
    match private_load::<String>(&path) {
        Ok(pem) => KeyPair::from_pem(&pem).map_err(|_| Fault::State),
        Err(Fault::Io(e)) if e.kind() == ErrorKind::NotFound => {
            let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|_| Fault::State)?;
            private_save(&path, &key.serialize_pem())?;
            Ok(key)
        }
        Err(e) => Err(e),
    }
}

/// Waits until the CA should find the challenge: as soon as our name servers have it, or `PROPAGATION` when they can't
/// be asked. After a failure (`patient`) it always waits that long.
async fn propagated(answers: Vec<(&str, String)>, patient: bool) {
    let latest = Instant::now() + PROPAGATION;
    let there = async {
        for (label, value) in answers {
            let label = format!("_acme-challenge.{label}");
            let record = dns::Record::Texts(vec![value]);
            if !dns::everywhere(&label, record, latest - Instant::now()).await {
                return false;
            }
        }
        true
    };
    if !patient && there.await {
        tokio::time::sleep(ELSEWHERE).await;
    } else {
        tokio::time::sleep_until(latest).await;
    }
}

/// Has our DNS answer the CA's question about the automatic name or, with `own`, about the chosen one.
async fn answer(names: &Names, id: &str, own: Option<&str>, values: &[String]) -> Result<()> {
    match own {
        Some(own) => names.own_challenge(id, own, values).await,
        None => names.put(id, "/acme", json!({ "values": values })).await,
    }
}

/// A certificate for the automatic name, and for the chosen one `own` with it.
// A change interrupts CA calls and the propagation wait. Each DNS request is awaited before cleanup,
// so a challenge write started by this task cannot race its own delete.
#[expect(clippy::too_many_arguments)]
pub(super) async fn issue(
    names: &Names,
    id: &str,
    own: Option<&str>,
    directory: &Url,
    data: &Path,
    key: &KeyPair,
    patient: bool,
    changed: &mut watch::Receiver<()>,
) -> Result<String> {
    // Each name with its label in our domain, the automatic one first.
    let labels = [Some(id), own];
    let labels = labels.iter().flatten();
    let domains: Vec<(&str, String)> = labels.map(|label| (*label, super::domain(label))).collect();
    let key_names: Vec<Identifier> = (domains.iter())
        .map(|(_, domain)| Identifier::Dns(domain.clone()))
        .collect();
    let mut attempted_dns = Vec::new();
    let result = async {
        let account = cancellable(changed, account(&names.client, directory, data)).await?;
        let mut order = cancellable(changed, async {
            account
                .new_order(&NewOrder::new(&key_names))
                .await
                .map_err(acme_error)
        })
        .await?;
        let mut values = Vec::new();
        let mut authorizations = order.authorizations();
        while let Some(item) =
            cancellable(changed, async { Ok(authorizations.next().await) }).await?
        {
            let mut auth = item.map_err(acme_error)?;
            match auth.status {
                AuthorizationStatus::Valid => continue,
                AuthorizationStatus::Pending => {}
                _ => return Err(Fault::Acme),
            }
            let challenge = auth.challenge(ChallengeType::Dns01).ok_or(Fault::Acme)?;
            let identifier = challenge.identifier().to_string();
            let (label, _) = (domains.iter())
                .find(|(_, domain)| *domain == identifier)
                .ok_or(Fault::Acme)?;
            values.push((*label, challenge.key_authorization().dns_value()));
        }
        if !values.is_empty() {
            if changed.has_changed().unwrap_or(true) {
                return Err(Fault::Changed);
            }
            for (label, value) in &values {
                let own = own.filter(|own| own == label);
                attempted_dns.push(own);
                answer(names, id, own, std::slice::from_ref(value)).await?;
            }
            if !super::test_http(directory) {
                cancellable(changed, async {
                    propagated(values, patient).await;
                    Ok(())
                })
                .await?;
            }
            let mut authorizations = order.authorizations();
            while let Some(item) =
                cancellable(changed, async { Ok(authorizations.next().await) }).await?
            {
                let mut auth = item.map_err(acme_error)?;
                if auth.status == AuthorizationStatus::Pending {
                    let mut challenge = auth.challenge(ChallengeType::Dns01).ok_or(Fault::Acme)?;
                    cancellable(changed, async {
                        challenge.set_ready().await.map_err(acme_error)
                    })
                    .await?;
                }
            }
        }
        let retry = RetryPolicy::new().timeout(Duration::from_secs(120));
        let status = cancellable(changed, async {
            order.poll_ready(&retry).await.map_err(acme_error)
        })
        .await?;
        if status != OrderStatus::Ready {
            return Err(Fault::Acme);
        }
        let mut params = CertificateParams::new(
            domains
                .into_iter()
                .map(|(_, domain)| domain)
                .collect::<Vec<_>>(),
        )
        .map_err(|_| Fault::State)?;
        params.distinguished_name = DistinguishedName::new();
        let csr = params.serialize_request(key).map_err(|_| Fault::State)?;
        cancellable(changed, async {
            order.finalize_csr(csr.der()).await.map_err(acme_error)?;
            order.poll_certificate(&retry).await.map_err(acme_error)
        })
        .await
    }
    .await;
    for own in attempted_dns {
        if matches!(result, Err(Fault::Moved)) {
            break;
        }
        if matches!(answer(names, id, own, &[]).await, Err(Fault::Moved)) {
            return Err(Fault::Moved);
        }
    }
    result
}

// Don't mark the watch value as observed here. The runner still has to handle the switch.
async fn cancellable<T>(
    change: &watch::Receiver<()>,
    task: impl Future<Output = Result<T>>,
) -> Result<T> {
    let mut change = change.clone();
    tokio::select! {
        biased;
        _ = change.changed() => Err(Fault::Changed),
        result = task => result,
    }
}

fn acme_error(error: instant_acme::Error) -> Fault {
    #[cfg(test)]
    eprintln!("local ACME test: {error:?}");
    match error {
        instant_acme::Error::Api(problem)
            if problem.r#type.as_deref() == Some("urn:ietf:params:acme:error:rateLimited") =>
        {
            Fault::AcmeLimit
        }
        _ => Fault::Acme,
    }
}
